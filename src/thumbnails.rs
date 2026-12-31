// Image thumbnails in the timeline.
//
// Source: preferably the exact image the AI saw (base64 in the result of the Read tool in the transcript),
// otherwise the file from `file_path`, otherwise a quiet text. The window keeps only the transcript path and the
// byte position of the line; the base64 is read later on a worker thread. Decoding goes through WIC (COM without
// crates) off the window thread and is scaled down to the thumbnail right away.
// Nothing is ever written to the .claude* folders; an image from a transcript is saved to %TEMP%\TrayHawk\images
// when it is opened.
use crate::data::ImageRef;
use crate::ffi::*;
use crate::json::parse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// Extensions for which a Read step gets a thumbnail.
pub const EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "bmp", "webp"];
/// Largest thumbnail in logical px (multiplied by the DPI scale).
pub const MAX_WIDTH: f32 = 360.0;
pub const MAX_HEIGHT: f32 = 240.0;
/// Memory budget of the cache of scaled thumbnails.
pub const MAX_MEMORY: usize = 64 * 1024 * 1024;
const MAX_LINE: u64 = 48 * 1024 * 1024;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_PIXELS: u64 = 200_000_000;

/// Name of a folder whose images are never read or shown.
pub const SECRET_DIR: &str = ".secrets";

/// Why a thumbnail is not available. The text for the user comes from `text()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbError {
    /// The file is no longer on disk.
    Missing,
    /// The image cannot be read or decoded.
    Unreadable,
    /// The image is too large for a thumbnail.
    TooLarge,
}

impl ThumbError {
    /// Text for the user in the current language.
    pub fn text(self) -> &'static str {
        self.text_in(crate::i18n::lang())
    }

    pub fn text_in(self, lang: crate::i18n::Lang) -> &'static str {
        use crate::i18n::{t, Key};
        t(
            lang,
            match self {
                ThumbError::Missing => Key::ImgMissing,
                ThumbError::Unreadable => Key::ImgUnreadable,
                ThumbError::TooLarge => Key::ImgTooLarge,
            },
        )
    }
}

/// Lowercase file extension (from the file name only, not from a folder).
pub fn extension(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).filter(|e| !e.is_empty())
}

pub fn is_image(path: &str) -> bool {
    extension(path).is_some_and(|e| EXTENSIONS.contains(&e.as_str()))
}

/// A path inside the secret folder: such an image is never read or shown.
/// Windows ignores a trailing dot and space in a name (`name.` is the same folder).
pub fn is_secret_path(path: &str) -> bool {
    path.to_ascii_lowercase().split(['\\', '/']).any(|s| s.trim_end_matches(['.', ' ']) == SECRET_DIR)
}

/// `GetDriveTypeW` value of a network drive.
const DRIVE_REMOTE: u32 = 4;

/// A path that could reach the network: a UNC share (`\\server\share`, `//server/share`, `\\?\UNC\...`), a device
/// path without a drive letter, or a mapped network drive. Even asking for the size of such a file opens an SMB
/// connection, so its image is never read (TrayHawk makes no network calls).
pub fn is_network_path(path: &str) -> bool {
    let p = path.replace('/', "\\");
    match p.strip_prefix("\\\\") {
        Some(rest) => match rest.strip_prefix("?\\").or_else(|| rest.strip_prefix(".\\")) {
            // \\?\C:\... and \\.\C:\... are local long paths when the drive is local
            Some(device) => !has_drive_letter(device) || drive_is_remote(device),
            None => true,
        },
        None => has_drive_letter(&p) && drive_is_remote(&p),
    }
}

fn has_drive_letter(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn drive_is_remote(p: &str) -> bool {
    let root = ws(&format!("{}:\\", p.as_bytes()[0] as char));
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

/// Like `is_secret_path`, but also after resolving the path (short 8.3 names, links, junctions).
fn is_secret_on_disk(path: &str) -> bool {
    is_secret_path(path) || std::fs::canonicalize(path).is_ok_and(|c| is_secret_path(&c.to_string_lossy()))
}

/// Thumbnail size: scale down into max_w x max_h keeping the aspect ratio, never scale up.
pub fn thumb_dims(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return (0, 0);
    }
    let k = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    (((w as f64 * k).round() as u32).clamp(1, max_w), ((h as f64 * k).round() as u32).clamp(1, max_h))
}

/// Pixels (0xAARRGGBB, premultiplied alpha) scaled down to `nw` × `nh` by the average of the area under each new pixel.
/// Returns a copy when the size is the same; never scales up.
pub fn scale_down(px: &[u32], w: u32, h: u32, nw: u32, nh: u32) -> Vec<u32> {
    let (nw, nh) = (nw.min(w), nh.min(h));
    if (nw, nh) == (w, h) || nw == 0 || nh == 0 || px.len() < (w * h) as usize {
        return px.to_vec();
    }
    let mut out = Vec::with_capacity((nw * nh) as usize);
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h).div_ceil(nh));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w).div_ceil(nw));
            let mut sum = [0u32; 4];
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let c = px[(yy * w + xx) as usize];
                    for (i, s) in sum.iter_mut().enumerate() {
                        *s += (c >> (24 - 8 * i)) & 255;
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            out.push(sum.iter().fold(0, |c, s| (c << 8) | ((s + n / 2) / n)));
        }
    }
    out
}

/// Base64 decoding (standard alphabet, with or without padding; spaces and line breaks are skipped).
pub fn base64_decode(t: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(t.len() / 4 * 3);
    let (mut buf, mut n) = (0u32, 0u32);
    for c in t.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((buf >> n) as u8);
            buf &= (1 << n) - 1;
        }
    }
    Some(out)
}

/// File extension for a transcript `media_type` (only the images Read supports).
pub fn media_extension(m: &str) -> Option<&'static str> {
    match m {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Origin {
    /// Exactly what the AI saw (base64 from the transcript).
    Transcript,
    /// The file from `file_path` (there is no result in the transcript).
    Disk,
}

pub struct LoadedBytes {
    pub data: Vec<u8>,
    pub origin: Origin,
    pub extension: String,
}

/// The image from a tool result in the transcript line at position `pos` (the line must belong to the call `id`).
pub fn from_transcript(path: &Path, pos: u64, id: &str) -> Option<(&'static str, Vec<u8>)> {
    let mut f = std::fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(pos)).ok()?;
    let mut line = Vec::new();
    BufReader::new(f.take(MAX_LINE)).read_until(b'\n', &mut line).ok()?;
    let t = std::str::from_utf8(&line).ok()?;
    if !t.contains(id) {
        return None;
    }
    let o = parse(t.trim())?;
    for b in o.get("message").get("content").arr() {
        if b.get("type").s() != Some("tool_result") || b.get("tool_use_id").s() != Some(id) {
            continue;
        }
        for x in b.get("content").arr() {
            let src = x.get("source");
            if x.get("type").s() == Some("image") && src.get("type").s() == Some("base64") {
                let ext = media_extension(src.get("media_type").s().unwrap_or(""))?;
                return Some((ext, base64_decode(src.get("data").s()?)?));
            }
        }
    }
    None
}

/// Source choice: the transcript (exactly what the AI saw), then the disk, otherwise `Missing`.
pub fn load(image: &ImageRef) -> Result<LoadedBytes, ThumbError> {
    if is_secret_path(&image.file) {
        return Err(ThumbError::Unreadable);
    }
    if let Some((p, pos)) = &image.transcript {
        if let Some((ext, data)) = from_transcript(p, *pos, &image.id) {
            return Ok(LoadedBytes { data, origin: Origin::Transcript, extension: ext.into() });
        }
    }
    if is_network_path(&image.file) {
        return Err(ThumbError::Unreadable);
    }
    match std::fs::metadata(&image.file) {
        Ok(m) if m.is_file() && is_secret_on_disk(&image.file) => Err(ThumbError::Unreadable),
        Ok(m) if m.is_file() && m.len() > MAX_FILE => Err(ThumbError::TooLarge),
        Ok(m) if m.is_file() => match std::fs::read(&image.file) {
            Ok(data) => Ok(LoadedBytes { data, origin: Origin::Disk, extension: extension(&image.file).unwrap_or_default() }),
            // it is on disk but cannot be read (locked, being written right now)
            Err(_) => Err(ThumbError::Unreadable),
        },
        _ => Err(ThumbError::Missing),
    }
}

/// A scaled-down image: pixels 0xAARRGGBB with premultiplied alpha, top to bottom.
pub struct Thumbnail {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
    /// Original size (the row height is computed from it even after the thumbnail left the cache).
    pub source_w: u32,
    pub source_h: u32,
}

impl Thumbnail {
    pub fn byte_size(&self) -> usize {
        self.px.len() * 4
    }
}

// --- Cache (least recently used goes first) ---

pub struct ThumbCache {
    map: HashMap<String, (Arc<Thumbnail>, u64)>,
    bytes: usize,
    max: usize,
    clock: u64,
}

impl ThumbCache {
    pub fn new(max: usize) -> ThumbCache {
        ThumbCache { map: HashMap::new(), bytes: 0, max, clock: 0 }
    }

    pub fn insert(&mut self, k: String, n: Arc<Thumbnail>) {
        self.clock += 1;
        self.bytes += n.byte_size();
        if let Some((old, _)) = self.map.insert(k.clone(), (n, self.clock)) {
            self.bytes -= old.byte_size();
        }
        while self.bytes > self.max && self.map.len() > 1 {
            let Some(oldest) = self.map.iter().filter(|(kk, _)| **kk != k).min_by_key(|(_, (_, t))| *t).map(|(kk, _)| kk.clone()) else { break };
            if let Some((n, _)) = self.map.remove(&oldest) {
                self.bytes -= n.byte_size();
            }
        }
    }

    /// A thumbnail from the cache; using it moves it to the end of the queue.
    pub fn get(&mut self, k: &str) -> Option<Arc<Thumbnail>> {
        self.clock += 1;
        let t = self.clock;
        self.map.get_mut(k).map(|(n, used)| {
            *used = t;
            n.clone()
        })
    }

    pub fn contains(&self, k: &str) -> bool {
        self.map.contains_key(k)
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

// --- WIC through COM ---

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GUID {
    pub d1: u32,
    pub d2: u16,
    pub d3: u16,
    pub d4: [u8; 8],
}

const CLSID_WIC: GUID = GUID { d1: 0xcacaf262, d2: 0x9370, d3: 0x4615, d4: [0xa1, 0x3b, 0x9f, 0x55, 0x39, 0xda, 0x4c, 0x0a] };
const IID_WIC_FACTORY: GUID = GUID { d1: 0xec5ec8a9, d2: 0xc395, d3: 0x4314, d4: [0x9c, 0x77, 0x54, 0xd7, 0xa9, 0x35, 0xff, 0x70] };
const PBGRA32: GUID = GUID { d1: 0x6fddc324, d2: 0x4e03, d3: 0x4bfe, d4: [0xb1, 0x85, 0x3d, 0x77, 0x76, 0x8d, 0xc9, 0x10] };
const CLSCTX_INPROC_SERVER: u32 = 1;
const COINIT_MULTITHREADED: u32 = 0;
const COINIT_APARTMENTTHREADED: u32 = 2;
const COINIT_DISABLE_OLE1DDE: u32 = 4;
const WIC_FANT: u32 = 3;

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(r: *mut c_void, f: u32) -> i32;
    fn CoCreateInstance(clsid: *const GUID, outer: *mut c_void, ctx: u32, iid: *const GUID, out: *mut *mut c_void) -> i32;
}

#[link(name = "shlwapi")]
extern "system" {
    fn SHCreateMemStream(p: *const u8, n: u32) -> *mut c_void;
}

/// A pointer to a COM interface; released on drop.
struct Com(*mut c_void);

impl Com {
    /// Method number `i` from the interface vtable (0 to 2 are IUnknown).
    unsafe fn method(&self, i: usize) -> *const c_void {
        let vt = *(self.0 as *const *const *const c_void);
        *vt.add(i)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.method(2));
                release(self.0);
            }
        }
    }
}

fn check(hr: i32) -> Result<(), ThumbError> {
    if hr < 0 {
        Err(ThumbError::Unreadable)
    } else {
        Ok(())
    }
}

/// The WIC factory for one thread.
pub struct WicFactory(Com);

impl WicFactory {
    pub fn new() -> Option<WicFactory> {
        unsafe {
            // a thread without COM gets MTA; if it already has STA, CoCreateInstance works anyway
            CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED);
            let mut f: *mut c_void = std::ptr::null_mut();
            if CoCreateInstance(&CLSID_WIC, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_WIC_FACTORY, &mut f) < 0 || f.is_null() {
                return None;
            }
            Some(WicFactory(Com(f)))
        }
    }

    /// Decodes PNG, JPEG, GIF (first frame), BMP or WebP and scales it down into max_w x max_h right away.
    pub fn decode(&self, data: &[u8], max_w: u32, max_h: u32) -> Result<Thumbnail, ThumbError> {
        if data.is_empty() || data.len() as u64 > MAX_FILE {
            return Err(ThumbError::Unreadable);
        }
        unsafe {
            type FnStream = unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, u32, *mut *mut c_void) -> i32;
            type FnCreate = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32;
            type FnFrame = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
            type FnSize = unsafe extern "system" fn(*mut c_void, *mut u32, *mut u32) -> i32;
            type FnConvert = unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, u32, *mut c_void, f64, u32) -> i32;
            type FnScale = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32) -> i32;
            type FnCopy = unsafe extern "system" fn(*mut c_void, *const c_void, u32, u32, *mut u8) -> i32;
            let f = &self.0;
            let stream = Com(SHCreateMemStream(data.as_ptr(), data.len() as u32));
            if stream.0.is_null() {
                return Err(ThumbError::Unreadable);
            }
            let mut p: *mut c_void = std::ptr::null_mut();
            // IWICImagingFactory::CreateDecoderFromStream (4), WICDecodeMetadataCacheOnDemand
            check(std::mem::transmute::<*const c_void, FnStream>(f.method(4))(f.0, stream.0, std::ptr::null(), 0, &mut p))?;
            let decoder = Com(p);
            let mut p: *mut c_void = std::ptr::null_mut();
            // IWICBitmapDecoder::GetFrame (13)
            check(std::mem::transmute::<*const c_void, FnFrame>(decoder.method(13))(decoder.0, 0, &mut p))?;
            let frame = Com(p);
            let (mut w, mut h) = (0u32, 0u32);
            // IWICBitmapSource::GetSize (3)
            check(std::mem::transmute::<*const c_void, FnSize>(frame.method(3))(frame.0, &mut w, &mut h))?;
            if w == 0 || h == 0 {
                return Err(ThumbError::Unreadable);
            }
            if w as u64 * h as u64 > MAX_PIXELS {
                return Err(ThumbError::TooLarge);
            }
            let (tw, th) = thumb_dims(w, h, max_w, max_h);
            // first to 32bpp PBGRA (premultiplied alpha so that scaling does not smear transparent edges), then scale down
            let mut p: *mut c_void = std::ptr::null_mut();
            check(std::mem::transmute::<*const c_void, FnCreate>(f.method(10))(f.0, &mut p))?;
            let converter = Com(p);
            check(std::mem::transmute::<*const c_void, FnConvert>(converter.method(8))(converter.0, frame.0, &PBGRA32, 0, std::ptr::null_mut(), 0.0, 0))?;
            let mut source = &converter;
            let scaler;
            if (tw, th) != (w, h) {
                let mut p: *mut c_void = std::ptr::null_mut();
                check(std::mem::transmute::<*const c_void, FnCreate>(f.method(11))(f.0, &mut p))?;
                scaler = Com(p);
                check(std::mem::transmute::<*const c_void, FnScale>(scaler.method(8))(scaler.0, converter.0, tw, th, WIC_FANT))?;
                source = &scaler;
            }
            let mut px = vec![0u32; (tw * th) as usize];
            // IWICBitmapSource::CopyPixels (7)
            check(std::mem::transmute::<*const c_void, FnCopy>(source.method(7))(source.0, std::ptr::null(), tw * 4, tw * th * 4, px.as_mut_ptr() as *mut u8))?;
            Ok(Thumbnail { w: tw, h: th, px, source_w: w, source_h: h })
        }
    }
}

// --- Worker threads ---

pub struct Request {
    /// Thumbnail key (step id, source, size).
    pub key: String,
    /// Step key; the row height is recomputed from it.
    pub id: String,
    /// Step and source key (without the size): the original image size is remembered under it.
    pub source: String,
    pub image: ImageRef,
    pub max_w: u32,
    pub max_h: u32,
}

pub struct Outcome {
    pub key: String,
    pub id: String,
    pub source: String,
    pub thumb: Result<Thumbnail, ThumbError>,
}

#[derive(Default)]
struct Shared {
    queue: VecDeque<Request>,
    working: HashSet<String>,
    done: Vec<Outcome>,
    quit: bool,
}

/// Decodes thumbnails off the window thread. After each result it posts a message to the window (if there is one).
pub struct Decoder {
    s: Arc<(Mutex<Shared>, Condvar)>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Decoder {
    pub fn new(threads: usize, window: HWND, message: u32) -> Decoder {
        let s: Arc<(Mutex<Shared>, Condvar)> = Arc::default();
        let threads = (0..threads.max(1))
            .map(|_| {
                let s = s.clone();
                std::thread::spawn(move || worker(&s, window, message))
            })
            .collect();
        Decoder { s, threads }
    }

    /// Replaces the queue of wanted thumbnails (in order of importance). What is no longer wanted (scrolled away)
    /// is dropped; work in progress and finished results that were not taken yet are not duplicated.
    pub fn want(&self, requests: Vec<Request>) {
        let (m, c) = &*self.s;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let done: HashSet<String> = g.done.iter().map(|v| v.key.clone()).collect();
        let mut seen = HashSet::new();
        let queue: VecDeque<Request> =
            requests.into_iter().filter(|p| !g.working.contains(&p.key) && !done.contains(&p.key) && seen.insert(p.key.clone())).collect();
        g.queue = queue;
        if !g.queue.is_empty() {
            c.notify_all();
        }
    }

    /// Finished results (taken over by the window).
    pub fn take(&self) -> Vec<Outcome> {
        let mut g = self.s.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut g.done)
    }

    /// Whether anything is still waiting, running or not yet taken.
    pub fn busy(&self) -> bool {
        let g = self.s.0.lock().unwrap_or_else(|e| e.into_inner());
        !g.queue.is_empty() || !g.working.is_empty() || !g.done.is_empty()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        {
            let mut g = self.s.0.lock().unwrap_or_else(|e| e.into_inner());
            g.quit = true;
            g.queue.clear();
        }
        self.s.1.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn worker(s: &(Mutex<Shared>, Condvar), window: HWND, message: u32) {
    let mut factory: Option<WicFactory> = None;
    loop {
        let p = {
            let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.quit {
                    return;
                }
                if let Some(p) = g.queue.pop_front() {
                    g.working.insert(p.key.clone());
                    break p;
                }
                g = s.1.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        };
        if factory.is_none() {
            factory = WicFactory::new();
        }
        let thumb = match (&factory, load(&p.image)) {
            (_, Err(e)) => Err(e),
            (None, Ok(_)) => Err(ThumbError::Unreadable),
            (Some(t), Ok(b)) => t.decode(&b.data, p.max_w, p.max_h),
        };
        {
            let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
            g.working.remove(&p.key);
            g.done.push(Outcome { key: p.key, id: p.id, source: p.source, thumb });
        }
        if window != 0 {
            unsafe { PostMessageW(window, message, 0, 0) };
        }
    }
}

// --- Open at full size ---

/// Where to save an image from a transcript so it can be opened: %TEMP%\TrayHawk\images\<id>.<extension>.
/// Never into .claude*.
pub fn temp_target(temp: &Path, id: &str, extension: &str) -> Option<PathBuf> {
    let folder = temp.join("TrayHawk").join("images");
    if folder.to_string_lossy().to_ascii_lowercase().split(['\\', '/']).any(|s| s.starts_with(".claude")) {
        return None;
    }
    let name: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').take(80).collect();
    let extension = if EXTENSIONS.contains(&extension) { extension } else { "png" };
    if name.is_empty() {
        return None;
    }
    Some(folder.join(format!("{name}.{extension}")))
}

/// How long a copy saved for the image viewer is kept in %TEMP%\TrayHawk\images.
pub const TEMP_IMAGE_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 86400);

/// Deletes the copies in %TEMP%\TrayHawk\images older than `max_age` (run at start). Only image files directly
/// in that folder are touched; returns how many were deleted.
pub fn prune_temp_images(temp: &Path, max_age: std::time::Duration) -> usize {
    let folder = temp.join("TrayHawk").join("images");
    let Ok(entries) = std::fs::read_dir(&folder) else { return 0 };
    let now = std::time::SystemTime::now();
    let mut deleted = 0;
    for e in entries.flatten() {
        let path = e.path();
        let Ok(m) = e.metadata() else { continue };
        let old = m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > max_age);
        if m.is_file() && old && is_image(&path.to_string_lossy()) && std::fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

/// The path the image viewer opens: an image from the transcript is saved to %TEMP%, a file from disk is opened directly.
pub fn file_to_open(image: &ImageRef, temp: &Path) -> Option<PathBuf> {
    let b = load(image).ok()?;
    match b.origin {
        Origin::Disk => Some(PathBuf::from(&image.file)),
        Origin::Transcript => {
            let target = temp_target(temp, &image.id, &b.extension)?;
            if std::fs::metadata(&target).map(|m| m.len() == b.data.len() as u64).unwrap_or(false) {
                return Some(target);
            }
            std::fs::create_dir_all(target.parent()?).ok()?;
            // every write goes to its own temporary file (two quick clicks do not collide), then it is renamed to the target
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let extension = target.extension()?.to_string_lossy().to_string();
            let temporary = target.with_extension(format!("{}-{n}.{extension}", std::process::id()));
            std::fs::write(&temporary, &b.data).ok()?;
            if std::fs::rename(&temporary, &target).is_err() {
                // the viewer has the target open from another click: the copy is opened (nothing is deleted)
                return Some(temporary);
            }
            Some(target)
        }
    }
}

/// Opens the image in the default Windows image viewer (on its own thread so the window does not hang).
pub fn open(image: ImageRef) {
    if !crate::ffi::may_show("an image") {
        return;
    }
    std::thread::spawn(move || {
        let Some(path) = file_to_open(&image, &std::env::temp_dir()) else { return };
        unsafe {
            CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let op = ws("open");
            let c = ws(&path.to_string_lossy());
            ShellExecuteW(0, op.as_ptr(), c.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_down_averages_and_keeps_the_whole_image() {
        // 4 x 2: left half red, right half blue, opaque
        let (r, b) = (0xFFFF_0000u32, 0xFF00_00FFu32);
        let px = [r, r, b, b, r, r, b, b];
        assert_eq!(scale_down(&px, 4, 2, 2, 1), vec![r, b], "both halves are still there, nothing is cut off");
        assert_eq!(scale_down(&px, 4, 2, 1, 1), vec![0xFF80_0080]);
        // the same size and a larger one: the pixels as they are
        assert_eq!(scale_down(&px, 4, 2, 4, 2), px.to_vec());
        assert_eq!(scale_down(&px, 4, 2, 9, 9), px.to_vec());
        // sizes that do not divide
        let out = scale_down(&vec![0x8040_2010u32; 360 * 240], 360, 240, 254, 169);
        assert_eq!(out.len(), 254 * 169);
        assert!(out.iter().all(|c| *c == 0x8040_2010));
    }

    const PNG: &[u8] = include_bytes!("../tests/fixtures/image.png");
    const JPG: &[u8] = include_bytes!("../tests/fixtures/image.jpg");
    const WEBP: &[u8] = include_bytes!("../tests/fixtures/image.webp");

    fn b64(d: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for ch in d.chunks(3) {
            let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                s.push(if i <= ch.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        s
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-thumbs-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn extensions() {
        for c in ["a.png", "C:\\Users\\Alice\\B.PNG", "c.jpg", "d.JPEG", "e.gif", "f.bmp", "g.webp", "work/demo/screenshot.png"] {
            assert!(is_image(c), "{c}");
        }
        for c in ["a.pdf", "b.png.txt", "png", "C:\\Users\\Alice\\x.png\\file", "c.svg", "", "README"] {
            assert!(!is_image(c), "{c}");
        }
        assert!(is_secret_path(&format!("C:\\Users\\Alice\\{SECRET_DIR}\\a.png")));
        assert!(is_secret_path(&format!("c:/users/alice/{}/x/a.png", SECRET_DIR.to_ascii_uppercase())));
        assert!(is_secret_path(&format!("C:\\Users\\Alice\\{SECRET_DIR}.\\a.png")), "Windows ignores a trailing dot");
        assert!(is_secret_path(&format!("C:\\Users\\Alice\\{SECRET_DIR} \\a.png")));
        assert!(!is_secret_path("C:\\Users\\Alice\\secrets-guide\\a.png"));
    }

    #[test]
    fn network_paths() {
        for p in [
            "\\\\server\\share\\a.png",
            "//server/share/a.png",
            "\\\\?\\UNC\\server\\share\\a.png",
            "\\\\?\\unc\\server\\a.png",
            "\\\\.\\pipe\\x",
            "\\\\server",
        ] {
            assert!(is_network_path(p), "{p}");
        }
        // the system drive is local, a relative path resolves against the local working folder
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        for p in [format!("{system}\\Windows\\a.png"), format!("\\\\?\\{system}\\Windows\\a.png"), "work\\a.png".into(), "a.png".into()] {
            assert!(!is_network_path(&p), "{p}");
        }
    }

    #[test]
    fn thumbnail_size() {
        assert_eq!(thumb_dims(1920, 1080, 360, 240), (360, 203), "wide: width limits");
        assert_eq!(thumb_dims(1080, 1920, 360, 240), (135, 240), "tall: height limits");
        assert_eq!(thumb_dims(100, 50, 360, 240), (100, 50), "small is not enlarged");
        assert_eq!(thumb_dims(5000, 10, 360, 240), (360, 1), "at least 1 px");
        assert_eq!(thumb_dims(1920, 1080, 540, 360), (540, 304), "150 % scale");
        assert_eq!(thumb_dims(0, 10, 360, 240), (0, 0));
    }

    #[test]
    fn base64_round_trip() {
        for d in [&b""[..], b"a", b"ab", b"abc", b"abcd", PNG] {
            assert_eq!(base64_decode(&b64(d)).unwrap(), d);
        }
        assert_eq!(base64_decode("YW Jj\nZA").unwrap(), b"abcd");
        assert!(base64_decode("ab*c").is_none());
    }

    #[test]
    fn media_types() {
        assert_eq!(media_extension("image/png"), Some("png"));
        assert_eq!(media_extension("image/jpeg"), Some("jpg"));
        assert_eq!(media_extension("image/jpg"), Some("jpg"));
        assert_eq!(media_extension("image/svg+xml"), None);
    }

    #[test]
    fn error_texts_are_distinct() {
        let all = [ThumbError::Missing, ThumbError::Unreadable, ThumbError::TooLarge];
        let texts: HashSet<&str> = all.iter().map(|e| e.text()).collect();
        assert_eq!(texts.len(), 3);
    }

    fn result_line(id: &str, media: &str, data: &[u8]) -> String {
        format!(
            "{{\"type\":\"user\",\"timestamp\":\"2026-12-07T20:00:01.000Z\",\"message\":{{\"role\":\"user\",\"content\":[{{\"tool_use_id\":\"{id}\",\"type\":\"tool_result\",\"content\":[{{\"type\":\"image\",\"source\":{{\"type\":\"base64\",\"data\":\"{}\",\"media_type\":\"{media}\"}}}}]}}]}}}}\n",
            b64(data)
        )
    }

    #[test]
    fn source_choice() {
        let d = temp_dir("source");
        let disk = d.join("on-disk.png");
        let transcript = d.join("session.jsonl");
        let first = "{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n".to_string();
        std::fs::write(&transcript, first.clone() + &result_line("toolu_1", "image/png", b"FROM-TRANSCRIPT")).unwrap();
        std::fs::write(&disk, b"FROM-DISK").unwrap();
        let mut o = ImageRef { id: "toolu_1".into(), file: disk.to_string_lossy().into(), transcript: Some((transcript.clone(), first.len() as u64)) };
        // 1. the transcript wins (the next round may have overwritten the disk file)
        let b = load(&o).unwrap();
        assert_eq!((b.origin, b.data.as_slice(), b.extension.as_str()), (Origin::Transcript, &b"FROM-TRANSCRIPT"[..], "png"));
        // wrong position or a foreign id: the transcript is not used, the disk is
        o.transcript = Some((transcript.clone(), 0));
        assert_eq!(load(&o).unwrap().origin, Origin::Disk);
        o.transcript = Some((transcript.clone(), first.len() as u64));
        o.id = "toolu_other".into();
        assert_eq!(load(&o).unwrap().data, b"FROM-DISK");
        // 2. no result in the transcript: disk
        o.transcript = None;
        assert_eq!(load(&o).unwrap().origin, Origin::Disk);
        // 3. not on disk either: a quiet text
        std::fs::remove_file(&disk).unwrap();
        assert_eq!(load(&o).err(), Some(ThumbError::Missing));
        // the secret folder is never read
        o.file = format!("C:\\Users\\Alice\\{SECRET_DIR}\\x.png");
        assert_eq!(load(&o).err(), Some(ThumbError::Unreadable));
        // a network share is refused before any file call (no SMB connection); the host name is reserved, never resolvable
        for f in ["\\\\host.invalid\\share\\x.png", "//host.invalid/share/x.png", "\\\\?\\UNC\\host.invalid\\share\\x.png"] {
            o.file = f.into();
            assert_eq!(load(&o).err(), Some(ThumbError::Unreadable), "{f}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn wic_decoding() {
        let t = WicFactory::new().expect("WIC");
        let n = t.decode(PNG, 360, 240).unwrap();
        assert_eq!((n.source_w, n.source_h, n.w, n.h), (640, 400, 360, 225));
        assert_eq!(n.px.len(), 360 * 225);
        // the top left corner of the image is fully opaque red (tests/fixtures/make_images.py)
        let p = n.px[5 * 360 + 5];
        assert_eq!(p >> 24, 255);
        assert!((p >> 16 & 255) > 200 && (p >> 8 & 255) < 60, "{p:08x}");
        let n = t.decode(JPG, 360, 240).unwrap();
        assert_eq!((n.w, n.h), (360, 225));
        let n = t.decode(WEBP, 180, 120).unwrap();
        assert_eq!((n.w, n.h), (180, 113));
        assert_eq!(t.decode(b"not an image", 360, 240).err(), Some(ThumbError::Unreadable));
        assert_eq!(t.decode(b"", 360, 240).err(), Some(ThumbError::Unreadable));
    }

    fn thumb(bytes: usize) -> Arc<Thumbnail> {
        Arc::new(Thumbnail { w: (bytes / 4) as u32, h: 1, px: vec![0; bytes / 4], source_w: 1, source_h: 1 })
    }

    #[test]
    fn thumb_cache() {
        let mb = 1024 * 1024;
        let mut p = ThumbCache::new(MAX_MEMORY);
        assert!(p.is_empty());
        for i in 0..64 {
            p.insert(format!("n{i}"), thumb(mb));
        }
        assert_eq!((p.len(), p.bytes()), (64, 64 * mb));
        // using n0 saves it, the oldest unused n1 goes out
        assert!(p.get("n0").is_some());
        p.insert("n64".into(), thumb(mb));
        assert!(p.contains("n0") && !p.contains("n1") && p.contains("n64"));
        assert!(p.bytes() <= MAX_MEMORY);
        // the same key again: bytes do not double
        p.insert("n64".into(), thumb(mb));
        assert!(p.bytes() <= MAX_MEMORY && p.len() == 64);
        // one huge thumbnail does not evict itself
        p.insert("huge".into(), thumb(80 * mb));
        assert_eq!(p.len(), 1);
        assert!(p.contains("huge"));
    }

    #[test]
    fn twenty_at_once_off_the_thread() {
        let d = temp_dir("twenty");
        let transcript = d.join("session.jsonl");
        let mut t = String::new();
        let mut pos = Vec::new();
        for i in 0..20 {
            pos.push(t.len() as u64);
            t += &result_line(&format!("toolu_{i}"), "image/png", PNG);
        }
        std::fs::write(&transcript, &t).unwrap();
        let dec = Decoder::new(2, 0, 0);
        let requests = |from: usize| -> Vec<Request> {
            (from..20)
                .map(|i| Request {
                    key: format!("k{i}"),
                    id: format!("toolu_{i}"),
                    source: format!("z{i}"),
                    image: ImageRef { id: format!("toolu_{i}"), file: "C:\\missing\\file.png".into(), transcript: Some((transcript.clone(), pos[i])) },
                    max_w: 360,
                    max_h: 240,
                })
                .collect()
        };
        let start = std::time::Instant::now();
        dec.want(requests(0));
        // the next drawing round sends the same queue: nothing is duplicated
        dec.want(requests(0));
        let mut done = Vec::new();
        while done.len() < 20 && start.elapsed().as_secs() < 30 {
            done.extend(dec.take());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        done.extend(dec.take());
        assert_eq!(done.len(), 20, "every image exactly once");
        assert!(done.iter().all(|v| v.thumb.as_ref().map(|n| (n.w, n.h)) == Ok((360, 225))));
        assert!(!dec.busy());
        drop(dec);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn temp_file_outside_claude() {
        let t = Path::new("C:\\Users\\Alice\\AppData\\Local\\Temp");
        assert_eq!(temp_target(t, "toolu_01Ab", "png").unwrap(), t.join("TrayHawk").join("images").join("toolu_01Ab.png"));
        assert_eq!(temp_target(t, "a/../../b", "exe").unwrap().file_name().unwrap(), "ab.png", "id without slashes, image extensions only");
        assert!(temp_target(Path::new("C:\\Users\\Alice\\.claude-work\\tmp"), "x", "png").is_none());
        assert!(temp_target(t, "", "png").is_none());
        // an image from a transcript is saved to the temp folder, a file on disk is opened as the original
        let d = temp_dir("open");
        let transcript = d.join("session.jsonl");
        std::fs::write(&transcript, result_line("toolu_9", "image/jpeg", JPG)).unwrap();
        let o = ImageRef { id: "toolu_9".into(), file: "C:\\missing\\file.png".into(), transcript: Some((transcript.clone(), 0)) };
        let c = file_to_open(&o, &d).unwrap();
        assert_eq!(c, d.join("TrayHawk").join("images").join("toolu_9.jpg"));
        assert_eq!(std::fs::read(&c).unwrap(), JPG);
        let disk = d.join("original.png");
        std::fs::write(&disk, PNG).unwrap();
        let o = ImageRef { id: "toolu_8".into(), file: disk.to_string_lossy().into(), transcript: None };
        assert_eq!(file_to_open(&o, &d).unwrap(), disk);
        // a fresh copy stays, one older than the age is deleted at start, nothing outside the folder is touched
        assert_eq!(prune_temp_images(&d, TEMP_IMAGE_AGE), 0);
        assert!(c.is_file());
        let ten_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86400);
        std::fs::File::options().write(true).open(&c).unwrap().set_modified(ten_days_ago).unwrap();
        std::fs::File::options().write(true).open(&disk).unwrap().set_modified(ten_days_ago).unwrap();
        assert_eq!(prune_temp_images(&d, TEMP_IMAGE_AGE), 1);
        assert!(!c.exists() && disk.is_file());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
