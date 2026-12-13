//! Replay packets inside the engine. The test does not use SendInput, move
//! the pointer, register input devices, or send keystrokes to applications.
use super::*;
use crate::{
    app::{Apartment, Host},
    motion::Tuning,
};
use windows_sys::Win32::UI::Input::{KeyboardAndMouse::VK_SNAPSHOT, *};

fn mouse(dx: i32, flags: u16) -> RAWINPUT {
    let mut mouse = RAWMOUSE {
        lLastX: dx,
        ..Default::default()
    };
    mouse.Anonymous.Anonymous.usButtonFlags = flags;
    RAWINPUT {
        header: RAWINPUTHEADER {
            dwType: RIM_TYPEMOUSE,
            ..Default::default()
        },
        data: RAWINPUT_0 { mouse },
    }
}

fn begin_shake(engine: &mut Engine, cfg: &Settings) {
    let mut trigger = false;
    for i in 0..42 {
        let dx = if (i / 10) % 2 == 0 { 20 } else { -20 };
        trigger = engine.packet(&mouse(dx, 0), i * 8, cfg, trigger);
    }
    assert!(trigger);
    engine.trigger(cfg);
}

fn shake(engine: &mut Engine, cfg: &Settings) {
    begin_shake(engine, cfg);
    while engine.pending_pulses != 0 {
        let mut msg = MSG::default();
        if let Some(running) = engine.step(&mut msg, cfg) {
            assert!(running);
            unsafe {
                DispatchMessageW(&msg);
            }
        }
    }
    assert!(engine.animation.active());
    assert_ne!(
        unsafe { IsWindowVisible(engine.overlay.as_ref().unwrap().hwnd()) },
        0
    );
}

#[test]
#[ignore = "briefly enlarges the visible pointer on an interactive desktop using synthetic packets"]
fn timed_gesture_drag_and_screenshot() {
    let _ = crate::platform::isolate_legacy_extensions();
    let _apt = Apartment::init().unwrap();
    let host = Host::new().unwrap();
    let mut cfg = Settings {
        enabled: false,
        keyboard: false,
        video: false,
        tuning: Tuning {
            grow_ms: 90,
            hold_ms: 110,
            shrink_ms: 100,
            cooldown_ms: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut engine = Engine::new(host.0, &cfg).unwrap();
    // Mirror app::run: the inexpensive shared graphics device is prepared
    // during startup. No overlay, image, or cursor guard has been created yet.
    let setup = Instant::now();
    let _ = crate::graphics::Graphics::new().unwrap();
    println!("device startup={:?}", setup.elapsed());
    // All packets are supplied directly. Keep the actual Windows devices unregistered.
    cfg.enabled = true;
    assert!(
        engine.allowed_cursor(&cfg).is_some(),
        "place the pointer on an ordinary desktop window"
    );
    let begin = Instant::now();
    shake(&mut engine, &cfg);
    let first = begin.elapsed();
    // A timeout keeps GetMessage bounded after animation switches itself off.
    unsafe {
        assert_ne!(SetTimer(host.0, 999, 25, None), 0);
    }
    while engine.animation.active() && begin.elapsed() < Duration::from_secs(2) {
        let mut msg = MSG::default();
        assert!(engine.next_message(&mut msg, &cfg));
        unsafe {
            DispatchMessageW(&msg);
        }
    }
    unsafe {
        KillTimer(host.0, 999);
    }
    assert!(!engine.animation.active());
    assert!(engine.frames >= 6);
    let window = engine.overlay.as_ref().unwrap().hwnd();
    assert_eq!(unsafe { IsWindowVisible(window) }, 0);
    println!(
        "gesture first submit={first:?}, frames={} in 300 ms, interval={:?}",
        engine.frames, engine.interval
    );

    let warm = Instant::now();
    shake(&mut engine, &cfg);
    let warm = warm.elapsed();
    let drag = Instant::now();
    assert!(!engine.packet(&mouse(0, 1), 350, &cfg, true));
    assert_eq!(unsafe { IsWindowVisible(window) }, 0);
    let drag = drag.elapsed();
    engine.packet(&mouse(0, 2), 360, &cfg, false);
    engine.input.reset();
    // Let the real four-second idle timer release the popup, surface and
    // helper. Time the next gesture with just the shared D2D device left.
    let idle = Instant::now();
    unsafe {
        assert_ne!(SetTimer(host.0, 999, 5500, None), 0);
    }
    while engine.overlay.is_some() && idle.elapsed() < Duration::from_secs(5) {
        let mut msg = MSG::default();
        assert!(engine.next_message(&mut msg, &cfg));
        if msg.hwnd == host.0 && msg.message == WM_TIMER && msg.wParam == RECLAIM {
            engine.reclaim();
        } else {
            unsafe {
                DispatchMessageW(&msg);
            }
        }
    }
    unsafe {
        KillTimer(host.0, 999);
    }
    assert!(engine.overlay.is_none());
    assert!(idle.elapsed() >= Duration::from_millis(3900));
    println!("idle timer reclaimed overlay after {:?}", idle.elapsed());
    std::thread::sleep(Duration::from_millis(150));
    crate::diagnostics::Counts::now().log("post-gesture");
    let restart = Instant::now();
    shake(&mut engine, &cfg);
    let restart = restart.elapsed();
    let window = engine.overlay.as_ref().unwrap().hwnd();
    let print = RAWINPUT {
        header: RAWINPUTHEADER {
            dwType: RIM_TYPEKEYBOARD,
            ..Default::default()
        },
        data: RAWINPUT_0 {
            keyboard: RAWKEYBOARD {
                VKey: VK_SNAPSHOT,
                ..Default::default()
            },
        },
    };
    cfg.keyboard = true;
    let tick = now_ms();
    let shot = Instant::now();
    assert!(!engine.packet(&print, tick, &cfg, true));
    assert_eq!(unsafe { IsWindowVisible(window) }, 0);
    println!(
        "warm gesture={warm:?}, after reclaim={restart:?}, drag cancel={drag:?}, PrintScreen cancel={:?}",
        shot.elapsed()
    );
    assert!(engine.policy.quiet(tick + 1999));
    assert!(!engine.policy.quiet(tick + 2000));
    assert!(!engine.animation.active());
    assert!(warm < Duration::from_millis(32));
    engine.reclaim();
    assert!(engine.overlay.is_none());

    // Cancel *before* the helper handshake is serviced. Both paths must drop
    // the hidden window, with no first frame and no guard ever being armed.
    for (packet, label) in [(mouse(0, 1), "drag"), (print, "shortcut")] {
        engine.reset();
        engine.policy = Policy::default();
        let frames = engine.frames;
        begin_shake(&mut engine, &cfg);
        assert_eq!(engine.pending_pulses, 1);
        let h = engine.overlay.as_ref().unwrap().hwnd();
        assert_eq!(unsafe { IsWindowVisible(h) }, 0);
        assert!(!engine.packet(&packet, now_ms(), &cfg, true));
        assert_eq!(engine.pending_pulses, 0, "{label}");
        assert!(engine.overlay.is_none());
        assert_eq!(engine.frames, frames);
        assert!(!engine.animation.active());
    }
}
