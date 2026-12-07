//! The tray icon: a small flag on a pole.
//!
//! Windows tray icons are a single colour matching the taskbar, so there are
//! light and dark versions. Linux panels vary too much to guess, so there the
//! flag is light with a dark outline, which reads on any panel colour.

pub const SIZE: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    /// Dark glyph for a light taskbar.
    #[cfg_attr(not(windows), allow(dead_code))]
    Dark,
    /// Light glyph for a dark taskbar.
    #[cfg_attr(not(windows), allow(dead_code))]
    Light,
    /// Light glyph with a dark outline.
    #[cfg_attr(windows, allow(dead_code))]
    Outlined,
}

/// RGBA pixels, row by row.
pub fn rgba(style: Style) -> Vec<u8> {
    let coverage = shape();
    let (fill, edge) = match style {
        Style::Dark => ([0x1f, 0x1f, 0x1f], None),
        Style::Light => ([0xf3, 0xf3, 0xf3], None),
        Style::Outlined => ([0xf3, 0xf3, 0xf3], Some([0x20, 0x20, 0x20])),
    };
    let n = SIZE as i32;
    let at = |x: i32, y: i32| if x < 0 || y < 0 || x >= n || y >= n { 0.0 } else { coverage[(y * n + x) as usize] };
    let mut px = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..n {
        for x in 0..n {
            let a = at(x, y);
            let i = ((y * n + x) * 4) as usize;
            if a > 0.0 {
                px[i..i + 3].copy_from_slice(&fill);
                px[i + 3] = (a * 255.0) as u8;
            } else if let Some(edge) = edge {
                // Outline: empty pixels next to the shape.
                let near =
                    (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy))).any(|(dx, dy)| at(x + dx, y + dy) > 0.5);
                if near {
                    px[i..i + 3].copy_from_slice(&edge);
                    px[i + 3] = 0xe0;
                }
            }
        }
    }
    px
}

/// How much of each pixel the flag covers, 0 to 1.
fn shape() -> Vec<f32> {
    let n = SIZE as usize;
    let mut c = vec![0f32; n * n];
    let mut put = |x: usize, y: usize, a: f32| {
        if x < n && y < n {
            c[y * n + x] = c[y * n + x].max(a.clamp(0.0, 1.0));
        }
    };
    // Pole.
    for y in 3..30 {
        put(6, y, 1.0);
        put(7, y, 1.0);
    }
    // Cloth with a gentle wave, anti-aliased along its top and bottom edges.
    for x in 8..28 {
        let t = (x - 8) as f32 / 19.0;
        let wave = (t * std::f32::consts::PI * 1.6).sin() * 1.6;
        let (top, bottom) = (4.0 + wave, 18.0 + wave);
        for y in 2..22 {
            let yf = y as f32 + 0.5;
            put(x, y, (yf - top + 0.5).min(bottom - yf + 0.5));
        }
    }
    c
}

/// The style that suits the taskbar right now.
pub fn current() -> Style {
    #[cfg(windows)]
    {
        if taskbar_is_light() { Style::Dark } else { Style::Light }
    }
    #[cfg(not(windows))]
    {
        Style::Outlined
    }
}

#[cfg(windows)]
pub const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

#[cfg(windows)]
fn taskbar_is_light() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut v = 0u32;
    let mut len = 4u32;
    // SAFETY: strings are NUL-terminated; v is a 4-byte buffer.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w(PERSONALIZE_KEY).as_ptr(),
            w("SystemUsesLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut v as *mut u32).cast(),
            &mut len,
        ) == 0
    };
    ok && v == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_differ_only_where_expected() {
        let (d, l, o) = (rgba(Style::Dark), rgba(Style::Light), rgba(Style::Outlined));
        assert_eq!(d.len(), (SIZE * SIZE * 4) as usize);
        let alpha = |v: &[u8]| v.chunks(4).filter(|p| p[3] > 0).count();
        assert_eq!(alpha(&d), alpha(&l));
        assert!(alpha(&o) > alpha(&l), "outline adds pixels around the shape");
    }
}
