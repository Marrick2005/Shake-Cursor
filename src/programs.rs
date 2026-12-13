//! On-demand, local application discovery. Never launch an item or crawl drives.
//! All COM objects and temporary paths stay on the scanning thread.
use crate::{
    com::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IPersistFile, IShellItem,
        IShellItem2, IShellLinkW, PKEY_AppUserModel_ID, PKEY_Link_TargetParsingPath,
        SHGetKnownFolderItem, SIGDN_NORMALDISPLAY, SLGP_RAWPATH, ShellLink,
    },
    config::{application_rule, executable},
    platform::{OwnedHandle, from_wide, wide},
};
use std::{
    collections::BTreeMap,
    fs,
    os::windows::fs::MetadataExt,
    path::Path,
    ptr::{null, null_mut},
};
use windows_core::{Interface, PWSTR};
use windows_sys::{
    Win32::{
        Foundation::*,
        Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::{Com::*, Diagnostics::ToolHelp::*, Registry::*},
        UI::Shell::{
            FOLDERID_CommonPrograms, FOLDERID_Programs, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
        },
    },
    core::w,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    pub rule: String,
}

impl Program {
    pub fn matches(&self, query: &str) -> bool {
        query.is_empty() || self.rule.contains(query) || self.name.to_lowercase().contains(query)
    }
}

// Index by the actual window-matching key, so a shortcut, App Paths entry and
// running process for the same program yield just one selectable row.
#[derive(Default)]
struct Library(BTreeMap<String, String>);

impl Library {
    fn add(&mut self, name: &str, rule: String) {
        let title = name.trim();
        let title = if title.is_empty() { &rule } else { title };
        let title = title.replace(['\t', '\n', '\r'], " ");
        self.0.entry(rule).or_insert(title);
    }

    fn finish(self) -> Vec<Program> {
        let mut apps: Vec<_> = self
            .0
            .into_iter()
            .map(|(rule, name)| Program { name, rule })
            .collect();
        apps.sort_by_cached_key(|a| a.name.to_lowercase());
        apps
    }

    fn shell(&mut self) -> windows_core::Result<()> {
        unsafe {
            let mut ptr = null_mut();
            SHGetKnownFolderItem(
                &FOLDERID_AppsFolder,
                0,
                null_mut(),
                &IShellItem::IID,
                &mut ptr,
            )
            .ok()?;
            let folder = IShellItem::from_raw(ptr);
            let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut item = None;
                items.Next(1, &mut item, None).ok()?;
                let Some(item) = item else { break };
                let Ok(properties) = item.cast::<IShellItem2>() else {
                    continue;
                };
                let target =
                    shell_string(|out| properties.GetString(&PKEY_Link_TargetParsingPath, out));
                let rule = executable(&target).or_else(|| {
                    let id = shell_string(|out| properties.GetString(&PKEY_AppUserModel_ID, out));
                    application_rule(&format!("app:{id}"), false)
                });
                if let Some(rule) = rule {
                    let name = shell_string(|out| item.GetDisplayName(SIGDN_NORMALDISPLAY, out));
                    self.add(&name, rule);
                }
            }
        }
        Ok(())
    }

    fn start_menu(&mut self) {
        for id in [FOLDERID_Programs, FOLDERID_CommonPrograms] {
            let folder = shell_string(|out| unsafe {
                windows_core::HRESULT(SHGetKnownFolderPath(
                    &id,
                    KF_FLAG_DONT_VERIFY as u32,
                    null_mut(),
                    out.cast(),
                ))
            });
            if folder.is_empty() || folder.starts_with(r"\\") {
                continue;
            }
            let mut dirs = vec![std::path::PathBuf::from(folder)];
            while let Some(dir) = dirs.pop() {
                let Ok(entries) = fs::read_dir(dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(meta) = entry.metadata() else { continue };
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        continue;
                    }
                    let path = entry.path();
                    if meta.is_dir() {
                        dirs.push(path);
                    } else if let Some(ext) = path.extension() {
                        if ext.eq_ignore_ascii_case("lnk") {
                            if let Some(rule) = shortcut_target(&path) {
                                self.add(
                                    &path.file_stem().unwrap_or_default().to_string_lossy(),
                                    rule,
                                );
                            }
                        } else if let Some(rule) = executable(&entry.file_name().to_string_lossy())
                        {
                            self.add(&entry.file_name().to_string_lossy(), rule);
                        }
                    }
                }
            }
        }
    }

    fn registered(&mut self) {
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
                let mut key = null_mut();
                unsafe {
                    if RegOpenKeyExW(
                        hive,
                        w!("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths"),
                        0,
                        KEY_ENUMERATE_SUB_KEYS | view,
                        &mut key,
                    ) != ERROR_SUCCESS
                    {
                        continue;
                    }
                    let mut buf = [0u16; 256];
                    for index in 0.. {
                        let mut n = buf.len() as u32;
                        if RegEnumKeyExW(
                            key,
                            index,
                            buf.as_mut_ptr(),
                            &mut n,
                            null(),
                            null_mut(),
                            null_mut(),
                            null_mut(),
                        ) != ERROR_SUCCESS
                        {
                            break;
                        }
                        let name = from_wide(&buf[..n as usize]);
                        if let Some(rule) = executable(&name) {
                            self.add(&name, rule);
                        }
                    }
                    RegCloseKey(key);
                }
            }
        }
    }

    fn running(&mut self) {
        unsafe {
            let snapshot = OwnedHandle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
            if snapshot.0 == INVALID_HANDLE_VALUE {
                return;
            }
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut ok = Process32FirstW(snapshot.0, &mut entry);
            while ok != 0 {
                let name = from_wide(&entry.szExeFile);
                if let Some(rule) = executable(&name) {
                    self.add(&name, rule);
                }
                ok = Process32NextW(snapshot.0, &mut entry);
            }
        }
    }
}

/// Read the stored target without invoking ShellLink::Resolve (which may open
/// dialogs, search for missing files or change the shortcut).
fn shortcut_target(path: &Path) -> Option<String> {
    unsafe {
        let mut ptr = null_mut();
        if CoCreateInstance(
            std::ptr::from_ref(&ShellLink).cast(),
            null_mut(),
            CLSCTX_INPROC_SERVER,
            std::ptr::from_ref(&IShellLinkW::IID).cast(),
            &mut ptr,
        ) < 0
        {
            return None;
        }
        let link = IShellLinkW::from_raw(ptr);
        let file = link.cast::<IPersistFile>().ok()?;
        file.Load(wide(path).as_ptr(), 0).ok().ok()?;
        let mut target = [0u16; 4096];
        link.GetPath(
            PWSTR(target.as_mut_ptr()),
            target.len() as i32,
            None,
            SLGP_RAWPATH as u32,
        )
        .ok()
        .ok()?;
        executable(&from_wide(&target))
    }
}

fn shell_string(get: impl FnOnce(*mut PWSTR) -> windows_core::HRESULT) -> String {
    let mut value = PWSTR::null();
    let result = get(&mut value);
    unsafe {
        let s = if result.is_ok() && !value.is_null() {
            String::from_utf16_lossy(value.as_wide())
        } else {
            String::new()
        };
        CoTaskMemFree(value.0.cast());
        s
    }
}

pub fn enumerate() -> Vec<Program> {
    let mut library = Library::default();
    unsafe {
        if CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0 {
            let _ = library.shell();
            library.start_menu();
            CoUninitialize();
        }
    }
    // Also support portable utilities and machines without a Shell namespace.
    library.registered();
    library.running();
    library.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_keeps_friendly_names_and_deduplicates_by_rule() {
        let mut lib = Library::default();
        lib.add("图库", "viewer.exe".into());
        lib.add("Viewer.exe", "viewer.exe".into());
        lib.add("Editor", "app:edit_123!app".into());
        let apps = lib.finish();
        assert_eq!(apps.len(), 2);
        assert!(apps[0].matches("edit"));
        assert!(apps[1].matches("图"));
        assert!(apps[1].matches("view"));
        assert!(!apps[0].matches("view"));
    }

    #[test]
    #[ignore = "enumerates this Windows desktop without logging local program names"]
    fn desktop_library() {
        let _apt = crate::app::Apartment::init().unwrap();
        let mut lib = Library::default();
        lib.shell().unwrap();
        assert!(!lib.0.is_empty());
        let packaged = lib.0.keys().filter(|s| s.starts_with("app:")).count();
        println!(
            "AppsFolder returned {} distinct rules ({packaged} packaged)",
            lib.0.len()
        );
        let mut shortcuts = Library::default();
        shortcuts.start_menu();
        println!("Start menu returned {} distinct rules", shortcuts.0.len());
        let mut registered = Library::default();
        registered.registered();
        println!("App Paths returned {} distinct rules", registered.0.len());
        let apps = std::thread::spawn(enumerate).join().unwrap();
        let mine = std::env::current_exe().unwrap();
        let mine = executable(mine.to_str().unwrap()).unwrap();
        assert!(apps.iter().any(|item| item.rule == mine));
        assert!(
            apps.iter()
                .all(|item| application_rule(&item.rule, false).as_ref() == Some(&item.rule))
        );
        println!("Merged program library has {} distinct rules", apps.len());
    }
}
