// The hawk of the three looks: line art as coverage masks, one drawn for each Windows scale from 100 to 250 %, so it is
// never stretched there. assets/hawk.bin holds them all (4 bits per pixel, deflate); only the ones on screen are unpacked.
// Source: John James Audubon, Goshawk (National Gallery of Art, public domain), redrawn as an engraving by our script.
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const DATA: &[u8] = include_bytes!("../assets/hawk.bin");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Art {
    /// The head in the sign of the app (30 x 30).
    Sign,
    /// The left header of the Classic look (230 x 60).
    Classic,
    /// The right header of the Bold look (262 x 102).
    Bold,
    /// The settings of the Classic and Bold looks (330 x 138).
    Settings,
}

impl Art {
    pub const ALL: [Art; 4] = [Art::Sign, Art::Classic, Art::Bold, Art::Settings];

    /// Logical size (at 100 %).
    pub fn size(self) -> (f32, f32) {
        match self {
            Art::Sign => (30.0, 30.0),
            Art::Classic => (230.0, 60.0),
            Art::Bold => (262.0, 102.0),
            Art::Settings => (330.0, 138.0),
        }
    }
}

/// Coverage 0 to 255 per pixel, row by row.
#[derive(Debug, PartialEq, Eq)]
pub struct Mask {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u8>,
}

struct Entry {
    art: u8,
    percent: u16,
    w: u16,
    h: u16,
    data: &'static [u8],
}

fn entries() -> impl Iterator<Item = Entry> {
    let u16_at = |p: usize| u16::from_le_bytes([DATA[p], DATA[p + 1]]);
    let u32_at = |p: usize| u32::from_le_bytes([DATA[p], DATA[p + 1], DATA[p + 2], DATA[p + 3]]) as usize;
    let n = u16_at(0) as usize;
    let base = 2 + n * 15;
    (0..n).map(move |i| {
        let p = 2 + i * 15;
        let at = base + u32_at(p + 7);
        Entry { art: DATA[p], percent: u16_at(p + 1), w: u16_at(p + 3), h: u16_at(p + 5), data: &DATA[at..at + u32_at(p + 11)] }
    })
}

/// The mask exactly as drawn for a Windows scale (`percent`).
fn drawn(art: Art, percent: u16) -> Option<Mask> {
    let e = entries().find(|e| e.art == art as u8 && e.percent == percent)?;
    let stride = (e.w as usize).div_ceil(2);
    let raw = inflate(e.data, stride * e.h as usize)?;
    let mut px = Vec::with_capacity(e.w as usize * e.h as usize);
    for row in raw.chunks_exact(stride) {
        for x in 0..e.w as usize {
            let b = row[x / 2];
            px.push(if x % 2 == 0 { b >> 4 } else { b & 15 } * 17);
        }
    }
    Some(Mask { w: e.w as i32, h: e.h as i32, px })
}

/// The mask at any scale: as drawn when Windows has that scale, otherwise the next larger one scaled down (above 250 %
/// the largest one scaled up).
pub fn mask_at(art: Art, scale: f32) -> Option<Mask> {
    let (w, h) = art.size();
    let size = |v: f32| ((v * scale).round() as i32).max(1);
    let (w, h) = (size(w), size(h));
    let percent = (scale * 100.0).round() as u16;
    let near = entries().filter(|e| e.art == art as u8).map(|e| e.percent).filter(|&p| p >= percent).min().unwrap_or(250);
    let m = drawn(art, near)?;
    Some(if (m.w, m.h) == (w, h) { m } else { resized(&m, w, h) })
}

/// Area average (scaling down) or the nearest covered area (scaling up).
fn resized(m: &Mask, w: i32, h: i32) -> Mask {
    // for each target pixel the source span with the share of its first and last pixel
    let spans = |n: i32, of: i32| -> Vec<(usize, Vec<f32>)> {
        let k = of as f32 / n as f32;
        (0..n)
            .map(|i| {
                let (a, b) = (i as f32 * k, ((i + 1) as f32 * k).min(of as f32));
                let first = (a as i32).min(of - 1);
                let last = ((b.ceil() as i32).max(first + 1)).min(of);
                let part = (first..last).map(|x| (b.min((x + 1) as f32) - a.max(x as f32)).max(0.0) / (b - a).max(1e-6)).collect();
                (first as usize, part)
            })
            .collect()
    };
    let (sx, sy) = (spans(w, m.w), spans(h, m.h));
    let mut px = Vec::with_capacity((w * h) as usize);
    for (y0, wy) in &sy {
        for (x0, wx) in &sx {
            let mut v = 0.0;
            for (j, ky) in wy.iter().enumerate() {
                let row = (y0 + j) * m.w as usize;
                v += ky * wx.iter().enumerate().map(|(i, kx)| kx * m.px[row + x0 + i] as f32).sum::<f32>();
            }
            px.push(v.round().clamp(0.0, 255.0) as u8);
        }
    }
    Mask { w, h, px }
}

/// At most this many masks are kept (two windows and three previews at one scale).
const KEPT: usize = 8;

thread_local! {
    static CACHE: RefCell<HashMap<(Art, u32), Rc<Mask>>> = RefCell::default();
}

/// The mask at a scale, kept while it is in use.
pub fn mask(art: Art, scale: f32) -> Option<Rc<Mask>> {
    let key = (art, (scale * 1000.0).round() as u32);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(m) = c.get(&key) {
            return Some(m.clone());
        }
        let m = Rc::new(mask_at(art, scale)?);
        if c.len() >= KEPT {
            c.clear();
        }
        c.insert(key, m.clone());
        Some(m)
    })
}

/// Unpacks a raw deflate stream (RFC 1951) of known length; None when it is damaged.
pub fn inflate(src: &[u8], len: usize) -> Option<Vec<u8>> {
    const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
    const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
    const DIST_BASE: [u16; 30] =
        [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
    const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

    struct Bits<'a> {
        src: &'a [u8],
        at: usize,
        hold: u32,
        n: u32,
    }
    impl Bits<'_> {
        fn take(&mut self, n: u32) -> Option<u32> {
            while self.n < n {
                self.hold |= (*self.src.get(self.at)? as u32) << self.n;
                self.at += 1;
                self.n += 8;
            }
            let v = self.hold & ((1 << n) - 1);
            self.hold >>= n;
            self.n -= n;
            Some(v)
        }
    }
    /// Canonical Huffman code: how many codes of each length, and the symbols by code.
    struct Code {
        count: [u16; 16],
        symbol: Vec<u16>,
    }
    impl Code {
        fn new(lengths: &[u8]) -> Code {
            let mut count = [0u16; 16];
            lengths.iter().for_each(|&l| count[l as usize] += 1);
            count[0] = 0;
            let mut at = [0u16; 16];
            for i in 1..16 {
                at[i] = at[i - 1] + count[i - 1];
            }
            let mut symbol = vec![0u16; lengths.len()];
            for (s, &l) in lengths.iter().enumerate().filter(|(_, &l)| l > 0) {
                symbol[at[l as usize] as usize] = s as u16;
                at[l as usize] += 1;
            }
            Code { count, symbol }
        }
        fn read(&self, b: &mut Bits) -> Option<u16> {
            let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
            for l in 1..16 {
                code |= b.take(1)? as i32;
                let n = self.count[l] as i32;
                if code - n < first {
                    return self.symbol.get((index + code - first) as usize).copied();
                }
                index += n;
                first = (first + n) << 1;
                code <<= 1;
            }
            None
        }
    }

    let mut b = Bits { src, at: 0, hold: 0, n: 0 };
    let mut out = Vec::with_capacity(len);
    loop {
        let last = b.take(1)? == 1;
        let (lit, dist) = match b.take(2)? {
            0 => {
                (b.hold, b.n) = (0, 0);
                let n = b.take(16)?;
                if b.take(16)? != n ^ 0xFFFF {
                    return None;
                }
                for _ in 0..n {
                    out.push(b.take(8)? as u8);
                }
                if last {
                    break;
                }
                continue;
            }
            1 => {
                let l: Vec<u8> = (0..288).map(|i| [8, 9, 7, 8][(i > 143) as usize + (i > 255) as usize + (i > 279) as usize]).collect();
                (Code::new(&l), Code::new(&[5; 30]))
            }
            2 => {
                let (nl, nd, nc) = (b.take(5)? as usize + 257, b.take(5)? as usize + 1, b.take(4)? as usize + 4);
                let mut l = [0u8; 19];
                for &i in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15].iter().take(nc) {
                    l[i] = b.take(3)? as u8;
                }
                let code = Code::new(&l);
                let mut l: Vec<u8> = Vec::with_capacity(nl + nd);
                while l.len() < nl + nd {
                    let (v, n) = match code.read(&mut b)? {
                        s @ 0..=15 => (s as u8, 1),
                        16 => (*l.last()?, 3 + b.take(2)?),
                        17 => (0, 3 + b.take(3)?),
                        _ => (0, 11 + b.take(7)?),
                    };
                    l.extend((0..n).map(|_| v));
                }
                (Code::new(&l[..nl]), Code::new(l.get(nl..nl + nd)?))
            }
            _ => return None,
        };
        loop {
            match lit.read(&mut b)? as usize {
                s @ 0..=255 => out.push(s as u8),
                256 => break,
                s => {
                    let i = s - 257;
                    let n = *LEN_BASE.get(i)? as usize + b.take(LEN_EXTRA[i] as u32)? as usize;
                    let d = dist.read(&mut b)? as usize;
                    let back = *DIST_BASE.get(d)? as usize + b.take(DIST_EXTRA[d] as u32)? as usize;
                    let from = out.len().checked_sub(back)?;
                    for k in 0..n {
                        out.push(out[from + k]);
                    }
                }
            }
            if out.len() > len {
                return None;
            }
        }
        if last {
            break;
        }
    }
    (out.len() == len).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_windows_scale_has_its_own_drawing() {
        for art in Art::ALL {
            for percent in [100u16, 125, 150, 175, 200, 225, 250] {
                let m = drawn(art, percent).unwrap_or_else(|| panic!("{art:?} at {percent} %"));
                let scale = percent as f32 / 100.0;
                assert_eq!(m, mask_at(art, scale).unwrap(), "{art:?} at {percent} % is not scaled");
                let (w, h) = art.size();
                assert!((m.w as f32 - w * scale).abs() <= 1.0 && (m.h as f32 - h * scale).abs() <= 1.0, "{art:?} at {percent} %: {} x {}", m.w, m.h);
                // sharp: most pixels are paper or full ink, not a grey between them
                let mid = m.px.iter().filter(|&&p| (64..192).contains(&p)).count();
                let ink = m.px.iter().filter(|&&p| p >= 192).count();
                assert!(ink * 100 > m.px.len() * 8, "{art:?} at {percent} %: {ink} px of ink");
                assert!(mid < ink, "{art:?} at {percent} %: {mid} grey px, {ink} of ink");
            }
        }
    }

    #[test]
    fn other_scales_are_resized_and_kept() {
        for scale in [0.3, 1.1, 1.37, 2.0, 3.0, 5.0] {
            let m = mask(Art::Bold, scale).unwrap();
            assert_eq!((m.w, m.h), ((262.0 * scale).round() as i32, (102.0 * scale).round() as i32));
            assert_eq!(m.px.len(), (m.w * m.h) as usize);
            assert!(m.px.iter().any(|&p| p > 150) && m.px.contains(&0));
            assert!(Rc::ptr_eq(&m, &mask(Art::Bold, scale).unwrap()), "kept at {scale}");
        }
        // the average coverage stays the same when scaled
        let mean = |m: &Mask| m.px.iter().map(|&p| p as f64).sum::<f64>() / m.px.len() as f64;
        let (a, b) = (mask_at(Art::Settings, 2.0).unwrap(), mask_at(Art::Settings, 1.9).unwrap());
        assert!((mean(&a) - mean(&b)).abs() < 4.0, "{} and {}", mean(&a), mean(&b));
    }

    #[test]
    fn damaged_data_is_refused() {
        assert_eq!(inflate(&[], 10), None);
        assert_eq!(inflate(&[0x07], 10), None);
        // stored block "abc"
        assert_eq!(inflate(&[1, 3, 0, 0xFC, 0xFF, b'a', b'b', b'c'], 3).as_deref(), Some(&b"abc"[..]));
        assert_eq!(inflate(&[1, 3, 0, 0xFC, 0xFF, b'a', b'b', b'c'], 4), None);
        // fixed codes: zlib.compressobj(9, DEFLATED, -15) of "aaaaaaaaaab"
        assert_eq!(inflate(&[0x4B, 0x4C, 0x84, 0x81, 0x24, 0x00], 11).as_deref(), Some(&b"aaaaaaaaaab"[..]));
        let e = entries().next().unwrap();
        for cut in [1, e.data.len() / 2, e.data.len() - 1] {
            assert_eq!(inflate(&e.data[..cut], (e.w as usize).div_ceil(2) * e.h as usize), None);
        }
    }
}
