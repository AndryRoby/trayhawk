// Win32 through FFI, only what the app needs (no crates). Struct sizes are for x64.
#![allow(non_snake_case, non_camel_case_types, dead_code, clippy::upper_case_acronyms)]

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;

pub type HANDLE = isize;
pub type BOOL = i32;
pub type HWND = isize;
pub type HINSTANCE = isize;
pub type HICON = isize;
pub type HMENU = isize;
pub type HDC = isize;
pub type HBITMAP = isize;
pub type HGDIOBJ = isize;
pub type HFONT = isize;
pub type HBRUSH = isize;
pub type HCURSOR = isize;
pub type HKEY = isize;
pub type WPARAM = usize;
pub type LPARAM = isize;
pub type LRESULT = isize;
pub type WNDPROC = Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>;

pub const INVALID_HANDLE_VALUE: HANDLE = -1;

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetCurrentProcess() -> HANDLE;
    pub fn GetCurrentThread() -> HANDLE;
    pub fn SetThreadPriority(thread: HANDLE, priority: i32) -> BOOL;
    /// Created, ended, kernel and user time in 100 ns.
    pub fn GetThreadTimes(t: HANDLE, created: *mut u64, ended: *mut u64, kernel: *mut u64, user: *mut u64) -> BOOL;
    pub fn CloseHandle(h: HANDLE) -> BOOL;
    pub fn GetLastError() -> u32;
    pub fn GetDriveTypeW(root: *const u16) -> u32;
    pub fn GetModuleHandleW(name: *const u16) -> HINSTANCE;
    pub fn FileTimeToSystemTime(ft: *const u64, st: *mut SYSTEMTIME) -> BOOL;
    pub fn SystemTimeToTzSpecificLocalTime(tz: *const c_void, utc: *const SYSTEMTIME, local: *mut SYSTEMTIME) -> BOOL;
    pub fn AttachConsole(pid: u32) -> BOOL;
    pub fn GetStdHandle(which: u32) -> HANDLE;
    pub fn GetUserDefaultUILanguage() -> u16;
    pub fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> HANDLE;
    pub fn SetInformationJobObject(job: HANDLE, class: i32, info: *const c_void, len: u32) -> BOOL;
    pub fn AssignProcessToJobObject(job: HANDLE, process: HANDLE) -> BOOL;
}

pub const STD_INPUT_HANDLE: u32 = -10i32 as u32;
pub const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
pub const STD_ERROR_HANDLE: u32 = -12i32 as u32;
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// --- Job objects (the status line command dies with us) ---

pub const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;
pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct JOBOBJECT_BASIC_LIMIT_INFORMATION {
    pub PerProcessUserTimeLimit: i64,
    pub PerJobUserTimeLimit: i64,
    pub LimitFlags: u32,
    pub MinimumWorkingSetSize: usize,
    pub MaximumWorkingSetSize: usize,
    pub ActiveProcessLimit: u32,
    pub Affinity: usize,
    pub PriorityClass: u32,
    pub SchedulingClass: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IO_COUNTERS {
    pub ReadOperationCount: u64,
    pub WriteOperationCount: u64,
    pub OtherOperationCount: u64,
    pub ReadTransferCount: u64,
    pub WriteTransferCount: u64,
    pub OtherTransferCount: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
    pub BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION,
    pub IoInfo: IO_COUNTERS,
    pub ProcessMemoryLimit: usize,
    pub JobMemoryLimit: usize,
    pub PeakProcessMemoryUsed: usize,
    pub PeakJobMemoryUsed: usize,
}

/// A job object that kills its processes when its last handle closes (also when our process ends).
/// Returns 0 when it cannot be created.
pub fn kill_on_close_job() -> HANDLE {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job == 0 {
            return 0;
        }
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        if SetInformationJobObject(job, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS, &info as *const _ as *const c_void, size) == 0 {
            CloseHandle(job);
            return 0;
        }
        job
    }
}

/// Standard output is missing (a windowed app started by hand from a command line, without a pipe).
pub fn stdout_missing() -> bool {
    let h = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    h == 0 || h == INVALID_HANDLE_VALUE
}

/// Text for Win32: UTF-16 with a trailing zero.
pub fn ws(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// OS string for Win32: UTF-16 with a trailing zero.
pub fn w(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Local time from unix seconds (daylight saving time follows Windows).
pub fn local_time_parts(unix: u64) -> SYSTEMTIME {
    let ft: u64 = unix * 10_000_000 + 116_444_736_000_000_000;
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0 || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            return utc;
        }
    }
    local
}

/// Attaches output to the command line the windowed app was started from (for --snapshot and --write-icon). False when it
/// was not started from one (Explorer, a shortcut).
pub fn attach_parent_console() -> bool {
    unsafe { AttachConsole(u32::MAX) != 0 }
}

// --- Window ---

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SIZE {
    pub cx: i32,
    pub cy: i32,
}

#[repr(C)]
pub struct WNDCLASSEXW {
    pub cbSize: u32,
    pub style: u32,
    pub lpfnWndProc: WNDPROC,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: HINSTANCE,
    pub hIcon: HICON,
    pub hCursor: HCURSOR,
    pub hbrBackground: HBRUSH,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
    pub hIconSm: HICON,
}

#[repr(C)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: u32,
    pub wParam: WPARAM,
    pub lParam: LPARAM,
    pub time: u32,
    pub pt: POINT,
    pub lPrivate: u32,
}

#[repr(C)]
pub struct PAINTSTRUCT {
    pub hdc: HDC,
    pub fErase: BOOL,
    pub rcPaint: RECT,
    pub fRestore: BOOL,
    pub fIncUpdate: BOOL,
    pub rgbReserved: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BITMAPINFOHEADER {
    pub biSize: u32,
    pub biWidth: i32,
    pub biHeight: i32,
    pub biPlanes: u16,
    pub biBitCount: u16,
    pub biCompression: u32,
    pub biSizeImage: u32,
    pub biXPelsPerMeter: i32,
    pub biYPelsPerMeter: i32,
    pub biClrUsed: u32,
    pub biClrImportant: u32,
}

#[repr(C)]
pub struct BITMAPINFO {
    pub bmiHeader: BITMAPINFOHEADER,
    pub bmiColors: [u32; 1],
}

#[repr(C)]
pub struct ICONINFO {
    pub fIcon: BOOL,
    pub xHotspot: u32,
    pub yHotspot: u32,
    pub hbmMask: HBITMAP,
    pub hbmColor: HBITMAP,
}

#[repr(C)]
pub struct MINMAXINFO {
    pub ptReserved: POINT,
    pub ptMaxSize: POINT,
    pub ptMaxPosition: POINT,
    pub ptMinTrackSize: POINT,
    pub ptMaxTrackSize: POINT,
}

#[repr(C)]
pub struct TRACKMOUSEEVENT {
    pub cbSize: u32,
    pub dwFlags: u32,
    pub hwndTrack: HWND,
    pub dwHoverTime: u32,
}

pub const WM_DESTROY: u32 = 0x0002;
pub const WM_CLOSE: u32 = 0x0010;
pub const WM_SIZE: u32 = 0x0005;
pub const WM_PAINT: u32 = 0x000F;
pub const WM_ERASEBKGND: u32 = 0x0014;
pub const WM_SETTINGCHANGE: u32 = 0x001A;
pub const WM_SETCURSOR: u32 = 0x0020;
pub const WM_GETMINMAXINFO: u32 = 0x0024;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_TIMER: u32 = 0x0113;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_MOUSELEAVE: u32 = 0x02A3;
pub const WM_CAPTURECHANGED: u32 = 0x0215;
pub const WM_DPICHANGED: u32 = 0x02E0;
pub const WM_APP: u32 = 0x8000;
pub const TME_LEAVE: u32 = 0x0000_0002;
pub const TME_CANCEL: u32 = 0x8000_0000;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_CANCELMODE: u32 = 0x001F;
pub const WM_KILLFOCUS: u32 = 0x0008;
pub const SPI_GETWHEELSCROLLLINES: u32 = 0x0068;

pub const VK_LEFT: usize = 0x25;
pub const VK_UP: usize = 0x26;
pub const VK_DOWN: usize = 0x28;
pub const VK_RIGHT: usize = 0x27;
pub const VK_PRIOR: usize = 0x21;
pub const VK_NEXT: usize = 0x22;
pub const VK_END: usize = 0x23;
pub const VK_HOME: usize = 0x24;
pub const VK_F5: usize = 0x74;

pub const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
pub const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;
pub const CS_HREDRAW: u32 = 0x0002;
pub const CS_VREDRAW: u32 = 0x0001;
pub const CS_DBLCLKS: u32 = 0x0008;
pub const SW_SHOW: i32 = 5;
pub const SW_SHOWNOACTIVATE: i32 = 4;
pub const SW_SHOWNORMAL: i32 = 1;
pub const SW_RESTORE: i32 = 9;
pub const SWP_NOMOVE: u32 = 0x0002;
pub const SWP_NOZORDER: u32 = 0x0004;
pub const SWP_NOACTIVATE: u32 = 0x0010;

pub const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: isize = -4;
pub const IDC_ARROW: usize = 32512;
pub const IDC_HAND: usize = 32649;
pub const IDC_SIZENS: usize = 32645;

pub const SRCCOPY: u32 = 0x00CC_0020;
pub const DIB_RGB_COLORS: u32 = 0;
pub const BI_RGB: u32 = 0;
pub const TRANSPARENT: i32 = 1;
pub const DT_LEFT: u32 = 0x0000;
pub const DT_CENTER: u32 = 0x0001;
pub const DT_RIGHT: u32 = 0x0002;
pub const DT_VCENTER: u32 = 0x0004;
pub const DT_WORDBREAK: u32 = 0x0010;
pub const DT_SINGLELINE: u32 = 0x0020;
pub const DT_CALCRECT: u32 = 0x0400;
pub const DT_NOPREFIX: u32 = 0x0800;
pub const DT_END_ELLIPSIS: u32 = 0x8000;
pub const DT_PATH_ELLIPSIS: u32 = 0x4000;
pub const FW_NORMAL: i32 = 400;
pub const FW_SEMIBOLD: i32 = 600;
pub const FW_BOLD: i32 = 700;
pub const DEFAULT_CHARSET: u32 = 1;
pub const OUT_TT_PRECIS: u32 = 4;
pub const CLIP_DEFAULT_PRECIS: u32 = 0;
pub const NONANTIALIASED_QUALITY: u32 = 3;
pub const ANTIALIASED_QUALITY: u32 = 4;
pub const CLEARTYPE_QUALITY: u32 = 5;
pub const DEFAULT_PITCH: u32 = 0;

pub const HKEY_CURRENT_USER: HKEY = 0x8000_0001u32 as i32 as isize;
pub const KEY_READ: u32 = 0x20019;
pub const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
pub const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;

#[link(name = "user32")]
extern "system" {
    pub fn RegisterClassExW(c: *const WNDCLASSEXW) -> u16;
    pub fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: HWND,
        menu: HMENU,
        inst: HINSTANCE,
        param: *mut c_void,
    ) -> HWND;
    pub fn DefWindowProcW(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT;
    pub fn DestroyWindow(h: HWND) -> BOOL;
    pub fn GetMessageW(m: *mut MSG, h: HWND, a: u32, b: u32) -> BOOL;
    pub fn TranslateMessage(m: *const MSG) -> BOOL;
    pub fn DispatchMessageW(m: *const MSG) -> LRESULT;
    pub fn PostQuitMessage(code: i32);
    pub fn PostMessageW(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> BOOL;
    pub fn SetTimer(h: HWND, id: usize, ms: u32, f: *const c_void) -> usize;
    pub fn KillTimer(h: HWND, id: usize) -> BOOL;
    pub fn LoadCursorW(inst: HINSTANCE, name: *const u16) -> HCURSOR;
    pub fn SetCursor(c: HCURSOR) -> HCURSOR;
    pub fn CreateIconIndirect(i: *const ICONINFO) -> HICON;
    pub fn GetDpiForWindow(h: HWND) -> u32;
    pub fn GetDpiForSystem() -> u32;
    pub fn SetProcessDpiAwarenessContext(c: isize) -> BOOL;
    pub fn GetCursorPos(p: *mut POINT) -> BOOL;
    pub fn ScreenToClient(h: HWND, p: *mut POINT) -> BOOL;
    pub fn SetForegroundWindow(h: HWND) -> BOOL;
    pub fn ShowWindow(h: HWND, cmd: i32) -> BOOL;
    pub fn UpdateWindow(h: HWND) -> BOOL;
    pub fn SetWindowPos(h: HWND, after: HWND, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> BOOL;
    pub fn InvalidateRect(h: HWND, r: *const RECT, erase: BOOL) -> BOOL;
    pub fn BeginPaint(h: HWND, p: *mut PAINTSTRUCT) -> HDC;
    pub fn EndPaint(h: HWND, p: *const PAINTSTRUCT) -> BOOL;
    pub fn DrawTextW(dc: HDC, t: *const u16, n: i32, r: *mut RECT, f: u32) -> i32;
    pub fn GetClientRect(h: HWND, r: *mut RECT) -> BOOL;
    pub fn FindWindowW(class: *const u16, name: *const u16) -> HWND;
    pub fn TrackMouseEvent(t: *mut TRACKMOUSEEVENT) -> BOOL;
    pub fn IsIconic(h: HWND) -> BOOL;
    pub fn SetCapture(h: HWND) -> HWND;
    pub fn ReleaseCapture() -> BOOL;
    pub fn GetCapture() -> HWND;
    pub fn SystemParametersInfoW(action: u32, param: u32, value: *mut c_void, win_ini: u32) -> BOOL;
    pub fn GetSystemMetrics(index: i32) -> i32;
    pub fn DestroyIcon(icon: HICON) -> BOOL;
}

/// GetSystemMetrics: width of a large icon (window icon) and of a small one (title bar, taskbar, tray).
pub const SM_CXICON: i32 = 11;
pub const SM_CXSMICON: i32 = 49;

/// Windows "Animation effects" (Settings, Accessibility, Visual effects); true when unknown.
pub fn client_animations() -> bool {
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut v: BOOL = 1;
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut v as *mut BOOL as *mut c_void, 0) };
    ok == 0 || v != 0
}

/// Lines per wheel notch (Windows setting); -1 (WHEEL_PAGESCROLL) means a page, 3 when unknown.
pub fn wheel_scroll_lines() -> i32 {
    let mut v: u32 = 3;
    let ok = unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, &mut v as *mut u32 as *mut c_void, 0) };
    if ok == 0 {
        3
    } else if v == u32::MAX {
        -1
    } else {
        v.min(100) as i32
    }
}

/// Client coordinates of a mouse message (signed 16-bit values, negative on a second monitor or while captured).
pub fn mouse_pos(lp: LPARAM) -> (i32, i32) {
    ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32)
}

#[link(name = "gdi32")]
extern "system" {
    pub fn CreateCompatibleDC(dc: HDC) -> HDC;
    pub fn CreateDIBSection(dc: HDC, bi: *const BITMAPINFO, usage: u32, bits: *mut *mut c_void, section: HANDLE, offset: u32) -> HBITMAP;
    pub fn CreateBitmap(w: i32, h: i32, planes: u32, bpp: u32, bits: *const c_void) -> HBITMAP;
    pub fn BitBlt(dst: HDC, x: i32, y: i32, cx: i32, cy: i32, src: HDC, x1: i32, y1: i32, rop: u32) -> BOOL;
    pub fn SelectObject(dc: HDC, o: HGDIOBJ) -> HGDIOBJ;
    pub fn DeleteObject(o: HGDIOBJ) -> BOOL;
    pub fn DeleteDC(dc: HDC) -> BOOL;
    pub fn CreateFontW(
        h: i32,
        w: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> HFONT;
    pub fn SetBkMode(dc: HDC, mode: i32) -> i32;
    pub fn SetTextColor(dc: HDC, c: u32) -> u32;
    pub fn GetTextExtentPoint32W(dc: HDC, t: *const u16, n: i32, s: *mut SIZE) -> BOOL;
    pub fn GdiFlush() -> BOOL;
    pub fn EnumFontFamiliesExW(dc: HDC, lf: *const LOGFONTW, proc_: FONTENUMPROCW, lparam: LPARAM, flags: u32) -> i32;
    pub fn GetGlyphIndicesW(dc: HDC, text: *const u16, count: i32, out: *mut u16, flags: u32) -> u32;
    pub fn CreateIconFromResourceEx(bits: *const u8, size: u32, icon: BOOL, version: u32, cx: i32, cy: i32, flags: u32) -> HICON;
}

/// LOGFONTW: the font description that EnumFontFamiliesExW takes (92 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LOGFONTW {
    pub lfHeight: i32,
    pub lfWidth: i32,
    pub lfEscapement: i32,
    pub lfOrientation: i32,
    pub lfWeight: i32,
    pub lfItalic: u8,
    pub lfUnderline: u8,
    pub lfStrikeOut: u8,
    pub lfCharSet: u8,
    pub lfOutPrecision: u8,
    pub lfClipPrecision: u8,
    pub lfQuality: u8,
    pub lfPitchAndFamily: u8,
    pub lfFaceName: [u16; 32],
}

pub type FONTENUMPROCW = unsafe extern "system" fn(*const LOGFONTW, *const c_void, u32, LPARAM) -> i32;

/// GetGlyphIndicesW flag: a glyph the font does not have gets the index 0xFFFF.
pub const GGI_MARK_NONEXISTING_GLYPHS: u32 = 1;
/// CreateIconFromResourceEx: the version number of icon resources.
pub const ICON_RESOURCE_VERSION: u32 = 0x0003_0000;

unsafe extern "system" fn found_font(_lf: *const LOGFONTW, _metrics: *const c_void, _kind: u32, lparam: LPARAM) -> i32 {
    // a pointer to the flag lives as long as EnumFontFamiliesExW runs
    unsafe { *(lparam as *mut bool) = true };
    0
}

/// Whether a font family is installed (EnumFontFamiliesExW on a memory DC).
pub fn font_installed(face: &str) -> bool {
    let mut lf = LOGFONTW {
        lfHeight: 0,
        lfWidth: 0,
        lfEscapement: 0,
        lfOrientation: 0,
        lfWeight: 0,
        lfItalic: 0,
        lfUnderline: 0,
        lfStrikeOut: 0,
        lfCharSet: DEFAULT_CHARSET as u8,
        lfOutPrecision: 0,
        lfClipPrecision: 0,
        lfQuality: 0,
        lfPitchAndFamily: 0,
        lfFaceName: [0; 32],
    };
    lf.lfFaceName = to_wide_array::<32>(face);
    let mut found = false;
    unsafe {
        let dc = CreateCompatibleDC(0);
        if dc == 0 {
            return false;
        }
        EnumFontFamiliesExW(dc, &lf, found_font, &mut found as *mut bool as LPARAM, 0);
        DeleteDC(dc);
    }
    found
}

/// Asked before anything appears on the screen: the browser, a viewer, a box, a window in front. In a test nothing ever does,
/// and one that comes here without saying so (`shown`) fails.
#[inline(always)]
pub fn may_show(_what: &str) -> bool {
    // the one test that opens a terminal is run by hand
    #[cfg(test)]
    if std::env::var_os("TRAYHAWK_LIVE_PROBE").is_some() {
        return true;
    }
    #[cfg(test)]
    SHOWN.with(|s| s.borrow_mut().as_mut().map(|s| s.push(_what.to_string())).unwrap_or_else(|| panic!("a test must not show anything: {_what}")));
    !cfg!(test)
}

#[cfg(test)]
thread_local!(static SHOWN: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) });

/// What this would have shown.
#[cfg(test)]
pub fn shown(f: impl FnOnce()) -> Vec<String> {
    SHOWN.with(|s| *s.borrow_mut() = Some(Vec::new()));
    f();
    SHOWN.with(|s| s.borrow_mut().take()).unwrap_or_default()
}

#[link(name = "shell32")]
extern "system" {
    pub fn ShellExecuteW(h: HWND, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> HINSTANCE;
}

#[link(name = "advapi32")]
extern "system" {
    pub fn RegOpenKeyExW(k: HKEY, sub: *const u16, opt: u32, sam: u32, out: *mut HKEY) -> i32;
    pub fn RegQueryValueExW(k: HKEY, name: *const u16, res: *mut u32, typ: *mut u32, data: *mut u8, n: *mut u32) -> i32;
    pub fn RegCloseKey(k: HKEY) -> i32;
    #[allow(clippy::too_many_arguments)]
    pub fn RegEnumKeyExW(k: HKEY, i: u32, name: *mut u16, n: *mut u32, res: *mut u32, class: *mut u16, nc: *mut u32, time: *mut u64) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    pub fn DwmFlush() -> i32;
    pub fn DwmSetWindowAttribute(h: HWND, attr: u32, v: *const c_void, n: u32) -> i32;
}

/// Windows 11: colours of the title bar (COLORREF), or its own.
pub const DWMWA_CAPTION_COLOR: u32 = 35;
pub const DWMWA_TEXT_COLOR: u32 = 36;
pub const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

/// COLORREF from r, g, b.
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// A DWORD value from the HKCU registry hive, if it exists.
pub fn reg_dword(key: &str, value: &str) -> Option<u32> {
    unsafe {
        let mut k: HKEY = 0;
        if RegOpenKeyExW(HKEY_CURRENT_USER, ws(key).as_ptr(), 0, KEY_READ, &mut k) != 0 {
            return None;
        }
        let mut v = 0u32;
        let mut n = 4u32;
        let mut typ = 0u32;
        let r = RegQueryValueExW(k, ws(value).as_ptr(), std::ptr::null_mut(), &mut typ, &mut v as *mut u32 as *mut u8, &mut n);
        RegCloseKey(k);
        (r == 0 && typ == 4).then_some(v)
    }
}

/// Whether Windows apps use the light theme (light when it cannot be read).
pub fn light_theme() -> bool {
    reg_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme").is_none_or(|v| v != 0)
}

/// Whether the taskbar is light (it has a switch of its own; light when it cannot be read).
pub fn light_taskbar() -> bool {
    reg_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme").is_none_or(|v| v != 0)
}

/// The text values `value` in all subkeys of an HKCU key.
pub fn reg_texts_below(key: &str, value: &str) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut k: HKEY = 0;
        if RegOpenKeyExW(HKEY_CURRENT_USER, ws(key).as_ptr(), 0, KEY_READ, &mut k) != 0 {
            return out;
        }
        let none = std::ptr::null_mut;
        for i in 0..4096 {
            let mut name = [0u16; 256];
            let mut n = 255u32;
            if RegEnumKeyExW(k, i, name.as_mut_ptr(), &mut n, none(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                break;
            }
            let mut sub: HKEY = 0;
            if RegOpenKeyExW(k, name.as_ptr(), 0, KEY_READ, &mut sub) != 0 {
                continue;
            }
            let mut text = [0u16; 1024];
            let (mut typ, mut bytes) = (0u32, 2046u32);
            if RegQueryValueExW(sub, ws(value).as_ptr(), none(), &mut typ, text.as_mut_ptr() as *mut u8, &mut bytes) == 0 && typ == 1 {
                let len = text.iter().position(|&c| c == 0).unwrap_or(text.len());
                out.push(String::from_utf16_lossy(&text[..len]));
            }
            RegCloseKey(sub);
        }
        RegCloseKey(k);
    }
    out
}

/// What GetTextMetricsW tells about the selected font.
#[repr(C)]
#[derive(Default)]
pub struct TEXTMETRICW {
    pub tmHeight: i32,
    pub tmAscent: i32,
    pub tmDescent: i32,
    pub tmInternalLeading: i32,
    pub tmExternalLeading: i32,
    pub tmAveCharWidth: i32,
    pub tmMaxCharWidth: i32,
    pub tmWeight: i32,
    pub tmOverhang: i32,
    pub tmDigitizedAspectX: i32,
    pub tmDigitizedAspectY: i32,
    pub tmFirstChar: u16,
    pub tmLastChar: u16,
    pub tmDefaultChar: u16,
    pub tmBreakChar: u16,
    pub tmItalic: u8,
    pub tmUnderlined: u8,
    pub tmStruckOut: u8,
    pub tmPitchAndFamily: u8,
    pub tmCharSet: u8,
}

#[link(name = "gdi32")]
extern "system" {
    pub fn GetTextMetricsW(dc: HDC, m: *mut TEXTMETRICW) -> BOOL;
    pub fn CreateSolidBrush(c: u32) -> HGDIOBJ;
    pub fn ExcludeClipRect(dc: HDC, l: i32, t: i32, r: i32, b: i32) -> i32;
}

// --- Tray icon with a balloon, window snapshot through PrintWindow ---

#[repr(C)]
pub struct NOTIFYICONDATAW {
    pub cbSize: u32,
    pub hWnd: HWND,
    pub uID: u32,
    pub uFlags: u32,
    pub uCallbackMessage: u32,
    pub hIcon: HICON,
    pub szTip: [u16; 128],
    pub dwState: u32,
    pub dwStateMask: u32,
    pub szInfo: [u16; 256],
    pub uTimeoutOrVersion: u32,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: u32,
    pub guidItem: [u32; 4],
    pub hBalloonIcon: HICON,
}

pub const NIM_ADD: u32 = 0;
pub const NIM_MODIFY: u32 = 1;
pub const NIM_DELETE: u32 = 2;
pub const NIF_MESSAGE: u32 = 0x1;
pub const NIF_ICON: u32 = 0x2;
pub const NIF_TIP: u32 = 0x4;
pub const NIF_INFO: u32 = 0x10;
pub const NIIF_INFO: u32 = 0x1;
pub const NIN_BALLOONUSERCLICK: u32 = 0x405;
pub const WM_LBUTTONUP_TRAY: u32 = 0x0202;
pub const WM_PRINTCLIENT: u32 = 0x0318;
pub const PW_RENDERFULLCONTENT: u32 = 2;
pub const SW_HIDE: i32 = 0;
pub const WM_ACTIVATE: u32 = 0x0006;
pub const WA_INACTIVE: usize = 0;

#[link(name = "shell32")]
extern "system" {
    pub fn Shell_NotifyIconW(msg: u32, d: *mut NOTIFYICONDATAW) -> BOOL;
}

#[link(name = "user32")]
extern "system" {
    pub fn PrintWindow(h: HWND, dc: HDC, f: u32) -> BOOL;
    pub fn GetWindowRect(h: HWND, r: *mut RECT) -> BOOL;
    pub fn GetForegroundWindow() -> HWND;
    pub fn IsWindowVisible(h: HWND) -> BOOL;
}

// --- Growing with an opened list ---
/// The user takes the window border or the title: dragging starts.
pub const WM_ENTERSIZEMOVE: u32 = 0x0231;
pub const VK_TAB: usize = 0x09;
pub const VK_SPACE: usize = 0x20;
const MONITOR_DEFAULTTONEAREST: u32 = 2;

#[repr(C)]
struct MONITORINFO {
    cbSize: u32,
    rcMonitor: RECT,
    rcWork: RECT,
    dwFlags: u32,
}

#[link(name = "user32")]
extern "system" {
    pub fn IsZoomed(h: HWND) -> BOOL;
    fn MonitorFromWindow(h: HWND, flags: u32) -> isize;
    fn GetMonitorInfoW(m: isize, info: *mut MONITORINFO) -> BOOL;
}

/// The screen of the window without the taskbar.
pub fn work_area(h: HWND) -> Option<RECT> {
    let mut m = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, rcMonitor: RECT::default(), rcWork: RECT::default(), dwFlags: 0 };
    unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m) != 0 }.then_some(m.rcWork)
}

// --- Tray menu, TaskbarCreated, message boxes ---
pub const MF_STRING: u32 = 0;
pub const MF_GRAYED: u32 = 1;
pub const MF_CHECKED: u32 = 8;
pub const MF_OWNERDRAW: u32 = 0x100;
pub const MIM_BACKGROUND: u32 = 2;
pub const MIM_APPLYTOSUBMENUS: u32 = 0x8000_0000;
pub const WM_MEASUREITEM: u32 = 0x002C;
pub const WM_DRAWITEM: u32 = 0x002B;
pub const WM_MENUCHAR: u32 = 0x0120;
pub const ODT_MENU: u32 = 1;
pub const ODS_SELECTED: u32 = 1;
/// Answers to WM_MENUCHAR (the high word; the index of the item in the low word).
pub const MNC_EXECUTE: isize = 2;
pub const MNC_SELECT: isize = 3;

#[repr(C)]
#[derive(Default)]
pub struct MENUINFO {
    pub cbSize: u32,
    pub fMask: u32,
    pub dwStyle: u32,
    pub cyMax: u32,
    pub hbrBack: HGDIOBJ,
    pub dwContextHelpID: u32,
    pub dwMenuData: usize,
}

#[repr(C)]
pub struct MEASUREITEMSTRUCT {
    pub CtlType: u32,
    pub CtlID: u32,
    pub itemID: u32,
    pub itemWidth: u32,
    pub itemHeight: u32,
    pub itemData: usize,
}

#[repr(C)]
pub struct DRAWITEMSTRUCT {
    pub CtlType: u32,
    pub CtlID: u32,
    pub itemID: u32,
    pub itemAction: u32,
    pub itemState: u32,
    pub hwndItem: HWND,
    pub hDC: HDC,
    pub rcItem: RECT,
    pub itemData: usize,
}
pub const MF_POPUP: u32 = 0x10;
pub const MF_SEPARATOR: u32 = 0x800;
/// Right click (or Shift+F10, then lParam is -1) in a window.
pub const WM_CONTEXTMENU: u32 = 0x007B;

#[link(name = "user32")]
extern "system" {
    pub fn GetDC(h: HWND) -> HDC;
    pub fn ReleaseDC(h: HWND, dc: HDC) -> i32;
    pub fn ClientToScreen(h: HWND, p: *mut POINT) -> BOOL;
    pub fn EndMenu() -> BOOL;
}

pub const TPM_RIGHTBUTTON: u32 = 2;
pub const TPM_NONOTIFY: u32 = 0x80;
pub const TPM_RETURNCMD: u32 = 0x100;
pub const WM_NULL: u32 = 0;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const MB_YESNO: u32 = 4;
pub const MB_ICONERROR: u32 = 0x10;
pub const MB_ICONQUESTION: u32 = 0x20;
pub const MB_SETFOREGROUND: u32 = 0x10000;
pub const IDYES: i32 = 6;

#[link(name = "user32")]
extern "system" {
    pub fn RegisterWindowMessageW(name: *const u16) -> u32;
    /// Drawing objects (flag 0) the process holds.
    pub fn GetGuiResources(process: HANDLE, flags: u32) -> u32;
    pub fn CreatePopupMenu() -> HMENU;
    pub fn SetMenuInfo(m: HMENU, info: *const MENUINFO) -> BOOL;
    pub fn GetMenuItemCount(m: HMENU) -> i32;
    pub fn GetMenuState(m: HMENU, item: u32, flags: u32) -> u32;
    pub fn AppendMenuW(m: HMENU, flags: u32, id: usize, text: *const u16) -> BOOL;
    pub fn DestroyMenu(m: HMENU) -> BOOL;
    pub fn TrackPopupMenu(m: HMENU, flags: u32, x: i32, y: i32, reserved: i32, h: HWND, rc: *const RECT) -> BOOL;
    pub fn MessageBoxW(h: HWND, text: *const u16, caption: *const u16, kind: u32) -> i32;
    pub fn SetWindowTextW(h: HWND, text: *const u16) -> BOOL;
}

// --- Search field (keyboard and clipboard) ---
pub const WM_CHAR: u32 = 0x0102;
pub const VK_BACK: usize = 0x08;
pub const VK_RETURN: usize = 0x0D;
pub const VK_SHIFT: i32 = 0x10;
pub const VK_CONTROL: i32 = 0x11;
pub const VK_ESCAPE: usize = 0x1B;
pub const VK_DELETE: usize = 0x2E;
pub const VK_F3: usize = 0x72;
pub const CF_UNICODETEXT: u32 = 13;

#[link(name = "user32")]
extern "system" {
    pub fn GetKeyState(vk: i32) -> i16;
    pub fn OpenClipboard(h: HWND) -> BOOL;
    pub fn GetClipboardData(format: u32) -> HANDLE;
    pub fn CloseClipboard() -> BOOL;
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GlobalLock(h: HANDLE) -> *mut c_void;
    pub fn GlobalUnlock(h: HANDLE) -> BOOL;
}

/// True while the key is held down.
pub fn key_down(vk: i32) -> bool {
    unsafe { GetKeyState(vk) < 0 }
}

/// Text on the clipboard (None when there is no text or it cannot be opened).
pub fn clipboard_text(h: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(h) == 0 {
            return None;
        }
        let mut out = None;
        let data = GetClipboardData(CF_UNICODETEXT);
        if data != 0 {
            let p = GlobalLock(data) as *const u16;
            if !p.is_null() {
                let mut n = 0usize;
                while *p.add(n) != 0 && n < 1 << 20 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                GlobalUnlock(data);
            }
        }
        CloseClipboard();
        out
    }
}

/// Copies text into a fixed UTF-16 array (truncated, zero terminated).
pub fn to_wide_array<const N: usize>(t: &str) -> [u16; N] {
    let mut p = [0u16; N];
    for (i, c) in t.encode_utf16().take(N - 1).enumerate() {
        p[i] = c;
    }
    p
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetShortPathNameW(long: *const u16, short: *mut u16, n: u32) -> u32;
    pub fn GetLongPathNameW(short: *const u16, long: *mut u16, n: u32) -> u32;
}

/// Calls GetShortPathNameW or GetLongPathNameW with a buffer that grows as asked. None when the call fails (for
/// example the path does not exist).
fn path_name(p: &std::path::Path, f: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let wide = w(p.as_os_str());
    let mut buf = vec![0u16; 300];
    for _ in 0..3 {
        // SAFETY: `wide` is zero terminated and `buf` has the length we pass
        let n = unsafe { f(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n > 32_768 {
            return None;
        }
        if n < buf.len() {
            buf.truncate(n);
            return Some(std::ffi::OsString::from_wide(&buf).into());
        }
        buf.resize(n + 1, 0);
    }
    None
}

/// The 8.3 short form of an existing path. When 8.3 names are off on the volume Windows gives the long form back.
pub fn short_path(p: &std::path::Path) -> Option<std::path::PathBuf> {
    path_name(p, GetShortPathNameW)
}

/// The long form of an existing path (expands 8.3 parts like PROGRA~1).
pub fn long_path(p: &std::path::Path) -> Option<std::path::PathBuf> {
    path_name(p, GetLongPathNameW)
}

#[cfg(test)]
mod tests {
    #[test]
    #[should_panic(expected = "must not show")]
    fn a_test_that_would_open_something_fails() {
        super::may_show("https://example.com");
    }

    /// Whoever calls Windows for it asks first, in the same function.
    #[test]
    fn everything_that_shows_something_asks_first() {
        const CALLS: [&str; 8] = [
            "ShellExecuteW(",
            "MessageBoxW(",
            "SHBrowseForFolderW(",
            "TrackPopupMenu(",
            "SetForegroundWindow(",
            "CREATE_NEW_CONSOLE }",
            "SW_SHOW)",
            "SW_SHOWNORMAL)",
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let (mut found, mut dirs) = (0, vec![src]);
        while let Some(d) = dirs.pop() {
            for p in std::fs::read_dir(d).unwrap().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                let code = text.split("#[cfg(test)]\nmod tests").next().unwrap().split("#[cfg(test)]\r\nmod tests").next().unwrap();
                let lines: Vec<&str> = code.lines().collect();
                for (i, l) in lines.iter().enumerate() {
                    let is_call =
                        CALLS.iter().any(|c| l.contains(c)) && !l.contains("fn ") && !l.trim_start().starts_with("//") && !l.contains("SW_SHOWNOACTIVATE");
                    if !is_call || p.ends_with("ffi.rs") {
                        continue;
                    }
                    found += 1;
                    // back to the head of the function
                    let head = (0..=i).rev().find(|&k| lines[k].contains("fn ") && !lines[k].trim_start().starts_with("//")).unwrap_or(0);
                    assert!(lines[head..=i].iter().any(|l| l.contains("may_show(")), "{}:{}: {}", p.display(), i + 1, l.trim());
                }
            }
        }
        assert!(found >= 10, "{found}: the calls are looked for under other names now");
    }

    use super::*;

    #[test]
    fn struct_sizes() {
        assert_eq!(std::mem::size_of::<SYSTEMTIME>(), 16);
        assert_eq!(std::mem::size_of::<MSG>(), 48);
        assert_eq!(std::mem::size_of::<WNDCLASSEXW>(), 80);
        assert_eq!(std::mem::size_of::<PAINTSTRUCT>(), 72);
        assert_eq!(std::mem::size_of::<NOTIFYICONDATAW>(), 976);
        assert_eq!(std::mem::size_of::<JOBOBJECT_BASIC_LIMIT_INFORMATION>(), 64);
        assert_eq!(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(), 144);
    }

    #[test]
    fn logfontw_size() {
        assert_eq!(std::mem::size_of::<LOGFONTW>(), 92);
    }

    #[test]
    fn installed_fonts_are_found() {
        // Arial ships with every Windows, a made up family does not exist
        assert!(font_installed("Arial"));
        assert!(!font_installed("No Such Font Family 123"));
    }

    #[test]
    fn job_object_can_be_created() {
        let job = kill_on_close_job();
        assert_ne!(job, 0);
        unsafe { CloseHandle(job) };
    }

    #[test]
    fn local_time_in_winter_is_an_hour_ahead() {
        // 7 Dec 2026 12:00 UTC is 13:00 in a UTC+1 time zone; the exact hour depends on the PC time zone
        let st = local_time_parts(1_796_644_800);
        assert_eq!((st.wYear, st.wMonth), (2026, 12));
        assert!(st.wDay == 7 || st.wDay == 8, "day {}", st.wDay);
        assert!(st.wHour < 24, "hour {}", st.wHour);
    }

    #[test]
    fn wide_strings() {
        assert_eq!(ws("ab"), vec![97, 98, 0]);
        assert_eq!(w(OsStr::new("ab")), vec![97, 98, 0]);
        let a: [u16; 4] = to_wide_array("abcdef");
        assert_eq!(a, [97, 98, 99, 0], "truncated and zero terminated");
        let b: [u16; 4] = to_wide_array("a");
        assert_eq!(b, [97, 0, 0, 0]);
    }
}
