// Start with Windows: a shortcut TrayHawk.lnk (target trayhawk.exe, argument --tray) in the Startup folder of the user,
// %APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup. The registry is never used. The shortcut is made and read
// through the Windows shell (COM IShellLinkW and IPersistFile, called through their vtables). TRAYHAWK_STARTUP_DIR
// replaces the folder (tests and snapshots).
use std::ffi::c_void;
use std::path::{Path, PathBuf};

pub const LINK_NAME: &str = "TrayHawk.lnk";
pub const LINK_ARGS: &str = "--tray";

#[repr(C)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

const OLE_TAIL: [u8; 8] = [0xC0, 0, 0, 0, 0, 0, 0, 0x46];
const CLSID_SHELL_LINK: Guid = Guid { data1: 0x0002_1401, data2: 0, data3: 0, data4: OLE_TAIL };
const IID_ISHELL_LINK_W: Guid = Guid { data1: 0x0002_14F9, data2: 0, data3: 0, data4: OLE_TAIL };
const IID_IPERSIST_FILE: Guid = Guid { data1: 0x0000_010B, data2: 0, data3: 0, data4: OLE_TAIL };
const CLSCTX_INPROC_SERVER: u32 = 1;
const COINIT_APARTMENTTHREADED: u32 = 2;
const STGM_READ: u32 = 0;

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, ctx: u32, iid: *const Guid, out: *mut *mut c_void) -> i32;
}

// vtable slots (IUnknown 0..2, then the methods in the order of the SDK headers)
const RELEASE: usize = 2;
const SL_SET_DESCRIPTION: usize = 7;
const SL_SET_WORKING_DIRECTORY: usize = 9;
const SL_GET_ARGUMENTS: usize = 10;
const SL_SET_ARGUMENTS: usize = 11;
const SL_SET_PATH: usize = 20;
const SL_GET_PATH: usize = 3;
const PF_LOAD: usize = 5;
const PF_SAVE: usize = 6;

unsafe fn slot(obj: *mut c_void, i: usize) -> usize {
    let vt = *(obj as *const *const usize);
    *vt.add(i)
}

type SetStr = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
type GetStr = unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> i32;
type GetPath = unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32;
type QueryInterface = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
type Release = unsafe extern "system" fn(*mut c_void) -> u32;
type Load = unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32;
type Save = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;

fn ws(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_ws(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())])
}

/// COM initialized (single-threaded apartment) for the current thread while it lives.
pub struct ComThread(bool);

impl ComThread {
    pub fn new() -> ComThread {
        ComThread(unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) } >= 0)
    }
}

impl Default for ComThread {
    fn default() -> Self {
        ComThread::new()
    }
}

impl Drop for ComThread {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// A shell link object and its IPersistFile, released on drop (before COM of the thread ends).
struct Link {
    sl: *mut c_void,
    pf: *mut c_void,
    _com: ComThread,
}

impl Link {
    fn new() -> Result<Link, String> {
        unsafe {
            let mut l = Link { sl: std::ptr::null_mut(), pf: std::ptr::null_mut(), _com: ComThread::new() };
            let hr = CoCreateInstance(&CLSID_SHELL_LINK, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_ISHELL_LINK_W, &mut l.sl);
            if hr < 0 || l.sl.is_null() {
                return Err(format!("ShellLink 0x{hr:08X}"));
            }
            let qi: QueryInterface = std::mem::transmute(slot(l.sl, 0));
            let hr = qi(l.sl, &IID_IPERSIST_FILE, &mut l.pf);
            if hr < 0 || l.pf.is_null() {
                return Err(format!("IPersistFile 0x{hr:08X}"));
            }
            Ok(l)
        }
    }

    fn set(&self, i: usize, s: &str) -> Result<(), String> {
        let w = ws(s);
        let hr = unsafe { (std::mem::transmute::<usize, SetStr>(slot(self.sl, i)))(self.sl, w.as_ptr()) };
        if hr < 0 {
            Err(format!("0x{hr:08X}"))
        } else {
            Ok(())
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        unsafe {
            for p in [self.pf, self.sl] {
                if !p.is_null() {
                    (std::mem::transmute::<usize, Release>(slot(p, RELEASE)))(p);
                }
            }
        }
    }
}

/// The Startup folder: TRAYHAWK_STARTUP_DIR, otherwise %APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup.
pub fn startup_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("TRAYHAWK_STARTUP_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|a| PathBuf::from(a).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"))
}

/// Whether the shortcut exists in the folder.
pub fn is_enabled_in(dir: &Path) -> bool {
    dir.join(LINK_NAME).is_file()
}

#[cfg(test)]
fn test_guard(p: &Path) {
    let root = std::env::temp_dir().join("trayhawk");
    assert!(p.starts_with(&root), "tests write only under {}: {}", root.display(), p.display());
}

/// Creates (or replaces) the shortcut to `exe` with --tray in the folder.
pub fn enable_in(dir: &Path, exe: &Path) -> Result<(), String> {
    #[cfg(test)]
    test_guard(dir);
    let l = Link::new()?;
    l.set(SL_SET_PATH, &exe.to_string_lossy())?;
    l.set(SL_SET_ARGUMENTS, LINK_ARGS)?;
    l.set(SL_SET_DESCRIPTION, "TrayHawk")?;
    if let Some(wd) = exe.parent() {
        l.set(SL_SET_WORKING_DIRECTORY, &wd.to_string_lossy())?;
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let target = ws(&dir.join(LINK_NAME).to_string_lossy());
    let hr = unsafe { (std::mem::transmute::<usize, Save>(slot(l.pf, PF_SAVE)))(l.pf, target.as_ptr(), 1) };
    if hr < 0 {
        return Err(format!("saving the shortcut failed: 0x{hr:08X}"));
    }
    Ok(())
}

/// Deletes the shortcut (no shortcut is fine).
pub fn disable_in(dir: &Path) -> Result<(), String> {
    #[cfg(test)]
    test_guard(dir);
    match std::fs::remove_file(dir.join(LINK_NAME)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Target and arguments of a shortcut file.
pub fn read_link(path: &Path) -> Result<(String, String), String> {
    let l = Link::new()?;
    let p = ws(&path.to_string_lossy());
    unsafe {
        let hr = (std::mem::transmute::<usize, Load>(slot(l.pf, PF_LOAD)))(l.pf, p.as_ptr(), STGM_READ);
        if hr < 0 {
            return Err(format!("0x{hr:08X}"));
        }
        let mut target = vec![0u16; 1024];
        let mut args = vec![0u16; 1024];
        (std::mem::transmute::<usize, GetPath>(slot(l.sl, SL_GET_PATH)))(l.sl, target.as_mut_ptr(), 1024, std::ptr::null_mut(), 0);
        (std::mem::transmute::<usize, GetStr>(slot(l.sl, SL_GET_ARGUMENTS)))(l.sl, args.as_mut_ptr(), 1024);
        Ok((from_ws(&target), from_ws(&args)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_size() {
        assert_eq!(std::mem::size_of::<Guid>(), 16);
    }

    #[test]
    fn startup_link_in_temp_dir() {
        let dir = std::env::temp_dir().join("trayhawk").join(format!("startup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(dir.starts_with(std::env::temp_dir()));
        assert!(!is_enabled_in(&dir));
        let exe = std::env::current_exe().unwrap();
        enable_in(&dir, &exe).unwrap();
        assert!(is_enabled_in(&dir));
        let (target, args) = read_link(&dir.join(LINK_NAME)).unwrap();
        assert_eq!(args, "--tray");
        assert_eq!(target.to_lowercase(), exe.to_string_lossy().to_lowercase());
        disable_in(&dir).unwrap();
        assert!(!is_enabled_in(&dir));
        disable_in(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
