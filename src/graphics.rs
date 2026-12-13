//! One cached D2D device on the UI thread. Vector artwork is rasterized at the configured maximum,
//! then the compositor scales that surface without resampling the previous frame.
use crate::{
    art::{self, Artwork, Image},
    com::*,
    config::{Settings, Svg},
    platform::{from_wide, wide},
};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
};
use windows_core::{Error, Interface, PCWSTR, PWSTR, Result};
use windows_numerics::Matrix3x2;
use windows_sys::Win32::{
    Foundation::HWND as NativeWindow, Graphics::Gdi::HMONITOR, UI::WindowsAndMessaging::HCURSOR,
};

const FORMAT: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
};

fn matrix(x: f32, y: f32, tx: f32, ty: f32) -> Matrix3x2 {
    Matrix3x2 {
        m11: x,
        m22: y,
        m31: tx,
        m32: ty,
        ..Default::default()
    }
}

fn invalid() -> Error {
    Error::from_hresult(windows_core::HRESULT(0x80070057u32 as i32))
}

fn standalone_svg(text: &str) -> bool {
    if !text.contains("<svg")
        || text.contains("<!DOCTYPE")
        || text.contains("<!ENTITY")
        || text.contains("<?xml-stylesheet")
        || text.contains("@import")
    {
        return false;
    }
    // Direct2D is the XML parser. Narrow the accepted assets further to local
    // vector primitives, including internal references such as url(#blue).
    for tag in text.split('<').skip(1) {
        let name = tag
            .split(|c: char| c.is_whitespace() || matches!(c, '>' | '/'))
            .next()
            .unwrap_or("");
        if matches!(
            name.rsplit(':').next(),
            Some("image" | "script" | "foreignObject")
        ) {
            return false;
        }
    }
    let fragment = |s: &str| {
        s.trim_start()
            .trim_start_matches(['"', '\''])
            .starts_with('#')
    };
    for rest in text.split("href").skip(1) {
        if let Some(value) = rest.trim_start().strip_prefix('=')
            && !fragment(value)
        {
            return false;
        }
    }
    text.split("url(").skip(1).all(fragment)
}

pub struct Graphics {
    d2d: ID2D1Device,
}

thread_local! {
    // All rendering (including SVG previews) belongs to the Win32 UI thread.
    // Keep the small software device warm, but never retain a window or surface.
    static DEVICE: RefCell<Option<ID2D1Device>> = const { RefCell::new(None) };
}

impl Graphics {
    pub fn new() -> Result<Self> {
        // WARP avoids spinning up the display driver's worker pools and vendor
        // overlays for a small cursor texture. DWM still composites the visual.
        if let Some(d2d) = DEVICE.with_borrow(Clone::clone) {
            return Ok(Self { d2d });
        }
        let graphics = Self::create(D3D_DRIVER_TYPE_WARP)?;
        DEVICE.replace(Some(graphics.d2d.clone()));
        Ok(graphics)
    }

    pub fn release() {
        DEVICE.take();
    }

    pub(crate) fn create(driver: i32) -> Result<Self> {
        unsafe {
            let mut p = null_mut();
            D3D11CreateDevice(
                null_mut(),
                driver,
                null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT as u32,
                null(),
                0,
                D3D11_SDK_VERSION as u32,
                &mut p,
                null_mut(),
                null_mut(),
            )
            .ok()?;
            let d3d = ID3D11Device::from_raw(p);
            let dxgi: IDXGIDevice = d3d.cast()?;
            let mut raw = null_mut();
            D2D1CreateDevice(dxgi.as_raw(), null(), &mut raw).ok()?;
            Ok(Self {
                d2d: ID2D1Device::from_raw(raw),
            })
        }
    }

    pub fn scene(&self, window: NativeWindow) -> Result<Scene> {
        unsafe {
            let mut raw = null_mut();
            DCompositionCreateDevice2(
                self.d2d.as_raw(),
                &IDCompositionDesktopDevice::IID,
                &mut raw,
            )
            .ok()?;
            let desktop = IDCompositionDesktopDevice::from_raw(raw);
            let device: IDCompositionDevice2 = desktop.cast()?;
            let target = desktop.CreateTargetForHwnd(window.cast(), true)?;
            let visual: IDCompositionVisual = device.CreateVisual()?.cast()?;
            visual
                .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)
                .ok()?;
            target.SetRoot(&visual).ok()?;
            Ok(Scene {
                device,
                target,
                visual,
                surface: None,
                last_frame: None,
                last_matrix: None,
            })
        }
    }

    pub fn load(
        &self,
        handle: HCURSOR,
        role: Option<usize>,
        settings: &Settings,
    ) -> Option<(Artwork, bool)> {
        self.load_on(handle, role, settings, null_mut())
    }

    pub fn load_on(
        &self,
        handle: HCURSOR,
        role: Option<usize>,
        settings: &Settings,
        monitor: HMONITOR,
    ) -> Option<(Artwork, bool)> {
        let meta = art::metadata(handle)?;
        let (width, height) = meta.size_on(monitor, role);
        if let Some(svg) = role.and_then(|i| settings.svg.get(&i))
            && let Some(bytes) = art::local_file(&svg.path, 1024 * 1024)
        {
            let size = scaled_size(width, height, settings.tuning.max_scale());
            if let Ok(image) = self.svg(&bytes, size, svg) {
                return Some((Artwork::single(width, height, image), true));
            }
        }
        Artwork::load_original(handle, role, settings, meta, (width, height)).map(|a| (a, false))
    }

    /// SVG parsing and a single readback happen only on cache misses. Refuse blank
    /// artwork before hiding the OS cursor (including unsupported SVG features).
    fn svg(&self, bytes: &[u8], size: (u32, u32), mapping: &Svg) -> Result<Image> {
        let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        if !standalone_svg(text) {
            return Err(invalid());
        }
        let (width, height) = size;
        let sz = D2D1_SIZE_U { width, height };
        let props = |flags| D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: FORMAT,
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: flags,
            ..Default::default()
        };
        unsafe {
            let dc = self
                .d2d
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dc5: ID2D1DeviceContext5 = dc.cast()?;
            let stream =
                SHCreateMemStream(bytes.as_ptr(), bytes.len() as u32).ok_or_else(invalid)?;
            let doc = dc5.CreateSvgDocument(
                &stream,
                D2D_SIZE_F {
                    width: width as f32,
                    height: height as f32,
                },
            )?;
            let mut root = None;
            doc.GetRoot(&mut root);
            let root = root.ok_or_else(invalid)?;
            if !root.HasChildren().as_bool() {
                return Err(invalid());
            }
            let get = |name: &str| {
                let mut value = [0u16; 128];
                root.GetAttributeValue3(
                    PCWSTR(wide(name).as_ptr()),
                    D2D1_SVG_ATTRIBUTE_STRING_TYPE_SVG,
                    PWSTR(value.as_mut_ptr()),
                    value.len() as u32,
                )
                .ok()
                .ok()?;
                let s = from_wide(&value);
                (!s.is_empty()).then_some(s)
            };
            let set = |name: &str, value: &str| {
                root.SetAttributeValue3(
                    PCWSTR(wide(name).as_ptr()),
                    D2D1_SVG_ATTRIBUTE_STRING_TYPE_SVG,
                    PCWSTR(wide(value).as_ptr()),
                )
                .ok()
            };
            if !text.contains("viewBox") {
                let dimension = |s: String| {
                    s.trim_end_matches("px")
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite() && *v > 0.0)
                };
                let w = get("width").and_then(dimension).ok_or_else(invalid)?;
                let h = get("height").and_then(dimension).ok_or_else(invalid)?;
                set("viewBox", &format!("0 0 {w} {h}"))?;
            }
            set("width", "100%")?;
            set("height", "100%")?;
            let target = dc.CreateBitmap(sz, None, 0, &props(D2D1_BITMAP_OPTIONS_TARGET))?;
            let cpu = dc.CreateBitmap(
                sz,
                None,
                0,
                &props(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW),
            )?;
            let rt: ID2D1RenderTarget = dc.cast()?;
            dc.SetTarget(&target);
            rt.SetDpi(96., 96.);
            rt.BeginDraw();
            rt.Clear(None);
            dc5.DrawSvgDocument(&doc);
            rt.EndDraw(None, None).ok()?;
            let dst: ID2D1Bitmap = cpu.cast()?;
            dst.CopyFromBitmap(None, &target, None).ok()?;
            let mut mapped = D2D1_MAPPED_RECT::default();
            cpu.Map(D2D1_MAP_OPTIONS_READ, &mut mapped).ok()?;
            let mut pixels = Vec::with_capacity((width * height) as usize);
            for y in 0..height {
                let row = mapped.bits.add((y * mapped.pitch) as usize).cast::<u32>();
                pixels.extend_from_slice(std::slice::from_raw_parts(row, width as usize));
            }
            cpu.Unmap().ok()?;
            if !pixels.iter().any(|p| p >> 24 > 8) {
                return Err(invalid());
            }
            Ok(Image {
                width,
                height,
                pixels,
                hotspot: (mapping.hot_x as f32 / 100., mapping.hot_y as f32 / 100.),
            })
        }
    }
}

pub fn scaled_size(width: u32, height: u32, max: f32) -> (u32, u32) {
    let scale = max.min(1024.0 / width.max(height) as f32);
    (
        (width as f32 * scale).ceil() as u32,
        (height as f32 * scale).ceil() as u32,
    )
}

pub struct Scene {
    surface: Option<(IDCompositionSurface, (u32, u32))>,
    visual: IDCompositionVisual,
    target: IDCompositionTarget,
    device: IDCompositionDevice2,
    last_frame: Option<usize>,
    last_matrix: Option<Matrix3x2>,
}

impl Drop for Scene {
    fn drop(&mut self) {
        // Detach the graph before releasing its COM interfaces. Otherwise DWM
        // may keep the target and the entire graphics device alive after a shake.
        unsafe {
            let _ = self.visual.SetContent(None::<&windows_core::IUnknown>);
            let _ = self.target.SetRoot(None::<&IDCompositionVisual>);
            let _ = self.device.Commit();
        }
    }
}

impl Scene {
    pub fn invalidate(&mut self) {
        self.last_frame = None;
    }

    pub fn draw(
        &mut self,
        source: &Image,
        frame: usize,
        surface_size: (u32, u32),
        display_size: (f32, f32),
        offset: (f32, f32),
    ) -> Result<()> {
        let (w, h) = surface_size;
        let transform = matrix(
            display_size.0 / w as f32,
            display_size.1 / h as f32,
            offset.0,
            offset.1,
        );
        unsafe {
            let new_size = self
                .surface
                .as_ref()
                .is_none_or(|(_, s)| *s != surface_size);
            if new_size {
                let surface = self.device.CreateSurface(
                    w,
                    h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?;
                self.visual.SetContent(&surface).ok()?;
                self.surface = Some((surface, surface_size));
                self.last_frame = None;
            }
            if self.last_frame == Some(frame) && self.last_matrix == Some(transform) {
                return Ok(());
            }
            if self.last_frame != Some(frame) {
                let surface = &self.surface.as_ref().unwrap().0;
                let mut origin = POINT::default();
                let mut raw = null_mut();
                surface
                    .BeginDraw(None, &ID2D1DeviceContext::IID, &mut raw, &mut origin)
                    .ok()?;
                let ctx = ID2D1DeviceContext::from_raw(raw);
                let drawn = paint_image(ctx, origin, surface_size, source);
                // BeginDraw has to be balanced even on partial failure.
                surface.EndDraw().ok()?;
                drawn?;
                self.last_frame = Some(frame);
            }
            self.visual.SetTransform2(&transform).ok()?;
            self.device.Commit().ok()?;
            self.last_matrix = Some(transform);
        }
        Ok(())
    }

    pub fn flush(&self) -> Result<()> {
        unsafe { self.device.WaitForCommitCompletion().ok() }
    }
}

fn paint_image(
    ctx: ID2D1DeviceContext,
    origin: POINT,
    (w, h): (u32, u32),
    image: &Image,
) -> Result<()> {
    let target: ID2D1RenderTarget = ctx.cast()?;
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: FORMAT,
        dpiX: 96.,
        dpiY: 96.,
    };
    unsafe {
        let bitmap = target.CreateBitmap(
            D2D1_SIZE_U {
                width: image.width,
                height: image.height,
            },
            Some(image.pixels.as_ptr().cast()),
            image.width * 4,
            &props,
        )?;
        target.SetDpi(96., 96.);
        target.SetTransform(&matrix(1., 1., origin.x as f32, origin.y as f32));
        target.Clear(None);
        let bounds = D2D_RECT_F {
            left: 0.,
            top: 0.,
            right: w as f32,
            bottom: h as f32,
        };
        ctx.DrawBitmap(
            &bitmap,
            Some(&bounds),
            1.,
            D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            None,
            None,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_svg_references_only() {
        assert!(standalone_svg(
            "<svg><use xlink:href='#inner'/><path fill='url(#paint)'/></svg>"
        ));
        for svg in [
            "<svg><svg:image/></svg>",
            "<svg><script/></svg>",
            "<svg><use href = 'file:///external.svg'/></svg>",
            "<svg><path fill='url(https://example.invalid/p)'/></svg>",
            "<!DOCTYPE svg><svg/>",
        ] {
            assert!(!standalone_svg(svg));
        }
    }

    #[test]
    fn example_cursors_and_failure_fallback() {
        let g = Graphics::new().unwrap();
        let mut cfg = Settings::default();
        cfg.tuning.scale_tenths = 80;
        for (role, file, x, y) in [(0, "blue-arrow.svg", 8, 6), (2, "ink-ibeam.svg", 50, 50)] {
            let path = std::env::current_dir().unwrap().join("examples").join(file);
            let cursor = art::role_handle(role);
            cfg.svg.insert(
                role,
                Svg {
                    path,
                    hot_x: x,
                    hot_y: y,
                },
            );
            let (source, vector) = g.load(cursor, Some(role), &cfg).unwrap();
            assert!(vector, "{file}");
            let frame = &source.frames[0];
            assert_eq!(
                (frame.width, frame.height),
                scaled_size(source.width, source.height, 8.)
            );
            assert_eq!(frame.hotspot, (x as f32 / 100., y as f32 / 100.));
            assert!(frame.pixels.iter().any(|&p| p >> 24 == 0));
            assert!(frame.pixels.iter().any(|&p| p >> 24 == 255));
            cfg.svg.get_mut(&role).unwrap().path = "unavailable.svg".into();
            let (restored, vector) = g.load(cursor, Some(role), &cfg).unwrap();
            assert!(!vector && !restored.frames.is_empty());
        }
    }

    #[test]
    fn svg_is_rendered_at_requested_resolution() {
        let svg = Svg {
            path: "sample.svg".into(),
            hot_x: 4,
            hot_y: 8,
        };
        let graphics = Graphics::new().unwrap();
        for xml in [
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M0 0 L2 16 L14 10 Z" fill="#3377ff"/></svg>"##.as_slice(),
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path d="M0 0 L2 16 L14 10 Z" fill="#3377ff"/></svg>"##,
        ] {
            for size in [64,128,256] {
                let image=graphics.svg(xml,(size,size),&svg).unwrap();
                assert_eq!(image.pixels.len(),(size*size) as usize);
                assert_eq!(image.hotspot,(0.04,0.08));
                assert_eq!(image.pixels[(size*size*5/8 + size/2) as usize],0xff3377ff);
                assert_eq!(image.pixels[size as usize-1],0);
            }
        }
        assert!(graphics.svg(b"<svg/>", (100, 100), &svg).is_err());
        assert!(
            graphics
                .svg(b"<svg><image href=\"x\"/></svg>", (100, 100), &svg)
                .is_err()
        );
    }
}
