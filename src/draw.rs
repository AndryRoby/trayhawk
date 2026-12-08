// Drawing for the window: GDI into a 32-bit in-memory bitmap, text via DrawTextW. No crates.
// Contents: Canvas (rectangles, rounded shapes, triangle, image, text), Font, colour helpers, Theme, icon helpers.
use crate::ffi::*;
use std::ffi::c_void;
use std::ptr::null_mut;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.w > 0 && self.h > 0 && x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// In-memory 32-bit bitmap (pixels 0x00RRGGBB, top to bottom) with a device context to draw on.
pub struct Canvas {
    pub dc: HDC,
    pub bmp: HBITMAP,
    old: HGDIOBJ,
    pub bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Option<Canvas> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..Default::default() },
                bmiColors: [0],
            };
            let dc = CreateCompatibleDC(0);
            if dc == 0 {
                return None;
            }
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, 0, 0);
            if bmp == 0 || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas { dc, bmp, old, bits: bits as *mut u32, w, h })
        }
    }

    // the pixels belong to the bitmap that this Canvas owns, and GDI writes to them too: a shared reference is all it takes
    #[allow(clippy::mut_from_ref)]
    pub fn pixels(&self) -> &mut [u32] {
        unsafe { GdiFlush() };
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    /// Fills a rectangle with a colour (clipped to the canvas).
    pub fn fill(&self, r: Rect, c: u32) {
        let (x0, y0, x1, y1) = self.clip(r);
        if x0 >= x1 {
            return;
        }
        let px = self.pixels();
        for y in y0..y1 {
            px[(y * self.w + x0) as usize..(y * self.w + x1) as usize].fill(c);
        }
    }

    /// The rectangle clipped to the canvas as (x0, y0, x1, y1); empty gives all zeros.
    fn clip(&self, r: Rect) -> (i32, i32, i32, i32) {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = (r.x + r.w).min(self.w);
        let y1 = (r.y + r.h).min(self.h);
        if x1 <= x0 || y1 <= y0 {
            (0, 0, 0, 0)
        } else {
            (x0, y0, x1, y1)
        }
    }

    /// Anti-aliased rounded rectangle (filled).
    pub fn round_rect(&self, r: Rect, radius: f32, c: u32) {
        let (x0, y0, x1, y1) = self.clip(r);
        let px = self.pixels();
        let (l, t, rr, b) = (r.x as f32, r.y as f32, (r.x + r.w) as f32, (r.y + r.h) as f32);
        for y in y0..y1 {
            for x in x0..x1 {
                let a = coverage(x as f32 + 0.5, y as f32 + 0.5, l, t, rr, b, radius);
                if a > 0.0 {
                    let i = (y * self.w + x) as usize;
                    px[i] = mix(px[i], c, a);
                }
            }
        }
    }

    /// Anti-aliased rounded outline of thickness `t`.
    pub fn round_rect_outline(&self, r: Rect, radius: f32, t: f32, c: u32) {
        let (x0, y0, x1, y1) = self.clip(r);
        let px = self.pixels();
        let (l, tp, rr, b) = (r.x as f32, r.y as f32, (r.x + r.w) as f32, (r.y + r.h) as f32);
        for y in y0..y1 {
            for x in x0..x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let outer = coverage(fx, fy, l, tp, rr, b, radius);
                let inner = coverage(fx, fy, l + t, tp + t, rr - t, b - t, (radius - t).max(0.0));
                let a = (outer - inner).max(0.0);
                if a > 0.0 {
                    let i = (y * self.w + x) as usize;
                    px[i] = mix(px[i], c, a);
                }
            }
        }
    }

    /// Anti-aliased triangle (the expand arrow in the list): coverage from 4 x 4 samples per pixel.
    pub fn triangle(&self, a: (f32, f32), b: (f32, f32), c: (f32, f32), color: u32) {
        let x0 = a.0.min(b.0).min(c.0).floor().max(0.0) as i32;
        let x1 = (a.0.max(b.0).max(c.0).ceil() as i32).min(self.w);
        let y0 = a.1.min(b.1).min(c.1).floor().max(0.0) as i32;
        let y1 = (a.1.max(b.1).max(c.1).ceil() as i32).min(self.h);
        let edge = |p: (f32, f32), q: (f32, f32), x: f32, y: f32| (q.0 - p.0) * (y - p.1) - (q.1 - p.1) * (x - p.0);
        let area = edge(a, b, c.0, c.1);
        if area.abs() < 1e-3 {
            return;
        }
        let px = self.pixels();
        for y in y0..y1 {
            for x in x0..x1 {
                let mut n = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let (fx, fy) = (x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0);
                        let (w0, w1, w2) = (edge(b, c, fx, fy), edge(c, a, fx, fy), edge(a, b, fx, fy));
                        if (w0 * area >= 0.0) && (w1 * area >= 0.0) && (w2 * area >= 0.0) {
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    let i = (y * self.w + x) as usize;
                    px[i] = mix(px[i], color, n as f32 / 16.0);
                }
            }
        }
    }

    pub fn circle(&self, cx: i32, cy: i32, radius: f32, c: u32) {
        let p = radius.ceil() as i32 + 1;
        self.round_rect(Rect { x: cx - p, y: cy - p, w: 2 * p, h: 2 * p }, radius, c);
    }

    /// Image w x h (pixels 0xAARRGGBB with premultiplied alpha) at (x, y) with rounded corners;
    /// transparent areas show the colour `under`. At most `max_w` px wide (narrow window), clipped to the canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn image(&self, x: i32, y: i32, w: i32, h: i32, max_w: i32, src: &[u32], radius: f32, under: u32) {
        if w <= 0 || h <= 0 || src.len() < (w * h) as usize {
            return;
        }
        let stride = w;
        let w = w.min(max_w);
        if w <= 0 {
            return;
        }
        let (x0, y0, x1, y1) = self.clip(Rect { x, y, w, h });
        if x0 >= x1 {
            return;
        }
        let px = self.pixels();
        let (l, t, rr, b) = (x as f32, y as f32, (x + w) as f32, (y + h) as f32);
        let (ur, ug, ub) = ((under >> 16) & 255, (under >> 8) & 255, under & 255);
        for yy in y0..y1 {
            let corner_y = (yy - y) as f32 + 0.5 < radius || (y + h - yy) as f32 - 0.5 < radius;
            for xx in x0..x1 {
                let s = src[((yy - y) * stride + (xx - x)) as usize];
                let a = s >> 24;
                let c = if a == 255 {
                    s & 0xFF_FF_FF
                } else {
                    let k = 255 - a;
                    let chan = |sc: u32, uc: u32| (sc + (uc * k + 127) / 255).min(255);
                    (chan((s >> 16) & 255, ur) << 16) | (chan((s >> 8) & 255, ug) << 8) | chan(s & 255, ub)
                };
                let i = (yy * self.w + xx) as usize;
                let corner = corner_y && ((xx - x) as f32 + 0.5 < radius || (x + w - xx) as f32 - 0.5 < radius);
                if !corner {
                    px[i] = c;
                } else {
                    let k = coverage(xx as f32 + 0.5, yy as f32 + 0.5, l, t, rr, b, radius);
                    if k > 0.0 {
                        px[i] = mix(px[i], c, k);
                    }
                }
            }
        }
    }

    /// Text in a rectangle; returns the height. `flags` are DT_* flags.
    pub fn text(&self, font: &Font, c: u32, text: &str, r: Rect, flags: u32) -> i32 {
        if r.w <= 0 || text.is_empty() {
            return 0;
        }
        unsafe {
            SelectObject(self.dc, font.0);
            SetTextColor(self.dc, cref(c));
            let t: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h.max(1) };
            let mut measured = rc;
            DrawTextW(self.dc, t.as_ptr(), t.len() as i32, &mut measured, flags | DT_CALCRECT | DT_NOPREFIX);
            DrawTextW(self.dc, t.as_ptr(), t.len() as i32, &mut rc, flags | DT_NOPREFIX);
            measured.bottom - measured.top
        }
    }

    pub fn text_width(&self, font: &Font, text: &str) -> i32 {
        unsafe {
            SelectObject(self.dc, font.0);
            let t: Vec<u16> = text.encode_utf16().collect();
            let mut s = SIZE::default();
            GetTextExtentPoint32W(self.dc, t.as_ptr(), t.len() as i32, &mut s);
            s.cx
        }
    }

    /// Pixels as BGRA with full alpha (for saving).
    pub fn snapshot_pixels(&self) -> Vec<u32> {
        self.pixels().iter().map(|c| c | 0xFF00_0000).collect()
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteDC(self.dc);
            DeleteObject(self.bmp);
        }
    }
}

pub struct Font(pub HFONT);

/// Which fonts the window uses: Windows 11 has Segoe UI Variable and Segoe Fluent Icons, Windows 10 only Segoe UI
/// and Segoe MDL2 Assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Families {
    pub text: &'static str,
    pub icons: &'static str,
    /// The icon font is Segoe Fluent Icons (otherwise Segoe MDL2 Assets, see `data::icons::glyph`).
    pub fluent: bool,
}

pub const TEXT_FONT: &str = "Segoe UI Variable Text";
pub const TEXT_FONT_FALLBACK: &str = "Segoe UI";
pub const ICON_FONT: &str = "Segoe Fluent Icons";
pub const ICON_FONT_FALLBACK: &str = "Segoe MDL2 Assets";

impl Families {
    /// Picks the preferred family when it is installed, otherwise the Windows 10 one.
    pub fn pick(text_installed: bool, fluent_installed: bool) -> Families {
        Families {
            text: if text_installed { TEXT_FONT } else { TEXT_FONT_FALLBACK },
            icons: if fluent_installed { ICON_FONT } else { ICON_FONT_FALLBACK },
            fluent: fluent_installed,
        }
    }
}

/// Looks the fonts up now; `force_win10` pretends that the Windows 11 fonts are missing (for the Windows 10 snapshot).
pub fn detect_families(force_win10: bool) -> Families {
    if force_win10 {
        Families::pick(false, false)
    } else {
        Families::pick(font_installed(TEXT_FONT), font_installed(ICON_FONT))
    }
}

static FAMILIES: std::sync::OnceLock<Families> = std::sync::OnceLock::new();

/// The fonts of this run, looked up once at start; the first call decides (`force_win10` only counts in that call).
pub fn font_families(force_win10: bool) -> &'static Families {
    FAMILIES.get_or_init(|| detect_families(force_win10))
}

impl Font {
    pub fn new(height: i32, weight: i32) -> Font {
        let face = ws(font_families(false).text);
        let h = unsafe {
            CreateFontW(
                -height.max(1),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH,
                face.as_ptr(),
            )
        };
        Font(h)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// Coverage of the pixel centred at (px, py) by a rounded rectangle, 0 to 1, edge smoothed over 1 px.
fn coverage(px: f32, py: f32, l: f32, t: f32, r: f32, b: f32, radius: f32) -> f32 {
    if r <= l || b <= t {
        return 0.0;
    }
    let rad = radius.min((r - l) / 2.0).min((b - t) / 2.0).max(0.0);
    let qx = (px - (l + r) / 2.0).abs() - ((r - l) / 2.0 - rad);
    let qy = (py - (t + b) / 2.0).abs() - ((b - t) / 2.0 - rad);
    let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad;
    (0.5 - d).clamp(0.0, 1.0)
}

// --- Colours (0xRRGGBB) ---

/// COLORREF (0x00BBGGRR) from 0xRRGGBB.
pub fn cref(c: u32) -> u32 {
    ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

/// 0xRRGGBB from COLORREF.
pub fn from_cref(c: u32) -> u32 {
    cref(c)
}

pub fn mix(a: u32, b: u32, k: f32) -> u32 {
    if k <= 0.0 {
        return a & 0xFF_FFFF;
    }
    if k >= 1.0 {
        return b & 0xFF_FFFF;
    }
    let f = |s: u32| -> u32 {
        let x = ((a >> s) & 0xFF) as f32;
        let y = ((b >> s) & 0xFF) as f32;
        ((x + (y - x) * k).round() as u32).min(255) << s
    };
    f(16) | f(8) | f(0)
}

pub fn lighter(c: u32, k: f32) -> u32 {
    mix(c, 0xFF_FFFF, k)
}

pub fn darker(c: u32, k: f32) -> u32 {
    mix(c, 0x00_0000, k)
}

/// Relative luminance per WCAG (linear sRGB), 0 to 1.
pub fn luminance_wcag(c: u32) -> f32 {
    let lin = |s: u32| {
        let x = ((c >> s) & 0xFF) as f32 / 255.0;
        if x <= 0.039_28 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(16) + 0.7152 * lin(8) + 0.0722 * lin(0)
}

/// Contrast ratio of two colours per WCAG (1 to 21).
pub fn contrast(a: u32, b: u32) -> f32 {
    let (x, y) = (luminance_wcag(a), luminance_wcag(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Text colour on a background: near black or white, whichever has the higher contrast.
pub fn text_on(c: u32) -> u32 {
    if contrast(c, 0x10_10_10) >= contrast(c, 0xFF_FF_FF) {
        0x10_10_10
    } else {
        0xFF_FF_FF
    }
}

/// Colour saturation 0 to 1 (grey is 0).
pub fn saturation(c: u32) -> f32 {
    let r = ((c >> 16) & 0xFF) as f32;
    let g = ((c >> 8) & 0xFF) as f32;
    let b = (c & 0xFF) as f32;
    let max = r.max(g).max(b);
    if max <= 0.0 {
        0.0
    } else {
        (max - r.min(g).min(b)) / max
    }
}

/// Colour brightness 0 to 1 (to pick a text colour).
pub fn brightness(c: u32) -> f32 {
    let r = ((c >> 16) & 0xFF) as f32;
    let g = ((c >> 8) & 0xFF) as f32;
    let b = (c & 0xFF) as f32;
    (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0
}

/// Window colours following the Windows light or dark mode.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    pub background: u32,
    pub panel: u32,
    pub line: u32,
    pub text: u32,
    pub muted: u32,
    pub faint: u32,
    pub hover: u32,
    pub accent: u32,
    /// Usage went up (orange).
    pub warn: u32,
    /// Usage went down (green).
    pub ok: u32,
    pub error: u32,
    /// Scrollbar: the track (only under the mouse) and the thumb at rest, under the mouse and while dragged.
    pub scroll_track: u32,
    pub scroll_thumb: u32,
    pub scroll_thumb_hover: u32,
    pub scroll_thumb_drag: u32,
}

impl Theme {
    pub fn from_windows() -> Theme {
        Theme::new(!light_theme(), accent_color().map(from_cref))
    }

    pub fn new(dark: bool, accent: Option<u32>) -> Theme {
        // a grey Windows accent (for example dark grey) would be invisible on the coloured bars: use our own blue then
        let accent = accent.filter(|&a| saturation(a) >= 0.25);
        if dark {
            // the accent must be light enough on a dark background
            let a = accent.map(|a| if brightness(a) < 0.45 { lighter(a, 0.45) } else { a }).unwrap_or(0x4C_C2_FF);
            Theme {
                dark,
                background: 0x1C_1C_1C,
                panel: 0x24_24_24,
                line: 0x38_38_38,
                text: 0xF2_F2_F2,
                muted: 0xA8_A8_A8,
                faint: 0x70_70_70,
                hover: 0x30_30_30,
                accent: a,
                warn: 0xFF_A2_4A,
                ok: 0x5F_D6_8E,
                error: 0xFF_7B_7B,
                scroll_track: 0x2B_2B_2B,
                scroll_thumb: 0x6E_6E_6E,
                scroll_thumb_hover: 0x9A_9A_9A,
                scroll_thumb_drag: 0xB8_B8_B8,
            }
        } else {
            let a = accent.map(|a| if brightness(a) > 0.55 { darker(a, 0.35) } else { a }).unwrap_or(0x00_5F_B8);
            Theme {
                dark,
                background: 0xF3_F3_F3,
                panel: 0xFF_FF_FF,
                line: 0xE0_E0_E0,
                text: 0x1B_1B_1B,
                muted: 0x5E_5E_5E,
                faint: 0x9C_9C_9C,
                hover: 0xEE_EE_EE,
                accent: a,
                warn: 0xC2_5E_00,
                ok: 0x10_7C_41,
                error: 0xC4_2B_1C,
                scroll_track: 0xE8_E8_E8,
                scroll_thumb: 0x8A_8A_8A,
                scroll_thumb_hover: 0x6A_6A_6A,
                scroll_thumb_drag: 0x50_50_50,
            }
        }
    }
}

/// Saves BGRA pixels as a BMP (bottom to top, 32 bit) to check the drawing.
pub fn save_bmp(path: &std::path::Path, px: &[u32], w: i32, h: i32) -> std::io::Result<()> {
    let size = (w * h * 4) as u32;
    let mut b: Vec<u8> = Vec::with_capacity(54 + size as usize);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&(54 + size).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&w.to_le_bytes());
    b.extend_from_slice(&h.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&size.to_le_bytes());
    b.extend_from_slice(&[0u8; 16]);
    for y in (0..h).rev() {
        for x in 0..w {
            b.extend_from_slice(&px[(y * w + x) as usize].to_le_bytes());
        }
    }
    if crate::statusline::inside_claude_folder(path) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "TrayHawk never writes into a .claude* folder"));
    }
    std::fs::write(path, b)
}

// --- App icon ---

/// Icon font: Segoe Fluent Icons (Windows 11), otherwise Segoe MDL2 Assets (Windows 10).
pub fn icon_font(height: i32, smooth: bool) -> Font {
    let face = ws(font_families(false).icons);
    let quality = if smooth { ANTIALIASED_QUALITY } else { CLEARTYPE_QUALITY };
    let h = unsafe {
        CreateFontW(-height.max(1), 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, quality, DEFAULT_PITCH, face.as_ptr())
    };
    Font(h)
}

/// Whether a font (by family name) has a glyph for each character: one flag per character.
pub fn glyphs_present(face: &str, chars: &[char]) -> Vec<bool> {
    let mut present = vec![false; chars.len()];
    let text: Vec<u16> = chars.iter().map(|&c| c as u32 as u16).collect();
    let name = ws(face);
    unsafe {
        let dc = CreateCompatibleDC(0);
        if dc == 0 {
            return present;
        }
        let font =
            CreateFontW(-16, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH, name.as_ptr());
        let old = SelectObject(dc, font);
        let mut idx = vec![0u16; text.len()];
        let n = GetGlyphIndicesW(dc, text.as_ptr(), text.len() as i32, idx.as_mut_ptr(), GGI_MARK_NONEXISTING_GLYPHS);
        if n != u32::MAX {
            for (flag, i) in present.iter_mut().zip(&idx) {
                *flag = *i != 0xFFFF;
            }
        }
        SelectObject(dc, old);
        DeleteObject(font);
        DeleteDC(dc);
    }
    present
}

// --- App icon (assets/trayhawk.ico, made by the icon script; no Microsoft font) ---

/// The icon file embedded in the program (sizes 16 to 256).
pub const ICON_BYTES: &[u8] = include_bytes!("../assets/trayhawk.ico");

/// One image of an .ico file: size in pixels, where its data starts and how long it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IcoEntry {
    pub size: i32,
    pub offset: usize,
    pub len: usize,
}

/// Reads the directory of an .ico file (an entry with width 0 means 256); empty when the bytes are not an icon.
pub fn ico_entries(bytes: &[u8]) -> Vec<IcoEntry> {
    let u16_at = |p: usize| bytes.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let u32_at = |p: usize| bytes.get(p..p + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let (Some(0), Some(1), Some(count)) = (u16_at(0), u16_at(2), u16_at(4)) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0..count {
        let p = 6 + 16 * i;
        let (Some(&w), Some(len), Some(offset)) = (bytes.get(p), u32_at(p + 8), u32_at(p + 12)) else { break };
        if offset.checked_add(len).is_none_or(|end| end > bytes.len()) {
            continue;
        }
        out.push(IcoEntry { size: if w == 0 { 256 } else { w as i32 }, offset, len });
    }
    out
}

/// The entry that suits a wanted size: the smallest one that is not smaller, otherwise the largest.
pub fn pick_ico_entry(entries: &[IcoEntry], size: i32) -> Option<IcoEntry> {
    entries.iter().filter(|e| e.size >= size).min_by_key(|e| e.size).or_else(|| entries.iter().max_by_key(|e| e.size)).copied()
}

/// HICON of the wanted size from .ico bytes (0 when there is none); Windows scales the image when no size matches.
pub fn icon_from_ico(bytes: &[u8], size: i32) -> HICON {
    let Some(e) = pick_ico_entry(&ico_entries(bytes), size) else { return 0 };
    unsafe { CreateIconFromResourceEx(bytes[e.offset..].as_ptr(), e.len as u32, 1, ICON_RESOURCE_VERSION, size, size, 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_from_ico_picks_size() {
        let entries = ico_entries(ICON_BYTES);
        let sizes: Vec<i32> = entries.iter().map(|e| e.size).collect();
        assert_eq!(sizes, vec![16, 20, 24, 32, 40, 48, 64, 128, 256]);
        let pick = |want: i32| pick_ico_entry(&entries, want).map(|e| e.size);
        assert_eq!(pick(16), Some(16));
        assert_eq!(pick(17), Some(20), "the next larger one");
        assert_eq!(pick(30), Some(32));
        assert_eq!(pick(100), Some(128));
        assert_eq!(pick(300), Some(256), "nothing larger: the largest");
        assert_eq!(pick_ico_entry(&[], 16), None);
        // every image can be turned into an icon handle
        for &s in &sizes {
            let h = icon_from_ico(ICON_BYTES, s);
            assert_ne!(h, 0, "size {s}");
            unsafe { DestroyIcon(h) };
        }
        assert_eq!(icon_from_ico(b"not an icon", 32), 0);
        assert!(ico_entries(&ICON_BYTES[..30]).len() < sizes.len(), "a cut file loses its tail entries");
    }

    #[test]
    fn font_fallback_names() {
        let win11 = Families::pick(true, true);
        assert_eq!((win11.text, win11.icons, win11.fluent), ("Segoe UI Variable Text", "Segoe Fluent Icons", true));
        let win10 = Families::pick(false, false);
        assert_eq!((win10.text, win10.icons, win10.fluent), ("Segoe UI", "Segoe MDL2 Assets", false));
        let mixed = Families::pick(false, true);
        assert_eq!((mixed.text, mixed.icons), ("Segoe UI", "Segoe Fluent Icons"));
        assert_eq!(detect_families(true), win10, "the switch for the Windows 10 snapshot");
        // the real lookup always lands on one of the two names
        let real = detect_families(false);
        assert!(real.text == TEXT_FONT || real.text == TEXT_FONT_FALLBACK);
        assert!(real.icons == ICON_FONT || real.icons == ICON_FONT_FALLBACK);
    }

    #[test]
    fn colour_helpers() {
        assert_eq!(cref(0x11_22_33), 0x33_22_11);
        assert_eq!(from_cref(cref(0xAB_CD_EF)), 0xAB_CD_EF);
        assert_eq!(mix(0x00_00_00, 0xFF_FF_FF, 0.0), 0x00_00_00);
        assert_eq!(mix(0x00_00_00, 0xFF_FF_FF, 1.0), 0xFF_FF_FF);
        assert_eq!(mix(0x00_00_00, 0xFF_FF_FF, 0.5), 0x80_80_80);
        assert_eq!(text_on(0xFF_FF_FF), 0x10_10_10);
        assert_eq!(text_on(0x00_00_00), 0xFF_FF_FF);
        assert!((contrast(0x00_00_00, 0xFF_FF_FF) - 21.0).abs() < 0.01);
        assert_eq!(saturation(0x80_80_80), 0.0);
        assert!(brightness(0xFF_FF_FF) > 0.99);
    }

    #[test]
    fn theme_accent_rules() {
        let light = Theme::new(false, None);
        let dark = Theme::new(true, None);
        assert!(!light.dark && dark.dark);
        assert_eq!(light.accent, 0x00_5F_B8);
        assert_eq!(dark.accent, 0x4C_C2_FF);
        // a grey accent is ignored, a saturated one is used
        assert_eq!(Theme::new(false, Some(0x55_55_55)).accent, 0x00_5F_B8);
        assert_eq!(Theme::new(false, Some(0x10_20_C0)).accent, 0x10_20_C0);
        // a dark accent is lightened on the dark theme
        assert!(brightness(Theme::new(true, Some(0x10_20_C0)).accent) > brightness(0x10_20_C0));
    }

    #[test]
    fn canvas_fill_clips_and_rect_contains() {
        let c = Canvas::new(10, 10).expect("canvas");
        c.fill(Rect { x: -5, y: -5, w: 10, h: 10 }, 0x12_34_56);
        let px = c.pixels();
        assert_eq!(px[0], 0x12_34_56);
        assert_eq!(px[4 * 10 + 4], 0x12_34_56);
        assert_eq!(px[5 * 10 + 5], 0);
        c.fill(Rect { x: 20, y: 20, w: 5, h: 5 }, 0xFF_FF_FF);
        assert!(c.pixels().iter().all(|&p| p != 0xFF_FF_FF));
        let r = Rect { x: 2, y: 3, w: 4, h: 5 };
        assert!(r.contains(2, 3) && r.contains(5, 7));
        assert!(!r.contains(6, 3) && !r.contains(2, 8) && !r.contains(1, 3));
        assert!(!Rect::default().contains(0, 0));
    }
}
