//! DPI-scaled, double-buffered drawing for the settings window. Only the panel
//! starts GDI+; a tray-only launch has no fonts or drawing buffers to maintain.
use crate::{art::Image, platform::wide};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Gdi::*, GdiPlus::*},
    System::Registry::*,
};
pub type Box2 = (i32, i32, i32, i32);
pub type Color = u32;

pub struct PaintRuntime(usize);
impl PaintRuntime {
    pub fn start() -> Option<Self> {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: 1,
            ..Default::default()
        };
        let mut token = 0;
        (unsafe { GdiplusStartup(&mut token, &input, null_mut()) } == 0).then_some(Self(token))
    }
}
impl Drop for PaintRuntime {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                GdiplusShutdown(self.0);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Colors {
    pub dark: bool,
    pub page: Color,
    pub rail: Color,
    pub line: Color,
    pub ink: Color,
    pub muted: Color,
    pub accent: Color,
    pub selected: Color,
    pub track: Color,
    pub grid: Color,
    pub preview: Color,
    pub good: Color,
    pub alert: Color,
}

impl Colors {
    pub fn system() -> Self {
        let mut light = 1u32;
        let mut len = 4;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize").as_ptr(),
                wide("AppsUseLightTheme").as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut light).cast(),
                &mut len,
            );
        }
        Self::for_dark(light == 0)
    }

    pub fn for_dark(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                page: 0x202329,
                rail: 0x191c22,
                line: 0x383e48,
                ink: 0xf1f4fa,
                muted: 0xa7b2c3,
                accent: 0x86baff,
                selected: 0x243e62,
                track: 0x4a5463,
                preview: 0x192b43,
                grid: 0x374d68,
                good: 0x4bdaad,
                alert: 0xffb079,
            }
        } else {
            Self {
                dark,
                page: 0xffffff,
                rail: 0xf5f7fb,
                line: 0xe6eaf0,
                ink: 0x17233a,
                muted: 0x5d6b80,
                accent: 0x185fca,
                selected: 0xdeebff,
                track: 0xdce3ec,
                preview: 0xeff6ff,
                grid: 0xcbddf5,
                good: 0x168367,
                alert: 0xbd530e,
            }
        }
    }
}

pub fn bgr(c: Color) -> u32 {
    ((c & 0xff) << 16) | (c & 0xff00) | (c >> 16)
}

#[derive(Clone, Copy)]
pub struct Scale(pub f32);
impl Scale {
    pub fn px(self, v: i32) -> i32 {
        (v as f32 * self.0).round() as i32
    }
    pub fn rect(self, (x, y, w, h): Box2) -> RECT {
        RECT {
            left: self.px(x),
            top: self.px(y),
            right: self.px(x + w),
            bottom: self.px(y + h),
        }
    }
}

pub const BODY: usize = 0;
pub const SMALL: usize = 1;
pub const BOLD: usize = 2;
pub const TITLE: usize = 3;
pub const LOGO: usize = 4;
pub const SYMBOL: usize = 5;

pub struct Fonts(pub [HFONT; 6]);
impl Fonts {
    pub fn new(scale: Scale) -> Self {
        let font = |name: &str, size: i32, weight: i32| unsafe {
            CreateFontW(
                -scale.px(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                0,
                0,
                CLEARTYPE_QUALITY as u32,
                0,
                wide(name).as_ptr(),
            )
        };
        let ui = "Microsoft YaHei UI";
        Self([
            font(ui, 14, 400),
            font(ui, 12, 400),
            font(ui, 14, 600),
            font(ui, 24, 600),
            font("Segoe UI", 18, 600),
            font("Segoe MDL2 Assets", 17, 400),
        ])
    }
}
impl Drop for Fonts {
    fn drop(&mut self) {
        for f in self.0 {
            unsafe {
                DeleteObject(f);
            }
        }
    }
}

pub struct Canvas<'a> {
    pub dc: HDC,
    dest: HDC,
    origin: (i32, i32),
    bmp: HBITMAP,
    previous: HGDIOBJ,
    pub width: i32,
    pub height: i32,
    pub scale: Scale,
    pub fonts: &'a Fonts,
}

impl<'a> Canvas<'a> {
    pub fn new(dest: HDC, rect: RECT, scale: Scale, fonts: &'a Fonts) -> Option<Self> {
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        if w < 1 || h < 1 || dest.is_null() {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(dest);
            if dc.is_null() {
                return None;
            }
            let bmp = CreateCompatibleBitmap(dest, w, h);
            if bmp.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT as i32);
            Some(Self {
                dc,
                dest,
                origin: (rect.left, rect.top),
                bmp,
                previous,
                width: w,
                height: h,
                scale,
                fonts,
            })
        }
    }
    pub fn all(&self, color: Color) {
        self.fill_px(
            RECT {
                left: 0,
                top: 0,
                right: self.width,
                bottom: self.height,
            },
            color,
        );
    }
    pub fn fill(&self, r: Box2, color: Color) {
        self.fill_px(self.scale.rect(r), color);
    }
    fn fill_px(&self, r: RECT, color: Color) {
        unsafe {
            SetDCBrushColor(self.dc, bgr(color));
            FillRect(self.dc, &r, GetStockObject(DC_BRUSH));
        }
    }
    pub fn text(&self, text: &str, r: Box2, font: usize, color: Color, align: u32) {
        let mut rect = self.scale.rect(r);
        unsafe {
            let old = SelectObject(self.dc, self.fonts.0[font]);
            SetTextColor(self.dc, bgr(color));
            DrawTextW(
                self.dc,
                wide(text).as_ptr(),
                -1,
                &mut rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | align,
            );
            SelectObject(self.dc, old);
        }
    }
    pub fn geometry(&self, draw: impl FnOnce(&Shapes)) {
        let mut gfx = null_mut();
        unsafe {
            if GdipCreateFromHDC(self.dc, &mut gfx) != 0 {
                return;
            }
            GdipSetSmoothingMode(gfx, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(gfx, PixelOffsetModeHalf);
        }
        draw(&Shapes {
            gfx,
            scale: self.scale,
        });
    }
}

impl Drop for Canvas<'_> {
    fn drop(&mut self) {
        unsafe {
            BitBlt(
                self.dest,
                self.origin.0,
                self.origin.1,
                self.width,
                self.height,
                self.dc,
                0,
                0,
                SRCCOPY,
            );
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

pub struct Shapes {
    gfx: *mut GpGraphics,
    scale: Scale,
}

impl Drop for Shapes {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.gfx);
        }
    }
}

impl Shapes {
    fn brush(&self, color: Color, draw: impl FnOnce(*mut GpBrush)) {
        let mut brush = null_mut();
        unsafe {
            if GdipCreateSolidFill(0xff000000 | color, &mut brush) != 0 {
                return;
            }
            draw(brush.cast());
            GdipDeleteBrush(brush.cast());
        }
    }

    pub fn round(&self, r: Box2, radius: i32, color: Color) {
        let rct = self.scale.rect(r);
        self.round_px(
            rct.left,
            rct.top,
            rct.right - rct.left,
            rct.bottom - rct.top,
            self.scale.px(radius),
            color,
        );
    }

    pub fn round_px(&self, x: i32, y: i32, w: i32, h: i32, r: i32, color: Color) {
        let d = (2 * r).min(w).min(h);
        if d <= 0 {
            return;
        }
        self.brush(color, |brush| unsafe {
            if w == h && w == d {
                GdipFillEllipseI(self.gfx, brush, x, y, w, h);
                return;
            }
            let mut path = null_mut();
            if GdipCreatePath(FillModeAlternate, &mut path) != 0 {
                return;
            }
            for (left, top, angle) in [
                (x, y, 180.),
                (x + w - d, y, 270.),
                (x + w - d, y + h - d, 0.),
                (x, y + h - d, 90.),
            ] {
                GdipAddPathArcI(path, left, top, d, d, angle, 90.);
            }
            GdipClosePathFigure(path);
            GdipFillPath(self.gfx, brush, path);
            GdipDeletePath(path);
        });
    }

    pub fn dots(&self, (x, y, w, h): Box2, color: Color) {
        self.brush(color, |brush| unsafe {
            for j in (y..y + h).step_by(16) {
                for i in (x..x + w).step_by(16) {
                    let d = (self.scale.0 * 1.5).max(1.3);
                    GdipFillEllipse(
                        self.gfx,
                        brush,
                        self.scale.px(i) as f32,
                        self.scale.px(j) as f32,
                        d,
                        d,
                    );
                }
            }
        });
    }

    pub fn image(&self, image: &Image, area: Box2) {
        const PARGB: i32 = 0xE200B;
        let r = self.scale.rect(area);
        let mut bitmap = null_mut();
        unsafe {
            if GdipCreateBitmapFromScan0(
                image.width as i32,
                image.height as i32,
                image.width as i32 * 4,
                PARGB,
                image.pixels.as_ptr().cast(),
                &mut bitmap,
            ) != 0
            {
                return;
            }
            GdipSetInterpolationMode(self.gfx, InterpolationModeHighQualityBicubic);
            GdipDrawImageRectI(
                self.gfx,
                bitmap.cast(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
            );
            GdipDisposeImage(bitmap.cast());
        }
    }
}
