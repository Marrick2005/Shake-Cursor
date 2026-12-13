//! The test publishes only its own temporary session. No audio, video, screen
//! capture, media files or commands to other players are involved.
use super::Media;
use crate::{
    app::{Apartment, Host},
    com::{
        IPropertyStore, PKEY_AppUserModel_ID, PROPVARIANT, SHGetPropertyStoreForWindow, VT_LPWSTR,
    },
    config::Settings,
    platform,
};
use std::{
    ptr::null_mut,
    time::{Duration, Instant},
};
use windows_core::{Interface, PWSTR};
use windows_sys::Win32::UI::{
    Shell::SetCurrentProcessExplicitAppUserModelID, WindowsAndMessaging::*,
};

#[allow(warnings, clippy::all)]
mod test_api {
    include!(concat!(env!("OUT_DIR"), "/test-session.rs"));
}
use test_api::{
    ISystemMediaTransportControlsInterop, MediaPlaybackStatus as Playback, MediaPlaybackType,
    SystemMediaTransportControls as Controls,
};

struct Session(Controls);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.SetPlaybackStatus(Playback::Closed);
        let _ = self.0.SetIsEnabled(false);
    }
}

struct WindowId(IPropertyStore);
impl WindowId {
    fn attach(host: &Host, name: &str) -> Self {
        let mut ptr = null_mut();
        unsafe {
            SHGetPropertyStoreForWindow(host.0.cast(), &IPropertyStore::IID, &mut ptr).unwrap();
            let store = IPropertyStore::from_raw(ptr);
            let mut id = platform::wide(name);
            let mut attr = PROPVARIANT::default();
            let value = &mut *attr.Anonymous.Anonymous;
            value.vt = VT_LPWSTR as u16;
            value.Anonymous.pwszVal = PWSTR(id.as_mut_ptr());
            // SetValue copies the string while the borrowed buffer is alive.
            store.SetValue(&PKEY_AppUserModel_ID, &attr).unwrap();
            Self(store)
        }
    }
}
impl Drop for WindowId {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .0
                .SetValue(&PKEY_AppUserModel_ID, &PROPVARIANT::default());
        }
    }
}

fn pump_for(duration: Duration, ready: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < duration {
        if ready() {
            return true;
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    ready()
}

#[test]
#[ignore = "creates a silent session for the hidden test window on an interactive desktop"]
fn own_video_play_pause_resume_and_close() {
    const ID: &str = "shakecursor.test.player";
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_name().unwrap().to_string_lossy().to_lowercase();
    let _ = platform::isolate_legacy_extensions();
    let _apt = Apartment::init().unwrap();
    assert!(unsafe { SetCurrentProcessExplicitAppUserModelID(platform::wide(ID).as_ptr()) } >= 0);
    let host = Host::new().unwrap();
    let media = Media::start();
    let timeout = Duration::from_secs(3);
    assert!(
        pump_for(timeout, || media.available()),
        "GSMTC was not available"
    );
    let playing = || media.playing_in(&name, ID);
    assert!(!playing());
    let factory =
        windows_core::factory::<Controls, ISystemMediaTransportControlsInterop>().unwrap();
    let session = Session(unsafe { factory.GetForWindow(host.0.cast()).unwrap() });
    let controls = &session.0;
    controls.SetIsEnabled(true).unwrap();
    controls.SetIsPlayEnabled(true).unwrap();
    controls.SetIsPauseEnabled(true).unwrap();
    let updater = controls.DisplayUpdater().unwrap();
    updater.SetType(MediaPlaybackType::Video).unwrap();
    updater
        .VideoProperties()
        .unwrap()
        .SetTitle("ShakeCursor test video")
        .unwrap();
    updater.Update().unwrap();
    for (state, expected) in [
        (Playback::Playing, true),
        (Playback::Paused, false),
        (Playback::Playing, true),
    ] {
        let start = Instant::now();
        controls.SetPlaybackStatus(state).unwrap();
        assert!(
            pump_for(timeout, || playing() == expected),
            "video playing={expected} event not reflected"
        );
        assert!(!media.playing_in("unrelated-test-application.exe", ""));
        {
            let cfg = Settings {
                excluded: vec![format!("{name}={ID}")],
                ..Default::default()
            };
            assert_eq!(
                crate::policy::test_video_in_window(host.0, &media, &cfg),
                expected,
                "custom process mapping"
            );
            let _id = WindowId::attach(&host, ID);
            assert_eq!(
                crate::policy::test_video_in_window(host.0, &media, &Settings::default()),
                expected,
                "window identity"
            );
        }
        println!(
            "test video playing={expected}, event delay {:?}",
            start.elapsed()
        );
    }
    controls.SetPlaybackStatus(Playback::Paused).unwrap();
    assert!(pump_for(timeout, || !playing()));
    updater.SetType(MediaPlaybackType::Music).unwrap();
    updater
        .MusicProperties()
        .unwrap()
        .SetTitle("ShakeCursor test music")
        .unwrap();
    updater.Update().unwrap();
    controls.SetPlaybackStatus(Playback::Playing).unwrap();
    assert!(
        !pump_for(Duration::from_millis(300), playing),
        "music suppressed the cursor"
    );
    updater.SetType(MediaPlaybackType::Video).unwrap();
    updater
        .VideoProperties()
        .unwrap()
        .SetTitle("ShakeCursor test video 2")
        .unwrap();
    updater.Update().unwrap();
    assert!(
        pump_for(timeout, playing),
        "music to video transition without pause did not update"
    );
    drop(session);
    assert!(
        pump_for(timeout, || !playing()),
        "closed player remained active"
    );
}
