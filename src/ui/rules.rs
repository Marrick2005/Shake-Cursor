//! The three Do Not Disturb subpages share controls and list management. A
//! typed value is a draft until Add or Enter, so navigation never applies a
//! partial shortcut or an invalid program name.
mod render;

use super::*;
use crate::programs::{self, Program};
use std::sync::mpsc::{self, Receiver};

pub(super) const LIBRARY_READY: u32 = WM_APP + 21;
pub(super) const BACK: usize = 320;
pub(super) const ENTRY: usize = 321;
pub(super) const ADD_ENTRY: usize = 322;
pub(super) const PICK_EXE: usize = 323;
pub(super) const FILTER: usize = 324;
pub(super) const CHOICES: usize = 325;
pub(super) const ACTIVE: usize = 326;
pub(super) const ADD_CHOICE: usize = 327;
pub(super) const REMOVE: usize = 328;
pub(super) const REFRESH: usize = 329;
const PRESETS: &[&str] = &[
    "Win+Shift+S",
    "PrintScreen",
    "Alt+A",
    "Ctrl+Alt+A",
    "Ctrl+Shift+A",
    "Ctrl+Shift+S",
    "Alt+PrintScreen",
    "Win+PrintScreen",
    "Ctrl+PrintScreen",
    "Shift+PrintScreen",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Keys,
    Apps,
    Tools,
}

impl Kind {
    fn contains(self, cfg: &Settings, value: &str) -> bool {
        match self {
            Self::Keys => cfg.shortcuts.iter().any(|s| s.to_string() == value),
            Self::Apps => cfg.excluded.iter().any(|s| s == value),
            Self::Tools => cfg.capture_apps.iter().any(|s| s == value),
        }
    }

    fn button(self) -> usize {
        match self {
            Self::Keys => HOTKEYS,
            Self::Apps => APPS,
            Self::Tools => TOOLS,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Keys => "截图快捷键",
            Self::Apps => "排除应用",
            Self::Tools => "截图工具",
        }
    }

    fn count(self, cfg: &Settings) -> usize {
        match self {
            Self::Keys => cfg.shortcuts.len(),
            Self::Apps => cfg.excluded.len(),
            Self::Tools => cfg.capture_apps.len(),
        }
    }

    fn reset(self, cfg: &mut Settings) {
        let default = Settings::default();
        match self {
            Self::Keys => cfg.shortcuts = default.shortcuts,
            Self::Apps => cfg.excluded = default.excluded,
            Self::Tools => cfg.capture_apps = default.capture_apps,
        }
    }

    fn remove(self, cfg: &mut Settings, index: usize) {
        match self {
            Self::Keys => {
                cfg.shortcuts.remove(index);
            }
            Self::Apps => {
                cfg.excluded.remove(index);
            }
            Self::Tools => {
                cfg.capture_apps.remove(index);
            }
        }
    }

    fn add(self, cfg: &mut Settings, value: &str) -> Result<(), &'static str> {
        let before = self.count(cfg);
        if value.trim_matches([' ', ';', ',', '，', '；']).is_empty() {
            return Err("请先输入内容，或从下方选择。");
        }
        if self == Self::Keys {
            let keys = config::shortcuts(value)
                .ok_or("快捷键格式有误。可输入 Ctrl+Alt+A、F8 或 PrintScreen。")?;
            for key in keys {
                if !cfg.shortcuts.contains(&key) {
                    cfg.shortcuts.push(key);
                }
            }
        } else {
            let allow_media = self == Self::Apps;
            // Validate the entire batch before mutating any of the live rules.
            let parsed = value
                .split([';', ',', '，', '；'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| config::application_rule(s, allow_media))
                .collect::<Option<Vec<_>>>()
                .ok_or(if allow_media {
                    "请输入有效的 .exe 文件名，或使用 player.exe=媒体ID。"
                } else {
                    "请输入有效的 .exe 文件名，或选择可执行文件。"
                })?;
            let apps = if allow_media {
                &mut cfg.excluded
            } else {
                &mut cfg.capture_apps
            };
            for rule in parsed {
                if !apps.contains(&rule) {
                    apps.push(rule);
                }
            }
        }
        if self.count(cfg) == before {
            Err("该规则已在右侧列表中。")
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
pub(super) struct Editor {
    pub kind: Cell<Option<Kind>>,
    pub error: Cell<Option<&'static str>>,
    library: RefCell<Option<Vec<Program>>>,
    pending: RefCell<Option<Receiver<Vec<Program>>>>,
}

#[cfg(test)]
impl Editor {
    // UI fixtures are intentionally independent of the local application list.
    pub fn sample_programs(&self) {
        let samples = [
            ("画板", "paint.exe"),
            ("照片查看器", "app:gallery_123!photos"),
            ("示例播放器", "player.exe"),
            ("截图工具", "snippingtool.exe"),
            ("文字编辑器", "editor.exe"),
            ("Game", "game.exe"),
        ];
        self.library.replace(Some(
            samples
                .into_iter()
                .map(|(name, rule)| Program {
                    name: name.into(),
                    rule: rule.into(),
                })
                .collect(),
        ));
    }
}

pub(super) fn create_controls(
    create: impl Fn(usize, PCWSTR, u32, &str) -> io::Result<HWND>,
) -> io::Result<()> {
    let button = |id, label| create(id, w!("BUTTON"), BS_OWNERDRAW as u32, label);
    let edit = |id, limit| -> io::Result<()> {
        let h = create(id, w!("EDIT"), ES_AUTOHSCROLL as u32, "")?;
        unsafe {
            SendMessageW(h, EM_SETLIMITTEXT, limit, 0);
        }
        Ok(())
    };
    let list = |id| {
        create(
            id,
            w!("LISTBOX"),
            WS_VSCROLL
                | (LBS_HASSTRINGS | LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED) as u32,
            "",
        )
    };
    button(BACK, "返回免打扰")?;
    edit(ENTRY, 2048)?;
    button(ADD_ENTRY, "添加")?;
    button(PICK_EXE, "选择 EXE")?;
    button(REFRESH, "刷新")?;
    edit(FILTER, 128)?;
    list(CHOICES)?;
    button(ADD_CHOICE, "添加所选")?;
    list(ACTIVE)?;
    button(REMOVE, "移除所选")?;
    Ok(())
}

pub(super) fn is_command(id: usize, code: usize) -> bool {
    matches!(id, CHOICES | ACTIVE) && matches!(code as u32, LBN_SELCHANGE | LBN_DBLCLK)
        || id == FILTER && code == EN_CHANGE as usize
}

impl Panel {
    pub fn rule_key(&self, msg: &MSG) -> bool {
        let v = &self.0;
        if msg.message != WM_KEYDOWN || v.editor.kind.get().is_none() {
            return false;
        }
        let action = match msg.wParam as u16 {
            VK_ESCAPE => BACK,
            VK_RETURN if msg.hwnd == v.child(ENTRY) => ADD_ENTRY,
            VK_RETURN if msg.hwnd == v.child(CHOICES) || msg.hwnd == v.child(FILTER) => ADD_CHOICE,
            VK_DELETE if msg.hwnd == v.child(ACTIVE) => REMOVE,
            _ => return false,
        };
        v.post(action, 0);
        true
    }
}

fn text_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 2049];
    unsafe {
        GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    }
    platform::from_wide(&buf)
}

fn item_text(list: HWND, index: usize) -> String {
    unsafe {
        let n = SendMessageW(list, LB_GETTEXTLEN, index, 0);
        if n < 0 {
            return String::new();
        }
        let mut buf = vec![0u16; n as usize + 1];
        SendMessageW(list, LB_GETTEXT, index, buf.as_mut_ptr() as isize);
        platform::from_wide(&buf)
    }
}

fn selected(list: HWND) -> Option<usize> {
    usize::try_from(unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) }).ok()
}

fn choice_value(row: &str) -> &str {
    row.split_once('\t').map_or(row, |(_, key)| key)
}

fn populate(list: HWND, entries: &[String], select: Option<usize>) {
    unsafe {
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for value in entries {
            SendMessageW(list, LB_ADDSTRING, 0, wide(value).as_ptr() as isize);
        }
        if let Some(n) = select
            && !entries.is_empty()
        {
            SendMessageW(list, LB_SETCURSEL, n.min(entries.len() - 1), 0);
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        ShowWindow(
            list,
            if entries.is_empty() {
                SW_HIDE
            } else {
                SW_SHOWNA
            },
        );
        InvalidateRect(list, null(), 1);
    }
}

impl View {
    pub(super) fn layout_rules(&self, place: impl Fn(usize, bool, Box2)) {
        let page = self.editor.kind.get();
        let open = page.is_some();
        let apps = open && page != Some(Kind::Keys);
        place(BACK, open, (LEFT, 25, 111, 34));
        place(
            ENTRY,
            open,
            (LEFT + 11, 111, if apps { 327 } else { 446 }, 22),
        );
        place(ADD_ENTRY, open, (if apps { 572 } else { 691 }, 103, 79, 38));
        place(PICK_EXE, apps, (661, 103, 109, 38));
        place(REFRESH, apps, (436, 181, 66, 30));
        place(FILTER, apps, (LEFT + 10, 231, 270, 22));
        place(
            CHOICES,
            open,
            if apps {
                (LEFT + 2, 273, 286, 192)
            } else {
                (LEFT + 2, 225, 286, 240)
            },
        );
        place(ACTIVE, open, (524, 225, 244, 240));
        place(ADD_CHOICE, open, (LEFT, 481, 290, 36));
        place(REMOVE, open, (522, 481, 248, 36));
        if open {
            for id in [CHOICES, ACTIVE] {
                let height = if id == CHOICES && apps { 48 } else { 30 };
                unsafe {
                    let list = self.child(id);
                    SendMessageW(
                        list,
                        LB_SETITEMHEIGHT,
                        0,
                        self.scale.get().px(height) as isize,
                    );
                    if SendMessageW(list, LB_GETCOUNT, 0, 0) == 0 {
                        ShowWindow(list, SW_HIDE);
                    }
                }
            }
        }
    }

    fn open_rules(&self, kind: Kind, cfg: &Settings) {
        self.editor.kind.set(Some(kind));
        self.editor.error.set(None);
        self.layout();
        unsafe {
            let cue = match kind {
                Kind::Keys => w!("输入组合键，如 Ctrl+Alt+S 或 F8"),
                Kind::Apps => w!("输入进程名，如 game.exe"),
                Kind::Tools => w!("输入截图工具进程名，如 Snipaste.exe"),
            };
            for (id, hint) in [(ENTRY, cue), (FILTER, w!("搜索应用或进程名"))] {
                let edit = self.child(id);
                SetWindowTextW(edit, w!(""));
                SendMessageW(edit, EM_SETCUEBANNER, 1, hint as isize);
            }
            if IsWindowVisible(self.hwnd.get()) != 0 {
                SetFocus(self.child(ENTRY));
            }
        }
        if kind != Kind::Keys && self.editor.library.borrow().is_none() {
            self.scan_library();
        }
        self.update_choices(kind);
        self.update_active(kind, cfg, None);
    }

    fn scan_library(&self) {
        if self.editor.pending.borrow().is_some() {
            return;
        }
        let hwnd = self.hwnd.get() as usize;
        let (tx, rx) = mpsc::channel();
        let result = std::thread::Builder::new()
            .name("application library".into())
            .spawn(move || {
                if tx.send(programs::enumerate()).is_ok() {
                    unsafe {
                        PostMessageW(hwnd as HWND, LIBRARY_READY, 0, 0);
                    }
                }
            });
        if result.is_ok() {
            self.editor.pending.replace(Some(rx));
        } else {
            self.editor
                .error
                .set(Some("无法读取程序库。可手动输入或选择 EXE。"));
        }
        self.rule_buttons();
    }

    pub(super) fn receive_library(&self) {
        let apps = self
            .editor
            .pending
            .borrow()
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        let Some(apps) = apps else { return };
        self.editor.pending.replace(None);
        self.editor.library.replace(Some(apps));
        if let Some(kind @ (Kind::Apps | Kind::Tools)) = self.editor.kind.get() {
            self.update_choices(kind);
            self.update_active(kind, &self.cfg.borrow(), selected(self.child(ACTIVE)));
        }
    }

    fn update_choices(&self, kind: Kind) {
        let values: Vec<String> = if kind == Kind::Keys {
            PRESETS.iter().map(|s| s.to_string()).collect()
        } else {
            let query = text_of(self.child(FILTER)).trim().to_lowercase();
            self.editor
                .library
                .borrow()
                .iter()
                .flatten()
                .filter(|p| p.matches(&query))
                .map(|p| format!("{}\t{}", p.name, p.rule))
                .collect()
        };
        let first = values
            .iter()
            .position(|row| !kind.contains(&self.cfg.borrow(), choice_value(row)));
        populate(self.child(CHOICES), &values, first.or(Some(0)));
        self.rule_buttons();
    }

    fn update_active(&self, kind: Kind, cfg: &Settings, index: Option<usize>) {
        let values: Vec<_> = match kind {
            Kind::Keys => cfg.shortcuts.iter().map(ToString::to_string).collect(),
            Kind::Apps => cfg.excluded.clone(),
            Kind::Tools => cfg.capture_apps.clone(),
        };
        populate(self.child(ACTIVE), &values, index);
        self.rule_buttons();
    }

    fn rule_buttons(&self) {
        let choices = self.child(CHOICES);
        let can_add = selected(choices).is_some_and(|i| {
            self.editor.kind.get().is_some_and(|kind| {
                !kind.contains(&self.cfg.borrow(), choice_value(&item_text(choices, i)))
            })
        });
        for (button, on) in [
            (ADD_CHOICE, can_add),
            (REMOVE, selected(self.child(ACTIVE)).is_some()),
            (REFRESH, self.editor.pending.borrow().is_none()),
        ] {
            unsafe {
                EnableWindow(self.child(button), on as i32);
            }
        }
        self.repaint();
    }

    pub(super) fn rule_command(
        &self,
        id: usize,
        code: usize,
        cfg: &mut Settings,
    ) -> Option<Outcome> {
        let Some(kind) = self.editor.kind.get() else {
            let kind = match id {
                HOTKEYS => Kind::Keys,
                APPS => Kind::Apps,
                TOOLS => Kind::Tools,
                _ => return None,
            };
            self.open_rules(kind, cfg);
            return Some(Outcome::Nothing);
        };
        let mut select = None;
        let done = Some(Outcome::Nothing);
        match id {
            BACK | 2 => {
                self.editor.kind.set(None);
                self.layout();
                unsafe {
                    if IsWindowVisible(self.hwnd.get()) != 0 {
                        SetFocus(self.child(kind.button()));
                    }
                }
                self.repaint();
                return done;
            }
            FILTER if kind != Kind::Keys => {
                self.update_choices(kind);
                return done;
            }
            REFRESH if kind != Kind::Keys => {
                self.scan_library();
                return done;
            }
            ACTIVE | CHOICES if code == LBN_SELCHANGE as usize => {
                self.rule_buttons();
                return done;
            }
            RESET => kind.reset(cfg),
            REMOVE => {
                let Some(index) = selected(self.child(ACTIVE)).filter(|i| *i < kind.count(cfg))
                else {
                    return done;
                };
                kind.remove(cfg, index);
                select = Some(index);
            }
            ADD_ENTRY | ADD_CHOICE | PICK_EXE | CHOICES | 1 => {
                let manual = matches!(id, ADD_ENTRY | 1);
                let value = if manual {
                    text_of(self.child(ENTRY))
                } else if id == PICK_EXE && kind != Kind::Keys {
                    let Some(path) = choose_file(
                        self.hwnd.get(),
                        w!("可执行程序 (*.exe)\0*.exe\0"),
                        w!("选择应用程序"),
                    ) else {
                        return done;
                    };
                    let Some(name) = config::executable(&path.to_string_lossy()) else {
                        self.editor
                            .error
                            .set(Some("请选择 .exe 文件，文件名不能包含逗号、分号或等号。"));
                        self.repaint();
                        return done;
                    };
                    name
                } else {
                    let list = self.child(CHOICES);
                    let Some(i) = selected(list) else { return done };
                    choice_value(&item_text(list, i)).to_owned()
                };
                if let Err(message) = kind.add(cfg, &value) {
                    self.editor.error.set(Some(message));
                    if manual && unsafe { IsWindowVisible(self.hwnd.get()) != 0 } {
                        unsafe {
                            SetFocus(self.child(ENTRY));
                            SendMessageW(self.child(ENTRY), EM_SETSEL, 0, -1);
                        }
                    }
                    self.repaint();
                    return done;
                }
                select = kind.count(cfg).checked_sub(1);
                if manual {
                    unsafe {
                        SetWindowTextW(self.child(ENTRY), w!(""));
                    }
                }
            }
            _ => return None,
        }
        self.editor.error.set(None);
        self.cfg.replace(cfg.clone());
        self.update_active(kind, cfg, select);
        Some(Outcome::Changed)
    }
}
