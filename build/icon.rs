//! The program and tray share a small, original multi-resolution 32-bit icon.
//! Rasterize its simple geometry at build time so no image decoder is needed.
fn inside(x: f32, y: f32, vertices: &[(f32, f32)]) -> bool {
    let mut hit = false;
    let mut a = vertices[vertices.len() - 1];
    for &b in vertices {
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            hit = !hit;
        }
        a = b;
    }
    hit
}

fn color(x: f32, y: f32) -> Option<[f32; 3]> {
    let dx = (x - 32.).abs().max(17.) - 17.;
    let dy = (y - 32.).abs().max(17.) - 17.;
    if dx * dx + dy * dy > 14. * 14. {
        return None;
    }
    let arrow = [
        (15., 13.),
        (47., 32.),
        (34., 35.),
        (42., 48.),
        (35., 52.),
        (27., 39.),
        (19., 49.),
    ];
    if inside(x, y, &arrow) {
        return Some([255., 255., 255.]);
    }
    let r = (x - 25.).hypot(y - 35.);
    if x > 33. && y < 26. && ((r - 21.).abs() < 1.7 || (r - 28.).abs() < 1.7) {
        return Some([128., 250., 234.]);
    }
    let t = (y + 0.3 * x) / 83.;
    Some([47. - 18. * t, 151. - 69. * t, 246. - 32. * t])
}

fn frame(n: u32) -> Vec<u8> {
    let stride = n.div_ceil(32) * 4;
    let length = n * n * 4 + stride * n;
    let mut buf = Vec::new();
    for v in [40, n, 2 * n, 1 | (32 << 16), 0, length, 0, 0, 0, 0] {
        buf.extend(v.to_le_bytes());
    }
    for y in (0..n).rev() {
        for x in 0..n {
            let mut sum = [0_f32; 3];
            let mut count = 0;
            for i in 0..4 {
                for j in 0..4 {
                    let pos = |pixel: u32, offset: u32| {
                        (pixel as f32 + (offset as f32 + 0.5) / 4.) * 64. / n as f32
                    };
                    if let Some(rgb) = color(pos(x, i), pos(y, j)) {
                        count += 1;
                        for c in 0..3 {
                            sum[c] += rgb[c];
                        }
                    }
                }
            }
            for v in sum.into_iter().rev() {
                buf.push((v / count.max(1) as f32).round() as u8);
            }
            buf.push((count * 255 / 16) as u8);
        }
    }
    buf.resize(40 + length as usize, 0);
    buf
}

pub fn bytes() -> Vec<u8> {
    let sizes = [16u32, 20, 24, 32, 40, 48, 64];
    let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut images = vec![];
    for size in sizes {
        let data = frame(size);
        ico.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        ico.extend((data.len() as u32).to_le_bytes());
        let offset = 6 + sizes.len() * 16 + images.len();
        ico.extend((offset as u32).to_le_bytes());
        images.extend(data);
    }
    ico.extend(images);
    ico
}
