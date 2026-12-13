use crate::{
    motion::{SLIDERS, Tuning},
    platform::wide,
};
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
    UI::Input::KeyboardAndMouse::*,
};

/// Windows' built-in OCR identifiers and the corresponding scheme registry values.
pub const ROLES: &[(u16, &str, &str)] = &[
    (32512, "Arrow", "正常选择 · 箭头"),
    (32649, "Hand", "链接选择 · 手形"),
    (32513, "IBeam", "文本选择"),
    (32515, "Crosshair", "精确选择"),
    (32650, "AppStarting", "后台运行"),
    (32514, "Wait", "忙碌"),
    (32651, "Help", "帮助选择"),
    (32648, "No", "不可用"),
    (32646, "SizeAll", "移动"),
    (32644, "SizeWE", "水平调整"),
    (32645, "SizeNS", "垂直调整"),
    (32642, "SizeNWSE", "斜向调整 ↘"),
    (32643, "SizeNESW", "斜向调整 ↗"),
    (32516, "UpArrow", "候选选择"),
    (32671, "Pin", "位置选择"),
    (32672, "Person", "人员选择"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Svg {
    pub path: PathBuf,
    /// Percent of the cursor canvas, independent of the current monitor DPI.
    pub hot_x: u32,
    pub hot_y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub mods: u32,
    pub vk: u16,
}

impl Shortcut {
    fn parse(s: &str) -> Option<Self> {
        let mut mods = 0;
        let mut vk = 0;
        for part in s.split('+') {
            let name = part.trim().to_ascii_uppercase();
            let key = match name.as_str() {
                "ALT" => {
                    mods |= MOD_ALT;
                    continue;
                }
                "CTRL" => {
                    mods |= MOD_CONTROL;
                    continue;
                }
                "SHIFT" => {
                    mods |= MOD_SHIFT;
                    continue;
                }
                "WIN" => {
                    mods |= MOD_WIN;
                    continue;
                }
                "PRINTSCREEN" | "PRTSC" => VK_SNAPSHOT,
                "SPACE" => VK_SPACE,
                k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                    k.as_bytes()[0] as u16
                }
                k if k.starts_with('F') => {
                    VK_F1
                        + k[1..]
                            .parse::<u16>()
                            .ok()
                            .filter(|v| (1..=24).contains(v))?
                        - 1
                }
                _ => return None,
            };
            if vk != 0 {
                return None;
            }
            vk = key;
        }
        if vk == 0 || (mods == 0 && vk != VK_SNAPSHOT && !(VK_F1..=VK_F24).contains(&vk)) {
            return None;
        }
        Some(Self { mods, vk })
    }

    pub fn matches(self, vk: u16, mods: u32) -> bool {
        self.vk == vk && (self.mods == mods || (self.mods == 0 && vk == VK_SNAPSHOT))
    }
}

impl std::fmt::Display for Shortcut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (flag, name) in [
            (MOD_WIN, "Win"),
            (MOD_CONTROL, "Ctrl"),
            (MOD_ALT, "Alt"),
            (MOD_SHIFT, "Shift"),
        ] {
            if self.mods & flag != 0 {
                write!(f, "{name}+")?;
            }
        }
        match self.vk {
            VK_SNAPSHOT => f.write_str("PrintScreen"),
            VK_SPACE => f.write_str("Space"),
            VK_F1..=VK_F24 => write!(f, "F{}", self.vk - VK_F1 + 1),
            v => write!(f, "{}", v as u8 as char),
        }
    }
}

pub fn shortcuts(s: &str) -> Option<Vec<Shortcut>> {
    s.split([';', ',', '，', '；'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Shortcut::parse)
        .collect()
}

/// Keep only the process name used by Window::query. A directory can contain
/// separators which are reserved in the INI's list of rules.
pub fn executable(path: &str) -> Option<String> {
    let name = path
        .trim()
        .trim_matches('"')
        .rsplit(['\\', '/'])
        .next()?
        .to_lowercase();
    (name.len() > 4
        && name.ends_with(".exe")
        && !name.contains([';', '；', ',', '，', '=', ':', '"', '*', '?', '<', '>', '|'])
        && !name.chars().any(char::is_control))
    .then_some(name)
}

/// One rule from the editor, file chooser, or Windows application library.
/// Packaged apps may have no exposed executable, but do have a stable AUMID.
pub fn application_rule(text: &str, allow_media: bool) -> Option<String> {
    let text = text.trim();
    if let Some(id) = text.strip_prefix("app:") {
        let (package, app) = id.split_once('!')?;
        if !package.is_empty()
            && !app.is_empty()
            && !id.contains([';', '；', ',', '，', '=', '\\', '/', '"', ':'])
            && !id.chars().any(char::is_control)
        {
            return Some(text.to_lowercase());
        }
        return None;
    }
    // A media ID can itself end with an executable name. Split at the rule
    // boundary first, while still allowing "=" in directory names.
    let Some((path, source)) = text.match_indices('=').find_map(|(i, _)| {
        let prefix = text[..i].trim_end().trim_end_matches('"');
        prefix
            .get(prefix.len().saturating_sub(4)..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".exe"))
            .then_some((prefix, &text[i + 1..]))
    }) else {
        return executable(text);
    };
    let source = source.trim();
    if !allow_media
        || source.is_empty()
        || source.contains([';', '；', ',', '，'])
        || source.chars().any(char::is_control)
    {
        return None;
    }
    Some(format!("{}={}", executable(path)?, source.to_lowercase()))
}

pub fn apps(s: &str) -> Vec<String> {
    s.split([';', ',', '，', '；'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            // Preserve unrecognized entries from older hand-edited files.
            application_rule(s, true).unwrap_or_else(|| {
                s.trim_matches('"')
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or("")
                    .to_lowercase()
            })
        })
        .filter(|s| !s.is_empty())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub keyboard: bool,
    pub fullscreen: bool,
    pub video: bool,
    pub tuning: Tuning,
    pub shortcuts: Vec<Shortcut>,
    pub excluded: Vec<String>,
    pub capture_apps: Vec<String>,
    pub svg: BTreeMap<usize, Svg>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            keyboard: true,
            fullscreen: true,
            video: true,
            tuning: Tuning::default(),
            shortcuts: shortcuts("Win+Shift+S; PrintScreen; Alt+A; Ctrl+Alt+A").unwrap(),
            excluded: vec![],
            capture_apps: apps("SnippingTool.exe; ScreenClippingHost.exe; ScreenSketch.exe"),
            svg: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn hotkey_text(&self) -> String {
        self.shortcuts
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// A bare executable always excludes its pointed window. The optional
    /// "player.exe=source.id" form only matches the active media session.
    pub fn video_ids<'a>(&'a self, executable: &'a str) -> impl Iterator<Item = &'a str> {
        self.excluded.iter().filter_map(move |rule| {
            let (name, id) = rule.split_once('=')?;
            let id = id.trim();
            (!executable.is_empty() && executable == name.trim() && !id.is_empty()).then_some(id)
        })
    }

    fn encode(&self) -> String {
        let mut s = format!(
            "[General]\nenabled={}\nkeyboard={}\nfullscreen={}\nvideo={}\n\n[Motion]\n",
            self.enabled, self.keyboard, self.fullscreen, self.video,
        );
        for slider in SLIDERS {
            let _ = writeln!(s, "{}={}", slider.key, (slider.get)(&self.tuning));
        }
        let _ = writeln!(
            s,
            "\n[Exclusions]\nshortcuts={}\napps={}\ncapture_apps={}\n\n[SVG]",
            self.hotkey_text(),
            self.excluded.join("; "),
            self.capture_apps.join("; ")
        );
        for (&index, svg) in &self.svg {
            let _ = writeln!(
                s,
                "{}={},{},{}",
                ROLES[index].1,
                svg.hot_x,
                svg.hot_y,
                svg.path.display()
            );
        }
        s
    }

    fn parse(s: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = "";
        for l in s.trim_start_matches('\u{feff}').lines().map(str::trim) {
            if l.starts_with('[') && l.ends_with(']') {
                section = l;
                continue;
            }
            let Some((key, value)) = l.split_once('=') else {
                continue;
            };
            let (key, v) = (key.trim(), value.trim());
            match (section, key) {
                ("[General]", "enabled") => cfg.enabled = v.parse().unwrap_or(cfg.enabled),
                ("[General]", "keyboard") => cfg.keyboard = v.parse().unwrap_or(cfg.keyboard),
                ("[General]", "fullscreen") => cfg.fullscreen = v.parse().unwrap_or(cfg.fullscreen),
                ("[General]", "video") => cfg.video = v.parse().unwrap_or(cfg.video),
                ("[Motion]", _) => {
                    if let Some(slider) = SLIDERS.iter().find(|s| s.key == key)
                        && let Ok(n) = v.parse()
                    {
                        (slider.set)(&mut cfg.tuning, n);
                    }
                }
                ("[Exclusions]", "shortcuts") => {
                    if let Some(keys) = shortcuts(v) {
                        cfg.shortcuts = keys;
                    }
                }
                ("[Exclusions]", "apps") => cfg.excluded = apps(v),
                ("[Exclusions]", "capture_apps") => cfg.capture_apps = apps(v),
                ("[SVG]", _) => {
                    let Some(i) = ROLES.iter().position(|r| r.1 == key) else {
                        continue;
                    };
                    let mut parts = v.splitn(3, ',');
                    if let (Some(x), Some(y), Some(path)) =
                        (parts.next(), parts.next(), parts.next())
                        && let (Ok(x), Ok(y)) = (x.parse::<u32>(), y.parse::<u32>())
                        && !path.is_empty()
                    {
                        cfg.svg.insert(
                            i,
                            Svg {
                                path: path.into(),
                                hot_x: x.min(100),
                                hot_y: y.min(100),
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        match fs::metadata(path) {
            Ok(m) if m.len() > 256 * 1024 => {
                Err(io::Error::new(io::ErrorKind::InvalidData, "设置文件过大"))
            }
            Ok(_) => fs::read_to_string(path).map(|s| Self::parse(&s)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let data = self.encode();
        if data.len() > 256 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "设置文件过大，请减少规则。",
            ));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("ini.tmp");
        fs::write(&tmp, data)?;
        if unsafe {
            MoveFileExW(
                wide(&tmp).as_ptr(),
                wide(path).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

pub fn settings_path() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("ShakeCursor").join("settings.ini"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法定位本地应用数据文件夹"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_round_trip() {
        let mut s = Settings::default();
        println!("default configuration: {} UTF-8 bytes", s.encode().len());
        assert!(s.encode().len() < 32 * 1024);
        s.tuning.scale_tenths = 63;
        s.svg.insert(
            0,
            Svg {
                path: r"D:\图标\黑色=测试,4.svg".into(),
                hot_x: 22,
                hot_y: 19,
            },
        );
        s.svg.insert(
            5,
            Svg {
                path: r"D:\hourglass.svg".into(),
                hot_x: 50,
                hot_y: 50,
            },
        );
        s.shortcuts = shortcuts("Win+Shift+S; PrtSc; Alt+F3; Ctrl+Space; F1").unwrap();
        s.excluded = apps(r"FOX.EXE, D:\Test\abc.EXE; 测试.exe");
        assert_eq!(Settings::parse(&s.encode()), s);
        assert_eq!(s.excluded, ["fox.exe", "abc.exe", "测试.exe"]);
    }

    #[test]
    fn malformed_entries_are_bounded() {
        let s = Settings::parse(
            "[Motion]\nsensitivity=500\nscale_tenths=0\nshrink_ms=nan\n[SVG]\nArrow=xxx",
        );
        assert_eq!(
            (
                s.tuning.sensitivity,
                s.tuning.scale_tenths,
                s.tuning.shrink_ms
            ),
            (100, 15, 250)
        );
        assert!(s.svg.is_empty());
        assert!(shortcuts("Ctrl+X+S").is_none());
        assert!(shortcuts("B").is_none());
        assert!(shortcuts("F25").is_none());
    }

    #[test]
    fn screenshot_shortcuts_require_exact_modifiers() {
        let s = Settings::default();
        let matches = |vk, mods| s.shortcuts.iter().any(|k| k.matches(vk, mods));
        assert!(matches(VK_S, MOD_WIN | MOD_SHIFT));
        assert!(matches(VK_SNAPSHOT, MOD_ALT));
        assert!(matches(VK_A, MOD_ALT | MOD_CONTROL));
        assert!(!matches(VK_A, MOD_CONTROL));
        assert!(!matches(VK_S, MOD_CONTROL | MOD_SHIFT));
    }

    #[test]
    fn application_editor_validates_names_and_preserves_media_ids() {
        assert_eq!(
            executable(r#""D:\测试,目录;1\My APP.EXE""#).as_deref(),
            Some("my app.exe")
        );
        assert_eq!(
            application_rule(r"D:\测试\Player.EXE = Media/ID", true).as_deref(),
            Some("player.exe=media/id")
        );
        assert!(application_rule("player.exe=id", false).is_none());
        assert!(application_rule("player.exe=vendor/other.exe", false).is_none());
        assert_eq!(
            application_rule(r"C:\App=2\player.exe=vendor/other.exe", true).as_deref(),
            Some("player.exe=vendor/other.exe")
        );
        assert!(application_rule("app:pkg!", false).is_none());
        for invalid in [
            "",
            "*.exe",
            "demo.lnk",
            "demo.exe=",
            "demo.exe --test",
            "\n.exe",
            "bad,name.exe",
        ] {
            assert!(application_rule(invalid, true).is_none(), "{invalid:?}");
        }
        let rules = apps("APP.exe; app:Demo_1234!Sample; Player.exe = Media/ID");
        assert_eq!(
            rules,
            ["app.exe", "app:demo_1234!sample", "player.exe=media/id"]
        );
        let cfg = Settings {
            excluded: rules,
            ..Default::default()
        };
        assert_eq!(Settings::parse(&cfg.encode()), cfg);
    }

    #[test]
    fn custom_video_rule_is_not_an_unconditional_exclusion() {
        let cfg = Settings {
            excluded: apps("game.exe; Player.exe=Media.Id; Player.exe = Media.Id2"),
            ..Default::default()
        };
        assert!(cfg.excluded.contains(&"game.exe".to_string()));
        assert!(!cfg.excluded.contains(&"player.exe".to_string()));
        assert_eq!(
            cfg.video_ids("player.exe").collect::<Vec<_>>(),
            ["media.id", "media.id2"]
        );
        assert!(cfg.video_ids("player2.exe").next().is_none());
        assert_eq!(Settings::parse(&cfg.encode()), cfg);
    }
}
