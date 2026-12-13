//! Event-driven GSMTC tracking. Only retain source application IDs of active
//! video/unknown sessions. No media titles or transport controls are requested.
use crate::com::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status, MediaPlaybackType,
    RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, SyncSender},
};
use std::time::Duration;
use windows_core::Result;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const SESSION_CHANGED: u32 = WM_APP + 12;

#[derive(Default)]
struct State {
    sources: Mutex<Option<Vec<String>>>,
    stop: AtomicBool,
    listener: usize,
}

impl State {
    fn publish(&self, value: Option<Vec<String>>) {
        if let Ok(mut current) = self.sources.lock()
            && *current != value
        {
            *current = value;
            drop(current);
            if self.listener != 0 && !self.stop.load(Ordering::Acquire) {
                unsafe {
                    PostMessageW(self.listener as HWND, SESSION_CHANGED, 0, 0);
                }
            }
        }
    }
}

pub struct Media {
    state: Arc<State>,
    signal: SyncSender<()>,
}

impl Media {
    #[cfg(test)]
    pub fn start() -> Self {
        Self::for_host(std::ptr::null_mut())
    }

    pub fn for_host(host: HWND) -> Self {
        let state = Arc::new(State {
            listener: host as usize,
            ..Default::default()
        });
        let shared = state.clone();
        let (signal, rx) = mpsc::sync_channel(1);
        let tx = signal.clone();
        let _ = std::thread::Builder::new()
            .name("media sessions".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let result = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                if result.is_ok() {
                    // A user's media service can still be starting at login.
                    // Retry only on failure. Healthy sessions block on events.
                    while !shared.stop.load(Ordering::Acquire) {
                        if track(&shared, &tx, &rx).is_ok() {
                            break;
                        }
                        shared.publish(None);
                        if shared.stop.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = rx.recv_timeout(Duration::from_secs(30));
                    }
                    unsafe {
                        RoUninitialize();
                    }
                } else {
                    #[cfg(debug_assertions)]
                    eprintln!("WinRT: {result:?}");
                }
            });
        Self { state, signal }
    }

    pub fn playing_in(&self, exe: &str, aumid: &str) -> bool {
        self.state.sources.lock().is_ok_and(|list| {
            list.as_ref()
                .is_some_and(|ids| ids.iter().any(|id| matches_source(id, exe, aumid)))
        })
    }

    pub fn available(&self) -> bool {
        self.state.sources.lock().is_ok_and(|s| s.is_some())
    }

    pub fn active(&self) -> bool {
        self.state
            .sources
            .lock()
            .is_ok_and(|s| s.as_ref().is_some_and(|v| !v.is_empty()))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        let _ = self.signal.try_send(());
    }
}

fn track(state: &State, notify: &SyncSender<()>, events: &Receiver<()>) -> Result<()> {
    let manager = Manager::RequestAsync()?.join()?;
    let changed = notify.clone();
    let _listener = manager.SessionsChanged(move |_, _| {
        let _ = changed.try_send(());
    })?;
    while !state.stop.load(Ordering::Acquire) {
        // Recreate subscriptions when the session list changes. Access to WinRT
        // never occurs on the raw input or rendering path.
        let mut subscriptions = Vec::new();
        let mut playing = Vec::new();
        let sessions = manager.GetSessions()?;
        for i in 0..sessions.Size()? {
            let Ok(session) = sessions.GetAt(i) else {
                continue;
            };
            let tx = notify.clone();
            if let Ok(revoker) = session.PlaybackInfoChanged(move |_, _| {
                let _ = tx.try_send(());
            }) {
                subscriptions.push(revoker);
            }
            // Only observe that the content changed, so switching from a
            // video to music without pausing does not leave a stale block.
            let tx = notify.clone();
            if let Ok(revoker) = session.MediaPropertiesChanged(move |_, _| {
                let _ = tx.try_send(());
            }) {
                subscriptions.push(revoker);
            }
            let Ok(info) = session.GetPlaybackInfo() else {
                continue;
            };
            if info.PlaybackStatus() == Ok(Status::Playing)
                && !matches!(
                    content_type(&session).or_else(|| info.PlaybackType().ok()),
                    Some(MediaPlaybackType::Music | MediaPlaybackType::Image)
                )
                && let Ok(id) = session.SourceAppUserModelId()
                && !id.is_empty()
            {
                playing.push(id.to_lowercase());
            }
        }
        state.publish(Some(playing));
        if events.recv().is_err() {
            break;
        }
        drop(subscriptions);
    }
    Ok(())
}

// PlaybackInfo may retain the *previous* type while a player continuously
// streams two different items. Ask for the item's type only, never its title,
// thumbnail or artist. A slow or unresponsive player must not block the worker.
fn content_type(session: &Session) -> Option<MediaPlaybackType> {
    let op = session.TryGetMediaPropertiesAsync().ok()?;
    let (tx, rx) = mpsc::sync_channel(1);
    op.when(move |result| {
        let _ = tx.try_send(result.ok().and_then(|item| item.PlaybackType().ok()));
    })
    .ok()?;
    rx.recv_timeout(Duration::from_millis(80)).ok().flatten()
}

fn matches_source(id: &str, exe: &str, aumid: &str) -> bool {
    if !aumid.is_empty() && id == aumid {
        return true;
    }
    if exe.is_empty() {
        return false;
    }
    let leaf = id.rsplit(['\\', '/']).next().unwrap_or(id);
    let stem = exe.trim_end_matches(".exe");
    if leaf == exe || leaf == stem || leaf.strip_prefix(stem).is_some_and(|s| s.starts_with('.')) {
        return true;
    }
    match exe {
        "chrome.exe" => id.starts_with("googlechrome") || id.starts_with("google.chrome"),
        "msedge.exe" => {
            id.starts_with("microsoft.microsoftedge") || id.starts_with("microsoftedge")
        }
        "firefox.exe" => {
            id.contains("mozilla.firefox") || matches!(id, "308046b0af4a39cb" | "e7cf176e110c211b")
        }
        "vlc.exe" => id.starts_with("videolan.vlc"),
        "potplayermini64.exe" | "potplayermini.exe" => id.contains("potplayer"),
        "microsoft.media.player.exe" | "music.ui.exe" => id.starts_with("microsoft.zunemusic_"),
        "video.ui.exe" => id.starts_with("microsoft.zunevideo_"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sessions_are_local_to_the_pointed_application() {
        assert!(matches_source("chrome.default", "chrome.exe", ""));
        assert!(!matches_source("chrome.default", "notepad.exe", ""));
        assert!(matches_source("msedge", "msedge.exe", ""));
        assert!(!matches_source("msedge", "chrome.exe", ""));
        assert!(matches_source(
            "package!app",
            "different.exe",
            "package!app"
        ));
        assert!(!matches_source("player2.exe", "player.exe", ""));
        assert!(matches_source(r"d:\video\vlc.exe", "vlc.exe", ""));
    }
    #[test]
    #[ignore = "requires an interactive Windows session with GSMTC"]
    fn can_connect_to_media_manager() {
        let media = Media::start();
        for _ in 0..100 {
            if media.available() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("Media manager unavailable in this Windows session");
    }
}

#[cfg(test)]
mod desktop_test;
