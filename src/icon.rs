//! The app's icon: a small flag on a pole, drawn in code at any size.
//!
//! Windows notification area icons are one colour matching the taskbar, so
//! there are light and dark versions. Linux panels vary too much to guess, so
//! there (and for the file icon) the flag is light with a dark outline.
//!
//! `build.rs` includes this file too, to put the icon into the Windows
//! executable, so it must not depend on anything else in the crate.

/// Every style is used somewhere, but not on every platform.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// Dark glyph for a light taskbar.
    Dark,
    /// Light glyph for a dark taskbar.
    Light,
    /// Light glyph with a dark outline, readable on any background.
    Outlined,
}

/// The drawing is laid out on a 32 by 32 grid and scaled to `size`.
const GRID: f32 = 32.0;

/// RGBA pixels, row by row, `size` by `size`.
pub fn rgba(style: Style, size: u32) -> Vec<u8> {
    let n = size as i32;
    let coverage = shape(size);
    let (fill, edge) = match style {
        Style::Dark => ([0x1f, 0x1f, 0x1f], None),
        Style::Light => ([0xf3, 0xf3, 0xf3], None),
        Style::Outlined => ([0xf3, 0xf3, 0xf3], Some([0x20, 0x20, 0x20])),
    };
    let at = |x: i32, y: i32| if x < 0 || y < 0 || x >= n || y >= n { 0.0 } else { coverage[(y * n + x) as usize] };
    // The outline is a pixel wide at 32 px and grows with the icon.
    let reach = (size as f32 / GRID).round().max(1.0) as i32;
    let mut px = vec![0u8; (size * size * 4) as usize];
    for y in 0..n {
        for x in 0..n {
            let i = ((y * n + x) * 4) as usize;
            let a = at(x, y);
            let near = edge.is_some() && (-reach..=reach).any(|dy| (-reach..=reach).any(|dx| at(x + dx, y + dy) > 0.5));
            match edge {
                // Blend the fill over the outline so the edge stays smooth.
                Some(e) if near => {
                    for c in 0..3 {
                        px[i + c] = (fill[c] as f32 * a + e[c] as f32 * (1.0 - a)) as u8;
                    }
                    px[i + 3] = (255.0 * a + 224.0 * (1.0 - a)) as u8;
                }
                _ if a > 0.0 => {
                    px[i..i + 3].copy_from_slice(&fill);
                    px[i + 3] = (a * 255.0).round() as u8;
                }
                _ => {}
            }
        }
    }
    px
}

/// How much of each pixel the flag covers, 0 to 1, from 4x4 samples per pixel.
fn shape(size: u32) -> Vec<f32> {
    let n = size as usize;
    let scale = GRID / size as f32;
    let inside = |gx: f32, gy: f32| {
        let pole = (6.0..8.0).contains(&gx) && (3.0..30.0).contains(&gy);
        let t = (gx - 8.0) / 19.0;
        let wave = (t * std::f32::consts::PI * 1.6).sin() * 1.6;
        let cloth = (8.0..28.0).contains(&gx) && gy >= 4.0 + wave && gy < 18.0 + wave;
        pole || cloth
    };
    let mut c = vec![0f32; n * n];
    for y in 0..n {
        for x in 0..n {
            let mut hits = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let gx = (x as f32 + (sx as f32 + 0.5) / 4.0) * scale;
                    let gy = (y as f32 + (sy as f32 + 0.5) / 4.0) * scale;
                    hits += inside(gx, gy) as u32;
                }
            }
            c[y * n + x] = hits as f32 / 16.0;
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_differ_only_where_expected() {
        for size in [16, 20, 24, 32, 48, 64] {
            let (d, l, o) = (rgba(Style::Dark, size), rgba(Style::Light, size), rgba(Style::Outlined, size));
            assert_eq!(d.len(), (size * size * 4) as usize);
            let alpha = |v: &[u8]| v.chunks(4).filter(|p| p[3] > 0).count();
            assert_eq!(alpha(&d), alpha(&l));
            assert!(alpha(&o) > alpha(&l), "outline adds pixels around the shape at {size}");
            // The flag fills a fair part of the icon at every size.
            assert!(alpha(&d) * 5 > (size * size) as usize, "{size}");
        }
    }
}
