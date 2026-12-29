// The usage tray icon ("tray_icon": "usage"): the week's percent of one account as a number on a rounded square in the
// colour of the forecast (crate::pace::icon_color) and of the look. The number is real text: Bold Bahnschrift through GDI
// (Segoe UI when Bahnschrift is missing), the largest size whose ink fits inside the square, centred on its ink.
// Below 24 px it is drawn without smoothing, so every pixel is the number or the background; from 24 px it is smoothed.
// Pure functions up to `icon_handle`, which turns the pixels into an HICON.
use crate::config::Look;
use crate::draw::{Font, INK, YELLOW};
use crate::ffi::*;
use crate::pace::IconColor;
use std::ffi::c_void;
use std::ptr::null_mut;

/// The sizes Windows asks for at 100, 125, 150 and 200 % (SM_CXSMICON).
pub const SIZES: [i32; 4] = [16, 20, 24, 32];

/// The font of the number and its stand-in when it is not installed.
pub const FACE: &str = "Bahnschrift";
pub const FACE_FALLBACK: &str = "Segoe UI";

/// The colours of the icon: the square and the number on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    pub square: u32,
    pub number: u32,
}

/// The colours of a level in a look. The same state has the same colour as in the window: yellow while nothing is wrong,
/// orange, red, grey for an old reading. In the Bold look the first two are the panel and its inverted card, which
/// depend on a light or dark taskbar. A light square has a dark number and a dark one a light number, so the levels
/// differ in brightness too.
pub fn paint(c: IconColor, look: Look, light_taskbar: bool) -> Paint {
    let yellow = Paint { square: YELLOW, number: INK };
    let ink = Paint { square: INK, number: YELLOW };
    let white_on = |square: u32| Paint { square, number: 0xFF_FF_FF };
    match (c, look == Look::Bold) {
        (IconColor::Green, false) => yellow,
        (IconColor::Orange, false) => white_on(0xB0_51_00),
        (IconColor::Green, true) => {
            if light_taskbar {
                yellow
            } else {
                ink
            }
        }
        (IconColor::Orange, true) => {
            if light_taskbar {
                ink
            } else {
                yellow
            }
        }
        (IconColor::Red, _) => white_on(0xC6_28_28),
        (IconColor::Gray, _) => white_on(0x71_75_7B),
    }
}

/// The number the icon shows: the percent as the window writes it, without its decimal (99.6 is not 100 before it is
/// used up; 94.96 reads "95.0%" in the window and 95 here), 0 to 100.
pub fn icon_text(percent: Option<f64>) -> Option<String> {
    percent.filter(|p| p.is_finite()).map(|p| (crate::pace::shown_share(p).clamp(0.0, 100.0).floor() as i64).to_string())
}

/// The face for the number: Bahnschrift when it is installed, otherwise Segoe UI.
pub fn pick_face(bahnschrift_installed: bool) -> &'static str {
    if bahnschrift_installed {
        FACE
    } else {
        FACE_FALLBACK
    }
}

static FACE_OF_RUN: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The face of this run, looked up once.
pub fn icon_face() -> &'static str {
    FACE_OF_RUN.get_or_init(|| pick_face(font_installed(FACE)))
}

/// Smoothed edges from 24 px up; below, the number is drawn without smoothing (sharp, no half-tone pixel).
pub fn smooth(size: i32) -> bool {
    size >= 24
}

fn radius(s: i32) -> f32 {
    (s as f32 * 0.22).max(2.0)
}

/// Signed distance of the pixel centre (x, y) to the rounded square of size `s` (negative inside).
fn distance(s: i32, x: i32, y: i32) -> f32 {
    let r = radius(s);
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let (cx, cy) = (px.clamp(r, s as f32 - r), py.clamp(r, s as f32 - r));
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r
}

/// The number as coverage (0 to 255 per pixel, row by row) in an icon of `size` px and the font height used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Number {
    pub coverage: Vec<u8>,
    pub font_height: i32,
    pub face: &'static str,
}

/// Ink of `text` in `face` (Bold) `height` px high: coverage in a canvas of `c` × `c` px with the text centred, the
/// box of the ink (left, top, right, bottom, exclusive) and the advance width of the text. None when GDI fails or
/// nothing is drawn.
type Ink = (Vec<u8>, (i32, i32, i32, i32), i32);
fn ink(text: &str, face: &str, height: i32, smooth: bool, c: i32) -> Option<Ink> {
    let canvas = crate::draw::Canvas::new(c, c)?;
    let name = ws(face);
    let quality = if smooth { ANTIALIASED_QUALITY } else { NONANTIALIASED_QUALITY };
    // SAFETY: the font is selected into the canvas only while drawing and the old font goes back before it is deleted
    let font = Font(unsafe {
        CreateFontW(-height.max(1), 0, 0, 0, FW_BOLD, 0, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, quality, DEFAULT_PITCH, name.as_ptr())
    });
    if font.0 == 0 {
        return None;
    }
    let t: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    unsafe {
        let old = SelectObject(canvas.dc, font.0);
        GetTextExtentPoint32W(canvas.dc, t.as_ptr(), t.len() as i32, &mut size);
        SetBkMode(canvas.dc, TRANSPARENT);
        SetTextColor(canvas.dc, 0x00FF_FFFF);
        let mut r = RECT { left: 0, top: 0, right: c, bottom: c };
        DrawTextW(canvas.dc, t.as_ptr(), t.len() as i32, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        GdiFlush();
        SelectObject(canvas.dc, old);
    }
    let cov: Vec<u8> = canvas.pixels().iter().map(|p| ((p >> 16) & 0xFF).max((p >> 8) & 0xFF).max(p & 0xFF) as u8).collect();
    let (mut l, mut t0, mut r, mut b) = (c, c, -1, -1);
    for y in 0..c {
        for x in 0..c {
            if cov[(y * c + x) as usize] > 0 {
                l = l.min(x);
                t0 = t0.min(y);
                r = r.max(x);
                b = b.max(y);
            }
        }
    }
    (r >= 0).then_some((cov, (l, t0, r + 1, b + 1), size.cx))
}

/// Whether the size of the number is measured with the side bearings of the text. Bahnschrift: yes (by the ink alone,
/// 100 at 16 px grows a size and its zeros lose their round left side).
/// Segoe UI: no, its wide side bearings shrink 100 at 16 px until the zeros touch; by the ink it stays apart.
pub fn fit_with_bearings(face: &str) -> bool {
    face == FACE
}

/// The number `text` in an icon of `size` px drawn in `face`: the largest Bold font (from 0.88 of the icon down) whose
/// ink (and text with side bearings, see `fit_with_bearings`) is at most `size` - 2 wide and whose ink lies, centred,
/// a full pixel inside the opaque square. None when it is empty or nothing fits.
pub fn number(size: i32, text: &str, face: &'static str) -> Option<Number> {
    if text.is_empty() || size < 8 {
        return None;
    }
    let s = size;
    let c = 3 * s;
    let top = (s as f32 * 0.88).round() as i32;
    let bottom = (s as f32 * 0.4).round().max(5.0) as i32;
    for h in (bottom..=top).rev() {
        let Some((cov, (l, t, r, b), advance)) = ink(text, face, h, smooth(s), c) else { continue };
        let (iw, ih) = (r - l, b - t);
        if (fit_with_bearings(face) && advance > s - 2) || iw > s - 2 || ih > s - 2 {
            continue;
        }
        // centre the ink; a spare pixel goes right and down
        let (ox, oy) = ((s - iw + 1) / 2 - l, (s - ih + 1) / 2 - t);
        let mut out = vec![0u8; (s * s) as usize];
        let mut fits = true;
        for y in t..b {
            for x in l..r {
                let k = cov[(y * c + x) as usize];
                if k == 0 {
                    continue;
                }
                let (dx, dy) = (x + ox, y + oy);
                if distance(s, dx, dy) > -0.5 {
                    fits = false;
                }
                out[(dy * s + dx) as usize] = k;
            }
        }
        if fits {
            return Some(Number { coverage: out, font_height: h, face });
        }
    }
    None
}

/// A dash for "no data": a bar of 45 % of the icon, as thick as a stroke of the number.
fn dash_mask(size: i32) -> Vec<u8> {
    let mut mask = vec![0u8; (size * size) as usize];
    let t = (size / 8).max(2);
    let w = ((size as f32 * 0.45).round() as i32).max(3);
    let (x0, y0) = ((size - w) / 2, (size - t) / 2);
    for y in y0..y0 + t {
        for x in x0..x0 + w {
            mask[(y * size + x) as usize] = 255;
        }
    }
    mask
}

/// Pixels of the icon in `face` (BGRA with straight alpha, 0xAARRGGBB, row by row).
pub fn icon_pixels_in(size: i32, percent: Option<f64>, paint: Paint, face: &'static str) -> Vec<u32> {
    let s = size.clamp(8, 256);
    let cov = icon_text(percent).and_then(|t| number(s, &t, face)).map(|n| n.coverage).unwrap_or_else(|| dash_mask(s));
    let (bg, ink) = (paint.square, paint.number);
    let mut out = vec![0u32; (s * s) as usize];
    for y in 0..s {
        for x in 0..s {
            let a = (0.5 - distance(s, x, y)).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let i = (y * s + x) as usize;
            let k = cov[i] as u32;
            let mix = |sh: u32| ((((bg >> sh) & 0xFF) * (255 - k) + ((ink >> sh) & 0xFF) * k + 127) / 255) << sh;
            out[i] = (((a * 255.0).round() as u32) << 24) | mix(16) | mix(8) | mix(0);
        }
    }
    out
}

/// Pixels of the icon (BGRA with straight alpha, 0xAARRGGBB, row by row): the rounded square in the colour and the
/// percent on it, rounded down; a dash without a percent.
pub fn icon_pixels(size: i32, percent: Option<f64>, paint: Paint) -> Vec<u32> {
    icon_pixels_in(size, percent, paint, icon_face())
}

/// An HICON from the pixels of `icon_pixels` (alpha from the pixels, an empty mask); 0 on a failure.
/// The caller destroys it with DestroyIcon.
pub fn icon_handle(px: &[u32], size: i32) -> HICON {
    if size <= 0 || px.len() != (size * size) as usize {
        return 0;
    }
    // SAFETY: a DIB section of size × size 32-bit pixels gets exactly px.len() values; every bitmap is deleted after
    // CreateIconIndirect, which copies them.
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            bmiColors: [0],
        };
        let mut bits: *mut c_void = null_mut();
        let color = CreateDIBSection(0, &bi, DIB_RGB_COLORS, &mut bits, 0, 0);
        if color == 0 || bits.is_null() {
            if color != 0 {
                DeleteObject(color);
            }
            return 0;
        }
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        GdiFlush();
        let mask_bits = vec![0u8; (((size + 15) / 16) * 2 * size) as usize];
        let mask = CreateBitmap(size, size, 1, 1, mask_bits.as_ptr() as *const c_void);
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let h = if mask != 0 { CreateIconIndirect(&ii) } else { 0 };
        if mask != 0 {
            DeleteObject(mask);
        }
        DeleteObject(color);
        h
    }
}

/// The values on the sheet: one and two digits, every colour, 100 and no data.
pub const SHEET_VALUES: [Option<f64>; 8] = [Some(0.0), Some(7.0), Some(42.0), Some(86.0), Some(91.0), Some(97.0), Some(100.0), None];

/// A sheet to judge the icons by eye (`trayhawk --snapshot-tray-icons <folder>`): one row per level (good, orange, red,
/// old) on a dark and on a light taskbar, first Calm and Classic, then Bold, in columns the sizes 16, 20, 24 and 32 with SHEET_VALUES, enlarged
/// `zoom` times without smoothing, in `face`. Returns the pixels (0xAARRGGBB, opaque) and the size.
pub fn sheet_in(zoom: i32, face: &'static str) -> (Vec<u32>, i32, i32) {
    let zoom = zoom.clamp(1, 8);
    let colors = [IconColor::Green, IconColor::Orange, IconColor::Red, IconColor::Gray];
    let pad = 4;
    let cell = |s: i32| s + 2 * pad;
    let w1: i32 = SIZES.iter().map(|&s| cell(s) * SHEET_VALUES.len() as i32 + pad).sum();
    let row_h = cell(32);
    let rows: Vec<(IconColor, Look)> = [Look::Calm, Look::Bold].into_iter().flat_map(|l| colors.map(|c| (c, l))).collect();
    let h1 = row_h * (rows.len() as i32 * 2);
    let (w, h) = (w1 * zoom, h1 * zoom);
    let mut out = vec![0xFF00_0000u32; (w * h) as usize];
    for (ci, &(c, look)) in rows.iter().enumerate() {
        for (bi, under) in [0x1C1C1Cu32, 0xF3F3F3].into_iter().enumerate() {
            let y0 = (ci as i32 * 2 + bi as i32) * row_h;
            let mut x0 = 0;
            for &s in SIZES.iter() {
                for v in SHEET_VALUES {
                    let px = icon_pixels_in(s, v, paint(c, look, bi == 1), face);
                    for y in 0..cell(32) {
                        for x in 0..cell(s) {
                            let (ix, iy) = (x - pad, y - (row_h - s) / 2);
                            let mut rgb = under;
                            if (0..s).contains(&ix) && (0..s).contains(&iy) {
                                let p = px[(iy * s + ix) as usize];
                                let a = (p >> 24) as f32 / 255.0;
                                let mix = |sh: u32| {
                                    let (fg, bgc) = ((p >> sh) & 0xFF, (under >> sh) & 0xFF);
                                    ((bgc as f32 * (1.0 - a) + fg as f32 * a).round() as u32) << sh
                                };
                                rgb = mix(16) | mix(8) | mix(0);
                            }
                            for dy in 0..zoom {
                                for dx in 0..zoom {
                                    let (ox, oy) = ((x0 + x) * zoom + dx, (y0 + y) * zoom + dy);
                                    out[(oy * w + ox) as usize] = 0xFF00_0000 | rgb;
                                }
                            }
                        }
                    }
                    x0 += cell(s);
                }
                x0 += pad;
            }
        }
    }
    (out, w, h)
}

/// Large icons side by side on a taskbar colour, for the pictures of the README: `size` px each, `gap` px around them.
/// Returns the pixels (0xAARRGGBB, opaque) and the size of the picture.
pub fn row(size: i32, gap: i32, icons: &[(f64, Paint)], under: u32) -> (Vec<u32>, i32, i32) {
    let (w, h) = ((size + gap) * icons.len() as i32 + gap, size + 2 * gap);
    let mut out = vec![0xFF00_0000 | under; (w * h) as usize];
    for (i, &(percent, paint)) in icons.iter().enumerate() {
        let x0 = gap + i as i32 * (size + gap);
        for (k, p) in icon_pixels(size, Some(percent), paint).into_iter().enumerate() {
            let (x, y) = (x0 + k as i32 % size, gap + k as i32 / size);
            out[(y * w + x) as usize] = 0xFF00_0000 | crate::draw::mix(under, p & 0xFF_FFFF, (p >> 24) as f32 / 255.0);
        }
    }
    (out, w, h)
}

/// The sheet in the face of this run.
pub fn sheet(zoom: i32) -> (Vec<u32>, i32, i32) {
    sheet_in(zoom, icon_face())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sizes at 100 to 300 % (16 px steps of 25 %).
    const ALL: [i32; 9] = [16, 20, 24, 28, 32, 36, 40, 44, 48];

    fn faces() -> Vec<&'static str> {
        let mut f = vec![FACE_FALLBACK];
        if font_installed(FACE) {
            f.insert(0, FACE);
        }
        f
    }

    fn ink_box(cov: &[u8], s: i32) -> (i32, i32, i32, i32) {
        let (mut l, mut t, mut r, mut b) = (s, s, -1, -1);
        for y in 0..s {
            for x in 0..s {
                if cov[(y * s + x) as usize] > 0 {
                    (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
                }
            }
        }
        (l, t, r + 1, b + 1)
    }

    #[test]
    fn number_text_is_rounded_down_and_clamped() {
        assert_eq!(icon_text(Some(99.6)).as_deref(), Some("99"));
        assert_eq!(icon_text(Some(100.0)).as_deref(), Some("100"));
        assert_eq!(icon_text(Some(104.2)).as_deref(), Some("100"));
        assert_eq!(icon_text(Some(-1.0)).as_deref(), Some("0"));
        assert_eq!(icon_text(Some(7.9)).as_deref(), Some("7"));
        // the same number as in the window, which writes one decimal
        assert_eq!(icon_text(Some(94.96)).as_deref(), Some("95"));
        assert_eq!(icon_text(Some(94.94)).as_deref(), Some("94"));
        assert_eq!(icon_text(None), None);
        assert_eq!(icon_text(Some(f64::NAN)), None);
    }

    /// WCAG contrast of two colours.
    fn contrast(a: u32, b: u32) -> f64 {
        let l = |c: u32| {
            let f = |sh: u32| {
                let v = ((c >> sh) & 0xFF) as f64 / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(16) + 0.7152 * f(8) + 0.0722 * f(0)
        };
        let (x, y) = (l(a).max(l(b)), l(a).min(l(b)));
        (x + 0.05) / (y + 0.05)
    }

    #[test]
    fn contrast_of_the_number_and_the_square() {
        for look in Look::ALL {
            for c in [IconColor::Green, IconColor::Orange, IconColor::Red, IconColor::Gray] {
                for (light, taskbar) in [(false, 0x1C_1C1C), (true, 0xF3_F3F3)] {
                    let p = paint(c, look, light);
                    assert!(contrast(p.number, p.square) >= 4.5, "{look:?} {c:?}: number {:.2}", contrast(p.number, p.square));
                    // the square or, where it melts into the taskbar, the number itself stands out
                    let seen = contrast(taskbar, p.square).max(contrast(taskbar, p.number));
                    assert!(seen >= 3.0, "{look:?} {c:?} on {taskbar:06X}: {seen:.2}");
                }
            }
        }
        // no two levels look the same
        for look in Look::ALL {
            for light in [false, true] {
                let all = [IconColor::Green, IconColor::Orange, IconColor::Red, IconColor::Gray].map(|c| paint(c, look, light));
                assert!((0..4).all(|i| (i + 1..4).all(|j| all[i] != all[j])));
            }
        }
    }

    #[test]
    fn bahnschrift_or_segoe_ui() {
        assert_eq!(pick_face(true), "Bahnschrift");
        assert_eq!(pick_face(false), "Segoe UI");
        assert_eq!(icon_face(), pick_face(font_installed(FACE)));
        assert!(fit_with_bearings(FACE) && !fit_with_bearings(FACE_FALLBACK));
        assert!(font_installed(FACE_FALLBACK), "Segoe UI is on every Windows 10 and 11");
    }

    #[test]
    fn every_number_fits_centred_and_sharp_in_both_faces_and_all_scales() {
        for face in faces() {
            for &s in &ALL {
                for p in 0..=100 {
                    let text = p.to_string();
                    let n = number(s, &text, face).unwrap_or_else(|| panic!("{p} does not fit into {s} px in {face}"));
                    let (l, t, r, b) = ink_box(&n.coverage, s);
                    assert!(r > l && b > t, "{p} at {s} px in {face}: no ink");
                    // Bahnschrift: the text with its side bearings fits too
                    if fit_with_bearings(face) {
                        let advance = ink(&text, face, n.font_height, smooth(s), 3 * s).unwrap().2;
                        assert!(advance <= s - 2, "{p} at {s} px in {face}: {advance} px with bearings");
                    }
                    // inside the opaque part of the square, at least a pixel from each side, centred to a pixel
                    assert!(l >= 1 && t >= 1 && r < s && b < s, "{p} at {s} px in {face}: {l},{t}..{r},{b}");
                    assert!((l - (s - r)).abs() <= 1 && (t - (s - b)).abs() <= 1, "{p} at {s} px in {face} off centre: {l},{t}..{r},{b}");
                    for y in 0..s {
                        for x in 0..s {
                            if n.coverage[(y * s + x) as usize] > 0 {
                                assert!(distance(s, x, y) <= -0.5, "{p} at {s} px in {face}: pixel ({x},{y}) on the edge");
                            }
                        }
                    }
                    // the number is at least half the icon high (two digits) or a third (100 at 16 px)
                    let min_h = if p == 100 { s / 3 } else { s / 2 };
                    assert!(b - t >= min_h, "{p} at {s} px in {face}: {} px high", b - t);
                    // below 24 px only white or the background: no half-tone pixel
                    if !smooth(s) {
                        assert!(n.coverage.iter().all(|k| *k == 0 || *k == 255), "{p} at {s} px in {face}: half-tones");
                        let two = paint(IconColor::Orange, Look::Calm, true);
                        let px = icon_pixels_in(s, Some(p as f64), two, face);
                        for &c in px.iter() {
                            if c >> 24 == 0xFF {
                                assert!(c == 0xFFFF_FFFF || c & 0xFF_FFFF == two.square, "{p} at {s} px: {c:08X}");
                            }
                        }
                    } else {
                        assert!(n.coverage.contains(&255), "{p} at {s} px in {face}: no full white pixel");
                    }
                }
            }
        }
    }

    #[test]
    fn hundred_reads_as_three_digits() {
        for face in faces() {
            for &s in &ALL {
                let n = number(s, "100", face).unwrap();
                // columns with ink form three runs: 1, 0 and 0 do not touch
                let cols: Vec<bool> = (0..s).map(|x| (0..s).any(|y| n.coverage[(y * s + x) as usize] > 96)).collect();
                let mut runs: Vec<(i32, i32)> = Vec::new();
                for x in 0..s {
                    if cols[x as usize] {
                        match runs.last_mut() {
                            Some(r) if r.1 == x => r.1 = x + 1,
                            _ => runs.push((x, x + 1)),
                        }
                    }
                }
                assert_eq!(runs.len(), 3, "100 at {s} px in {face}: {runs:?}");
                // each 0 has a hole: in the middle row an empty pixel between its two sides
                let (_, t, _, b) = ink_box(&n.coverage, s);
                let mid = (t + b) / 2;
                for &(a, e) in &runs[1..] {
                    let row: Vec<bool> = (a..e).map(|x| n.coverage[(mid * s + x) as usize] > 96).collect();
                    assert!(
                        row.first() == Some(&true) && row.last() == Some(&true) && row.iter().any(|k| !*k),
                        "100 at {s} px in {face}: the 0 at {a}..{e} is filled: {row:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn digits_differ_from_each_other() {
        for face in faces() {
            for &s in &ALL {
                let all: Vec<Vec<u8>> = (0..10).map(|d| number(s, &d.to_string(), face).unwrap().coverage).collect();
                for a in 0..10 {
                    for b in a + 1..10 {
                        assert_ne!(all[a], all[b], "{a} and {b} look the same at {s} px in {face}");
                    }
                }
                // two digits are not smaller than three
                assert!(number(s, "88", face).unwrap().font_height >= number(s, "100", face).unwrap().font_height);
            }
        }
        assert_eq!(number(4, "1", FACE_FALLBACK), None);
        assert_eq!(number(16, "", FACE_FALLBACK), None);
    }

    #[test]
    fn colours_no_data_and_the_handle() {
        let of = |c: IconColor| paint(c, Look::Calm, true);
        let g = icon_pixels(16, Some(42.0), of(IconColor::Gray));
        let r = icon_pixels(16, Some(42.0), of(IconColor::Red));
        assert!(g.contains(&(0xFF00_0000 | of(IconColor::Gray).square)) && r.contains(&(0xFF00_0000 | of(IconColor::Red).square)));
        assert_eq!(g.iter().filter(|c| **c == 0xFFFF_FFFF).count(), r.iter().filter(|c| **c == 0xFFFF_FFFF).count(), "the colour does not move the number");
        // corners are transparent, the middle opaque
        assert_eq!(g[0] >> 24, 0);
        assert_eq!(g[(8 * 16 + 8) as usize] >> 24, 0xFF);
        // no data: a dash, no digit
        let none = icon_pixels(16, None, of(IconColor::Gray));
        let white: Vec<usize> = (0..256).filter(|&i| none[i] == 0xFFFF_FFFF).collect();
        assert!(!white.is_empty());
        let rows: std::collections::BTreeSet<usize> = white.iter().map(|i| i / 16).collect();
        assert!(rows.len() <= 2, "a dash is one or two rows: {rows:?}");
        for &s in &SIZES {
            let px = icon_pixels(s, Some(88.0), of(IconColor::Orange));
            assert_eq!(px.len(), (s * s) as usize);
            let h = icon_handle(&px, s);
            assert_ne!(h, 0, "{s} px");
            unsafe { DestroyIcon(h) };
        }
        assert_eq!(icon_handle(&[0; 3], 16), 0);
        let (px, w, h) = row(64, 8, &[(41.0, of(IconColor::Green)), (88.0, of(IconColor::Orange))], 0x1C_1C1C);
        assert_eq!((px.len(), w, h), (152 * 80, 152, 80));
        assert!(px.contains(&(0xFF00_0000 | of(IconColor::Orange).square)) && px[0] == 0xFF1C_1C1C);
        let (sheet, w, h) = sheet(2);
        assert_eq!(sheet.len(), (w * h) as usize);
        assert!(sheet.iter().all(|c| c >> 24 == 0xFF));
    }
}
