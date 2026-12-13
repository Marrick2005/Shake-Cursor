use crate::{
    art::{Artwork, role_for},
    config::Settings,
    graphics::{Graphics, Scene, scaled_size},
    guard::Guard,
    platform::{TrimHeapOnDrop, instance, now_ms},
};
use std::{
    collections::VecDeque,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

unsafe extern "system" fn pass_through(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => 1,
        WM_CLOSE => 0,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

struct Popup {
    hwnd: HWND,
    excluded: bool,
}

impl Popup {
    fn create() -> Option<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        let class = *CLASS.get_or_init(|| unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(pass_through),
                hInstance: instance(),
                lpszClassName: w!("ShakeCursor.Overlay"),
                ..Default::default()
            })
        });
        if class == 0 {
            return None;
        }
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                class as usize as _,
                null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                instance(),
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let mut popup = Self {
                hwnd,
                excluded: false,
            };
            let disable = 1_i32;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&raw const disable).cast(),
                4,
            );
            if SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
                return None;
            }
            popup.excluded = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) != 0;
            Some(popup)
        }
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

pub fn cursor() -> Option<CURSORINFO> {
    let mut ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetCursorInfo(&mut ci) } == 0
        || ci.hCursor.is_null()
        || ci.flags & CURSOR_SHOWING == 0
        || ci.flags & CURSOR_SUPPRESSED != 0
    {
        return None;
    }
    Some(ci)
}

struct Cached {
    cursor: HCURSOR,
    monitor: HMONITOR,
    art: Artwork,
    bytes: usize,
    start: u64,
}

/// A brief shake over text or links can alternate the same two handles many
/// times. Keep at most three recent cursors within a 2 MiB pixel budget. A
/// single larger ANI is allowed, but never retained alongside other artwork.
#[derive(Default)]
struct Cache(VecDeque<Cached>);

impl Cache {
    fn select(
        &mut self,
        cursor: HCURSOR,
        monitor: HMONITOR,
        load: impl FnOnce() -> Option<Artwork>,
    ) -> Option<(&Cached, bool)> {
        let key = |c: &Cached| c.cursor == cursor && c.monitor == monitor;
        let changed = self.0.front().is_none_or(|c| !key(c));
        if changed {
            if let Some(index) = self.0.iter().position(key) {
                let entry = self.0.remove(index)?;
                self.0.push_front(entry);
            } else {
                let art = load()?;
                let bytes = art
                    .frames
                    .iter()
                    .map(|image| image.pixels.capacity() * 4)
                    .sum::<usize>();
                let start = self
                    .0
                    .iter()
                    .find(|c| c.cursor == cursor)
                    .map_or_else(now_ms, |c| c.start);
                while !self.0.is_empty()
                    && (self.0.len() >= 3
                        || self.0.iter().map(|c| c.bytes).sum::<usize>() + bytes > 2 * 1024 * 1024)
                {
                    self.0.pop_back();
                }
                self.0.push_front(Cached {
                    cursor,
                    monitor,
                    art,
                    bytes,
                    start,
                });
            }
        }
        Some((self.0.front()?, changed))
    }
}

/// The window always has the full zoom dimensions. Scaling around its *fixed*
/// hotspot avoids drift, including when the left/top coordinates are negative.
fn placement(
    p: POINT,
    full: (u32, u32),
    size: (f32, f32),
    hot: (f32, f32),
) -> (i32, i32, (f32, f32)) {
    let x = (hot.0 * full.0 as f32).round() as i32;
    let y = (hot.1 * full.1 as f32).round() as i32;
    (
        p.x - x,
        p.y - y,
        (x as f32 - hot.0 * size.0, y as f32 - hot.1 * size.1),
    )
}

pub struct Overlay {
    guard: Guard,
    scene: Scene,
    graphics: Graphics,
    popup: Popup,
    cache: Cache,
    visible: bool,
    last_rect: Option<(i32, i32, u32, u32)>,
    _trim: TrimHeapOnDrop,
}

impl Overlay {
    pub fn new() -> Option<Self> {
        let mut guard = Guard::start().ok()?;
        let popup = Popup::create()?;
        let graphics = Graphics::new().ok()?;
        let scene = graphics.scene(popup.hwnd).ok()?;
        if !guard.initialize() {
            return None;
        }
        Some(Self {
            guard,
            scene,
            graphics,
            popup,
            cache: Cache::default(),
            visible: false,
            last_rect: None,
            _trim: TrimHeapOnDrop,
        })
    }

    pub fn excludes_capture(&self) -> bool {
        self.popup.excluded
    }
    pub fn hwnd(&self) -> HWND {
        self.popup.hwnd
    }

    pub fn pending(&self) -> Option<HANDLE> {
        self.guard.pending()
    }

    pub fn prepare(&mut self) -> bool {
        self.guard.prepare()
    }

    // The first surface can be committed while the popup is still hidden.
    // The engine re-queries the real cursor, monitor and rules before showing.
    pub fn prime(&mut self, ci: CURSORINFO, cfg: &Settings) -> bool {
        self.paint(ci, 1.0, cfg).is_some()
    }

    fn paint(
        &mut self,
        ci: CURSORINFO,
        scale: f32,
        cfg: &Settings,
    ) -> Option<(i32, i32, u32, u32)> {
        let monitor = unsafe { MonitorFromPoint(ci.ptScreenPos, MONITOR_DEFAULTTONEAREST) };
        let (cached, changed) = self.cache.select(ci.hCursor, monitor, || {
            let role = role_for(ci.hCursor);
            self.graphics
                .load_on(ci.hCursor, role, cfg, monitor)
                .map(|(a, _)| a)
        })?;
        if changed {
            self.scene.invalidate();
        }
        let art = &cached.art;
        let index = art.frame_index(now_ms().saturating_sub(cached.start));
        let source = &art.frames[index];
        let full = scaled_size(art.width, art.height, cfg.tuning.max_scale());
        let size = (
            (art.width as f32 * scale).min(full.0 as f32),
            (art.height as f32 * scale).min(full.1 as f32),
        );
        let (left, top, offset) = placement(ci.ptScreenPos, full, size, source.hotspot);
        self.scene.draw(source, index, full, size, offset).ok()?;
        Some((left, top, full.0, full.1))
    }

    pub fn show(&mut self, ci: CURSORINFO, scale: f32, cfg: &Settings) -> bool {
        if self.pending().is_some() || !self.visible && ci.flags & CURSOR_SHOWING == 0 {
            return false;
        }
        let Some(rect @ (left, top, width, height)) = self.paint(ci, scale, cfg) else {
            return false;
        };
        if !self.visible && self.scene.flush().is_err() {
            return false;
        }
        if self.last_rect != Some(rect) || !self.visible {
            let shown = unsafe {
                SetWindowPos(
                    self.popup.hwnd,
                    HWND_TOPMOST,
                    left,
                    top,
                    width as i32,
                    height as i32,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                )
            };
            if shown == 0 {
                return false;
            }
            self.last_rect = Some(rect);
        }
        self.visible = true;
        self.guard.hide(now_ms())
    }

    pub fn stop(&mut self) {
        self.guard.restore();
        if self.visible {
            unsafe {
                ShowWindow(self.popup.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hot_cache_reuses_then_evicts_by_count_and_memory() {
        let mut cache = Cache::default();
        let make = |side: u32| {
            Some(Artwork::single(
                32,
                32,
                crate::art::Image {
                    width: side,
                    height: side,
                    pixels: vec![0; (side * side) as usize],
                    hotspot: (0., 0.),
                },
            ))
        };
        let screen = null_mut();
        let [arrow, text, link, other] = [0, 2, 1, 3].map(crate::art::role_handle);
        for cursor in [arrow, text, link] {
            assert!(cache.select(cursor, screen, || make(128)).unwrap().1);
        }
        assert!(cache.select(arrow, screen, || None).unwrap().1);
        assert!(!cache.select(arrow, screen, || None).unwrap().1);
        cache.select(other, screen, || make(128)).unwrap();
        assert!(cache.select(text, screen, || None).is_none());
        cache.select(text, screen, || make(1024)).unwrap();
        assert_eq!(cache.0.len(), 1);
        cache.select(arrow, screen, || make(128)).unwrap();
        assert_eq!(cache.0.len(), 1);
    }

    #[test]
    fn fixed_hotspot_on_negative_coordinate_monitor() {
        let pointer = POINT { x: -1575, y: -14 };
        for hot in [(0.0, 0.0), (0.237, 0.622), (1.0, 1.0)] {
            for n in 10..=80 {
                let d = (32. * n as f32 / 10., 48. * n as f32 / 10.);
                let (x, y, (tx, ty)) = placement(pointer, (256, 384), d, hot);
                assert!((x as f32 + tx + hot.0 * d.0 - pointer.x as f32).abs() < 0.01);
                assert!((y as f32 + ty + hot.1 * d.1 - pointer.y as f32).abs() < 0.01);
            }
        }
    }

    #[test]
    fn hidden_overlay_composes_and_requests_capture_exclusion() {
        let popup = Popup::create().unwrap();
        let mut affinity = 0;
        let actual = unsafe { GetWindowDisplayAffinity(popup.hwnd, &mut affinity) };
        println!(
            "WDA request={}, read={}, value={affinity}",
            popup.excluded, actual
        );
        let graphics = Graphics::new().unwrap();
        let mut scene = graphics.scene(popup.hwnd).unwrap();
        let icon = crate::art::role_handle(0);
        let (a, _) = graphics.load(icon, Some(0), &Settings::default()).unwrap();
        scene
            .draw(&a.frames[0], 0, (128, 128), (80., 80.), (0., 0.))
            .unwrap();
        scene.flush().unwrap();
        assert_eq!(unsafe { IsWindowVisible(popup.hwnd) }, 0);
        assert!(popup.excluded);
        assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE);
    }
}

#[cfg(test)]
mod desktop_test;
