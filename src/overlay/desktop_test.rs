//! Opt-in desktop verification. Only the small, solid test target is sampled.
//! Never synthesize input or move the user's physical pointer.
use super::*;
use crate::{
    app::Apartment,
    art::{Image, role_handle},
    platform::instance,
};
use std::time::{Duration, Instant};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

/// Separate child startup, graphics and source preparation from the visible
/// animation. This probe keeps the window hidden and never arms the guard.
#[test]
#[ignore = "profiles first-frame preparation on an interactive desktop without hiding the pointer"]
fn startup_stages() {
    let _ = crate::platform::isolate_legacy_extensions();
    let _apt = Apartment::init().unwrap();
    let graphics = Graphics::new().unwrap();
    let cfg = Settings::default();
    for i in 0..4 {
        let start = Instant::now();
        let mut guard = Guard::start().unwrap();
        let child = start.elapsed();
        assert!(guard.initialize());
        let popup = Popup::create().unwrap();
        let mut scene = graphics.scene(popup.hwnd).unwrap();
        let created = start.elapsed();
        let (art, _) = graphics.load(role_handle(0), Some(0), &cfg).unwrap();
        let full = scaled_size(art.width, art.height, cfg.tuning.max_scale());
        let size = (art.width as f32, art.height as f32);
        let img = &art.frames[0];
        let (_, _, offset) = placement(POINT::default(), full, size, img.hotspot);
        let loaded = start.elapsed();
        scene.draw(img, 0, full, size, offset).unwrap();
        scene.flush().unwrap();
        let painted = start.elapsed();
        assert!(guard.prepare());
        let ready = start.elapsed();
        println!(
            "#{i} launch request={child:?}, scene={:?}, image={:?}, render={:?}, remaining wait={:?}, total={ready:?}",
            created - child,
            loaded - created,
            painted - loaded,
            ready - painted,
        );
        assert_eq!(unsafe { IsWindowVisible(popup.hwnd) }, 0);
    }
}

unsafe extern "system" fn tile(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if m == WM_PAINT {
            let mut p = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut p);
            SetDCBrushColor(dc, 0x593a15);
            FillRect(dc, &p.rcPaint, GetStockObject(DC_BRUSH));
            EndPaint(h, &p);
            return 0;
        }
        DefWindowProcW(h, m, w, l)
    }
}

struct Target(HWND);
impl Drop for Target {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn settle() {
    unsafe {
        DwmFlush();
        DwmFlush();
    }
}

// Display color management can change the RGB values returned by GetPixel.
// Compare the tile against itself, not the pre-composition sRGB triplet.
fn distance(a: u32, b: u32) -> u32 {
    [0, 8, 16]
        .into_iter()
        .map(|n| ((a >> n) & 255).abs_diff((b >> n) & 255))
        .sum()
}

fn sample(base: HWND, x: i32, y: i32) -> u32 {
    // Reject the sample if another application is in the way.
    unsafe {
        assert_eq!(
            WindowFromPoint(POINT { x, y }),
            base,
            "overlay must be click-through"
        );
        let dc = GetDC(null_mut());
        // Request exactly one known test pixel with layered windows included.
        // Never capture the surrounding desktop, save a bitmap or use the clipboard.
        let mem = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, 1, 1);
        let old = SelectObject(mem, bitmap);
        let copied = BitBlt(mem, 0, 0, 1, 1, dc, x, y, SRCCOPY | CAPTUREBLT);
        let color = GetPixel(mem, 0, 0);
        SelectObject(mem, old);
        DeleteObject(bitmap);
        DeleteDC(mem);
        ReleaseDC(null_mut(), dc);
        assert_ne!(copied, 0);
        assert_ne!(color, CLR_INVALID);
        color
    }
}

#[test]
#[ignore = "briefly displays a test tile and checks the reversible visibility change on an interactive desktop"]
fn composition_visibility_and_recovery() {
    let _ = crate::platform::isolate_legacy_extensions();
    let _apt = Apartment::init().unwrap();
    let mut r = RECT::default();
    let (target, x, y) = unsafe {
        let class = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(tile),
            hInstance: instance(),
            lpszClassName: w!("ShakeCursor.TestTile"),
            ..Default::default()
        });
        assert_ne!(class, 0);
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0);
        let (x, y) = (r.right - 180, r.bottom - 180);
        let flags = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let h = CreateWindowExW(
            flags,
            class as usize as _,
            null(),
            WS_POPUP,
            x,
            y,
            144,
            144,
            null_mut(),
            null_mut(),
            instance(),
            null(),
        );
        assert!(!h.is_null());
        ShowWindow(h, SW_SHOWNOACTIVATE);
        UpdateWindow(h);
        (Target(h), x, y)
    };
    settle();
    std::thread::sleep(Duration::from_millis(120));
    let background = sample(target.0, x + 72, y + 72);
    assert_ne!(background, CLR_INVALID);
    let mut policy = crate::policy::Policy::default();
    let mut rules = Settings {
        video: false,
        fullscreen: false,
        capture_apps: vec![],
        ..Settings::default()
    };
    let point = POINT {
        x: x + 72,
        y: y + 72,
    };
    assert!(!policy.blocked(0, point, null_mut(), &rules, None));
    let test_exe = std::env::current_exe().unwrap();
    rules.excluded.push(
        test_exe
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_lowercase(),
    );
    assert!(policy.blocked(0, point, null_mut(), &rules, None));
    rules.excluded.clear();
    policy.screenshot(100);
    assert!(policy.blocked(2099, point, null_mut(), &rules, None));
    assert!(!policy.blocked(2100, point, null_mut(), &rules, None));
    let (visible, transparent, excluded);
    {
        let overlay = Popup::create().unwrap();
        let graphics = Graphics::new().unwrap();
        let mut scene = graphics.scene(overlay.hwnd).unwrap();
        let image = Image {
            width: 8,
            height: 8,
            pixels: vec![0xff37ddaa; 64],
            hotspot: (0., 0.),
        };
        unsafe {
            assert_ne!(SetWindowDisplayAffinity(overlay.hwnd, WDA_NONE), 0);
        }
        scene
            .draw(&image, 0, (80, 80), (80., 80.), (32., 32.))
            .unwrap();
        scene.flush().unwrap();
        unsafe {
            assert_ne!(
                SetWindowPos(
                    overlay.hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    144,
                    144,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW
                ),
                0
            );
        }
        settle();
        let ink = sample(target.0, x + 72, y + 72);
        let gap = sample(target.0, x + 5, y + 5);
        unsafe {
            assert_ne!(
                SetWindowDisplayAffinity(overlay.hwnd, WDA_EXCLUDEFROMCAPTURE),
                0
            );
        }
        settle();
        let protected = sample(target.0, x + 72, y + 72);
        println!(
            "test tile background={background:06x}, overlay={ink:06x}, transparent={gap:06x}, protected={protected:06x}"
        );
        visible = distance(ink, background) > 65;
        transparent = distance(gap, background) < 15;
        excluded = distance(protected, background) < 15;
    }
    let start = Instant::now();
    let mut overlay = Overlay::new().expect("guard/graphics/visibility API initialization");
    assert!(overlay.prepare());
    let cold = start.elapsed();
    let initial = cursor().expect("a visible pointer is required");
    let ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        flags: CURSOR_SHOWING,
        hCursor: role_handle(0),
        ptScreenPos: POINT {
            x: x + 12,
            y: y + 12,
        },
    };
    let cfg = Settings::default();
    let began = Instant::now();
    assert!(overlay.show(ci, 2., &cfg));
    let first = began.elapsed();
    settle();
    let hidden = cursor();
    overlay.stop();
    settle();
    let again = Instant::now();
    assert!(overlay.show(ci, 2., &cfg));
    let warm = again.elapsed();
    overlay.stop();
    let after = cursor().expect("cursor should be restored");
    println!(
        "startup={cold:?}, first={first:?}, warm={warm:?}, flags before/hidden/after={:?}/{:?}/{:?}",
        initial.flags,
        hidden.map(|c| c.flags),
        after.flags
    );
    assert!(
        hidden.is_some(),
        "cursor handle must remain queryable during enlargement"
    );
    assert_eq!(initial.flags, after.flags);
    assert!(warm < Duration::from_millis(32));
    assert!(visible, "compositor content must actually be visible");
    assert!(transparent, "no opaque rectangle behind the cursor");
    assert!(excluded, "GDI capture must omit overlay");
}
