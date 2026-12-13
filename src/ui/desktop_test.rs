//! Exercise the actual release message pump, native controls and save/reload path.
//! This test never sends input to the desktop or touches the user's configuration.
use super::*;
use crate::platform::OwnedHandle;
use std::{
    os::windows::io::IntoRawHandle,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{Diagnostics::ToolHelp::*, Threading::*};

fn until(mut condition: impl FnMut() -> bool, detail: &str) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(5), "{detail}");
        thread::sleep(Duration::from_millis(10));
    }
}

struct Instance {
    pid: u32,
    process: OwnedHandle,
}

impl Instance {
    fn start(local: &Path) -> Self {
        let child = Command::new("target/release/ShakeCursor.exe")
            .arg("--tray")
            .env("LOCALAPPDATA", local)
            .spawn()
            .unwrap();
        Self::attach(child.id(), OwnedHandle(child.into_raw_handle()))
    }

    fn attach(pid: u32, process: OwnedHandle) -> Self {
        assert!(!process.0.is_null());
        let instance = Self { pid, process };
        until(
            || {
                assert!(instance.running(), "another instance is already running");
                !instance.find(w!("ShakeCursor.Host")).is_null()
            },
            "missing host",
        );
        instance
    }

    fn running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.0, 0) == WAIT_TIMEOUT }
    }

    fn restart(&self) -> Self {
        self.menu(WM_CONTEXTMENU, tray::RESTART);
        until(|| !self.running(), "restart did not close the old process");
        // Only attach to a replacement spawned by this test's launch. Never
        // target an unrelated instance, even if a user starts one concurrently.
        let mut child = None;
        until(
            || unsafe {
                let snap = OwnedHandle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
                let mut item = PROCESSENTRY32W {
                    dwSize: size_of::<PROCESSENTRY32W>() as u32,
                    ..Default::default()
                };
                let mut ok = Process32FirstW(snap.0, &mut item);
                while ok != 0 {
                    if item.th32ParentProcessID == self.pid
                        && platform::from_wide(&item.szExeFile)
                            .eq_ignore_ascii_case("ShakeCursor.exe")
                    {
                        let mut owner = 0;
                        let host = FindWindowW(w!("ShakeCursor.Host"), null());
                        if !host.is_null()
                            && GetWindowThreadProcessId(host, &mut owner) != 0
                            && owner == item.th32ProcessID
                        {
                            child = Some(owner);
                            return true;
                        }
                    }
                    ok = Process32NextW(snap.0, &mut item);
                }
                false
            },
            "restarted instance did not claim the tray",
        );
        let pid = child.unwrap();
        Self::attach(
            pid,
            OwnedHandle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) }),
        )
    }

    fn find(&self, class: PCWSTR) -> HWND {
        unsafe {
            let hwnd = FindWindowW(class, null());
            let mut pid = 0;
            if !hwnd.is_null() && GetWindowThreadProcessId(hwnd, &mut pid) != 0 && pid == self.pid {
                hwnd
            } else {
                null_mut()
            }
        }
    }

    fn open(&self) -> HWND {
        let host = self.find(w!("ShakeCursor.Host"));
        assert!(!host.is_null());
        let select = (1 << 16) | WM_LBUTTONDBLCLK;
        send(host, tray::NOTIFY, 0, select as isize);
        self.wait_for_panel()
    }

    fn wait_for_panel(&self) -> HWND {
        let mut panel = null_mut();
        until(
            || {
                panel = self.find(w!("ShakeCursor.Settings"));
                !panel.is_null() && unsafe { IsWindowVisible(GetDlgItem(panel, ON as i32)) != 0 }
            },
            "settings did not open",
        );
        panel
    }

    // Exercise TrackPopupMenu's real modal loop. The keys target only the
    // temporary app's own window, never the foreground input queue.
    fn menu(&self, event: u32, command: u32) {
        let host = self.find(w!("ShakeCursor.Host"));
        assert!(!host.is_null());
        let tid = unsafe { GetWindowThreadProcessId(host, null_mut()) };
        let showing = || {
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            unsafe {
                GetGUIThreadInfo(tid, &mut info) != 0
                    && info.hwndMenuOwner == host
                    && info.flags & GUI_INMENUMODE != 0
            }
        };
        let (point, code) = if event == WM_RBUTTONUP {
            (1, event)
        } else {
            (240 | (330 << 16), (1 << 16) | event)
        };
        send(host, tray::NOTIFY, point, code as isize);
        let mut popup = null_mut();
        until(
            || {
                popup = unsafe { FindWindowW(w!("#32768"), null()) };
                showing()
                    && !popup.is_null()
                    && unsafe {
                        GetWindowThreadProcessId(popup, null_mut()) == tid
                            && IsWindowVisible(popup) != 0
                    }
            },
            "native tray popup did not appear",
        );
        let menu = send(popup, MN_GETHMENU, 0, 0) as HMENU;
        assert_eq!(unsafe { GetMenuItemCount(menu) }, 7);
        for (index, id) in [
            (0, tray::OPEN),
            (2, tray::TOGGLE),
            (3, tray::STARTUP),
            (5, tray::RESTART),
            (6, tray::EXIT),
        ] {
            assert_eq!(unsafe { GetMenuItemID(menu, index) }, id);
        }
        let steps: &[(u16, u32)] = match command {
            tray::OPEN => &[(VK_DOWN, 0)],
            tray::TOGGLE => &[(VK_DOWN, 0), (VK_DOWN, 2)],
            tray::RESTART => &[(VK_UP, 6), (VK_UP, 5)],
            tray::EXIT => &[(VK_UP, 6)],
            0 => &[],
            _ => panic!("test must not change startup settings"),
        };
        let press = |key| {
            assert_ne!(
                unsafe { PostMessageW(host, WM_KEYDOWN, key as usize, 1) },
                0
            )
        };
        for &(key, index) in steps {
            press(key);
            until(
                || {
                    let state = unsafe { GetMenuState(menu, index, MF_BYPOSITION) };
                    state != u32::MAX && state & MF_HILITE != 0
                },
                "native menu did not highlight the requested command",
            );
        }
        press(if command == 0 { VK_ESCAPE } else { VK_RETURN });
        until(|| !showing(), "native tray popup did not dismiss");
    }

    fn close(&self, panel: HWND) {
        unsafe {
            assert_ne!(PostMessageW(panel, WM_CLOSE, 0, 0), 0);
        }
        until(
            || self.find(w!("ShakeCursor.Settings")).is_null(),
            "closing settings did not return to the tray",
        );
        assert!(!self.find(w!("ShakeCursor.Host")).is_null());
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        let h = self.find(w!("ShakeCursor.Host"));
        if !h.is_null() {
            unsafe {
                SendMessageTimeoutW(h, WM_CANCELMODE, 0, 0, SMTO_ABORTIFHUNG, 500, null_mut());
            }
        }
        if !crate::app::quit_existing(Some(self.pid)) {
            return;
        }
        unsafe {
            WaitForSingleObject(self.process.0, 4000);
        }
    }
}

fn send(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> usize {
    assert!(!hwnd.is_null());
    let mut value = 0;
    unsafe {
        assert_ne!(
            SendMessageTimeoutW(
                hwnd,
                msg,
                wp,
                lp,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                2000,
                &mut value
            ),
            0
        );
    }
    value
}

#[test]
#[ignore = "uses a temporary release process on an interactive desktop, with no other ShakeCursor running"]
fn release_round_trip() {
    let local = std::env::current_dir()
        .unwrap()
        .join("target/qa/ui-process");
    let path = local.join("ShakeCursor/settings.ini");
    let mut initial = Settings {
        enabled: false,
        keyboard: false,
        shortcuts: vec![],
        ..Settings::default()
    };
    initial.svg.insert(
        0,
        Svg {
            path: std::env::current_dir()
                .unwrap()
                .join("examples/blue-arrow.svg"),
            hot_x: 8,
            hot_y: 6,
        },
    );
    initial.save(&path).unwrap();
    let app = Instance::start(&local);
    app.menu(WM_CONTEXTMENU, tray::OPEN);
    app.close(app.wait_for_panel());
    app.menu(WM_RBUTTONUP, 0);
    let panel = app.open();
    unsafe {
        ShowWindow(panel, SW_MINIMIZE);
    }
    until(
        || unsafe { IsIconic(panel) != 0 },
        "settings failed to minimize",
    );
    assert_eq!(app.open(), panel);
    until(
        || unsafe { IsIconic(panel) == 0 },
        "double-click failed to restore settings",
    );
    let child = |id: usize| unsafe { GetDlgItem(panel, id as i32) };
    let click = |id| {
        send(child(id), BM_CLICK, 0, 0);
    };
    let navigate = |page, visible| {
        click(NAV + page);
        until(
            || unsafe { IsWindowVisible(child(visible)) != 0 },
            "wrong page",
        );
    };
    let slide = |id, pos| {
        send(child(id), TBM_SETPOS, 1, pos);
        send(panel, WM_HSCROLL, TB_ENDTRACK as usize, child(id) as isize);
    };
    let drag = |id| {
        let h = child(id);
        let mut r = RECT::default();
        // The panel lays out its children one by one. A visible page title or
        // combo box does not mean that this slider is positioned yet.
        until(
            || unsafe {
                IsWindowVisible(h) != 0
                    && IsWindowEnabled(h) != 0
                    && GetClientRect(h, &mut r) != 0
                    && r.right > 0
            },
            "slider is not ready",
        );
        let point = |x: i32| ((r.bottom / 2) << 16 | (x & 0xffff)) as isize;
        send(h, WM_LBUTTONDOWN, 1, point(0));
        send(h, WM_MOUSEMOVE, 1, point(r.right + 5));
        let hi = send(h, TBM_GETPOS, 0, 0);
        send(h, WM_LBUTTONUP, 0, point(-5));
        let (min, max) = SLIDERS.get(id - RANGE).map_or((0, 100), |s| (s.min, s.max));
        assert_eq!(hi, max as usize, "slider {id} right edge at {}", r.right);
        assert_eq!(
            send(h, TBM_GETPOS, 0, 0),
            min as usize,
            "slider {id} left edge"
        );
    };
    drag(RANGE);
    drag(RANGE + 1);
    slide(RANGE, 61);
    slide(RANGE + 1, 78);
    click(ON);
    navigate(1, RANGE + 2);
    for id in RANGE + 2..=207 {
        drag(id);
    }
    slide(RANGE + 2, 386);
    slide(RANGE + 5, 712);
    click(DEMO);
    navigate(2, ROLE);
    drag(HX);
    drag(HY);
    slide(HX, 37);
    slide(HY, 82);
    // Drain the asynchronous thumb notifications before changing the role.
    until(
        || Settings::load(&path).is_ok_and(|s| s.svg[&0].hot_y == 82),
        "SVG drag did not persist",
    );
    send(child(ROLE), CB_SETCURSEL, 2, 0);
    send(
        panel,
        WM_COMMAND,
        ROLE | ((CBN_SELCHANGE as usize) << 16),
        child(ROLE) as isize,
    );
    navigate(3, APPS);
    click(FULLSCREEN);
    for (id, value) in [
        (APPS, "TEST.exe; 测试.exe"),
        (HOTKEYS, "F4; Alt+Q"),
        (TOOLS, "samplecapture.exe"),
    ] {
        click(id);
        until(
            || unsafe { IsWindowVisible(child(ENTRY)) != 0 },
            "rule editor did not open",
        );
        if id == APPS {
            send(child(FILTER), WM_SETTEXT, 0, w!("ShakeCursor.exe") as isize);
            until(
                || send(child(CHOICES), LB_GETCOUNT, 0, 0) == 1,
                "program search did not find the test executable",
            );
            click(ADD_CHOICE);
            until(
                || send(child(ACTIVE), LB_GETCOUNT, 0, 0) == 1,
                "selection did not add a rule",
            );
            click(REMOVE);
            until(
                || send(child(ACTIVE), LB_GETCOUNT, 0, 0) == 0,
                "removing the last rule failed",
            );
        }
        send(child(ENTRY), WM_SETTEXT, 0, wide(value).as_ptr() as isize);
        click(ADD_ENTRY);
        click(BACK);
        until(
            || unsafe { IsWindowVisible(child(id)) != 0 },
            "return from rule editor failed",
        );
    }
    navigate(4, QUIT);
    until(
        || Settings::load(&path).is_ok_and(|s| s.excluded.len() == 2 && s.capture_apps.len() == 4),
        "deferred save failed",
    );
    app.close(panel);
    let saved = Settings::load(&path).unwrap();
    assert!(saved.enabled && !saved.keyboard && !saved.fullscreen);
    assert_eq!(saved.tuning.scale_tenths, 61);
    assert_eq!(saved.tuning.sensitivity, 78);
    assert_eq!(saved.tuning.window_ms, 386);
    assert_eq!(saved.tuning.hold_ms, 712);
    assert_eq!((saved.svg[&0].hot_x, saved.svg[&0].hot_y), (37, 82));
    assert_eq!(saved.excluded, ["test.exe", "测试.exe"]);
    assert_eq!(saved.capture_apps.last().unwrap(), "samplecapture.exe");
    assert_eq!(saved.hotkey_text(), "F4; Alt+Q");
    // Send notifications to *this test instance only*, without affecting
    // Explorer, power, sessions, the physical display or global settings.
    let host = app.find(w!("ShakeCursor.Host"));
    let taskbar = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    assert_ne!(taskbar, 0);
    for (event, param) in [
        (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK),
        (WM_POWERBROADCAST, PBT_APMSUSPEND),
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
        (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK),
        (WM_DISPLAYCHANGE, 32),
        (WM_THEMECHANGED, 0),
        (taskbar, 0),
    ] {
        send(host, event, param as usize, 0);
    }
    for enabled in [false, true] {
        app.menu(WM_CONTEXTMENU, tray::TOGGLE);
        until(
            || Settings::load(&path).is_ok_and(|s| s.enabled == enabled),
            "tray toggle did not persist",
        );
    }
    let app = app.restart();
    assert!(app.find(w!("ShakeCursor.Settings")).is_null());
    let panel = app.open();
    assert_eq!(
        send(unsafe { GetDlgItem(panel, RANGE as i32) }, TBM_GETPOS, 0, 0),
        61
    );
    let app = app.restart();
    app.close(app.wait_for_panel());
    assert!(!crate::app::quit_existing(Some(0)));
    app.menu(WM_CONTEXTMENU, tray::EXIT);
    until(|| !app.running(), "menu exit did not shut down");
    drop(app);
    let app = Instance::start(&local);
    let panel = app.open();
    assert_eq!(
        send(
            unsafe { GetDlgItem(panel, (RANGE + 1) as i32) },
            TBM_GETPOS,
            0,
            0
        ),
        78
    );
    app.close(panel);
    drop(app);
    assert_eq!(Settings::load(&path).unwrap(), saved);
}
