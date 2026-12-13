//! Test the actual out-of-process accessibility notifications. The fixture
//! only creates off-screen 1 px windows, with no capture or keyboard input.
use super::*;
use crate::{
    app::{Apartment, Host},
    platform::{instance, wide},
};
use std::{
    os::windows::process::CommandExt,
    process::Command,
    time::{Duration, Instant},
};

const CHILD: &str = "SHAKE_TEST_SELECTION_FIXTURE";
const ACK: u32 = WM_APP + 100;
const CASES: [(&str, bool); 4] = [
    ("ScreenClippingHost", true),
    ("WeChatCaptureWnd", true),
    ("TXGuiScreenShots", true),
    ("WeChatMainWndForPC", false),
];

fn pump(mut read: impl FnMut(&MSG) -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(3);
    unsafe {
        while Instant::now() < until {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if read(&msg) {
                    return true;
                }
                DispatchMessageW(&msg);
            }
            MsgWaitForMultipleObjectsEx(0, null(), 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
    false
}

fn show_selections() {
    for (class, _) in CASES {
        let name = wide(class);
        unsafe {
            let atom = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: instance(),
                lpszClassName: name.as_ptr(),
                ..Default::default()
            });
            assert_ne!(atom, 0);
            let h = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                name.as_ptr(),
                null(),
                WS_POPUP,
                GetSystemMetrics(SM_XVIRTUALSCREEN) - 200,
                GetSystemMetrics(SM_YVIRTUALSCREEN) - 200,
                1,
                1,
                null_mut(),
                null_mut(),
                instance(),
                null(),
            );
            assert!(!h.is_null());
            for cmd in [SW_SHOWNOACTIVATE, SW_HIDE] {
                ShowWindow(h, cmd);
                // Retain the HWND until the receiving thread has consumed the
                // event so the class name and child PID are still available.
                assert!(
                    pump(|m| m.hwnd == h && m.message == ACK),
                    "{class} cmd={cmd}"
                );
            }
            DestroyWindow(h);
            UnregisterClassW(name.as_ptr(), instance());
        }
    }
}

#[test]
#[ignore = "uses a second test process with offscreen selection-window fixtures"]
fn selection_window_lifetime() {
    if std::env::var_os(CHILD).is_some() {
        show_selections();
        return;
    }
    let _ = crate::platform::isolate_legacy_extensions();
    let _apt = Apartment::init().unwrap();
    let host = Host::new().unwrap();
    let watch = Watch::new(host.0);
    assert!(watch.0.iter().all(|h| !h.is_null()));
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "policy::desktop_test::selection_window_lifetime",
            "--ignored",
            "--exact",
        ])
        .env(CHILD, "1")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let mut policy = Policy::default();
    let cfg = Settings::default();
    for (class, capture) in CASES {
        for kind in [EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE] {
            assert!(
                pump(|msg| {
                    if msg.hwnd != host.0
                        || msg.message != CONTEXT_CHANGE
                        || msg.wParam != kind as usize
                    {
                        return false;
                    }
                    let window = msg.lParam as HWND;
                    let mut pid = 0;
                    unsafe {
                        GetWindowThreadProcessId(window, &mut pid);
                    }
                    if pid != child.id() || !class_name(window).eq_ignore_ascii_case(class) {
                        return false;
                    }
                    assert_eq!(policy.notify(kind, window, 100, &cfg), capture);
                    let visible_capture = capture && kind == EVENT_OBJECT_SHOW;
                    assert_eq!(policy.capture_windows.contains(&window), visible_capture);
                    if visible_capture {
                        // A persistent selection must outlive the shortcut grace period.
                        assert!(policy.blocked(20_000, POINT::default(), null_mut(), &cfg, None));
                    }
                    assert_ne!(unsafe { PostMessageW(window, ACK, 0, 0) }, 0);
                    true
                }),
                "did not receive {class} event {kind}"
            );
        }
        assert!(policy.capture_windows.is_empty());
    }
    assert!(child.wait().unwrap().success());
}
