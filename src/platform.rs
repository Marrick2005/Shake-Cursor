//! Small Win32 helpers. Borrowed handles (notably HCURSOR and HWND) are never closed here.
use std::{
    ffi::OsStr,
    io,
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::OnceLock,
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Registry::*},
    UI::WindowsAndMessaging::*,
};

pub fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

pub fn from_wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

pub fn copy_wide(dest: &mut [u16], value: &str) {
    let mut used = 0;
    for c in value.chars() {
        if used + c.len_utf16() >= dest.len() {
            break;
        }
        used += c.encode_utf16(&mut dest[used..]).len();
    }
    dest[used] = 0;
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(null()) }
}

/// Put this last in the owner of a transient window. Rust drops fields in
/// declaration order, so the artwork and native controls have already been
/// released. Ask Windows to return unused pages from this process's heaps
/// without evicting the warm graphics device or running a periodic timer.
pub struct TrimHeapOnDrop;

impl Drop for TrimHeapOnDrop {
    fn drop(&mut self) {
        use windows_sys::Win32::System::{
            Memory::{HeapOptimizeResources, HeapSetInformation},
            SystemServices::{
                HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
            },
        };
        let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
            Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
            Flags: 0,
        };
        // Best effort. No live allocation depends on this optimization.
        unsafe {
            HeapSetInformation(
                null_mut(),
                HeapOptimizeResources,
                (&raw const info).cast(),
                size_of_val(&info),
            );
        }
    }
}

/// Keep legacy window extensions out of this lightweight process. This
/// documented setting is local to this process and expires on exit. Users of
/// legacy assistive tools or IMEs can opt back into the default with --compat.
pub fn isolate_legacy_extensions() -> bool {
    use windows_sys::Win32::System::Threading::{
        ProcessExtensionPointDisablePolicy, SetProcessMitigationPolicy,
    };
    let disable_extension_points = 1u32;
    unsafe {
        SetProcessMitigationPolicy(
            ProcessExtensionPointDisablePolicy,
            (&raw const disable_extension_points).cast(),
            size_of_val(&disable_extension_points),
        ) != 0
    }
}

pub fn alert(parent: HWND, text: &str) {
    unsafe {
        MessageBoxW(
            parent,
            wide(text).as_ptr(),
            wide("ShakeCursor").as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}

pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// RegGetValue also resolves REG_EXPAND_SZ paths used by Windows cursor schemes.
pub fn user_string(key: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut len = size_of_val(&buf) as u32;
    let error = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    (error == ERROR_SUCCESS)
        .then(|| from_wide(&buf))
        .filter(|s| !s.is_empty())
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_NAME: &str = "ShakeCursor";

fn startup_command(path: &std::path::Path, compat: bool) -> String {
    let flags = if compat { " --compat" } else { "" };
    format!("\"{}\" --tray{flags}", path.display())
}

pub fn autostart() -> bool {
    startup_at(RUN)
}

fn startup_at(key: &str) -> bool {
    user_string(key, STARTUP_NAME).is_some_and(|value| {
        std::env::current_exe().is_ok_and(|p| {
            [false, true]
                .into_iter()
                .any(|mode| startup_command(&p, mode).eq_ignore_ascii_case(value.trim()))
        })
    })
}

pub fn toggle_autostart(parent: HWND) {
    if let Err(err) = set_autostart(RUN, !autostart()) {
        alert(parent, &format!("更新开机自启设置失败。\n{err}"));
    }
}

fn set_autostart(key: &str, enable: bool) -> io::Result<()> {
    let key = wide(key);
    let name = wide(STARTUP_NAME);
    let err = unsafe {
        if enable {
            let compat = std::env::args_os().any(|a| a == "--compat");
            let command = wide(startup_command(&std::env::current_exe()?, compat));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr())
        }
    };
    if err == ERROR_SUCCESS || !enable && err == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(err as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_startup_quotes_unicode_paths_without_writing_registry() {
        let path = std::path::Path::new(r"D:\本地 工具\ShakeCursor.exe");
        let quoted = r#""D:\本地 工具\ShakeCursor.exe" --tray"#;
        assert_eq!(startup_command(path, false), quoted);
        assert_eq!(startup_command(path, true), format!("{quoted} --compat"));
        assert_eq!(from_wide(&wide(startup_command(path, false))), quoted);
    }

    #[test]
    #[ignore = "writes only to a temporary volatile registry key outside the Windows startup keys"]
    fn startup_round_trip_in_disposable_key() {
        struct Scratch(String);
        impl Drop for Scratch {
            fn drop(&mut self) {
                unsafe {
                    RegDeleteKeyW(HKEY_CURRENT_USER, wide(&self.0).as_ptr());
                }
            }
        }
        let key = format!(r"Software\ShakeCursor-Test-{}", std::process::id());
        let mut handle = null_mut();
        let mut disposition = 0;
        unsafe {
            assert_eq!(
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    wide(&key).as_ptr(),
                    0,
                    null(),
                    REG_OPTION_VOLATILE,
                    KEY_READ | KEY_WRITE,
                    null(),
                    &mut handle,
                    &mut disposition,
                ),
                ERROR_SUCCESS
            );
            RegCloseKey(handle);
        }
        assert_eq!(disposition, REG_CREATED_NEW_KEY);
        let scratch = Scratch(key);
        assert!(!startup_at(&scratch.0));
        for enabled in [true, false, false, true, false] {
            set_autostart(&scratch.0, enabled).unwrap();
            assert_eq!(startup_at(&scratch.0), enabled);
            assert_eq!(user_string(&scratch.0, STARTUP_NAME).is_some(), enabled);
        }
    }
}
