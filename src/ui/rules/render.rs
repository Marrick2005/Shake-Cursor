use super::*;

impl View {
    pub(in crate::ui) fn rule_row(&self, c: &Canvas, id: usize, highlight: bool) {
        let p = self.palette.get();
        let cfg = self.cfg.borrow();
        let (kind, glyph, detail) = match id {
            HOTKEYS => (Kind::Keys, "\u{e765}", "选择常用组合键，或输入自定义快捷键"),
            APPS => (Kind::Apps, "\u{e71d}", "指针进入所选应用的窗口时暂停放大"),
            _ => (Kind::Tools, "\u{e722}", "截图工具在前台时，全局暂停放大"),
        };
        c.all(p.page);
        c.geometry(|g| {
            g.round(
                (0, 0, CONTENT, 74),
                10,
                if highlight { p.accent } else { p.line },
            );
            g.round(
                (1, 1, CONTENT - 2, 72),
                9,
                if highlight { p.selected } else { p.page },
            );
            g.round((15, 17, 40, 40), 9, p.preview);
        });
        c.text(glyph, (15, 17, 40, 40), SYMBOL, p.accent, DT_CENTER);
        c.text(kind.title(), (69, 12, 240, 26), BOLD, p.ink, DT_LEFT);
        c.text(detail, (69, 38, 345, 24), SMALL, p.muted, DT_LEFT);
        c.text(
            &format!("{} 项", kind.count(&cfg)),
            (416, 17, 90, 40),
            BODY,
            p.muted,
            DT_RIGHT,
        );
        c.text("\u{e76c}", (516, 17, 31, 40), SYMBOL, p.muted, DT_CENTER);
    }

    pub(in crate::ui) fn paint_rules(&self, c: &Canvas, kind: Kind) {
        let p = self.palette.get();
        let apps = kind != Kind::Keys;
        let scanning = self.editor.pending.borrow().is_some();
        let count = |id| unsafe { SendMessageW(self.child(id), LB_GETCOUNT, 0, 0).max(0) };
        let choices = count(CHOICES);
        let active = count(ACTIVE);
        let (intro, hint) = match kind {
            Kind::Keys => (
                if self.cfg.borrow().keyboard {
                    "触发已添加的组合键后，收起光标并暂停放大 2 秒。"
                } else {
                    "快捷键识别已关闭。可返回免打扰页面开启，已添加的组合键会保留。"
                },
                "可用 Win、Ctrl、Alt、Shift 搭配字母、数字或空格键。多项用分号隔开。",
            ),
            Kind::Apps => (
                "指针位于这些应用的窗口内时暂停放大，移出窗口后恢复。",
                "可输入多个进程名，用分号隔开。仅播放时暂停可填 player.exe=媒体ID。",
            ),
            Kind::Tools => (
                "截图工具在前台时全局暂停放大，指针进入工具窗口时也会暂停。",
                "选择 EXE 只读取文件名。可输入多个进程名，用分号隔开。",
            ),
        };
        c.text(
            kind.title(),
            (LEFT + 129, 18, 300, 46),
            TITLE,
            p.ink,
            DT_LEFT,
        );
        c.text(intro, (LEFT, 63, CONTENT, 29), BODY, p.muted, DT_LEFT);
        let error = self.editor.error.get();
        c.text(
            error.unwrap_or(hint),
            (LEFT, 146, CONTENT, 26),
            SMALL,
            if error.is_some() { p.alert } else { p.muted },
            DT_LEFT,
        );
        let heading = if !apps {
            "常用组合键".to_string()
        } else if scanning {
            "正在读取程序库…".to_string()
        } else {
            format!("程序库 · {choices}")
        };
        c.text(&heading, (LEFT, 180, 220, 32), BOLD, p.ink, DT_LEFT);
        c.text(
            &format!("已添加 · {active}"),
            (522, 180, 166, 32),
            BOLD,
            p.ink,
            DT_LEFT,
        );
        c.text("自动保存", (680, 180, 90, 32), SMALL, p.muted, DT_RIGHT);
        let field = |id, (x, y, w, h): Box2| {
            let border = if id == ENTRY && error.is_some() {
                p.alert
            } else if unsafe { GetFocus() } == self.child(id) {
                p.accent
            } else {
                p.track
            };
            c.geometry(|g| {
                g.round((x, y, w, h), 7, border);
                g.round((x + 1, y + 1, w - 2, h - 2), 6, p.page);
            });
        };
        field(ENTRY, (LEFT, 103, if apps { 350 } else { 469 }, 38));
        if apps {
            field(FILTER, (LEFT, 223, 290, 38));
        }
        let left = if apps {
            (LEFT, 271, 290, 196)
        } else {
            (LEFT, 223, 290, 244)
        };
        field(CHOICES, left);
        field(ACTIVE, (522, 223, 248, 244));
        if choices == 0 {
            c.text(
                if scanning {
                    "正在读取，请稍候…"
                } else {
                    "没有匹配的程序"
                },
                left,
                BODY,
                p.muted,
                DT_CENTER,
            );
        }
        if active == 0 {
            c.text(
                "尚未添加规则",
                (522, 223, 248, 244),
                BODY,
                p.muted,
                DT_CENTER,
            );
        }
        c.text(
            if apps {
                "双击左侧程序即可添加。可从开始菜单、已注册程序和运行进程中选择。"
            } else {
                "双击左侧组合键即可添加。也可使用 F1–F24 或 PrintScreen。"
            },
            (LEFT, 526, CONTENT, 27),
            SMALL,
            p.muted,
            DT_LEFT,
        );
    }

    pub(in crate::ui) fn rule_item(&self, item: &DRAWITEMSTRUCT) {
        let p = self.palette.get();
        let scale = self.scale.get();
        let fonts = self.fonts.borrow();
        let Some(c) = Canvas::new(item.hDC, item.rcItem, scale, &fonts) else {
            return;
        };
        let highlight = item.itemState & ODS_SELECTED != 0;
        c.all(if highlight { p.selected } else { p.page });
        if item.itemID == u32::MAX {
            return;
        }
        let text = item_text(item.hwndItem, item.itemID as usize);
        let w = (c.width as f32 / scale.0).round() as i32;
        let h = (c.height as f32 / scale.0).round() as i32;
        let ink = if highlight { p.accent } else { p.ink };
        let added = item.CtlID as usize == CHOICES
            && self
                .editor
                .kind
                .get()
                .is_some_and(|kind| kind.contains(&self.cfg.borrow(), choice_value(&text)));
        let text_w = w - if added { 46 } else { 20 };
        if added {
            c.text("\u{e73e}", (w - 33, 0, 26, h), SYMBOL, p.good, DT_CENTER);
        }
        if let Some((name, rule)) = text.split_once('\t') {
            c.text(name, (10, 2, text_w, 24), BODY, ink, DT_LEFT);
            let detail = if rule.starts_with("app:") {
                "Windows 应用"
            } else if rule.eq_ignore_ascii_case(name) {
                "可执行程序"
            } else {
                rule
            };
            c.text(detail, (10, 25, text_w, 20), SMALL, p.muted, DT_LEFT);
        } else {
            let catalog = self.editor.library.borrow();
            let name = if text.starts_with("app:") {
                catalog
                    .iter()
                    .flatten()
                    .find(|a| a.rule == text)
                    .map(|a| a.name.as_str())
            } else {
                None
            };
            c.text(
                name.unwrap_or(&text),
                (10, 0, text_w, h),
                BODY,
                ink,
                DT_LEFT,
            );
        }
    }
}
