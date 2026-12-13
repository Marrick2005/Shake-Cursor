//! MagShowSystemCursor is desktop-wide and has no reference count. Only hide after
//! a second process confirms it can restore the cursor. The helper is this same
//! executable, sleeps in the kernel and lives only for the lifetime of a burst.
use crate::platform::{OwnedHandle, wide};
use std::{
    io,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, Command},
    ptr::null,
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{Foundation::*, System::Threading::*, UI::Magnification::*};

const TIMEOUT_MS: u32 = 1500;

struct Events {
    ready: OwnedHandle,
    armed: OwnedHandle,
    pulse: OwnedHandle,
    stop: OwnedHandle,
}

impl Events {
    fn named(pid: u32, nonce: u128, create: bool) -> io::Result<Self> {
        let event = |id: &str, manual: i32| {
            let name = wide(format!(r"Local\ShakeCursor-{pid}-{nonce}-{id}"));
            let h = unsafe {
                if create {
                    CreateEventW(null(), manual, 0, name.as_ptr())
                } else {
                    OpenEventW(EVENT_ALL_ACCESS, 0, name.as_ptr())
                }
            };
            if h.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(OwnedHandle(h))
            }
        };
        Ok(Self {
            ready: event("ready", 1)?,
            armed: event("armed", 1)?,
            pulse: event("pulse", 0)?,
            stop: event("stop", 1)?,
        })
    }

    fn is_armed(&self) -> bool {
        unsafe { WaitForSingleObject(self.armed.0, 0) == WAIT_OBJECT_0 }
    }

    fn watch(&self, parent: HANDLE, timeout_ms: u32) -> bool {
        let waits = [parent, self.stop.0, self.pulse.0];
        unsafe {
            if SetEvent(self.ready.0) == 0 {
                return false;
            }
            loop {
                let timeout = if self.is_armed() {
                    timeout_ms
                } else {
                    INFINITE
                };
                let result = WaitForMultipleObjects(3, waits.as_ptr(), 0, timeout);
                if result == WAIT_OBJECT_0 + 2 || (result == WAIT_TIMEOUT && !self.is_armed()) {
                    continue;
                }
                return self.is_armed();
            }
        }
    }
}

pub struct Guard {
    events: Events,
    launching: Option<JoinHandle<io::Result<Child>>>,
    child: Option<Child>,
    hidden: bool,
    initialized: bool,
    last_ping: u64,
}

impl Guard {
    pub fn start() -> io::Result<Self> {
        Self::start_for(std::process::id())
    }

    fn start_for(pid: u32) -> io::Result<Self> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let events = Events::named(pid, nonce, true)?;
        #[cfg(test)]
        let exe = std::env::current_dir()?.join("target/release/ShakeCursor.exe");
        #[cfg(not(test))]
        let exe = std::env::current_exe()?;
        // Process creation can block for much longer than a frame. The main
        // thread prepares the surface in parallel and keeps pumping messages.
        // Each side owns its handles. Dropping the Guard cancels the worker
        // even if the helper hasn't finished starting yet.
        let launching = thread::Builder::new().spawn(move || {
            let events = Events::named(pid, nonce, false)?;
            if unsafe { WaitForSingleObject(events.stop.0, 0) } != WAIT_TIMEOUT {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let child = Command::new(exe)
                .args(["--cursor-guard", &pid.to_string(), &nonce.to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()?;
            let handles = [events.ready.0, events.stop.0, child.as_raw_handle()];
            match unsafe { WaitForMultipleObjects(3, handles.as_ptr(), 0, TIMEOUT_MS) } {
                WAIT_OBJECT_0 => Ok(child),
                WAIT_TIMEOUT => Err(io::ErrorKind::TimedOut.into()),
                _ => Err(io::ErrorKind::Interrupted.into()),
            }
        })?;
        Ok(Self {
            events,
            launching: Some(launching),
            child: None,
            hidden: false,
            initialized: false,
            last_ping: 0,
        })
    }

    pub fn pending(&self) -> Option<HANDLE> {
        self.launching.as_ref().map(AsRawHandle::as_raw_handle)
    }

    pub fn initialize(&mut self) -> bool {
        if !self.initialized {
            self.initialized = unsafe { MagInitialize() != 0 };
        }
        self.initialized
    }

    // In the application this is called only once the worker's native handle
    // is signaled. Joining provides ownership of the already verified child.
    pub fn prepare(&mut self) -> bool {
        if let Some(launching) = self.launching.take() {
            self.child = launching.join().ok().and_then(Result::ok);
        }
        self.alive() && self.initialize()
    }

    fn alive(&self) -> bool {
        self.child.as_ref().is_some_and(|child| unsafe {
            WaitForSingleObject(child.as_raw_handle(), 0) == WAIT_TIMEOUT
        })
    }

    pub fn hide(&mut self, now: u64) -> bool {
        if !self.initialized || !self.alive() {
            return false;
        }
        if self.hidden {
            if !self.events.is_armed() {
                return false;
            }
            if now.saturating_sub(self.last_ping) < 200 {
                return true;
            }
        }
        unsafe {
            if SetEvent(self.events.armed.0) == 0 || SetEvent(self.events.pulse.0) == 0 {
                return false;
            }
            self.last_ping = now;
            if !self.hidden && MagShowSystemCursor(0) == 0 {
                ResetEvent(self.events.armed.0);
                return false;
            }
            self.hidden = true;
            // If the child disappeared while the API was blocked, rollback.
            self.alive() && self.events.is_armed()
        }
    }

    pub fn restore(&mut self) {
        if self.hidden {
            unsafe {
                if MagShowSystemCursor(1) != 0 {
                    self.hidden = false;
                    ResetEvent(self.events.armed.0);
                }
            }
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.restore();
        unsafe {
            if self.initialized {
                MagUninitialize();
            }
            SetEvent(self.events.stop.0);
        }
    }
}

/// The guard never reads input and cannot hide a cursor. Losing the heartbeats or
/// the parent process while armed has the same recovery path.
pub fn run(pid: u32, nonce: u128) -> io::Result<()> {
    let events = Events::named(pid, nonce, false)?;
    let parent = OwnedHandle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) });
    if parent.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    unsafe {
        // Confirm recovery is possible *before* authorizing the desktop change.
        if MagInitialize() == 0 {
            return Err(io::Error::last_os_error());
        }
        if events.watch(parent.0, TIMEOUT_MS) {
            for attempt in 0..3 {
                if MagShowSystemCursor(1) != 0 {
                    ResetEvent(events.armed.0);
                    break;
                }
                if attempt < 2 {
                    Sleep(15);
                }
            }
        }
        MagUninitialize();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{process::Stdio, time::Instant};

    #[test]
    fn backup_only_runs_while_the_cursor_is_owned() {
        // Exercise the real Win32 waits without changing cursor visibility.
        let events = Events::named(std::process::id(), 1, true).unwrap();
        let mut short_lived = Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        unsafe {
            SetEvent(events.armed.0);
        }
        assert!(events.watch(short_lived.as_raw_handle(), 5000));
        assert!(short_lived.try_wait().unwrap().is_some());
        unsafe {
            ResetEvent(events.armed.0);
        }
        assert!(!events.watch(short_lived.as_raw_handle(), 100));
        unsafe {
            let live = OwnedHandle(OpenProcess(PROCESS_SYNCHRONIZE, 0, std::process::id()));
            assert!(!live.0.is_null());
            SetEvent(events.armed.0);
            SetEvent(events.pulse.0);
            let start = Instant::now();
            assert!(events.watch(live.0, 50));
            assert!(start.elapsed().as_millis() >= 30);
            ResetEvent(events.armed.0);
            SetEvent(events.stop.0);
            assert!(!events.watch(live.0, 100));
        }
    }

    #[test]
    #[ignore = "verifies the release helper's restore API on an interactive desktop"]
    fn stalled_parent_recovery() {
        let _ = crate::platform::isolate_legacy_extensions();
        // Use an unarmed helper as a short-lived parent. Its exit drops the
        // process handle without sending any stop message to the second helper.
        // No existing process is terminated and the cursor stays visible.
        let mut parent = Guard::start().unwrap();
        assert!(parent.prepare());
        let mut backup = Guard::start_for(parent.child.as_ref().unwrap().id()).unwrap();
        assert!(backup.prepare());
        unsafe {
            assert_ne!(SetEvent(backup.events.armed.0), 0);
            assert_ne!(SetEvent(backup.events.pulse.0), 0);
            let began = Instant::now();
            drop(parent);
            assert_eq!(
                WaitForSingleObject(
                    backup.child.as_ref().unwrap().as_raw_handle(),
                    TIMEOUT_MS - 100
                ),
                WAIT_OBJECT_0
            );
            assert!(
                !backup.events.is_armed(),
                "exiting parent failed to restore"
            );
            println!("parent process exit recovered in {:?}", began.elapsed());
        }
        drop(backup);
        let mut guard = Guard::start().unwrap();
        assert!(guard.prepare());
        // Simulate a stalled parent without actually hiding the user's cursor.
        unsafe {
            assert_ne!(SetEvent(guard.events.armed.0), 0);
            assert_ne!(SetEvent(guard.events.pulse.0), 0);
            assert_eq!(
                WaitForSingleObject(
                    guard.child.as_ref().unwrap().as_raw_handle(),
                    TIMEOUT_MS + 3000
                ),
                WAIT_OBJECT_0
            );
        }
        assert!(!guard.events.is_armed(), "restore failed");
        assert!(
            !guard.hide(0),
            "never hide after losing the recovery process"
        );
    }
}
