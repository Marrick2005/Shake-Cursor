//! One UI thread. The procedures only forward control notifications; application
//! state stays on the stack of the outer message loop, including for modal dialogs.
use crate::{
    config::{Settings, settings_path},
    engine::{self, Engine},
    graphics::Graphics,
    platform::{OwnedHandle, alert, instance},
    policy,
    tray::{self, Tray},
    ui::{self, Outcome, Panel, Status},
};
use std::{
    io,
    path::PathBuf,
    process::Command,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{Com::*, RemoteDesktop::*, Threading::*},
        UI::{Controls::*, WindowsAndMessaging::*},
    },
    core::w,
};

const HOST: windows_sys::core::PCWSTR = w!("ShakeCursor.Host");
const SESSION: u32 = WM_APP + 5;
const SYSTEM: u32 = WM_APP + 6;
const EXPLORER: u32 = WM_APP + 7;
const POWER: u32 = WM_APP + 8;
const SAVE: usize = 11;
const RETRY_TRAY: usize = 12;
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

unsafe extern "system" fn procedure(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let forward = match m {
        // Shell callbacks can be sent directly to this procedure, bypassing
        // GetMessage. Defer the operation until the outer loop owns App again.
        tray::NOTIFY => match tray::notification(l) {
            Some(action) => action,
            None => return 0,
        },
        WM_CLOSE => tray::EXIT,
        WM_QUERYENDSESSION => return 1,
        WM_ENDSESSION if w != 0 => tray::EXIT,
        WM_WTSSESSION_CHANGE => SESSION,
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE | WM_THEMECHANGED => SYSTEM,
        WM_POWERBROADCAST => POWER,
        _ if TASKBAR_CREATED.get() == Some(&m) => EXPLORER,
        _ => return unsafe { DefWindowProcW(h, m, w, l) },
    };
    unsafe {
        PostMessageW(h, forward, w, if m == tray::NOTIFY { l } else { 0 });
    }
    (m == WM_POWERBROADCAST) as LRESULT
}

pub struct Apartment(bool);
impl Apartment {
    pub fn init() -> io::Result<Self> {
        let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        let apartment = Self(hr >= 0);
        let classes = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
        };
        if unsafe { InitCommonControlsEx(&classes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(apartment)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        Graphics::release();
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

pub struct Host(pub HWND);
impl Host {
    pub fn new() -> io::Result<Self> {
        unsafe {
            TASKBAR_CREATED.get_or_init(|| RegisterWindowMessageW(w!("TaskbarCreated")));
            let class = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance(),
                lpszClassName: HOST,
                ..Default::default()
            });
            if class == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(io::Error::last_os_error());
            }
            // An invisible top-level window also receives Explorer restart broadcasts.
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                HOST,
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance(),
                null(),
            );
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION);
            Ok(Self(h))
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            WTSUnRegisterSessionNotification(self.0);
            DestroyWindow(self.0);
        }
    }
}

struct App {
    engine: Engine,
    cfg: Settings,
    path: PathBuf,
    dirty: bool,
    panel: Option<Panel>,
    tray: Tray,
    host: Host,
    tray_retries: u32,
}

pub fn quit_existing(expected: Option<u32>) -> bool {
    unsafe {
        let hwnd = FindWindowW(HOST, null());
        let mut pid = 0;
        if hwnd.is_null()
            || GetWindowThreadProcessId(hwnd, &mut pid) == 0
            || expected.is_some_and(|id| id != pid)
        {
            return false;
        }
        PostMessageW(hwnd, tray::EXIT, 0, 0) != 0
    }
}

pub fn run(tray_only: bool) -> io::Result<()> {
    if let Some(pid) = std::env::args()
        .skip_while(|s| s != "--restart-after")
        .nth(1)
        .and_then(|s| s.parse::<u32>().ok())
    {
        // The old instance still owns the mutex while flushing and removing
        // its tray icon. Never let the replacement exit as a duplicate.
        let parent = OwnedHandle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) });
        if !parent.0.is_null() && unsafe { WaitForSingleObject(parent.0, 10_000) } != WAIT_OBJECT_0
        {
            return Err(io::Error::other("等待原进程退出超时。"));
        }
    }
    let _apartment = Apartment::init()?;
    let mutex =
        OwnedHandle(unsafe { CreateMutexW(null(), 0, w!("Local\\ShakeCursor.Desktop.v1")) });
    if mutex.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if !tray_only {
            unsafe {
                let h = FindWindowW(HOST, null());
                if !h.is_null() {
                    PostMessageW(h, tray::OPEN, 0, 0);
                }
            }
        }
        return Ok(());
    }
    let path = settings_path()?;
    let cfg = Settings::load(&path)?;
    let host = Host::new()?;
    let engine = Engine::new(host.0, &cfg)?;
    let tray = Tray::new(host.0);
    let mut app = App {
        engine,
        cfg,
        path,
        dirty: false,
        panel: None,
        tray,
        host,
        tray_retries: 0,
    };
    app.refresh_tray();
    if !tray_only {
        app.open()?;
    }
    if app.cfg.enabled {
        let _ = Graphics::new();
    }
    let mut msg = MSG::default();
    while app.engine.next_message(&mut msg, &app.cfg) {
        if msg.hwnd == app.host.0 && msg.message == tray::NOTIFY {
            // Posted callbacks follow the same route as sent callbacks.
            unsafe {
                DispatchMessageW(&msg);
            }
            continue;
        }
        if msg.hwnd == app.host.0 && app.handle(&msg)? {
            break;
        }
        if msg.hwnd == app.host.0
            && (msg.message >= WM_APP && msg.message < 0xc000 || msg.message == WM_TIMER)
        {
            continue;
        }
        if let Some(panel) = &app.panel
            && (panel.rule_key(&msg) || unsafe { IsDialogMessageW(panel.hwnd(), &msg) } != 0)
        {
            continue;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    app.engine.reset();
    app.flush();
    Ok(())
}

impl App {
    fn status(&self) -> Status {
        Status {
            video_ready: self.engine.media_ready(),
            capture_affinity: self.engine.capture_affinity,
        }
    }

    fn open(&mut self) -> io::Result<()> {
        self.engine.stop();
        let status = self.status();
        if self.panel.is_none() {
            self.panel = Some(Panel::new(self.host.0, &self.cfg, status)?);
        }
        if let Some(panel) = &self.panel {
            panel.status(status);
            panel.show();
        }
        Ok(())
    }

    fn refresh_tray(&mut self) {
        unsafe {
            KillTimer(self.host.0, RETRY_TRAY);
        }
        if self.tray.refresh(self.cfg.enabled) {
            self.tray_retries = 0;
        } else if self.tray_retries < 8 {
            self.tray_retries += 1;
            unsafe {
                SetTimer(self.host.0, RETRY_TRAY, 1500, None);
            }
        } else if self.panel.is_none() {
            let _ = self.open();
        }
    }

    fn flush(&mut self) {
        unsafe {
            KillTimer(self.host.0, SAVE);
        }
        if !self.dirty {
            return;
        }
        match self.cfg.save(&self.path) {
            Ok(()) => self.dirty = false,
            Err(err) => {
                self.engine.stop();
                alert(
                    self.host.0,
                    &format!("无法保存设置，本次更改仍在内存中。\n{err}"),
                );
            }
        }
    }

    fn updated(&mut self, previous: &Settings) -> io::Result<()> {
        if self.cfg == *previous {
            return Ok(());
        }
        if self.cfg.enabled != previous.enabled
            || self.cfg.video != previous.video
            || self.cfg.keyboard != previous.keyboard
            || self.cfg.shortcuts != previous.shortcuts
        {
            self.engine.configure(&self.cfg)?;
        } else {
            self.engine.reset();
        }
        if self.cfg.enabled != previous.enabled {
            self.refresh_tray();
        }
        self.dirty = true;
        // Coalesce a whole slider drag into a single atomic file replacement.
        unsafe {
            SetTimer(self.host.0, SAVE, 350, None);
        }
        Ok(())
    }

    fn restart(&mut self) -> io::Result<()> {
        self.engine.reset();
        self.flush();
        if self.dirty {
            return Err(io::Error::other("请先解决设置保存问题。"));
        }
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("--restart-after")
            .arg(std::process::id().to_string());
        if self
            .panel
            .as_ref()
            .is_none_or(|p| unsafe { IsIconic(p.hwnd()) != 0 })
        {
            command.arg("--tray");
        }
        if std::env::args_os().any(|a| a == "--compat") {
            command.arg("--compat");
        }
        command.spawn()?;
        Ok(())
    }

    fn handle(&mut self, msg: &MSG) -> io::Result<bool> {
        let (w, l) = (msg.wParam, msg.lParam);
        let event = if msg.message == tray::MENU {
            self.engine.stop();
            self.tray.menu(w, l, self.cfg.enabled)
        } else {
            msg.message
        };
        match event {
            WM_INPUT => {
                let previous = self.engine.capture_affinity;
                self.engine.raw(l, &self.cfg);
                if self.engine.capture_affinity != previous
                    && let Some(p) = &self.panel
                {
                    p.status(self.status());
                }
            }
            WM_INPUT_DEVICE_CHANGE => self.engine.reset(),
            policy::CONTEXT_CHANGE => self.engine.context(w as u32, l as HWND, &self.cfg),
            WM_TIMER if w == engine::RECLAIM => self.engine.reclaim(),
            WM_TIMER if w == SAVE => self.flush(),
            WM_TIMER if w == RETRY_TRAY => self.refresh_tray(),
            tray::OPEN => self.open()?,
            tray::STARTUP => {
                crate::platform::toggle_autostart(self.host.0);
                if let Some(p) = &self.panel {
                    p.refresh_startup();
                }
            }
            tray::RESTART => match self.restart() {
                Ok(()) => return Ok(true),
                Err(err) => alert(self.host.0, &format!("无法重新启动 ShakeCursor。\n{err}")),
            },
            tray::TOGGLE => {
                let before = self.cfg.clone();
                self.cfg.enabled = !self.cfg.enabled;
                self.updated(&before)?;
                if let Some(p) = &self.panel {
                    p.sync(&self.cfg);
                }
            }
            tray::EXIT => return Ok(true),
            SESSION => self.engine.session(w as u32, &self.cfg)?,
            POWER => self.engine.power(w as u32, &self.cfg)?,
            crate::media::SESSION_CHANGED => {
                self.engine.recheck_context(&self.cfg);
                if let Some(p) = &self.panel {
                    p.status(self.status());
                }
            }
            EXPLORER => self.refresh_tray(),
            SYSTEM => {
                self.engine.reset();
                Graphics::release();
                if let Some(p) = &self.panel {
                    p.theme();
                }
            }
            engine::RENDER_FAILED => {
                if let Some(p) = &self.panel {
                    alert(
                        p.hwnd(),
                        "无法安全显示放大光标，已恢复系统光标。\n请检查显示驱动和 Windows 放大镜服务。",
                    );
                }
            }
            ui::EVENT => {
                if let Some(panel) = &self.panel {
                    self.engine.stop();
                    let before = self.cfg.clone();
                    let outcome = panel.handle(w, l as usize, &mut self.cfg);
                    self.updated(&before)?;
                    match outcome {
                        Outcome::Closed => {
                            self.flush();
                            self.panel = None;
                        }
                        Outcome::Exit => return Ok(true),
                        _ => {
                            if let Some(p) = &self.panel {
                                p.status(self.status());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synchronous_shell_callbacks_reach_the_outer_message_loop() {
        let host = Host::new().unwrap();
        unsafe {
            for event in [WM_LBUTTONDBLCLK, WM_CONTEXTMENU, WM_RBUTTONUP] {
                let packed = ((1 << 16) | event) as isize;
                SendMessageW(host.0, tray::NOTIFY, 42, packed);
                let mut msg = MSG::default();
                assert_ne!(
                    PeekMessageW(&mut msg, host.0, WM_APP, 0xbfff, PM_REMOVE),
                    0,
                    "missing tray callback for {event:#x}"
                );
                assert_eq!((msg.wParam, msg.lParam), (42, packed));
                assert_eq!(Some(msg.message), tray::notification(packed));
            }
        }
    }
}
