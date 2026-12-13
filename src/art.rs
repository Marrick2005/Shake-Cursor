//! Read-only cursor artwork. No SetCursor/SetSystemCursor calls or screen captures.
mod mask;
use crate::{
    config::{ROLES, Settings},
    platform::{user_string, wide},
};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, Prefix},
    ptr::{copy_nonoverlapping, null_mut},
};
use windows_sys::Win32::{
    Graphics::Gdi::*,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, GetDriveTypeW, GetFileAttributesW,
    },
    System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    UI::{HiDpi::*, Shell::GetScaleFactorForMonitor, WindowsAndMessaging::*},
};

const MAX_FRAMES: usize = 128;
const MAX_DECODED: usize = 8 * 1024 * 1024;

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>, // premultiplied BGRA
    pub hotspot: (f32, f32),
}

impl Image {
    fn mean_color(&self) -> [f32; 3] {
        let mut sum = [0u64; 4];
        for &p in &self.pixels {
            for (i, channel) in sum.iter_mut().enumerate() {
                *channel += ((p >> (8 * i)) & 255) as u64;
            }
        }
        let weight = 255. / sum[3].max(1) as f32;
        std::array::from_fn(|i| sum[i] as f32 * weight)
    }

    fn similar_scheme(&self, candidate: &Self) -> bool {
        // A system recoloring or a live cursor override may leave the registry
        // pointing at the original asset. In that case preserve the live pixels.
        (self.hotspot.0 - candidate.hotspot.0).abs() < 0.10
            && (self.hotspot.1 - candidate.hotspot.1).abs() < 0.10
            && self
                .mean_color()
                .into_iter()
                .zip(candidate.mean_color())
                .all(|(a, b)| (a - b).abs() <= 65.)
    }

    /// Transparent padding is common in CUR files. The panel uses the centre
    /// of the ink; the overlay always uses the actual cursor hotspot.
    pub fn ink_bounds(&self) -> (f32, f32, f32, f32) {
        let (w, h) = (self.width as usize, self.height as usize);
        let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
        for (i, &p) in self.pixels.iter().enumerate() {
            if p >> 24 < 32 {
                continue;
            }
            let (x, y) = (i % w, i / w);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
        if left >= right || top >= bottom {
            return (0., 0., 1., 1.);
        }
        (
            left as f32 / self.width as f32,
            top as f32 / self.height as f32,
            right as f32 / self.width as f32,
            bottom as f32 / self.height as f32,
        )
    }
}

pub struct Artwork {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<Image>,
    // Cumulative end ticks in 1/60 s, and the corresponding frame index.
    steps: Vec<(u64, usize)>,
}

impl Artwork {
    pub fn single(width: u32, height: u32, image: Image) -> Self {
        Self {
            width,
            height,
            frames: vec![image],
            steps: vec![],
        }
    }

    pub fn frame_index(&self, elapsed_ms: u64) -> usize {
        let Some(&(period, _)) = self.steps.last() else {
            return 0;
        };
        let tick = (elapsed_ms * 60 / 1000) % period;
        self.steps[self.steps.partition_point(|&(end, _)| end <= tick)].1
    }

    pub fn load(h: HCURSOR, role: Option<usize>, cfg: &Settings) -> Option<Self> {
        let meta = metadata(h)?;
        Self::load_original(h, role, cfg, meta, (meta.width, meta.height))
    }

    pub fn load_original(
        h: HCURSOR,
        role: Option<usize>,
        cfg: &Settings,
        meta: Metadata,
        (width, height): (u32, u32),
    ) -> Option<Self> {
        let desired = (width as f32 * cfg.tuning.max_scale()).ceil() as u32;
        let single = |image| Self::single(width, height, mask::resample(image, desired));
        if let Some(i) = role
            && let Some(path) = user_string(r"Control Panel\Cursors", ROLES[i].1)
            && let Some(bytes) = local_file(Path::new(&path), 16 * 1024 * 1024)
            && let Some((mut frames, steps)) = decode(&bytes, desired)
        {
            if frames.len() == 1 {
                let candidate = frames.pop()?;
                if let Some(current) = rasterize(h, meta)
                    && (current.width >= candidate.width || !current.similar_scheme(&candidate))
                {
                    return Some(single(current));
                }
                return Some(single(candidate));
            }
            return Some(Self {
                width,
                height,
                frames,
                steps,
            });
        }
        let image = rasterize(h, meta).or_else(|| {
            let role = role.filter(|&i| role_handle(i) == h)?;
            stock_image(role, desired)
        })?;
        Some(single(image))
    }
}

pub fn local_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    // Avoid waiting on a network share or recalling a cloud placeholder while
    // the cursor is enlarged. UNC paths can also use forward slashes.
    let Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return None;
    };
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    if !path.is_absolute()
        || !matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
        )
    {
        return None;
    }
    let attrs = unsafe { GetFileAttributesW(wide(path).as_ptr()) };
    if attrs
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
    {
        return None;
    }
    let file = File::open(path).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > max_bytes as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(info.len() as usize);
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (!bytes.is_empty() && bytes.len() <= max_bytes).then_some(bytes)
}

pub fn role_handle(i: usize) -> HCURSOR {
    unsafe { LoadCursorW(null_mut(), ROLES[i].0 as usize as _) }
}

// In some desktop sessions the live shared masks are entirely transparent.
// The standard text and precision pointers often have no scheme path either.
// Use Windows' own corresponding monochrome files only for those two roles.
fn stock_image(role: usize, desired: u32) -> Option<Image> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let name = match ROLES.get(role)?.1 {
        "IBeam" => "beam_i.cur",
        "Crosshair" => "cross_i.cur",
        _ => return None,
    };
    let mut path = [0u16; 261];
    let len = unsafe { GetSystemWindowsDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if len == 0 || len >= path.len() {
        return None;
    }
    let file = PathBuf::from(OsString::from_wide(&path[..len]))
        .join("Cursors")
        .join(name);
    decode_cur(&local_file(&file, 1024 * 1024)?, desired)
}

pub fn role_for(h: HCURSOR) -> Option<usize> {
    (0..ROLES.len()).find(|&i| role_handle(i) == h)
}

#[derive(Clone, Copy)]
pub struct Metadata {
    pub width: u32,
    pub height: u32,
    pub hotspot: (f32, f32),
}

impl Metadata {
    /// GetIconInfoEx reports physical bitmap dimensions. Rebase only a standard
    /// system-sized cursor. An app may supply a bespoke size or Windows may have
    /// already replaced the bitmap as the pointer crossed to another monitor.
    pub fn size_on(self, monitor: HMONITOR, role: Option<usize>) -> (u32, u32) {
        let original = (self.width, self.height);
        if monitor.is_null() || role.is_none() {
            return original;
        }
        let mut factor = 0;
        if unsafe { GetScaleFactorForMonitor(monitor, &mut factor) } < 0
            || !(100..=500).contains(&factor)
        {
            return original;
        }
        let system_dpi = unsafe { GetDpiForSystem() };
        let target_dpi = (96 * factor as u32 + 50) / 100;
        if target_dpi == system_dpi {
            return original;
        }
        let metrics = |dpi| unsafe {
            (
                GetSystemMetricsForDpi(SM_CXCURSOR, dpi) as u32,
                GetSystemMetricsForDpi(SM_CYCURSOR, dpi) as u32,
            )
        };
        monitor_size(original, metrics(system_dpi), metrics(target_dpi))
    }
}

fn monitor_size(actual: (u32, u32), system: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    if actual == system && (1..=512).contains(&target.0) && (1..=512).contains(&target.1) {
        target
    } else {
        actual
    }
}

pub fn metadata(h: HCURSOR) -> Option<Metadata> {
    let mut info = ICONINFOEXW {
        cbSize: size_of::<ICONINFOEXW>() as u32,
        ..Default::default()
    };
    let mut bm = BITMAP::default();
    unsafe {
        if h.is_null() || GetIconInfoExW(h, &mut info) == 0 {
            return None;
        }
        let mono = info.hbmColor.is_null();
        let bitmap = if mono { info.hbmMask } else { info.hbmColor };
        let ok = GetObjectW(bitmap, size_of::<BITMAP>() as i32, (&raw mut bm).cast());
        for handle in [info.hbmMask, info.hbmColor] {
            if !handle.is_null() {
                DeleteObject(handle);
            }
        }
        if ok == 0 {
            return None;
        }
        let width = bm.bmWidth as u32;
        let height = bm.bmHeight as u32 / if mono { 2 } else { 1 };
        if !(1..=512).contains(&width) || !(1..=512).contains(&height) {
            return None;
        }
        Some(Metadata {
            width,
            height,
            hotspot: (
                info.xHotspot.min(width) as f32 / width as f32,
                info.yHotspot.min(height) as f32 / height as f32,
            ),
        })
    }
}

/// Draw the cursor onto black and white *memory* surfaces. The difference recovers
/// coverage for both ARGB cursors and legacy AND/XOR masks, without reading the desktop.
fn rasterize(h: HCURSOR, meta: Metadata) -> Option<Image> {
    let Metadata {
        width,
        height,
        hotspot,
    } = meta;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -2 * height as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let n = (width * height) as usize;
    let mut buf = vec![0u32; n * 2];
    buf[n..].fill(0x00ffffff);
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return None;
        }
        let mut bits = null_mut();
        let dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if dib.is_null() {
            DeleteDC(dc);
            return None;
        }
        let prev = SelectObject(dc, dib);
        copy_nonoverlapping(buf.as_ptr(), bits.cast(), buf.len());
        let ok = [0, height].into_iter().all(|y| {
            DrawIconEx(
                dc,
                0,
                y as i32,
                h,
                width as i32,
                height as i32,
                0,
                null_mut(),
                DI_NORMAL | DI_NOMIRROR,
            ) != 0
        });
        GdiFlush();
        copy_nonoverlapping(bits.cast(), buf.as_mut_ptr(), buf.len());
        SelectObject(dc, prev);
        DeleteObject(dib);
        DeleteDC(dc);
        if !ok {
            return None;
        }
    }

    let mut invert = false;
    for i in 0..n {
        let on_black = buf[i] & 0x00ff_ffff;
        let on_white = buf[i + n] & 0x00ff_ffff;
        if on_white == 0 && on_black == 0x00ff_ffff {
            // A destination-inverting monochrome cursor cannot be represented by
            // alpha alone. Give that shape a contrasting one-pixel outline.
            invert = true;
            buf[i] = 0xff151515;
        } else {
            let alpha = 255 - (on_white & 255).saturating_sub(on_black & 255);
            buf[i] = (alpha << 24) | on_black;
        }
    }
    buf.truncate(n);
    buf.shrink_to_fit();
    if !buf.iter().any(|p| p >> 24 != 0) {
        return None;
    }
    if invert {
        let w = width as usize;
        for i in 0..n {
            if buf[i] != 0xff151515 {
                continue;
            }
            for j in [i.wrapping_sub(w), i + w, i.wrapping_sub(1), i + 1] {
                if j < n && (j % w).abs_diff(i % w) <= 1 && buf[j] == 0 {
                    buf[j] = 0xffffffff;
                }
            }
        }
    }
    Some(Image {
        width,
        height,
        pixels: buf,
        hotspot,
    })
}

fn word(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn dword(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Ensure native decoding is bounded by the dimensions we selected in ICONDIR.
/// CUR images use either PNG's big-endian IHDR or a DIB with a second mask.
fn validate_payload(bytes: &[u8], w: u32, h: u32) -> Option<()> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return (bytes.len() >= 33
            && bytes.get(8..16)? == b"\0\0\0\rIHDR"
            && bytes.get(16..20)? == w.to_be_bytes()
            && bytes.get(20..24)? == h.to_be_bytes())
        .then_some(());
    }
    let header = dword(bytes, 0)?;
    let (width, height, planes, depth) = match header {
        12 => (
            word(bytes, 4)? as u32,
            word(bytes, 6)? as u32,
            word(bytes, 8)?,
            word(bytes, 10)?,
        ),
        40 | 52 | 56 | 108 | 124 => (
            dword(bytes, 4)? as u32,
            dword(bytes, 8)? as u32,
            word(bytes, 12)?,
            word(bytes, 14)?,
        ),
        _ => return None,
    };
    if width != w
        || (height != h * 2 && !(height == h && depth == 32))
        || planes != 1
        || !matches!(depth, 1 | 4 | 8 | 16 | 24 | 32)
    {
        return None;
    }
    let row = (w * depth as u32).div_ceil(32) * 4;
    (bytes.len() >= header + (row * h) as usize).then_some(())
}

fn decode_cur(bytes: &[u8], desired: u32) -> Option<Image> {
    if word(bytes, 0)? != 0 {
        return None;
    }
    let kind = word(bytes, 2)?;
    if !matches!(kind, 1 | 2) {
        return None;
    }
    let count = word(bytes, 4)? as usize;
    let entries = bytes.get(6..6 + 16 * count)?;
    let size = |v: u8| if v == 0 { 256 } else { v as u32 };
    // Smallest image covering the target, or the largest available original.
    let e = entries.as_chunks::<16>().0.iter().min_by_key(|entry| {
        let w = size(entry[0]);
        if w >= desired { w } else { 512 - w }
    })?;
    let (width, height) = (size(e[0]), size(e[1]));
    let (len, offset) = (dword(e, 8)?, dword(e, 12)?);
    let data = bytes.get(offset..offset.checked_add(len)?)?;
    if offset < 6 + entries.len() || !(16..=4 * 1024 * 1024).contains(&len) {
        return None;
    }
    validate_payload(data, width, height)?;
    let (x, y) = if kind == 2 {
        (
            (word(e, 4)? as u32).min(width - 1),
            (word(e, 6)? as u32).min(height - 1),
        )
    } else {
        (width / 2, height / 2)
    };
    // RT_CURSOR adds two WORDs for the hotspot, and must be DWORD aligned.
    let mut resource = vec![0u32; 1 + len.div_ceil(4)];
    resource[0] = x | y << 16;
    let h = unsafe {
        copy_nonoverlapping(data.as_ptr(), resource.as_mut_ptr().add(1).cast(), len);
        CreateIconFromResourceEx(
            resource.as_ptr().cast(),
            (len + 4) as u32,
            0,
            0x30000,
            width as i32,
            height as i32,
            0,
        )
    };
    if h.is_null() {
        return None;
    }
    let image = rasterize(
        h,
        Metadata {
            width,
            height,
            hotspot: (x as f32 / width as f32, y as f32 / height as f32),
        },
    );
    unsafe {
        DestroyCursor(h);
    }
    image
}

fn chunks(mut bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = dword(bytes, 4)?;
        let id = bytes.get(..4)?;
        let data = bytes.get(8..8 + size)?;
        bytes = bytes.get(8 + size + (size & 1)..).unwrap_or_default();
        Some((id, data))
    })
}

type Decoded = (Vec<Image>, Vec<(u64, usize)>);

fn decode(bytes: &[u8], desired: u32) -> Option<Decoded> {
    if !bytes.starts_with(b"RIFF") {
        return Some((vec![decode_cur(bytes, desired)?], vec![]));
    }
    if bytes.get(8..12)? != b"ACON" {
        return None;
    }
    let body = bytes.get(12..8 + dword(bytes, 4)?)?;
    let (mut header, mut seq, mut rates, mut icons) = (None, None, None, None);
    for (tag, chunk) in chunks(body) {
        match tag {
            b"anih" => header = Some(chunk),
            b"seq " => seq = Some(chunk),
            b"rate" => rates = Some(chunk),
            b"LIST" if chunk.starts_with(b"fram") => icons = Some(&chunk[4..]),
            _ => {}
        }
    }
    let header = header?;
    let (n, steps, base) = (dword(header, 4)?, dword(header, 8)?, dword(header, 28)?);
    if !(1..=MAX_FRAMES).contains(&n) || !(1..=1024).contains(&steps) {
        return None;
    }
    let mut frames = Vec::with_capacity(n);
    let mut decoded = 0;
    for (tag, data) in chunks(icons?) {
        if tag != b"icon" {
            continue;
        }
        let image = decode_cur(data, desired)?;
        decoded += image.pixels.len() * 4;
        if decoded > MAX_DECODED {
            return None;
        }
        frames.push(image);
        if frames.len() == n {
            break;
        }
    }
    if frames.len() != n {
        return None;
    }
    let mut timeline = Vec::with_capacity(steps);
    let mut total = 0;
    for i in 0..steps {
        let index = match seq {
            Some(items) => dword(items, i * 4)?,
            None => i % n,
        };
        if index >= n {
            return None;
        }
        total += rates.and_then(|r| dword(r, i * 4)).unwrap_or(base).max(1) as u64;
        timeline.push((total, index));
    }
    Some((frames, timeline))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_cursor_is_scaled_at_most_once() {
        for edge in [32, 40, 48, 64] {
            let target = (edge, edge);
            assert_eq!(monitor_size((32, 32), (32, 32), target), target);
            assert_eq!(monitor_size(target, (32, 32), target), target);
            assert_eq!(monitor_size((96, 64), (32, 32), target), (96, 64));
        }
        assert_eq!(monitor_size((64, 64), (64, 64), (32, 32)), (32, 32));
        assert_eq!(monitor_size((32, 32), (32, 32), (0, 0)), (32, 32));
    }

    #[test]
    fn rejects_incomplete_and_truncated_data() {
        for bytes in [
            b"".as_slice(),
            b"RIFF\xff\xff\xff\xffACON",
            b"\0\0\x02\x00\xff\xff",
            b"RIFF\x10\0\0\0ACONanih\xff\xff\xff\xff0000",
        ] {
            assert!(decode(bytes, 128).is_none());
        }
        let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..]);
        png.extend(32_u32.to_be_bytes());
        png.extend(128_u32.to_be_bytes());
        png.resize(33, 0);
        assert!(validate_payload(&png, 32, 128).is_some());
        assert!(validate_payload(&png, 32, 32).is_none());
    }

    #[test]
    fn custom_cursor_colors_and_local_only_paths() {
        let image = |color| Image {
            width: 2,
            height: 1,
            pixels: vec![0, color],
            hotspot: (0., 0.),
        };
        assert!(image(0xfff0f0f0).similar_scheme(&image(0xffe6e6e6)));
        assert!(!image(0xff00acea).similar_scheme(&image(0xffffffff)));
        for path in [
            r"relative.svg",
            r"\\example.invalid\test\a.cur",
            "//example.invalid/test/a.cur",
            r"\\?\UNC\example.invalid\test\a.svg",
        ] {
            assert!(local_file(Path::new(path), 8192).is_none());
        }
    }

    #[test]
    fn application_defined_cursor_preserves_pixels_and_hotspot() {
        // Build a private Win32 cursor in memory. Do not install it or move
        // the desktop pointer. Only the test owns and destroys this HCURSOR.
        let mut bgra = [0xff12c58fu32; 32 * 32];
        for row in bgra.as_chunks_mut::<32>().0 {
            row[..6].fill(0);
        }
        let mask = [0u8; 32 * 4];
        let cursor = unsafe {
            let info = ICONINFO {
                fIcon: 0,
                xHotspot: 11,
                yHotspot: 7,
                hbmMask: CreateBitmap(32, 32, 1, 1, mask.as_ptr().cast()),
                hbmColor: CreateBitmap(32, 32, 1, 32, bgra.as_ptr().cast()),
            };
            assert!(!info.hbmMask.is_null() && !info.hbmColor.is_null());
            let h = CreateIconIndirect(&info);
            DeleteObject(info.hbmMask);
            DeleteObject(info.hbmColor);
            h
        };
        assert!(!cursor.is_null());
        let role = role_for(cursor);
        let art = Artwork::load(cursor, role, &Settings::default());
        unsafe {
            DestroyCursor(cursor);
        }
        assert_eq!(role, None);
        let art = art.unwrap();
        assert_eq!((art.width, art.height), (32, 32));
        let image = &art.frames[0];
        assert_eq!(image.hotspot, (11. / 32., 7. / 32.));
        assert_eq!(image.pixels[0], 0);
        assert_eq!(image.pixels[16], 0xff12c58f);
    }

    #[test]
    fn inspect_local_windows_cursors() {
        let root = std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .unwrap()
            .join("Cursors");
        if !root.join("aero_arrow.cur").exists() {
            return;
        }
        let arrow = std::fs::read(root.join("aero_arrow.cur")).unwrap();
        // Windows releases can ship different sizes in the same named scheme.
        let count = word(&arrow, 4).unwrap() as usize;
        let mut available = (0..count)
            .map(|i| match arrow[6 + 16 * i] {
                0 => 256,
                width => u32::from(width),
            })
            .collect::<Vec<_>>();
        available.sort_unstable();
        for desired in [32, 48, 64, 96, 128, 256] {
            let image = decode_cur(&arrow, desired).unwrap();
            let expected = available
                .iter()
                .find(|&&w| w >= desired)
                .or(available.last())
                .unwrap();
            assert_eq!(image.width, *expected);
            assert!(image.pixels.contains(&0));
            assert!(image.pixels.iter().any(|&c| c >> 24 == 255));
            assert!(image.pixels.iter().any(|&c| c >> 24 > 0 && c >> 24 < 255));
        }
        if let Ok(ani) = std::fs::read(root.join("aero_working.ani")) {
            let (frames, steps) = decode(&ani, 128).unwrap();
            assert!(frames.len() > 1 && steps.len() > 1);
            assert_ne!(frames[0].pixels, frames[1].pixels);
            let art = Artwork {
                width: 32,
                height: 32,
                frames,
                steps,
            };
            assert_eq!(art.frame_index(0), art.steps[0].1);
            assert_eq!(
                art.frame_index((art.steps[0].0 * 1000).div_ceil(60)),
                art.steps[1].1
            );
        }
    }

    #[test]
    fn stock_resource_can_restore_empty_masks() {
        for role in [2, 3] {
            let img = stock_image(role, 128).expect("Windows text/precision cursor");
            assert!(img.pixels.iter().any(|p| p >> 24 > 0));
            assert!(img.pixels.iter().any(|p| p >> 24 == 0));
        }
        assert!(stock_image(0, 128).is_none());
    }

    #[test]
    fn standard_system_cursor_handles_are_borrowed() {
        for role in [0, 1, 2, 3, 5] {
            let handle = role_handle(role);
            assert!(!handle.is_null());
            assert_eq!(role_handle(role_for(handle).unwrap()), handle);
            let a = Artwork::load(handle, Some(role), &Settings::default()).unwrap();
            assert!(a.width >= 1 && a.height >= 1 && !a.frames.is_empty());
            assert_eq!(handle, role_handle(role));
        }
    }

    #[test]
    #[ignore = "checks only the stock Aero files installed on the current system"]
    fn installed_aero_scheme() {
        let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("Cursors");
        let mut total = 0;
        for item in std::fs::read_dir(dir).unwrap().flatten() {
            let file = item.file_name().to_string_lossy().to_lowercase();
            if !file.starts_with("aero_") || !(file.ends_with(".cur") || file.ends_with(".ani")) {
                continue;
            }
            let bytes = local_file(&item.path(), 16 * 1024 * 1024).unwrap();
            for desired in [64, 128, 256] {
                let (frames, steps) =
                    decode(&bytes, desired).unwrap_or_else(|| panic!("{file} {desired}"));
                assert!(!frames.is_empty());
                if file.ends_with(".ani") {
                    assert!(!steps.is_empty());
                }
            }
            total += 1;
        }
        println!("tested {total} installed Aero cursors at three target sizes");
        assert!(total > 0);
    }

    #[test]
    #[ignore = "checks the active arrow without changing the cursor or logging file names"]
    fn cursor_profile() {
        let h = role_handle(0);
        let meta = metadata(h).unwrap();
        let current = rasterize(h, meta);
        println!(
            "arrow {}x{} hotspot={:?}, live pixels={}",
            meta.width,
            meta.height,
            meta.hotspot,
            current.is_some()
        );
        let original = user_string(r"Control Panel\Cursors", "Arrow")
            .and_then(|p| local_file(Path::new(&p), 16 * 1024 * 1024));
        for scale in [4, 8] {
            let mut cfg = Settings::default();
            cfg.tuning.scale_tenths = scale * 10;
            let art = Artwork::load(h, Some(0), &cfg).unwrap();
            let image = &art.frames[0];
            let native = original
                .as_deref()
                .and_then(|bytes| decode(bytes, meta.width * scale))
                .is_some_and(|(frames, _)| frames[0].pixels == image.pixels);
            println!(
                "{scale}x selected {}x{} hotspot={:?} native pixels={native}",
                image.width, image.height, image.hotspot
            );
            assert!(image.pixels.iter().any(|&p| p >> 24 > 0));
            if let Some(current) = &current
                && art.frames.len() == 1
                && native
                && image.width > current.width
            {
                assert!(current.similar_scheme(image));
            } else if current.is_none() {
                let desired = meta.width * scale;
                let (mut frames, _) = decode(original.as_deref().unwrap(), desired).unwrap();
                let expected = if frames.len() == 1 {
                    mask::resample(frames.pop().unwrap(), desired)
                } else {
                    frames.remove(0)
                };
                assert_eq!(image.hotspot, expected.hotspot);
                assert!(image.pixels == expected.pixels);
            }
        }
    }
}
