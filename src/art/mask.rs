//! A small monochrome pointer often contains two antialiased masks, the ink
//! and the contrasting border. Reconstruct both at the destination resolution.
//! Keep colored art, animated art and native high-resolution frames untouched.
use super::Image;

fn light_foreground(image: &Image) -> Option<bool> {
    let mut solid = 0;
    let mut extremes = 0;
    let (mut darkest, mut lightest, mut sum) = (255, 0, 0u64);
    for &p in &image.pixels {
        let a = p >> 24;
        let value = p & 255;
        if a > 8 && (value.abs_diff(p >> 8 & 255) > 2 || value.abs_diff(p >> 16 & 255) > 2) {
            return None;
        }
        if a >= 240 {
            solid += 1;
            sum += u64::from(value);
            darkest = darkest.min(value);
            lightest = lightest.max(value);
            if !(32..=215).contains(&value) {
                extremes += 1;
            }
        }
    }
    (solid >= 4 && 5 * extremes >= 3 * solid && darkest <= 15 && lightest >= 235)
        .then_some(sum > solid * 128)
}

// Positive cubic B-spline weights smooth stair steps before reconstructing
// coverage. Clamp the end samples, including on a 1px-wide image.
fn samples(src: u32, dst: u32) -> Vec<[(usize, f32); 4]> {
    (0..dst)
        .map(|i| {
            let pos = (i as f32 + 0.5) * src as f32 / dst as f32 - 0.5;
            let ix = pos.floor() as i32;
            let t = pos - ix as f32;
            let u = 1. - t;
            let weights = [
                u * u * u / 6.,
                (4. - 6. * t * t + 3. * t * t * t) / 6.,
                (4. - 6. * u * u + 3. * u * u * u) / 6.,
                t * t * t / 6.,
            ];
            std::array::from_fn(|k| {
                (
                    (ix + k as i32 - 1).clamp(0, src as i32 - 1) as usize,
                    weights[k],
                )
            })
        })
        .collect()
}

pub fn resample(image: Image, desired: u32) -> Image {
    // Cache misses only, with at most 256 KiB of output per monochrome frame.
    let span = image.width.max(image.height);
    let scale = (desired as f32 / image.width as f32).min(256. / span as f32);
    if scale < 1.5 {
        return image;
    }
    let Some(light_ink) = light_foreground(&image) else {
        return image;
    };
    let width = (image.width as f32 * scale).round() as u32;
    let height = (image.height as f32 * scale).round() as u32;
    let x = samples(image.width, width);
    let y = samples(image.height, height);
    let mut pixels = Vec::with_capacity((width * height) as usize);
    let contrast = (1. + 0.85 * scale).min(5.0);
    let edge = |level: f32| ((level - 0.5) * contrast + 0.5).clamp(0., 1.);
    for row in &y {
        for col in &x {
            let (mut alpha, mut light) = (0., 0.);
            for &(j, wy) in row {
                for &(i, wx) in col {
                    let p = image.pixels[j * image.width as usize + i];
                    alpha += (p >> 24) as f32 * wx * wy;
                    light += (p & 255) as f32 * wx * wy;
                }
            }
            let a = (alpha / 255.).clamp(0., 1.);
            let dark = ((alpha - light) / 255.).clamp(0., 1.);
            // Preserve faint dark shadows under the high-contrast edge.
            let coverage = edge(a);
            let shadow = (1. - coverage) * dark * 0.65;
            let a = ((coverage + shadow) * 255.).round() as u32;
            let white = if light_ink {
                edge(light / 255.).min(coverage)
            } else {
                (coverage - edge(dark)).max(0.)
            };
            let gray = (white * 255.).round() as u32;
            pixels.push((a << 24) | (gray * 0x010101));
        }
    }
    Image {
        width,
        height,
        pixels,
        hotspot: image.hotspot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_mask_scaling_preserves_edges_color_and_hotspot() {
        let art = |color| Image {
            width: 4,
            height: 4,
            pixels: [0, 0xffffffff, color, 0].repeat(4),
            hotspot: (0.5, 0.75),
        };
        let gray = resample(art(0xff000000), 16);
        assert_eq!((gray.width, gray.height), (16, 16));
        assert_eq!(gray.hotspot, (0.5, 0.75));
        assert_eq!(gray.pixels[0], 0);
        assert_eq!(gray.pixels[6], 0xffffffff);
        assert_eq!(gray.pixels[10], 0xff000000);
        assert!(gray.pixels.iter().all(|&p| p & 255 <= p >> 24));
        let color = art(0xffed1258);
        assert_eq!(resample(art(0xffed1258), 32).pixels, color.pixels);
        assert_eq!(resample(art(0xff000000), 1024).width, 256);
        assert_eq!(resample(art(0xff000000), 4).width, 4);
    }
}
