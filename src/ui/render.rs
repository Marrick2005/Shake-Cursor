use super::*;

fn client(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(h, &mut r);
    }
    r
}

impl View {
    pub(super) fn paint(&self, dc: HDC) {
        let scale = self.scale.get();
        let fonts = self.fonts.borrow();
        let Some(c) = Canvas::new(dc, client(self.hwnd.get()), scale, &fonts) else {
            return;
        };
        let p = self.palette.get();
        let page = self.page.get();
        let cfg = self.cfg.borrow();
        c.all(p.page);
        c.fill((0, 0, 182, HEIGHT), p.rail);
        c.fill((181, 0, 1, HEIGHT), p.line);
        unsafe {
            let side = scale.px(32);
            DrawIconEx(
                c.dc,
                scale.px(21),
                scale.px(26),
                tray::icon(side),
                side,
                side,
                0,
                null_mut(),
                DI_NORMAL,
            );
        }
        c.text("ShakeCursor", (62, 20, 115, 44), LOGO, p.ink, DT_LEFT);
        c.fill((22, 503, 136, 1), p.line);
        c.geometry(|g| {
            g.round(
                (24, 534, 9, 9),
                5,
                if cfg.enabled { p.good } else { p.muted },
            )
        });
        c.text(
            if cfg.enabled {
                "运行中"
            } else {
                "已暂停"
            },
            (42, 521, 65, 34),
            SMALL,
            p.muted,
            DT_LEFT,
        );
        c.text(
            concat!("v", env!("CARGO_PKG_VERSION")),
            (105, 521, 52, 34),
            SMALL,
            p.muted,
            DT_RIGHT,
        );
        if let Some(kind) = self.editor.kind.get() {
            self.paint_rules(&c, kind);
            return;
        }
        c.text(PAGES[page], (LEFT, 18, 350, 46), TITLE, p.ink, DT_LEFT);
        if page < 3 {
            self.draw_preview(&c, &cfg);
        }
        match page {
            0 => {
                for i in 0..2 {
                    self.range_label(&c, &cfg, i);
                }
                c.fill((LEFT, 395, CONTENT, 1), p.line);
                self.switch_label(
                    &c,
                    408,
                    "启用摇晃放大",
                    "沿同一方向来回晃动鼠标，即可找到光标。",
                );
                self.switch_label(
                    &c,
                    482,
                    "登录 Windows 时启动",
                    "登录后在系统托盘中运行，不打开设置窗口。",
                );
            }
            1 => {
                for i in 2..8 {
                    self.range_label(&c, &cfg, i);
                }
            }
            2 => {
                let mapping = cfg.svg.get(&self.role.get());
                c.text("光标类型", (LEFT, 282, 125, 36), BODY, p.ink, DT_LEFT);
                c.text("放大时的图像", (LEFT, 335, 125, 36), BODY, p.ink, DT_LEFT);
                let path = mapping.map(|s| s.path.display().to_string());
                let invalid = mapping.is_some() && !self.preview.borrow().vector;
                let note = if invalid {
                    "SVG 无法读取，当前使用原图。"
                } else {
                    path.as_deref()
                        .unwrap_or("跟随 Windows 光标方案，保留原有点击位置。")
                };
                c.text(
                    note,
                    (LEFT + 138, 379, 420, 26),
                    SMALL,
                    if invalid { p.alert } else { p.muted },
                    DT_LEFT,
                );
                for (i, label) in ["横向热点", "纵向热点"].iter().enumerate() {
                    let y = 423 + i as i32 * 52;
                    let col = if mapping.is_some() { p.ink } else { p.muted };
                    c.text(label, (LEFT, y, 116, 36), BODY, col, DT_LEFT);
                    let val = unsafe { SendMessageW(self.child(HX + i), TBM_GETPOS, 0, 0) };
                    c.text(
                        &format!("{val}%"),
                        (LEFT + 469, y, 89, 36),
                        BODY,
                        col,
                        DT_RIGHT,
                    );
                }
                c.text(
                    "热点是点击生效的位置。指定 SVG 后，单击预览图定位，用滑块微调。",
                    (LEFT, 523, CONTENT, 28),
                    SMALL,
                    p.muted,
                    DT_LEFT,
                );
            }
            3 => {
                self.switch_label(
                    &c,
                    80,
                    "播放视频时暂停",
                    "只影响指针下正在播放视频的应用，其他窗口不受影响。",
                );
                self.switch_label(
                    &c,
                    142,
                    "全屏时暂停",
                    "指针位于全屏游戏、播放器或演示窗口内时暂停。",
                );
                self.switch_label(
                    &c,
                    204,
                    "识别截图快捷键",
                    "匹配已添加的组合键，不拦截或保存输入。",
                );
                c.fill((LEFT, 267, CONTENT, 1), p.line);
            }
            _ => {
                let status = self.status.get();
                c.geometry(|g| g.round((LEFT, 80, CONTENT, 125), 14, p.preview));
                unsafe {
                    let side = scale.px(61);
                    DrawIconEx(
                        c.dc,
                        scale.px(LEFT + 24),
                        scale.px(112),
                        tray::icon(side),
                        side,
                        side,
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                }
                c.text(
                    "ShakeCursor",
                    (LEFT + 106, 101, 280, 46),
                    TITLE,
                    p.ink,
                    DT_LEFT,
                );
                c.text(
                    concat!(env!("CARGO_PKG_VERSION"), "   /   Windows x64"),
                    (LEFT + 106, 143, 320, 34),
                    BODY,
                    p.muted,
                    DT_LEFT,
                );
                for (i, (name, value)) in [
                    ("作者", "Marrick"),
                    ("开源协议", "GNU GPL 3.0"),
                    (
                        "视频会话",
                        if !cfg.enabled || !cfg.video {
                            "未启用"
                        } else if status.video_ready {
                            "已连接"
                        } else {
                            "暂不可用，仍可使用应用排除规则"
                        },
                    ),
                    (
                        "截图排除",
                        match status.capture_affinity {
                            Some(true) => "系统已接受排除请求",
                            Some(false) => "不可用，仍会检测截图操作",
                            None => "首次放大时检测",
                        },
                    ),
                    ("配置文件", r"%LOCALAPPDATA%\ShakeCursor\settings.ini"),
                ]
                .iter()
                .enumerate()
                {
                    let y = 215 + i as i32 * 42;
                    c.text(name, (LEFT, y, 100, 41), BODY, p.ink, DT_LEFT);
                    c.text(value, (LEFT + 102, y, 456, 41), BODY, p.muted, DT_RIGHT);
                    c.fill((LEFT, y + 41, CONTENT, 1), p.line);
                }
                c.text(
                    "所有设置保存在本机。关闭窗口后，双击托盘图标可重新打开设置。",
                    (LEFT, 433, CONTENT, 29),
                    SMALL,
                    p.muted,
                    DT_LEFT,
                );
            }
        }
    }

    fn switch_label(&self, c: &Canvas, y: i32, title: &str, detail: &str) {
        let p = self.palette.get();
        c.text(title, (LEFT, y, 460, 25), BOLD, p.ink, DT_LEFT);
        c.text(detail, (LEFT, y + 25, 495, 23), SMALL, p.muted, DT_LEFT);
    }

    fn range_label(&self, c: &Canvas, cfg: &Settings, i: usize) {
        let p = self.palette.get();
        let slider = &SLIDERS[i];
        let value = (slider.get)(&cfg.tuning);
        let text = match i {
            0 => format!("{:.1} ×", cfg.tuning.max_scale()),
            1 => value.to_string(),
            3 => format!("{value} 次"),
            _ => format!("{value} ms"),
        };
        let y = slider_y(i);
        c.text(slider.label, (LEFT, y, 129, 36), BODY, p.ink, DT_LEFT);
        c.text(&text, (LEFT + 468, y, 90, 36), BOLD, p.accent, DT_RIGHT);
    }

    fn draw_preview(&self, c: &Canvas, cfg: &Settings) {
        let p = self.palette.get();
        let page = self.page.get();
        let (x, y, w, h) = preview_area(page);
        let now = now_ms();
        let preview = self.preview.borrow();
        let zoom = preview.zoom(now, cfg);
        self.hotspot_rect.set(None);
        c.geometry(|g| {
            g.round((x, y, w, h), 14, p.preview);
            g.dots((x + 15, y + 14, w - 26, h - 25), p.grid);
            if let Some(art) = &preview.art {
                let frame = art.frame_index(now.saturating_sub(preview.start));
                let image = &art.frames[frame];
                let (l, t, r, b) = if page == 2 && preview.vector {
                    (0., 0., 1., 1.)
                } else {
                    preview.ink
                };
                // Artwork is in physical pixels, the panel uses DIPs. Reserve the
                // same space for the whole slider range, not just a single frame.
                let peak = if page == 0 {
                    8.
                } else {
                    cfg.tuning.max_scale()
                };
                let factor = zoom
                    * (32. / art.width.max(art.height) as f32)
                        .min((h - 28) as f32 / (peak * art.height as f32 * (b - t)))
                        .min((w - 270) as f32 / (peak * art.width as f32 * (r - l)));
                let iw = (art.width as f32 * factor).round() as i32;
                let ih = (art.height as f32 * factor).round() as i32;
                let u = x + w / 2 - ((l + r) * iw as f32 / 2.).round() as i32;
                let v = y + h / 2 - ((t + b) * ih as f32 / 2.).round() as i32;
                g.image(image, (u, v, iw, ih));
                if page == 2
                    && preview.vector
                    && let Some(map) = cfg.svg.get(&self.role.get())
                {
                    self.hotspot_rect
                        .set(Some(self.scale.get().rect((u, v, iw, ih))));
                    let mx = u + map.hot_x as i32 * iw / 100;
                    let my = v + map.hot_y as i32 * ih / 100;
                    g.round((mx - 5, my - 5, 10, 10), 5, 0xffffff);
                    g.round((mx - 3, my - 3, 6, 6), 3, 0xe05232);
                }
            }
        });
        c.text(
            if preview.vector {
                "SVG 预览"
            } else {
                "实时预览"
            },
            (x + 17, y + 10, 132, 27),
            SMALL,
            p.accent,
            DT_LEFT,
        );
        let caption = if page == 0 {
            let amplitude = match cfg.tuning.sensitivity {
                1..=34 => "大幅摇动",
                35..=74 => "中等幅度",
                _ => "轻轻摇动",
            };
            format!("{zoom:.1} ×  ·  {amplitude}")
        } else {
            format!("{zoom:.1} ×")
        };
        c.text(
            &caption,
            (x + 17, y + h - 44, 140, 28),
            SMALL,
            p.muted,
            DT_LEFT,
        );
    }

    pub(super) fn slider(&self, hwnd: HWND, dc: HDC) {
        let scale = self.scale.get();
        let fonts = self.fonts.borrow();
        let Some(c) = Canvas::new(dc, client(hwnd), scale, &fonts) else {
            return;
        };
        let p = self.palette.get();
        c.all(p.page);
        let enabled = unsafe { IsWindowEnabled(hwnd) } != 0;
        let focused = unsafe { GetFocus() } == hwnd;
        let track = slider::Track::new(hwnd, scale);
        let r = track.radius;
        let x = track.center();
        let y = c.height / 2;
        let h = scale.px(4).max(2);
        let col = if enabled { p.accent } else { p.track };
        c.geometry(|g| {
            g.round_px(r, y - h / 2, c.width - 2 * r, h, h, p.track);
            g.round_px(r, y - h / 2, x - r, h, h, col);
            if focused {
                let ring = r + scale.px(4);
                g.round_px(x - ring, y - ring, 2 * ring, 2 * ring, ring, p.selected);
            }
            g.round_px(x - r, y - r, 2 * r, 2 * r, r, col);
            let inner = scale.px(5);
            g.round_px(x - inner, y - inner, 2 * inner, 2 * inner, inner, p.page);
        });
    }

    pub(super) fn combo(&self, hwnd: HWND, dc: HDC) {
        let scale = self.scale.get();
        let fonts = self.fonts.borrow();
        let Some(c) = Canvas::new(dc, client(hwnd), scale, &fonts) else {
            return;
        };
        let p = self.palette.get();
        let focus = unsafe { GetFocus() } == hwnd;
        let selected = unsafe { SendMessageW(hwnd, CB_GETCURSEL, 0, 0) } as usize;
        let text = ROLES.get(selected).map_or("选择光标类型", |r| r.2);
        let w = (c.width as f32 / scale.0).round() as i32;
        let h = (c.height as f32 / scale.0).round() as i32;
        c.all(p.page);
        c.geometry(|g| {
            g.round((0, 0, w, h), 6, if focus { p.accent } else { p.track });
            g.round((1, 1, w - 2, h - 2), 5, p.page);
        });
        c.text(text, (11, 0, w - 46, h), BODY, p.ink, DT_LEFT);
        c.text("\u{e70d}", (w - 35, 0, 32, h), SYMBOL, p.muted, DT_CENTER);
    }

    pub(super) fn edit_hint(&self, hwnd: HWND, dc: HDC) {
        let scale = self.scale.get();
        let fonts = self.fonts.borrow();
        let Some(c) = Canvas::new(dc, client(hwnd), scale, &fonts) else {
            return;
        };
        let mut buf = [0u16; 128];
        unsafe {
            SendMessageW(
                hwnd,
                EM_GETCUEBANNER,
                buf.as_mut_ptr() as usize,
                buf.len() as isize,
            );
        }
        let p = self.palette.get();
        c.all(p.page);
        let w = (c.width as f32 / scale.0).round() as i32;
        let h = (c.height as f32 / scale.0).round() as i32;
        c.text(
            &platform::from_wide(&buf),
            (0, 0, w, h),
            BODY,
            p.muted,
            DT_LEFT,
        );
    }

    pub(super) fn button(&self, item: &DRAWITEMSTRUCT) {
        let scale = self.scale.get();
        let fonts = self.fonts.borrow();
        let Some(c) = Canvas::new(item.hDC, item.rcItem, scale, &fonts) else {
            return;
        };
        let p = self.palette.get();
        let id = item.CtlID as usize;
        let pressed = item.itemState & ODS_SELECTED != 0;
        let focus = item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0;
        let disabled = item.itemState & ODS_DISABLED != 0;
        let width = (c.width as f32 / scale.0).round() as i32;
        let height = (c.height as f32 / scale.0).round() as i32;
        if (NAV..NAV + 5).contains(&id) {
            c.all(p.rail);
            let active = id == NAV + self.page.get();
            if active || pressed || focus {
                c.geometry(|g| {
                    g.round(
                        (0, 0, width, height),
                        8,
                        if active { p.selected } else { p.line },
                    );
                    if active {
                        g.round((0, 11, 3, 20), 2, p.accent);
                    }
                });
            }
            let glyph = ["\u{E713}", "\u{E9E9}", "\u{E962}", "\u{E7ED}", "\u{E946}"][id - NAV];
            let color = if active { p.accent } else { p.ink };
            c.text(
                glyph,
                (9, 0, 34, height),
                SYMBOL,
                if active { color } else { p.muted },
                DT_CENTER,
            );
            c.text(
                PAGES[id - NAV],
                (49, 0, 104, height),
                if active { BOLD } else { BODY },
                color,
                DT_LEFT,
            );
        } else if (HOTKEYS..=TOOLS).contains(&id) {
            self.rule_row(&c, id, pressed || focus);
        } else if (ON..=KEYS).contains(&id) {
            c.all(p.page);
            let cfg = self.cfg.borrow();
            let checked = match id {
                ON => cfg.enabled,
                START => self.startup.get(),
                VIDEO => cfg.video,
                FULLSCREEN => cfg.fullscreen,
                _ => cfg.keyboard,
            };
            c.geometry(|g| {
                if focus {
                    g.round((0, 1, 46, 28), 14, p.selected);
                }
                g.round((2, 4, 42, 22), 11, if checked { p.accent } else { p.track });
                g.round(
                    (if checked { 25 } else { 5 }, 7, 16, 16),
                    8,
                    if p.dark && checked { p.page } else { 0xffffff },
                );
            });
        } else {
            let demo = id == DEMO;
            c.all(if demo { p.preview } else { p.page });
            let primary = matches!(id, BROWSE | ADD_ENTRY | ADD_CHOICE) && !disabled;
            let color = if disabled {
                p.muted
            } else if primary {
                p.page
            } else if demo {
                p.accent
            } else {
                p.ink
            };
            let area = (0, 0, width, height);
            c.geometry(|g| {
                g.round(area, 7, if primary || focus { p.accent } else { p.track });
                if !primary || pressed {
                    g.round(
                        (1, 1, width - 2, height - 2),
                        6,
                        if primary {
                            0x114caa
                        } else if pressed {
                            p.selected
                        } else {
                            p.page
                        },
                    );
                }
            });
            let mut buf = [0u16; 64];
            unsafe {
                GetWindowTextW(item.hwndItem, buf.as_mut_ptr(), 64);
            }
            c.text(
                &platform::from_wide(&buf),
                area,
                if demo { SMALL } else { BODY },
                color,
                DT_CENTER,
            );
        }
    }
}
