//! Reproducible, opt-in resource and longevity checks. These never read keyboard
//! events and do not register the application's autostart entry.
use crate::{
    app::{Apartment, Host},
    art,
    com::*,
    config::Settings,
    graphics::Graphics,
    platform::OwnedHandle,
};
use std::{
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::{Diagnostics::ToolHelp::*, ProcessStatus::*, Threading::*},
    UI::{Magnification::*, WindowsAndMessaging::*},
};

#[derive(Clone, Copy)]
pub struct Counts {
    pub private: usize,
    pub handles: u32,
    pub gdi: u32,
    pub user: u32,
    pub threads: usize,
}

impl Counts {
    pub fn now() -> Self {
        unsafe {
            let h = GetCurrentProcess();
            let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
            assert_ne!(
                K32GetProcessMemoryInfo(h, (&raw mut mem).cast(), size_of_val(&mem) as u32),
                0
            );
            let mut handles = 0;
            GetProcessHandleCount(h, &mut handles);
            let snap = OwnedHandle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0));
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut threads = 0;
            let mut ok = Thread32First(snap.0, &mut entry);
            while ok != 0 {
                if entry.th32OwnerProcessID == std::process::id() {
                    threads += 1;
                }
                ok = Thread32Next(snap.0, &mut entry);
            }
            Self {
                private: mem.PrivateUsage,
                handles,
                threads,
                gdi: GetGuiResources(h, GR_GDIOBJECTS),
                user: GetGuiResources(h, GR_USEROBJECTS),
            }
        }
    }

    pub fn log(&self, stage: &str) {
        println!(
            "{stage}: private={}KiB threads={} handles={} GDI={} USER={}",
            self.private / 1024,
            self.threads,
            self.handles,
            self.gdi,
            self.user
        );
    }
}

fn pump(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "profiles repeated COM and Magnification initialization using hidden windows"]
fn resource_cycles() {
    let _apartment = Apartment::init().unwrap();
    let host = Host::new().unwrap();
    Counts::now().log("baseline");
    for mode in 0..3 {
        let name = ["device only", "scene", "draw"][mode];
        for i in 0..4 {
            let start = Instant::now();
            {
                let g = Graphics::create(D3D_DRIVER_TYPE_WARP).unwrap();
                let mut scene = (mode > 0).then(|| g.scene(host.0).unwrap());
                if mode == 2 {
                    let scene = scene.as_mut().unwrap();
                    let (art, _) = g
                        .load(art::role_handle(0), Some(0), &Settings::default())
                        .unwrap();
                    scene
                        .draw(&art.frames[0], 0, (128, 128), (127., 127.), (0., 0.))
                        .unwrap();
                    scene.flush().unwrap();
                }
                Counts::now().log(&format!("{name}#{i} {:?}", start.elapsed()));
            }
            pump(150);
            Counts::now().log("released");
        }
    }
    for i in 0..3 {
        if unsafe { MagInitialize() } != 0 {
            Counts::now().log(&format!("mag#{i}"));
            unsafe {
                MagUninitialize();
            }
            pump(150);
            Counts::now().log("released");
        }
    }
    pump(1000);
    Counts::now().log("settled");
}

fn process_time() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        );
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    (ticks(kernel) + ticks(user)) / 10_000
}

fn wait_until(end: Instant) {
    loop {
        let now = Instant::now();
        if end <= now {
            return;
        }
        unsafe {
            MsgWaitForMultipleObjectsEx(
                0,
                std::ptr::null(),
                (end - now).as_millis().max(1) as u32,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

fn burst(host: windows_sys::Win32::Foundation::HWND, i: u64) {
    use crate::{
        graphics::scaled_size,
        input::{Action, Input},
        motion::Animation,
    };
    use windows_sys::Win32::UI::Input::*;
    let cfg = Settings::default();
    let mut input = Input::default();
    let rate = [125, 1000, 8000][i as usize % 3];
    let mut pulses = 0;
    let mut last = 128;
    for packet in 0..rate / 2 {
        let t = packet as f64 / rate as f64;
        let x = (128.0 * (std::f64::consts::TAU * 6.0 * t).cos()).round() as i32;
        let raw = RAWINPUT {
            header: RAWINPUTHEADER {
                dwType: RIM_TYPEMOUSE,
                ..Default::default()
            },
            data: RAWINPUT_0 {
                mouse: RAWMOUSE {
                    lLastX: x - last,
                    ..Default::default()
                },
            },
        };
        if input.handle(&raw, packet * 1000 / rate, &cfg, false) == Action::Pulse {
            pulses += 1;
        }
        last = x;
    }
    assert!(pulses >= 1);
    let graphics = Graphics::new().unwrap();
    let role = [0, 1, 2, 3, 4, 5][i as usize % 6];
    let (a, _) = graphics
        .load(art::role_handle(role), Some(role), &cfg)
        .unwrap();
    let mut scene = graphics.scene(host).unwrap();
    let mut anim = Animation::default();
    anim.preview(0, cfg.tuning);
    let full = scaled_size(a.width, a.height, cfg.tuning.max_scale());
    for elapsed in (0..=760).step_by(16) {
        let Some(scale) = anim.frame(elapsed, cfg.tuning) else {
            break;
        };
        let idx = a.frame_index(elapsed);
        let img = &a.frames[idx];
        let size = (a.width as f32 * scale, a.height as f32 * scale);
        let offset = (
            (full.0 as f32 - size.0) * img.hotspot.0,
            (full.1 as f32 - size.1) * img.hotspot.1,
        );
        scene.draw(img, idx, full, size, offset).unwrap();
    }
    scene.flush().unwrap();
}

// Recreate the actual popup, scene, cache, launch thread and recovery process.
// Alternate cancelled and completed launches, but never show or arm either.
fn cold_overlay(i: u64) {
    let mut overlay = crate::overlay::Overlay::new().expect("offscreen popup and helper");
    let ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        flags: CURSOR_SHOWING,
        hCursor: art::role_handle(i as usize % 6),
        ..Default::default()
    };
    assert!(overlay.prime(ci, &Settings::default()));
    assert!(overlay.pending().is_some());
    if i.is_multiple_of(2) {
        assert!(overlay.prepare());
        assert!(overlay.pending().is_none());
    }
    assert_eq!(unsafe { IsWindowVisible(overlay.hwnd()) }, 0);
}

#[test]
#[ignore = "offscreen 8h soak, set SHAKE_SOAK_SECONDS only for a short rehearsal"]
fn soak() {
    use std::{
        fs,
        io::Write,
        ptr::{null, null_mut},
    };
    let with_panel = std::env::var("SHAKE_SOAK_UI").as_deref() == Ok("1");
    let with_guard = std::env::var("SHAKE_SOAK_GUARD").as_deref() == Ok("1");
    let _ = crate::platform::isolate_legacy_extensions();
    let _apartment = Apartment::init().unwrap();
    // A hidden test target, not the application's single-instance window.
    let host = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            windows_sys::core::w!("Static"),
            null(),
            WS_POPUP,
            0,
            0,
            512,
            512,
            null_mut(),
            null_mut(),
            crate::platform::instance(),
            null(),
        )
    };
    assert!(!host.is_null());
    let seconds = std::env::var("SHAKE_SOAK_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8 * 3600u64);
    let period = if seconds < 120 {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(60)
    };
    fs::create_dir_all("target/qa").unwrap();
    let label = match (with_panel, with_guard) {
        (false, false) => "soak",
        (true, false) => "soak-panel",
        (false, true) => "soak-guard",
        (true, true) => "soak-full",
    };
    let mut out = fs::File::create(format!("target/qa/{label}-{seconds}.csv")).unwrap();
    writeln!(
        out,
        "elapsed_s,bursts,private_kib,threads,handles,gdi,user,cpu_ms"
    )
    .unwrap();
    let cycle = |i| {
        burst(host, i);
        if with_panel {
            crate::ui::exercise_panel(host, i as usize);
        }
        if with_guard {
            cold_overlay(i);
        }
    };
    for i in 0..6 {
        cycle(i);
    }
    wait_until(Instant::now() + Duration::from_millis(300));
    let begin = Instant::now();
    let stop = begin + Duration::from_secs(seconds);
    let cpu = process_time();
    let initial = Counts::now();
    let mut n = 0;
    let mut next = begin;
    loop {
        let counts = Counts::now();
        writeln!(
            out,
            "{:.3},{},{},{},{},{},{},{}",
            begin.elapsed().as_secs_f64(),
            n,
            counts.private / 1024,
            counts.threads,
            counts.handles,
            counts.gdi,
            counts.user,
            process_time().saturating_sub(cpu)
        )
        .unwrap();
        out.flush().unwrap();
        if Instant::now() >= stop {
            counts.log("final");
            assert!(counts.gdi <= initial.gdi + 4 && counts.user <= initial.user + 4);
            assert!(
                counts.handles <= initial.handles + 30 && counts.threads <= initial.threads + 12
            );
            assert!(counts.private <= initial.private + 8 * 1024 * 1024);
            break;
        }
        cycle(n);
        n += 1;
        next = (next + period).max(Instant::now());
        wait_until(next.min(stop));
    }
    unsafe {
        DestroyWindow(host);
    }
}

#[test]
#[ignore = "interactive desktop comparison of Win32/GSMTC/graphics overhead, no pointer changes"]
fn startup_costs() {
    use crate::{media::Media, policy::Watch};
    Counts::now().log("before-init");
    Counts::now().log("second-counter");
    unsafe {
        use windows_sys::Win32::System::Com::*;
        let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        Counts::now().log("CoInitializeEx");
        if hr >= 0 {
            CoUninitialize();
        }
        Counts::now().log("CoUninitialize");
    }
    let _apartment = Apartment::init().unwrap();
    Counts::now().log("common controls");
    let host = Host::new().unwrap();
    Counts::now().log("host");
    let watch = Watch::new(host.0);
    Counts::now().log("events");
    let media = Media::start();
    pump(300);
    Counts::now().log(if media.available() {
        "media-connected"
    } else {
        "media-unavailable"
    });
    let start = Instant::now();
    let g = Graphics::new().unwrap();
    Counts::now().log(&format!("WARP {:?}", start.elapsed()));
    {
        let mut scene = g.scene(host.0).unwrap();
        let (a, _) = g
            .load(art::role_handle(0), Some(0), &Settings::default())
            .unwrap();
        scene
            .draw(&a.frames[0], 0, (128, 128), (128., 128.), (0., 0.))
            .unwrap();
        scene.flush().unwrap();
        Counts::now().log("draw");
    }
    pump(300);
    Counts::now().log("dropped scene");
    drop(g);
    Graphics::release();
    pump(500);
    Counts::now().log("released device");
    drop(watch);
    drop(media);
    pump(500);
    Counts::now().log("stop media");
}

#[test]
#[ignore = "isolates native window and COM costs"]
fn window_costs() {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{System::Com::*, UI::Controls::*};
    Counts::now().log("before");
    let before = module_sizes();
    unsafe {
        let hwnd = CreateWindowExW(
            0,
            windows_sys::core::w!("Static"),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            crate::platform::instance(),
            null(),
        );
        Counts::now().log("message-only");
        for (name, kib) in module_sizes() {
            if !before.contains_key(&name) && kib >= 1024 {
                println!("new module {name}, image size {kib} KiB");
            }
        }
        DestroyWindow(hwnd);
    }
    let host = Host::new().unwrap();
    Counts::now().log("ordinary host");
    let media = crate::media::Media::start();
    pump(300);
    Counts::now().log("media");
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES | ICC_BAR_CLASSES,
        });
        Counts::now().log("controls");
        let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        Counts::now().log("COM");
        if hr >= 0 {
            CoUninitialize();
        }
    }
    drop(media);
    drop(host);
}

// Inspect only this diagnostic's own image sizes. This helps differentiate
// library startup costs from retained drawing resources in release profiling.
fn module_sizes() -> std::collections::BTreeMap<String, u32> {
    let mut list = std::collections::BTreeMap::new();
    unsafe {
        let process = GetCurrentProcess();
        let mut modules = [std::ptr::null_mut(); 512];
        let mut bytes = 0;
        if K32EnumProcessModules(
            process,
            modules.as_mut_ptr(),
            size_of_val(&modules) as u32,
            &mut bytes,
        ) == 0
        {
            return list;
        }
        for &module in modules
            .iter()
            .take(bytes as usize / size_of_val(&modules[0]))
        {
            let mut info = MODULEINFO::default();
            let mut name = [0u16; 512];
            if K32GetModuleInformation(process, module, &mut info, size_of_val(&info) as u32) != 0
                && K32GetModuleBaseNameW(process, module, name.as_mut_ptr(), 512) > 0
            {
                list.insert(crate::platform::from_wide(&name), info.SizeOfImage / 1024);
            }
        }
    }
    list
}

#[test]
#[ignore = "isolated process only: measure native Windows extension point compatibility"]
fn isolated_costs() {
    // Limit this experiment to the current process. The setting is never saved
    // and does not change Windows configuration or any other application.
    assert!(crate::platform::isolate_legacy_extensions());
    window_costs();
}
