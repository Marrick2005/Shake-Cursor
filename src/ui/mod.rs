//! Native settings panel. Windows owns focus, keyboard navigation, range logic,
//! edit controls and the file chooser. We paint the surrounding chrome ourselves.
#[cfg(test)]
mod desktop_test;
mod paint;
mod render;
mod rules;
mod slider;

use super::{
    art::{self, Artwork},
    config::{self, ROLES, Settings, Svg},
    graphics::Graphics,
    motion::{Animation, SLIDERS},
    platform::{self, alert, instance, now_ms, wide},
    tray,
};
use paint::*;
use rules::*;
use std::{
    cell::{Cell, RefCell},
    io,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        UI::{
            Controls::{Dialogs::*, *},
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

pub const EVENT: u32 = WM_APP + 20;
// CommCtrl.h defines this message as an alias of WM_USER.
const TBM_GETPOS: u32 = WM_USER;
const RESCALE: usize = 501;
const CLOSE: usize = 502;
const SET_HOTSPOT: usize = 503;
const PREVIEW_TIMER: usize = 42;
const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
const WIDTH: i32 = 800;
const HEIGHT: i32 = 572;
const LEFT: i32 = 212;
const CONTENT: i32 = 558;
const PAGES: [&str; 5] = ["常规", "摇晃参数", "光标外观", "免打扰", "关于"];
const NAV: usize = 100;
const RANGE: usize = 200;
const HX: usize = 208;
const HY: usize = 209;
const ON: usize = 300;
const START: usize = 301;
const VIDEO: usize = 302;
const FULLSCREEN: usize = 303;
const KEYS: usize = 304;
const RESET: usize = 310;
const DEMO: usize = 311;
const ROLE: usize = 312;
const BROWSE: usize = 313;
const CLEAR: usize = 314;
const HOTKEYS: usize = 315;
const APPS: usize = 316;
const TOOLS: usize = 317;
const QUIT: usize = 318;
const RESET_ALL: usize = 319;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub video_ready: bool,
    pub capture_affinity: Option<bool>,
}

pub enum Outcome {
    Nothing,
    Changed,
    Closed,
    Exit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewPhase {
    Peak,
    Demo,
    Rest,
}

struct Preview {
    art: Option<Artwork>,
    vector: bool,
    animation: Animation,
    start: u64,
    phase: PreviewPhase,
    ink: (f32, f32, f32, f32),
}

impl Preview {
    fn load(settings: &Settings, role: usize) -> Self {
        let handle = art::role_handle(role);
        let (art, vector) = if settings.svg.contains_key(&role) {
            match Graphics::new()
                .ok()
                .and_then(|g| g.load(handle, Some(role), settings))
            {
                Some((art, used)) => (Some(art), used),
                None => (art::Artwork::load(handle, Some(role), settings), false),
            }
        } else {
            (art::Artwork::load(handle, Some(role), settings), false)
        };
        let ink = art
            .as_ref()
            .map_or((0., 0., 1., 1.), |a| a.frames[0].ink_bounds());
        Self {
            art,
            vector,
            animation: Animation::default(),
            start: now_ms(),
            phase: PreviewPhase::Peak,
            ink,
        }
    }

    fn zoom(&self, now: u64, cfg: &Settings) -> f32 {
        match self.phase {
            PreviewPhase::Peak => cfg.tuning.max_scale(),
            PreviewPhase::Demo => self.animation.value(now, cfg.tuning),
            PreviewPhase::Rest => 1.0,
        }
    }
}

struct View {
    host: HWND,
    hwnd: Cell<HWND>,
    scale: Cell<Scale>,
    palette: Cell<Colors>,
    fonts: RefCell<Fonts>,
    page: Cell<usize>,
    role: Cell<usize>,
    startup: Cell<bool>,
    status: Cell<Status>,
    cfg: RefCell<Settings>,
    preview: RefCell<Preview>,
    hotspot_rect: Cell<Option<RECT>>,
    drag: Cell<Option<slider::Drag>>,
    editor: Editor,
    _runtime: PaintRuntime,
    _trim: platform::TrimHeapOnDrop,
}

// A stable address for the window procedure. No mutable reference to View is
// held across a native call that could synchronously dispatch another message.
pub struct Panel(Box<View>);

impl Panel {
    pub fn new(host: HWND, cfg: &Settings, status: Status) -> io::Result<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        let class = *CLASS.get_or_init(|| unsafe {
            let wc = WNDCLASSW {
                hInstance: instance(),
                lpfnWndProc: Some(procedure),
                lpszClassName: w!("ShakeCursor.Settings"),
                hIcon: tray::icon(32),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            RegisterClassW(&wc)
        });
        if class == 0 {
            return Err(io::Error::last_os_error());
        }
        let runtime = PaintRuntime::start().ok_or_else(|| io::Error::other("无法初始化 GDI+"))?;
        let dpi = unsafe { GetDpiForSystem() };
        let (scale, r) = layout_rect(dpi, None);
        let view = Box::new(View {
            host,
            hwnd: Cell::new(null_mut()),
            scale: Cell::new(scale),
            palette: Cell::new(Colors::system()),
            fonts: RefCell::new(Fonts::new(scale)),
            page: Cell::new(0),
            role: Cell::new(0),
            startup: Cell::new(platform::autostart()),
            status: Cell::new(status),
            cfg: RefCell::new(cfg.clone()),
            preview: RefCell::new(Preview::load(cfg, 0)),
            hotspot_rect: Cell::new(None),
            drag: Cell::new(None),
            editor: Editor::default(),
            _runtime: runtime,
            _trim: platform::TrimHeapOnDrop,
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                class as usize as _,
                w!("ShakeCursor 设置"),
                STYLE,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                null_mut(),
                null_mut(),
                instance(),
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        view.hwnd.set(hwnd);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*view as *const View) as isize);
            SendMessageW(
                hwnd,
                WM_SETICON,
                ICON_SMALL as usize,
                tray::icon(scale.px(16)) as isize,
            );
        }
        let panel = Self(view);
        panel.0.create_children()?;
        panel.0.theme();
        panel.0.sync(cfg);
        panel.0.layout();
        Ok(panel)
    }

    pub fn hwnd(&self) -> HWND {
        self.0.hwnd.get()
    }
    pub fn show(&self) {
        self.refresh_startup();
        unsafe {
            let h = self.hwnd();
            ShowWindow(
                h,
                if IsIconic(h) != 0 {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
            // A launcher may pass STARTF_USESHOWWINDOW with SW_HIDE. That
            // overrides the first ShowWindow call even for a later tray click.
            if IsWindowVisible(h) == 0 {
                ShowWindow(h, SW_SHOW);
            }
            SetForegroundWindow(h);
        }
    }
    pub fn refresh_startup(&self) {
        let value = platform::autostart();
        if self.0.startup.replace(value) != value {
            unsafe {
                InvalidateRect(self.0.child(START), null(), 0);
            }
        }
    }
    pub fn theme(&self) {
        self.0.theme();
        let cfg = self.0.cfg.borrow();
        self.0.reload_preview(&cfg);
        self.0.update_mapping(&cfg);
        self.0.repaint();
    }
    pub fn sync(&self, cfg: &Settings) {
        self.0.sync(cfg);
        self.0.repaint();
    }
    pub fn status(&self, value: Status) {
        if self.0.status.replace(value) != value && self.0.page.get() == 4 {
            self.0.repaint();
        }
    }

    pub fn handle(&self, id: usize, code: usize, cfg: &mut Settings) -> Outcome {
        let v = &*self.0;
        let hwnd = self.hwnd();
        let page = v.page.get();
        let index = v.role.get();
        let mut refresh = false;
        if page == 3
            && let Some(outcome) = v.rule_command(id, code, cfg)
        {
            return outcome;
        }
        match id {
            CLOSE | 2 => return Outcome::Closed,
            RESCALE => {
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let mut pos = RECT::default();
                unsafe {
                    GetWindowRect(hwnd, &mut pos);
                }
                let (scale, r) = layout_rect(dpi, Some(pos));
                v.scale.set(scale);
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let old = v.fonts.replace(Fonts::new(scale));
                v.layout();
                drop(old);
                v.repaint();
                return Outcome::Nothing;
            }
            NAV..=104 => {
                v.editor.kind.set(None);
                v.page.set(id - NAV);
                v.sync(cfg);
                v.layout();
                v.reload_preview(cfg);
                v.repaint();
                return Outcome::Changed;
            }
            ON => cfg.enabled = !cfg.enabled,
            START => {
                platform::toggle_autostart(hwnd);
                self.refresh_startup();
            }
            VIDEO => cfg.video = !cfg.video,
            FULLSCREEN => cfg.fullscreen = !cfg.fullscreen,
            KEYS => cfg.keyboard = !cfg.keyboard,
            RESET => {
                if page <= 1 {
                    let defaults = Settings::default();
                    let subset = if page == 0 {
                        &SLIDERS[..2]
                    } else {
                        &SLIDERS[2..]
                    };
                    for slider in subset {
                        (slider.set)(&mut cfg.tuning, (slider.get)(&defaults.tuning));
                    }
                } else if page == 2 {
                    cfg.svg.remove(&index);
                } else {
                    let d = Settings::default();
                    cfg.video = d.video;
                    cfg.fullscreen = d.fullscreen;
                    cfg.keyboard = d.keyboard;
                    cfg.shortcuts = d.shortcuts;
                    cfg.excluded = d.excluded;
                    cfg.capture_apps = d.capture_apps;
                }
                v.sync(cfg);
                refresh = true;
            }
            RESET_ALL => {
                let result = unsafe {
                    MessageBoxW(
                        hwnd,
                        w!("恢复所有摇晃参数、光标映射和免打扰规则？登录启动设置保持不变。"),
                        w!("恢复默认设置"),
                        MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                    )
                };
                if result != IDYES {
                    return Outcome::Nothing;
                }
                *cfg = Settings::default();
                v.sync(cfg);
                refresh = true;
            }
            QUIT => return Outcome::Exit,
            DEMO => {
                v.demo(cfg);
                return Outcome::Nothing;
            }
            ROLE if code == CBN_SELCHANGE as usize => {
                let i = unsafe { SendMessageW(v.child(ROLE), CB_GETCURSEL, 0, 0) } as usize;
                if i >= ROLES.len() {
                    return Outcome::Nothing;
                }
                v.role.set(i);
                v.reload_preview(cfg);
                v.update_mapping(cfg);
                v.repaint();
                return Outcome::Nothing;
            }
            BROWSE => {
                let Some(path) = choose_file(
                    hwnd,
                    w!("SVG 矢量光标 (*.svg)\0*.svg\0"),
                    w!("选择放大时使用的 SVG"),
                ) else {
                    return Outcome::Nothing;
                };
                let handle = art::role_handle(index);
                let (x, y) = art::metadata(handle).map_or((0., 0.), |m| m.hotspot);
                let svg = Svg {
                    path,
                    hot_x: (x * 100.).round() as u32,
                    hot_y: (y * 100.).round() as u32,
                };
                let previous = cfg.svg.insert(index, svg);
                let preview = Preview::load(cfg, index);
                if !preview.vector {
                    cfg.svg.remove(&index);
                    if let Some(prev) = previous {
                        cfg.svg.insert(index, prev);
                    }
                    alert(
                        hwnd,
                        "无法渲染此 SVG。请选择 1 MB 以内的本地 UTF-8 矢量文件，包含 viewBox 或宽高，且不含脚本或嵌入图片。",
                    );
                    return Outcome::Nothing;
                }
                v.preview.replace(preview);
                v.hotspot_rect.set(None);
                v.schedule_preview();
                v.update_mapping(cfg);
            }
            CLEAR => {
                cfg.svg.remove(&index);
                refresh = true;
            }
            RANGE..=207 => {
                let slider = &SLIDERS[id - RANGE];
                let val = unsafe { SendMessageW(v.child(id), TBM_GETPOS, 0, 0) } as u32;
                (slider.set)(&mut cfg.tuning, val);
                if id == RANGE {
                    if code == TB_THUMBTRACK as usize {
                        v.preview.borrow_mut().phase = PreviewPhase::Peak;
                        v.schedule_preview();
                    } else {
                        v.reload_preview(cfg);
                    }
                }
                if page == 1
                    && (code != TB_THUMBTRACK as usize
                        || v.preview.borrow().phase != PreviewPhase::Demo)
                {
                    v.demo(cfg);
                }
            }
            HX | HY => {
                if let Some(svg) = cfg.svg.get_mut(&index) {
                    let val = unsafe { SendMessageW(v.child(id), TBM_GETPOS, 0, 0) } as u32;
                    if id == HX {
                        svg.hot_x = val;
                    } else {
                        svg.hot_y = val;
                    }
                }
            }
            SET_HOTSPOT if page == 2 => {
                if let Some(map) = cfg.svg.get_mut(&index) {
                    map.hot_x = (code as u32 & 0xff).min(100);
                    map.hot_y = ((code as u32 >> 8) & 0xff).min(100);
                    v.update_mapping(cfg);
                }
            }
            _ => return Outcome::Nothing,
        }
        if refresh {
            v.reload_preview(cfg);
            v.update_mapping(cfg);
        }
        v.cfg.replace(cfg.clone());
        v.repaint();
        Outcome::Changed
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let hwnd = self.hwnd();
            KillTimer(hwnd, PREVIEW_TIMER);
            DestroyWindow(hwnd);
        }
    }
}

fn layout_rect(dpi: u32, position: Option<RECT>) -> (Scale, RECT) {
    let mut work = RECT::default();
    unsafe {
        if let Some(r) = position {
            let monitor = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                work = info.rcWork;
            }
        }
        if work.right == 0 && work.left == 0 {
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0);
        }
    }
    let mut border = RECT::default();
    unsafe {
        AdjustWindowRectExForDpi(&mut border, STYLE, 0, WS_EX_CONTROLPARENT, dpi);
    }
    let (bw, bh) = (border.right - border.left, border.bottom - border.top);
    let scale = Scale(
        (dpi as f32 / 96.)
            .min((work.right - work.left - bw - 12) as f32 / WIDTH as f32)
            .min((work.bottom - work.top - bh - 12) as f32 / HEIGHT as f32)
            .max(0.65),
    );
    let (w, h) = (scale.px(WIDTH) + bw, scale.px(HEIGHT) + bh);
    let x = position
        .map_or((work.left + work.right - w) / 2, |r| r.left)
        .min(work.right - w)
        .max(work.left);
    let y = position
        .map_or((work.top + work.bottom - h) / 2, |r| r.top)
        .min(work.bottom - h)
        .max(work.top);
    (
        scale,
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
    )
}

fn choose_file(hwnd: HWND, filter: PCWSTR, title: PCWSTR) -> Option<PathBuf> {
    let mut buf = [0u16; 4096];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFile: buf.as_mut_ptr(),
        nMaxFile: buf.len() as u32,
        lpstrFilter: filter,
        lpstrTitle: title,
        Flags: OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_HIDEREADONLY
            | OFN_DONTADDTORECENT,
        ..Default::default()
    };
    (unsafe { GetOpenFileNameW(&mut ofn) } != 0).then(|| PathBuf::from(platform::from_wide(&buf)))
}

impl View {
    fn child(&self, id: usize) -> HWND {
        unsafe { GetDlgItem(self.hwnd.get(), id as i32) }
    }

    fn create_children(&self) -> io::Result<()> {
        let create = |id: usize, class: PCWSTR, style: u32, text: &str| -> io::Result<HWND> {
            let h = unsafe {
                CreateWindowExW(
                    0,
                    class,
                    wide(text).as_ptr(),
                    WS_CHILD | WS_TABSTOP | style,
                    0,
                    0,
                    1,
                    1,
                    self.hwnd.get(),
                    id as HMENU,
                    instance(),
                    null(),
                )
            };
            if h.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(h)
            }
        };
        let button = |id: usize, label: &str| create(id, w!("BUTTON"), BS_OWNERDRAW as u32, label);
        for (i, label) in PAGES.iter().enumerate() {
            button(NAV + i, label)?;
        }
        for (id, label) in [
            (RESET, "恢复默认"),
            (DEMO, "演示动画"),
            (BROWSE, "选择 SVG"),
            (CLEAR, "使用原图"),
            (ON, "启用摇晃放大"),
            (START, "登录 Windows 时启动"),
            (VIDEO, "播放视频时暂停"),
            (FULLSCREEN, "全屏时暂停"),
            (KEYS, "识别截图快捷键"),
            (QUIT, "退出程序"),
            (RESET_ALL, "恢复全部默认设置"),
            (HOTKEYS, "截图快捷键"),
            (APPS, "排除应用"),
            (TOOLS, "截图工具"),
        ] {
            button(id, label)?;
        }
        for id in RANGE..=HY {
            let (lo, hi, label) = if id <= 207 {
                let s = &SLIDERS[id - RANGE];
                (s.min, s.max, s.label)
            } else {
                (
                    0,
                    100,
                    if id == HX {
                        "横向热点"
                    } else {
                        "纵向热点"
                    },
                )
            };
            let hwnd = create(id, TRACKBAR_CLASSW, TBS_NOTICKS, label)?;
            unsafe {
                SendMessageW(hwnd, TBM_SETRANGEMIN, 0, lo as isize);
                SendMessageW(hwnd, TBM_SETRANGEMAX, 0, hi as isize);
                SendMessageW(hwnd, TBM_SETPAGESIZE, 0, ((hi - lo) / 10).max(1) as isize);
                SetWindowSubclass(hwnd, Some(control_proc), 1, self as *const Self as usize);
            }
        }
        let combo = create(
            ROLE,
            w!("COMBOBOX"),
            (CBS_DROPDOWNLIST | CBS_NOINTEGRALHEIGHT) as u32 | WS_VSCROLL,
            "",
        )?;
        unsafe {
            for r in ROLES {
                SendMessageW(combo, CB_ADDSTRING, 0, wide(r.2).as_ptr() as isize);
            }
            SendMessageW(combo, CB_SETCURSEL, 0, 0);
            SetWindowSubclass(combo, Some(control_proc), 2, self as *const Self as usize);
        }
        rules::create_controls(create)?;
        for id in [ENTRY, FILTER] {
            unsafe {
                SetWindowSubclass(
                    self.child(id),
                    Some(control_proc),
                    3,
                    self as *const Self as usize,
                );
            }
        }
        Ok(())
    }

    fn layout(&self) {
        let page = self.page.get();
        let scale = self.scale.get();
        let font = self.fonts.borrow().0[BODY];
        let place = |id: usize, vis: bool, area: Box2| unsafe {
            let hwnd = self.child(id);
            if !vis {
                ShowWindow(hwnd, SW_HIDE);
                return;
            }
            SendMessageW(hwnd, WM_SETFONT, font as usize, 0);
            let r = scale.rect(area);
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_SHOWWINDOW | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        for i in 0..PAGES.len() {
            place(NAV + i, true, (12, 88 + 48 * i as i32, 158, 42));
        }
        place(RESET, page < 4, (662, 25, 108, 34));
        let (x, y, w, h) = preview_area(page);
        place(DEMO, page < 3, (x + w - 111, y + h - 46, 98, 33));
        for i in 0..8 {
            place(
                RANGE + i,
                if i < 2 { page == 0 } else { page == 1 },
                (LEFT + 138, slider_y(i), 327, 36),
            );
        }
        place(ON, page == 0, (724, 418, 46, 30));
        place(START, page == 0, (724, 492, 46, 30));
        place(ROLE, page == 2, (LEFT + 138, 284, 244, 300));
        if page == 2 {
            unsafe {
                SendMessageW(
                    self.child(ROLE),
                    CB_SETITEMHEIGHT,
                    usize::MAX,
                    scale.px(28) as isize,
                );
            }
        }
        place(BROWSE, page == 2, (LEFT + 138, 337, 104, 34));
        place(CLEAR, page == 2, (LEFT + 252, 337, 104, 34));
        place(HX, page == 2, (LEFT + 138, 423, 327, 36));
        place(HY, page == 2, (LEFT + 138, 475, 327, 36));
        let overview = page == 3 && self.editor.kind.get().is_none();
        for (i, id) in [VIDEO, FULLSCREEN, KEYS].into_iter().enumerate() {
            place(id, overview, (724, 91 + i as i32 * 62, 46, 30));
        }
        for (i, id) in [HOTKEYS, APPS, TOOLS].into_iter().enumerate() {
            place(id, overview, (LEFT, 285 + i as i32 * 84, CONTENT, 74));
        }
        self.layout_rules(place);
        place(RESET_ALL, page == 4, (LEFT, 480, 166, 36));
        place(QUIT, page == 4, (LEFT + 180, 480, 110, 36));
    }

    fn theme(&self) {
        let palette = Colors::system();
        self.palette.set(palette);
        let dark = i32::from(palette.dark);
        unsafe {
            DwmSetWindowAttribute(
                self.hwnd.get(),
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const dark).cast(),
                size_of::<i32>() as u32,
            );
            SetWindowTheme(
                self.child(ROLE),
                if palette.dark {
                    w!("DarkMode_CFD")
                } else {
                    w!("Explorer")
                },
                null(),
            );
            for id in [ENTRY, FILTER, CHOICES, ACTIVE] {
                SetWindowTheme(
                    self.child(id),
                    if palette.dark {
                        w!("DarkMode_Explorer")
                    } else {
                        w!("Explorer")
                    },
                    null(),
                );
            }
        }
    }

    fn sync(&self, cfg: &Settings) {
        self.cfg.replace(cfg.clone());
        unsafe {
            for (i, s) in SLIDERS.iter().enumerate() {
                SendMessageW(
                    self.child(RANGE + i),
                    TBM_SETPOS,
                    1,
                    (s.get)(&cfg.tuning) as isize,
                );
            }
        }
        self.update_mapping(cfg);
    }

    fn update_mapping(&self, cfg: &Settings) {
        let mapping = cfg.svg.get(&self.role.get());
        let xy = mapping.map(|v| (v.hot_x, v.hot_y)).unwrap_or_else(|| {
            art::metadata(art::role_handle(self.role.get())).map_or((0, 0), |meta| {
                (
                    (meta.hotspot.0 * 100.).round() as u32,
                    (meta.hotspot.1 * 100.).round() as u32,
                )
            })
        });
        unsafe {
            for (id, pos) in [(HX, xy.0), (HY, xy.1)] {
                let handle = self.child(id);
                SendMessageW(handle, TBM_SETPOS, 1, pos as isize);
                EnableWindow(handle, mapping.is_some() as i32);
            }
            EnableWindow(self.child(CLEAR), mapping.is_some() as i32);
        }
    }

    fn reload_preview(&self, cfg: &Settings) {
        self.hotspot_rect.set(None);
        if self.page.get() >= 3 {
            self.preview.borrow_mut().art = None;
            self.schedule_preview();
            return;
        }
        let role = if self.page.get() == 2 {
            self.role.get()
        } else {
            0
        };
        let preview = Preview::load(cfg, role);
        self.preview.replace(preview);
        self.schedule_preview();
    }

    fn demo(&self, cfg: &Settings) {
        {
            let mut p = self.preview.borrow_mut();
            p.phase = PreviewPhase::Demo;
            p.animation.preview(now_ms(), cfg.tuning);
        }
        self.schedule_preview();
    }

    fn schedule_preview(&self) {
        let p = self.preview.borrow();
        unsafe {
            let playing = p.phase == PreviewPhase::Demo;
            if self.page.get() < 3
                && IsIconic(self.hwnd.get()) == 0
                && (playing || p.art.as_ref().is_some_and(|a| a.frames.len() > 1))
            {
                SetTimer(
                    self.hwnd.get(),
                    PREVIEW_TIMER,
                    if playing { 16 } else { 33 },
                    None,
                );
            } else {
                KillTimer(self.hwnd.get(), PREVIEW_TIMER);
            }
        }
    }

    fn tick(&self) {
        let mut p = self.preview.borrow_mut();
        if p.phase == PreviewPhase::Demo
            && p.animation
                .frame(now_ms(), self.cfg.borrow().tuning)
                .is_none()
        {
            p.phase = PreviewPhase::Rest;
            drop(p);
            self.schedule_preview();
        }
        let rect = self.scale.get().rect(preview_area(self.page.get()));
        unsafe {
            InvalidateRect(self.hwnd.get(), &rect, 0);
        }
    }

    fn repaint(&self) {
        unsafe {
            RedrawWindow(
                self.hwnd.get(),
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ALLCHILDREN,
            );
        }
    }

    fn post(&self, id: usize, code: usize) {
        unsafe {
            PostMessageW(self.host, EVENT, id, code as isize);
        }
    }

    fn pick_hotspot(&self, x: i32, y: i32) -> Option<usize> {
        let r = self.hotspot_rect.get()?;
        if self.page.get() != 2 || x < r.left || x > r.right || y < r.top || y > r.bottom {
            return None;
        }
        let percent = |pos: i32, a: i32, b: i32| {
            let length = (b - a).max(1);
            ((pos - a) * 100 + length / 2) / length
        };
        Some((percent(x, r.left, r.right) | (percent(y, r.top, r.bottom) << 8)) as usize)
    }
}

fn preview_area(page: usize) -> Box2 {
    (LEFT, 80, CONTENT, if page == 1 { 110 } else { 184 })
}

fn slider_y(index: usize) -> i32 {
    if index < 2 {
        286 + index as i32 * 54
    } else {
        207 + (index as i32 - 2) * 54
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const View;
        let Some(v) = ptr.as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            WM_DPICHANGED => {
                let r = &*(lp as *const RECT);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                v.post(RESCALE, 0);
                return 0;
            }
            WM_CLOSE => {
                v.post(CLOSE, 0);
                return 0;
            }
            WM_SIZE => v.schedule_preview(),
            WM_COMMAND => {
                let (id, code) = (wp & 0xffff, wp >> 16);
                if (matches!(id, ENTRY | FILTER)
                    && matches!(code as u32, EN_SETFOCUS | EN_KILLFOCUS))
                    || (matches!(id, CHOICES | ACTIVE)
                        && matches!(code as u32, LBN_SETFOCUS | LBN_KILLFOCUS))
                    || (id == ENTRY
                        && code == EN_CHANGE as usize
                        && v.editor.error.take().is_some())
                {
                    // The field borders and validation hint are drawn by the parent.
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                if code == 0
                    || (id == ROLE && code == CBN_SELCHANGE as usize)
                    || rules::is_command(id, code)
                {
                    v.post(id, code);
                }
                return 0;
            }
            LIBRARY_READY => {
                v.receive_library();
                return 0;
            }
            WM_MEASUREITEM if lp != 0 && matches!(wp, CHOICES | ACTIVE) => {
                (*(lp as *mut MEASUREITEMSTRUCT)).itemHeight = v.scale.get().px(32) as u32;
                return 1;
            }
            WM_HSCROLL => {
                if lp != 0 {
                    v.post(GetDlgCtrlID(lp as HWND) as usize, wp & 0xffff);
                }
                return 0;
            }
            WM_LBUTTONDOWN => {
                if let Some(code) = v.pick_hotspot(lp as i16 as i32, (lp >> 16) as i16 as i32) {
                    v.post(SET_HOTSPOT, code);
                    return 0;
                }
            }
            WM_DRAWITEM if lp != 0 => {
                let item = &*(lp as *const DRAWITEMSTRUCT);
                if item.CtlType == ODT_LISTBOX {
                    v.rule_item(item);
                } else {
                    v.button(item);
                }
                return 1;
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                v.paint(dc);
                EndPaint(hwnd, &ps);
                return 0;
            }
            WM_PRINTCLIENT => {
                v.paint(wp as HDC);
                return 0;
            }
            WM_TIMER if wp == PREVIEW_TIMER => {
                v.tick();
                return 0;
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORSTATIC => {
                let colors = v.palette.get();
                let dc = wp as HDC;
                SetTextColor(dc, bgr(colors.ink));
                SetBkColor(dc, bgr(colors.page));
                SetDCBrushColor(dc, bgr(colors.page));
                return GetStockObject(DC_BRUSH) as isize;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn control_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    kind: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        let v = &*(data as *const View);
        if kind == 1 && v.slider_mouse(hwnd, msg, lp) {
            return 0;
        }
        // Some Windows themes draw the native placeholder in dark gray on
        // dark gray. Only customize the empty, unfocused edit in dark mode.
        if kind == 3
            && (!matches!(msg, WM_PAINT | WM_PRINTCLIENT | WM_PRINT)
                || !v.palette.get().dark
                || GetFocus() == hwnd
                || GetWindowTextLengthW(hwnd) != 0)
        {
            if matches!(msg, WM_SETFOCUS | WM_KILLFOCUS) {
                InvalidateRect(hwnd, null(), 0);
            }
            return DefSubclassProc(hwnd, msg, wp, lp);
        }
        let draw = |dc| match kind {
            1 => v.slider(hwnd, dc),
            2 => v.combo(hwnd, dc),
            _ => v.edit_hint(hwnd, dc),
        };
        match msg {
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                draw(dc);
                EndPaint(hwnd, &ps);
                return 0;
            }
            WM_PRINT | WM_PRINTCLIENT => {
                draw(wp as HDC);
                return 0;
            }
            WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE => {
                InvalidateRect(hwnd, null(), 0);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
pub fn exercise_panel(host: HWND, cycle: usize) {
    let mut cfg = Settings {
        enabled: false,
        keyboard: false,
        ..Default::default()
    };
    if cycle.is_multiple_of(2) {
        cfg.svg.insert(
            0,
            Svg {
                path: std::env::current_dir()
                    .unwrap()
                    .join("examples")
                    .join("blue-arrow.svg"),
                hot_x: 8,
                hot_y: 6,
            },
        );
    }
    let panel = Panel::new(
        host,
        &cfg,
        Status {
            video_ready: false,
            capture_affinity: Some(true),
        },
    )
    .unwrap();
    panel.0.editor.sample_programs();
    unsafe {
        assert_eq!(IsWindowVisible(panel.hwnd()), 0);
        let dc = GetDC(panel.hwnd());
        assert!(!dc.is_null());
        for page in 0..5 {
            panel.handle(NAV + page, 0, &mut cfg);
            if page == 2 {
                SendMessageW(panel.0.child(ROLE), CB_SETCURSEL, cycle % ROLES.len(), 0);
                panel.handle(ROLE, CBN_SELCHANGE as usize, &mut cfg);
            }
            SendMessageW(
                panel.hwnd(),
                WM_PRINTCLIENT,
                dc as usize,
                PRF_CLIENT as isize,
            );
            if page == 3 {
                for kind in [HOTKEYS, APPS, TOOLS] {
                    panel.handle(kind, 0, &mut cfg);
                    SendMessageW(
                        panel.hwnd(),
                        WM_PRINTCLIENT,
                        dc as usize,
                        PRF_CLIENT as isize,
                    );
                    panel.handle(BACK, 0, &mut cfg);
                }
            }
        }
        ReleaseDC(panel.hwnd(), dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Apartment, Host};

    fn panel() -> (Panel, Host, Apartment) {
        let apartment = Apartment::init().unwrap();
        let host = Host::new().unwrap();
        let panel = Panel::new(
            host.0,
            &Settings::default(),
            Status {
                video_ready: true,
                capture_affinity: Some(true),
            },
        )
        .unwrap();
        (panel, host, apartment)
    }

    #[test]
    fn slider_responds_to_click_drag_and_release_outside() {
        let (panel, _host, _apt) = panel();
        let h = panel.0.child(RANGE);
        unsafe {
            let mut r = RECT::default();
            GetClientRect(h, &mut r);
            let point = |x: i32| ((r.bottom / 2) << 16 | (x & 0xffff)) as isize;
            let pos = || SendMessageW(h, TBM_GETPOS, 0, 0);
            SendMessageW(h, WM_LBUTTONDOWN, 1, point(1));
            assert_eq!(pos(), 15);
            SendMessageW(h, WM_MOUSEMOVE, 1, point(r.right / 2));
            assert!((47..=48).contains(&pos()));
            SendMessageW(h, WM_MOUSEMOVE, 1, point(r.right + 25));
            assert_eq!(pos(), 80);
            SendMessageW(h, WM_LBUTTONUP, 0, point(-20));
            assert_eq!(pos(), 15);
            assert_ne!(GetCapture(), h);
            SendMessageW(h, WM_MOUSEMOVE, 0, point(r.right));
            assert_eq!(pos(), 15);
        }
    }

    #[test]
    fn native_controls_apply_settings_without_installing_anything() {
        let (panel, _host, _apt) = panel();
        let mut cfg = Settings::default();
        let hwnd = panel.0.child(RANGE);
        let combo = panel.0.child(ROLE);
        assert_eq!(
            unsafe { SendMessageW(combo, CB_GETCOUNT, 0, 0) },
            ROLES.len() as isize
        );
        assert_eq!(unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0) }, 0);
        unsafe {
            SendMessageW(hwnd, TBM_SETPOS, 1, 55);
        }
        panel.handle(RANGE, TB_ENDTRACK as usize, &mut cfg);
        assert_eq!(cfg.tuning.scale_tenths, 55);
        panel.handle(DEMO, 0, &mut cfg);
        {
            let mut p = panel.0.preview.borrow_mut();
            p.animation.preview(0, cfg.tuning);
            assert_eq!(p.zoom(200, &cfg), 5.5);
            assert_eq!(p.zoom(900, &cfg), 1.0);
            p.phase = PreviewPhase::Rest;
        }
        panel.handle(RANGE, TB_THUMBTRACK as usize, &mut cfg);
        assert_eq!(panel.0.preview.borrow().zoom(1000, &cfg), 5.5);
        panel.handle(ON, 0, &mut cfg);
        assert!(!cfg.enabled);
        cfg.shortcuts.clear();
        panel.handle(NAV + 3, 0, &mut cfg);
        panel.handle(HOTKEYS, 0, &mut cfg);
        let hotkeys = panel.0.child(ENTRY);
        unsafe {
            SetWindowTextW(hotkeys, wide("Ctrl+Alt+V; F7").as_ptr());
        }
        panel.handle(ADD_ENTRY, 0, &mut cfg);
        assert_eq!(cfg.hotkey_text(), "Ctrl+Alt+V; F7");
        unsafe {
            SetWindowTextW(hotkeys, wide("A+B").as_ptr());
        }
        panel.handle(ADD_ENTRY, 0, &mut cfg);
        assert!(panel.0.editor.error.get().is_some());
        assert_eq!(cfg.hotkey_text(), "Ctrl+Alt+V; F7");
        panel.handle(2, 0, &mut cfg);
        assert!(panel.0.editor.kind.get().is_none());
        assert_eq!(cfg.hotkey_text(), "Ctrl+Alt+V; F7");
        panel.handle(RESET, 0, &mut cfg);
        assert_eq!(cfg.shortcuts, Settings::default().shortcuts);
        panel.handle(NAV, 0, &mut cfg);
        panel.handle(RESET, 0, &mut cfg);
        assert_eq!(cfg.tuning, Settings::default().tuning);
        cfg.svg.insert(
            0,
            Svg {
                path: std::env::current_dir()
                    .unwrap()
                    .join("examples")
                    .join("blue-arrow.svg"),
                hot_x: 8,
                hot_y: 6,
            },
        );
        panel.handle(NAV + 2, 0, &mut cfg);
        panel.0.hotspot_rect.set(Some(RECT {
            left: 100,
            top: 60,
            right: 260,
            bottom: 220,
        }));
        assert!(panel.0.pick_hotspot(99, 60).is_none());
        let picked = panel.0.pick_hotspot(140, 180).unwrap();
        panel.handle(SET_HOTSPOT, picked, &mut cfg);
        assert_eq!((cfg.svg[&0].hot_x, cfg.svg[&0].hot_y), (25, 75));
        assert_eq!(
            unsafe { SendMessageW(panel.0.child(HY), TBM_GETPOS, 0, 0) },
            75
        );
        panel.handle(CLEAR, 0, &mut cfg);
        assert!(panel.0.hotspot_rect.get().is_none());
    }

    #[test]
    fn rule_pages_filter_add_remove_and_validate_without_losing_other_rules() {
        let (panel, _host, _apt) = panel();
        let v = &panel.0;
        v.editor.sample_programs();
        let mut cfg = Settings::default();
        let set_text = |id, value: &str| unsafe {
            SetWindowTextW(v.child(id), wide(value).as_ptr());
        };
        panel.handle(NAV + 3, 0, &mut cfg);
        panel.handle(APPS, 0, &mut cfg);
        set_text(FILTER, "PLAY");
        panel.handle(FILTER, EN_CHANGE as usize, &mut cfg);
        assert_eq!(
            unsafe { SendMessageW(v.child(CHOICES), LB_GETCOUNT, 0, 0) },
            1
        );
        panel.handle(CHOICES, LBN_DBLCLK as usize, &mut cfg);
        assert_eq!(cfg.excluded, ["player.exe"]);
        panel.handle(ADD_CHOICE, 0, &mut cfg);
        assert!(v.editor.error.get().is_some());
        set_text(ENTRY, "game.exe; not-an-exe");
        panel.handle(ADD_ENTRY, 0, &mut cfg);
        assert_eq!(cfg.excluded, ["player.exe"]);
        set_text(ENTRY, "game.EXE; GAME.exe， 测试.exe");
        panel.handle(ADD_ENTRY, 0, &mut cfg);
        assert_eq!(cfg.excluded, ["player.exe", "game.exe", "测试.exe"]);
        panel.handle(REMOVE, 0, &mut cfg);
        assert_eq!(cfg.excluded, ["player.exe", "game.exe"]);
        panel.handle(BACK, 0, &mut cfg);
        panel.handle(TOOLS, 0, &mut cfg);
        set_text(FILTER, "照片");
        panel.handle(FILTER, EN_CHANGE as usize, &mut cfg);
        panel.handle(ADD_CHOICE, 0, &mut cfg);
        assert_eq!(cfg.capture_apps.last().unwrap(), "app:gallery_123!photos");
        set_text(ENTRY, "capture.exe=abc");
        panel.handle(ADD_ENTRY, 0, &mut cfg);
        assert!(v.editor.error.get().is_some());
        panel.handle(RESET, 0, &mut cfg);
        assert_eq!(cfg.capture_apps, Settings::default().capture_apps);
        panel.handle(BACK, 0, &mut cfg);
        panel.handle(HOTKEYS, 0, &mut cfg);
        unsafe {
            SendMessageW(v.child(CHOICES), LB_SETCURSEL, 4, 0);
        }
        panel.handle(ADD_CHOICE, 0, &mut cfg);
        assert!(cfg.hotkey_text().ends_with("Ctrl+Shift+A"));
        panel.handle(REMOVE, 0, &mut cfg);
        assert_eq!(cfg.shortcuts, Settings::default().shortcuts);
        panel.handle(2, 0, &mut cfg);
        assert_eq!(cfg.excluded, ["player.exe", "game.exe"]);
        assert!(matches!(panel.handle(2, 0, &mut cfg), Outcome::Closed));
    }

    /// Render only this application's hidden native controls into a test DIB.
    /// No screenshots of the desktop, user windows, or operating-system dialogs.
    #[test]
    #[ignore = "creates panel renderings under target/ui-check for visual review"]
    fn render_pages() {
        use windows_sys::Win32::Graphics::GdiPlus::{
            GdipCreateBitmapFromScan0, GdipDisposeImage, GdipGetImageEncoders,
            GdipGetImageEncodersSize, GdipSaveImageToFile, ImageCodecInfo, ImageFormatPNG,
        };
        let (panel, _host, _apt) = panel();
        let view = &panel.0;
        view.editor.sample_programs();
        let encoder = unsafe {
            let (mut count, mut bytes) = (0, 0);
            assert_eq!(GdipGetImageEncodersSize(&mut count, &mut bytes), 0);
            let mut buf = vec![
                ImageCodecInfo::default();
                (bytes as usize).div_ceil(size_of::<ImageCodecInfo>())
            ];
            assert_eq!(GdipGetImageEncoders(count, bytes, buf.as_mut_ptr()), 0);
            let key = |g: windows_sys::core::GUID| (g.data1, g.data2, g.data3, g.data4);
            buf.iter()
                .take(count as usize)
                .find(|c| key(c.FormatID) == key(ImageFormatPNG))
                .unwrap()
                .Clsid
        };
        let mut cfg = Settings::default();
        std::fs::create_dir_all("target/ui-check").unwrap();
        for (dark, scale) in [(false, 1.0), (true, 1.25), (false, 1.5), (true, 2.0)] {
            view.palette.set(Colors::for_dark(dark));
            let s = Scale(scale);
            view.scale.set(s);
            let mut r = s.rect((0, 0, WIDTH, HEIGHT));
            unsafe {
                AdjustWindowRectExForDpi(
                    &mut r,
                    STYLE,
                    0,
                    WS_EX_CONTROLPARENT,
                    GetDpiForWindow(panel.hwnd()),
                );
                SetWindowPos(
                    panel.hwnd(),
                    null_mut(),
                    0,
                    0,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            let old = view.fonts.replace(Fonts::new(s));
            for page in 0..9 {
                if page == 5 {
                    cfg.svg.insert(
                        0,
                        Svg {
                            path: std::env::current_dir()
                                .unwrap()
                                .join("examples")
                                .join("blue-arrow.svg"),
                            hot_x: 8,
                            hot_y: 6,
                        },
                    );
                } else {
                    cfg.svg.clear();
                }
                let section = match page {
                    5 => 2,
                    6.. => 3,
                    _ => page,
                };
                panel.handle(NAV + section, 0, &mut cfg);
                if page >= 6 {
                    panel.handle(HOTKEYS + page - 6, 0, &mut cfg);
                }
                if page == 5 {
                    assert!(view.preview.borrow().vector);
                    // Public examples should show the repository-relative path
                    // without the builder's local checkout or account name.
                    view.cfg.borrow_mut().svg.get_mut(&0).unwrap().path =
                        r"examples\blue-arrow.svg".into();
                }
                let (w, h) = (s.px(WIDTH), s.px(HEIGHT));
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = null_mut();
                unsafe {
                    let dc = CreateCompatibleDC(null_mut());
                    let dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
                    assert!(!dib.is_null());
                    let prev = SelectObject(dc, dib);
                    // The native WM_PRINT implementation places children in
                    // non-client coordinates even when PRF_NONCLIENT is absent.
                    // Composite them in the real client area at their HWND positions.
                    SendMessageW(
                        panel.hwnd(),
                        WM_PRINTCLIENT,
                        dc as usize,
                        PRF_CLIENT as isize,
                    );
                    if page == 5 {
                        let r = view
                            .hotspot_rect
                            .get()
                            .expect("SVG hit testing must use the painted rectangle");
                        assert_eq!(view.pick_hotspot(r.left, r.top), Some(0));
                        assert_eq!(view.pick_hotspot(r.right, r.bottom), Some(100 | (100 << 8)));
                    }
                    let mut child = GetWindow(panel.hwnd(), GW_CHILD);
                    while !child.is_null() {
                        if GetWindowLongW(child, GWL_STYLE) as u32 & WS_VISIBLE != 0 {
                            let mut pos = RECT::default();
                            GetWindowRect(child, &mut pos);
                            MapWindowPoints(null_mut(), panel.hwnd(), (&raw mut pos).cast(), 2);
                            let saved = SaveDC(dc);
                            SetViewportOrgEx(dc, pos.left, pos.top, null_mut());
                            IntersectClipRect(dc, 0, 0, pos.right - pos.left, pos.bottom - pos.top);
                            SendMessageW(
                                child,
                                WM_PRINT,
                                dc as usize,
                                (PRF_CLIENT | PRF_ERASEBKGND) as isize,
                            );
                            RestoreDC(dc, saved);
                        }
                        child = GetWindow(child, GW_HWNDNEXT);
                    }
                    GdiFlush();
                    // Write compressed previews directly instead of leaving a
                    // second set of large, uncompressed test bitmaps on disk.
                    let path = wide(format!(
                        "target/ui-check/{}-{page}.png",
                        (scale * 100.) as i32
                    ));
                    const RGB32: i32 = 0x22009;
                    let mut image = null_mut();
                    assert_eq!(
                        GdipCreateBitmapFromScan0(w, h, w * 4, RGB32, bits.cast(), &mut image),
                        0
                    );
                    let status = GdipSaveImageToFile(image.cast(), path.as_ptr(), &encoder, null());
                    GdipDisposeImage(image.cast());
                    SelectObject(dc, prev);
                    DeleteObject(dib);
                    DeleteDC(dc);
                    assert_eq!(status, 0);
                }
            }
            drop(old);
        }
    }
}
