//! Context checks are evaluated on a candidate shake and during animation, never
//! by an idle polling loop. The desktop and taskbar must not count as full-screen.
use crate::{
    com::{
        IPropertyStore, PKEY_AppUserModel_ID, PROPVARIANT, PropVariantClear, PropVariantToString,
        SHGetPropertyStoreForWindow,
    },
    config::Settings,
    media::Media,
    platform::{OwnedHandle, from_wide},
};
use std::{
    cell::Cell,
    ptr::{null, null_mut},
};
use windows_core::{Interface, PWSTR};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    Storage::Packaging::Appx::GetApplicationUserModelId,
    System::Threading::*,
    UI::{Accessibility::*, WindowsAndMessaging::*},
};
use windows_sys::core::w;

pub const CONTEXT_CHANGE: u32 = WM_APP + 9;
thread_local! {static WATCHER:Cell<HWND>=const{Cell::new(null_mut())};}

unsafe extern "system" fn event(
    _: HWINEVENTHOOK,
    kind: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if hwnd.is_null() || object != OBJID_WINDOW || child != 0 {
        return;
    }
    if kind != EVENT_SYSTEM_FOREGROUND && unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    WATCHER.with(|slot| {
        let host = slot.get();
        if !host.is_null() {
            unsafe {
                PostMessageW(host, CONTEXT_CHANGE, kind as WPARAM, hwnd as LPARAM);
            }
        }
    });
}

pub struct Watch([HWINEVENTHOOK; 2]);

impl Watch {
    pub fn new(hwnd: HWND) -> Self {
        WATCHER.with(|slot| slot.set(hwnd));
        let hook = |from, to| unsafe {
            SetWinEventHook(
                from,
                to,
                null_mut(),
                Some(event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        Self([
            hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            hook(EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
        ])
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        WATCHER.with(|slot| slot.set(null_mut()));
        for h in self.0 {
            if !h.is_null() {
                unsafe {
                    UnhookWinEvent(h);
                }
            }
        }
    }
}

#[derive(Default)]
struct Window {
    hwnd: HWND,
    exe: String,
    class: String,
    aumid: String,
    window_id: Option<String>,
}

fn explicit_window_id(hwnd: HWND) -> String {
    let mut attr = PROPVARIANT::default();
    let mut buf = [0u16; 256];
    unsafe {
        let mut ptr = null_mut();
        if SHGetPropertyStoreForWindow(hwnd.cast(), &IPropertyStore::IID, &mut ptr).is_err()
            || ptr.is_null()
        {
            return String::new();
        }
        let store = IPropertyStore::from_raw(ptr);
        let success = store.GetValue(&PKEY_AppUserModel_ID, &mut attr).is_ok()
            && PropVariantToString(&attr, PWSTR(buf.as_mut_ptr()), buf.len() as u32).is_ok();
        let _ = PropVariantClear(&mut attr);
        if success {
            return from_wide(&buf).to_lowercase();
        }
    }
    String::new()
}

fn class_name(hwnd: HWND) -> String {
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    String::from_utf16_lossy(&class[..n as usize]).to_ascii_lowercase()
}

impl Window {
    fn query(hwnd: HWND) -> Self {
        let mut result = Self {
            hwnd,
            ..Default::default()
        };
        if hwnd.is_null() {
            return result;
        }
        result.class = class_name(hwnd);
        let mut pid = 0;
        unsafe {
            // On Windows 10 the outer ApplicationFrameHost belongs to the
            // system. The child CoreWindow carries the real package identity.
            let child = if result.class == "applicationframewindow" {
                FindWindowExW(hwnd, null_mut(), w!("Windows.UI.Core.CoreWindow"), null())
            } else {
                null_mut()
            };
            GetWindowThreadProcessId(if child.is_null() { hwnd } else { child }, &mut pid);
            if pid == 0 {
                return result;
            }
            let handle = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid));
            if !handle.0.is_null() {
                let mut path = [0u16; 2048];
                let mut len = path.len() as u32;
                if QueryFullProcessImageNameW(handle.0, 0, path.as_mut_ptr(), &mut len) != 0 {
                    let full = from_wide(&path[..len as usize]);
                    result.exe = full.rsplit('\\').next().unwrap_or("").to_lowercase();
                }
                len = path.len() as u32;
                if GetApplicationUserModelId(handle.0, &mut len, path.as_mut_ptr()) == ERROR_SUCCESS
                {
                    result.aumid = from_wide(&path[..len as usize]).to_lowercase();
                }
            }
        }
        result
    }

    fn matches_any(&self, rules: &[String]) -> bool {
        rules.iter().any(|rule| {
            (!self.exe.is_empty() && rule == &self.exe)
                || (!self.aumid.is_empty()
                    && rule.strip_prefix("app:") == Some(self.aumid.as_str()))
        })
    }

    fn is_capture(&self, cfg: &Settings) -> bool {
        self.matches_any(&cfg.capture_apps) || capture_class(&self.class)
    }

    fn playing(&mut self, media: &Media, settings: &Settings) -> bool {
        if !media.active() {
            return false;
        }
        if media.playing_in(&self.exe, &self.aumid)
            || settings
                .video_ids(&self.exe)
                .any(|id| media.playing_in("", id))
        {
            return true;
        }
        // Win32 browser profiles can assign a distinct AppUserModelID per
        // window, even when the process has no package identity.
        let id = self
            .window_id
            .get_or_insert_with(|| explicit_window_id(self.hwnd));
        !id.is_empty() && media.playing_in("", id)
    }

    fn is_fullscreen(&self, pointer: POINT) -> bool {
        self.covers(unsafe { MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST) })
    }

    fn covers(&self, screen: HMONITOR) -> bool {
        if self.hwnd.is_null()
            || matches!(
                self.class.as_str(),
                "progman" | "workerw" | "shell_traywnd" | "shell_secondarytraywnd" | "#32769"
            )
        {
            return false;
        }
        let mut rect = RECT::default();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            if GetWindowRect(self.hwnd, &mut rect) == 0
                || GetMonitorInfoW(screen, &mut monitor) == 0
            {
                return false;
            }
            // An ordinary maximized document with a caption is not video.
            if IsZoomed(self.hwnd) != 0
                && GetWindowLongW(self.hwnd, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION
            {
                return false;
            }
        }
        let m = monitor.rcMonitor;
        rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
    }

    fn selection_after_shortcut(&self, cfg: &Settings) -> bool {
        // Newer versions can reuse the generic class of their chat window.
        // A full-monitor surface *appearing* during the screenshot shortcut's
        // short grace period is much more specific than excluding the messenger.
        (messenger(&self.exe) || self.matches_any(&cfg.capture_apps))
            && self.covers(unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) })
    }
}

fn messenger(exe: &str) -> bool {
    matches!(
        exe,
        "wechat.exe" | "weixin.exe" | "wechatappex.exe" | "qq.exe" | "qqnt.exe" | "tim.exe"
    )
}

fn capture_class(class: &str) -> bool {
    matches!(
        class,
        "screenclippinghost"
            | "microsoft-windows-snippercaptureform"
            | "snippingtoolcapturewindow"
            | "snippingtooloverlay"
            | "screenshotswindow"
            | "screenshotwindow"
            | "wechatcapturewnd"
            | "txguiscreenshots"
            | "txguiscreenshot"
            | "qqcapturewindow"
            | "screencapturewnd"
            | "wx_screenshot_window"
    ) || class.contains("screenclipping")
        || class.contains("snippingoverlay")
}

#[cfg(test)]
pub fn test_video_in_window(hwnd: HWND, media: &Media, cfg: &Settings) -> bool {
    Window::query(hwnd).playing(media, cfg)
}

#[derive(Default)]
pub struct Policy {
    foreground: Window,
    pointed: Window,
    capture_windows: Vec<HWND>,
    quiet_until: u64,
}

impl Policy {
    pub fn screenshot(&mut self, now: u64) {
        // Instant screenshots may not have windows. For longer interactions
        // foreground and visible selection-window checks take over.
        self.quiet_until = now + 2000;
    }

    pub fn quiet(&self, now: u64) -> bool {
        now < self.quiet_until
    }

    pub fn notify(&mut self, kind: u32, hwnd: HWND, now: u64, cfg: &Settings) -> bool {
        if self.pointed.hwnd == hwnd {
            self.pointed = Window::default();
        }
        if kind == EVENT_SYSTEM_FOREGROUND {
            self.foreground = Window::default();
        }
        if kind == EVENT_OBJECT_HIDE {
            let count = self.capture_windows.len();
            self.capture_windows.retain(|&h| h != hwnd);
            return count != self.capture_windows.len();
        } else if kind == EVENT_OBJECT_SHOW
            && !self.capture_windows.contains(&hwnd)
            && self.capture_windows.len() < 16
            && (capture_class(&class_name(hwnd))
                || self.quiet(now) && Window::query(hwnd).selection_after_shortcut(cfg))
        {
            self.capture_windows.push(hwnd);
            return true;
        }
        false
    }

    pub fn blocked(
        &mut self,
        now: u64,
        p: POINT,
        overlay: HWND,
        cfg: &Settings,
        media: Option<&Media>,
    ) -> bool {
        if self.quiet(now) {
            return true;
        }
        self.capture_windows
            .retain(|&w| unsafe { IsWindowVisible(w) != 0 });
        if !self.capture_windows.is_empty() {
            return true;
        }
        let front = unsafe { GetForegroundWindow() };
        if self.foreground.hwnd != front {
            self.foreground = Window::query(front);
        }
        if self.foreground.is_capture(cfg) {
            return true;
        }

        let mut h = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) };
        if !overlay.is_null() && h == overlay {
            h = unsafe {
                ChildWindowFromPointEx(
                    GetDesktopWindow(),
                    p,
                    CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT | CWP_SKIPDISABLED,
                )
            };
        }
        if h != self.pointed.hwnd {
            self.pointed = Window::query(h);
        }
        let w = &mut self.pointed;
        w.is_capture(cfg)
            || w.matches_any(&cfg.excluded)
            || cfg.fullscreen && w.is_fullscreen(p)
            || cfg.video && media.is_some_and(|m| w.playing(m, cfg))
    }
}

#[cfg(test)]
mod desktop_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_rules_match_executable_or_packaged_app_identity() {
        let window = Window {
            exe: "photo.exe".into(),
            aumid: "photos_123!editor".into(),
            ..Default::default()
        };
        assert!(window.matches_any(&["photo.exe".into()]));
        assert!(window.matches_any(&["app:photos_123!editor".into()]));
        assert!(!window.matches_any(&["photo.exe=video".into(), "app:photos_123!viewer".into()]));
        assert!(!Window::default().matches_any(&["".into(), "app:".into()]));
        assert!(window.is_capture(&Settings {
            capture_apps: vec!["app:photos_123!editor".into()],
            ..Default::default()
        }));
    }

    #[test]
    fn snip_cooldown_and_window_class_rules() {
        let mut policy = Policy::default();
        policy.screenshot(100);
        assert!(policy.quiet(2000));
        assert!(!policy.quiet(2100));
        assert!(capture_class("wechatcapturewnd"));
        assert!(capture_class("txguiscreenshots"));
        assert!(messenger("weixin.exe"));
        assert!(messenger("qq.exe"));
        assert!(!messenger("notepad.exe"));
        assert!(!capture_class("wechatmainwndforpc"));
        assert!(!capture_class("chrome_widgetwin_1"));
    }

    #[test]
    fn a_matching_selection_window_must_be_full_size_and_recent() {
        let mut policy = Policy::default();
        let mut cfg = Settings {
            fullscreen: false,
            ..Default::default()
        };
        let file = std::env::current_exe().unwrap();
        cfg.capture_apps
            .push(file.file_name().unwrap().to_string_lossy().to_lowercase());
        unsafe {
            let screen = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            assert_ne!(GetMonitorInfoW(screen, &mut info), 0);
            let r = info.rcMonitor;
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                null(),
                WS_POPUP,
                r.left,
                r.top,
                120,
                80,
                null_mut(),
                null_mut(),
                crate::platform::instance(),
                null(),
            );
            assert!(!h.is_null());
            policy.screenshot(100);
            assert!(!policy.notify(EVENT_OBJECT_SHOW, h, 120, &cfg));
            SetWindowPos(
                h,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            assert_eq!(IsWindowVisible(h), 0);
            assert!(Window::query(h).is_fullscreen(POINT::default()));
            assert!(policy.notify(EVENT_OBJECT_SHOW, h, 400, &cfg));
            assert_eq!(policy.capture_windows, [h]);
            assert!(policy.notify(EVENT_OBJECT_HIDE, h, 8100, &cfg));
            assert!(policy.capture_windows.is_empty());
            assert!(!policy.notify(EVENT_OBJECT_SHOW, h, 8300, &cfg));
            DestroyWindow(h);
        }
    }
}
