// What changed in the transcripts of an account since the last look, told by Windows (ReadDirectoryChangesW).
// Opening every transcript once per round to ask for its change time was nearly all the CPU TrayHawk used with many
// sessions. With a watch only the files that did change are opened. No thread: the owner asks (`poll`) in its own round.
// Whenever a watch cannot say what changed (just started, too many changes at once, a network folder, the folder is gone)
// the answer is `Changes::Unknown` and the caller lists the folders itself, as it also does from time to time anyway.
// The account folder is watched, not its `projects`: an open handle inside of a folder keeps it from being renamed, one on
// the folder itself does not.
use crate::ffi::HANDLE;
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

/// Room for the changes between two rounds (in 4-byte units: 32 kB, about 80 long paths). More are reported as unknown.
const BUFFER: usize = 8 * 1024;
/// A folder that could not be watched is tried again after this many seconds.
const RETRY_S: i64 = 60;

const FILE_LIST_DIRECTORY: u32 = 1;
const SHARE_ALL: u32 = 7;
/// FILE_FLAG_BACKUP_SEMANTICS (a folder) and FILE_FLAG_OVERLAPPED (never wait).
const FLAGS: u32 = 0x0200_0000 | 0x4000_0000;
/// FILE_NAME, DIR_NAME, SIZE and LAST_WRITE.
const FILTER: u32 = 0x1 | 0x2 | 0x8 | 0x10;
const ERROR_IO_INCOMPLETE: u32 = 996;
const ACTION_MODIFIED: u32 = 3;

#[repr(C)]
#[derive(Default)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: HANDLE,
}

#[link(name = "kernel32")]
extern "system" {
    fn ReadDirectoryChangesW(
        dir: HANDLE,
        buffer: *mut u32,
        len: u32,
        subtree: i32,
        filter: u32,
        returned: *mut u32,
        overlapped: *mut Overlapped,
        completion: *const std::ffi::c_void,
    ) -> i32;
    fn GetOverlappedResult(h: HANDLE, overlapped: *mut Overlapped, bytes: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(h: HANDLE, overlapped: *mut Overlapped) -> i32;
    fn GetFinalPathNameByHandleW(h: HANDLE, path: *mut u16, len: u32, flags: u32) -> u32;
    fn GetLastError() -> u32;
}

/// One changed path, relative to the watched folder.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Change {
    pub path: PathBuf,
    /// Added, removed or renamed (false: only written to).
    pub entry: bool,
}

#[derive(Debug, PartialEq)]
pub enum Changes {
    /// Everything that changed since the last call, each path once.
    Known(Vec<Change>),
    /// Anything may have changed.
    Unknown,
}

/// A running request. Windows writes into both boxes until it completes or is cancelled, so they are freed only after that.
struct Request {
    dir: std::fs::File,
    /// Where the folder really was when the watch started.
    path: Vec<u16>,
    buffer: *mut [u32; BUFFER],
    overlapped: *mut Overlapped,
}

impl Request {
    fn start(folder: &Path) -> Option<Request> {
        // a network folder reports changes unreliably
        if crate::thumbnails::is_network_path(&folder.to_string_lossy()) {
            return None;
        }
        let dir = std::fs::File::options().access_mode(FILE_LIST_DIRECTORY).share_mode(SHARE_ALL).custom_flags(FLAGS).open(folder).ok()?;
        let path = final_path(&dir);
        // a link to a network folder
        if path.is_empty() || String::from_utf16_lossy(&path).starts_with(r"\\?\UNC\") {
            return None;
        }
        let r = Request { dir, path, buffer: Box::into_raw(Box::new([0; BUFFER])), overlapped: Box::into_raw(Box::default()) };
        // a request that never started leaves nothing to cancel: Drop asks and gets "not found"
        r.issue().then_some(r)
    }

    fn handle(&self) -> HANDLE {
        self.dir.as_raw_handle() as HANDLE
    }

    fn issue(&self) -> bool {
        // SAFETY: both pointers come from Box::into_raw and live until Drop; no request is running (just made or completed).
        unsafe {
            *self.overlapped = Overlapped::default();
            ReadDirectoryChangesW(self.handle(), self.buffer.cast(), (BUFFER * 4) as u32, 1, FILTER, std::ptr::null_mut(), self.overlapped, std::ptr::null())
                != 0
        }
    }

    /// Ok(None): nothing yet. Ok(Some(bytes)): completed. Err: the watch is broken.
    fn completed(&self) -> Result<Option<usize>, ()> {
        let mut bytes = 0;
        // SAFETY: the handle and the structure belong to the request started by `issue`.
        unsafe {
            if GetOverlappedResult(self.handle(), self.overlapped, &mut bytes, 0) != 0 {
                return Ok(Some(bytes as usize));
            }
            if GetLastError() == ERROR_IO_INCOMPLETE {
                Ok(None)
            } else {
                Err(())
            }
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        let mut bytes = 0;
        // SAFETY: after the cancelled (or already completed) request ended, Windows does not touch the boxes any more.
        unsafe {
            if CancelIoEx(self.handle(), self.overlapped) != 0 || GetLastError() != 1168 {
                GetOverlappedResult(self.handle(), self.overlapped, &mut bytes, 1);
            }
            drop(Box::from_raw(self.buffer));
            drop(Box::from_raw(self.overlapped));
        }
    }
}

/// The real path of an open folder, empty when Windows does not tell.
fn final_path(dir: &std::fs::File) -> Vec<u16> {
    let mut path = vec![0u16; 1024];
    // SAFETY: the length is the one of the buffer.
    let n = unsafe { GetFinalPathNameByHandleW(dir.as_raw_handle() as HANDLE, path.as_mut_ptr(), path.len() as u32, 0) } as usize;
    path.truncate(if n < path.len() { n } else { 0 });
    path
}

/// Watches one folder with everything below it. Use it on one thread: Windows ends a request with the thread that made it.
#[derive(Default)]
pub struct Watch {
    request: Option<Request>,
    tried_at: Option<i64>,
}

impl Watch {
    /// Whether changes are being recorded (otherwise every `poll` says Unknown).
    pub fn is_on(&self) -> bool {
        self.request.is_some()
    }

    /// Ends the watch when its folder was renamed or moved: another one may be in its place by now, so `poll` starts again.
    pub fn check_place(&mut self) {
        if self.request.as_ref().is_some_and(|r| final_path(&r.dir) != r.path) {
            *self = Watch::default();
        }
    }

    /// The changes since the last call; never waits. The first call starts the watch and says Unknown, so what the
    /// caller lists after it and what the next call reports leave no gap.
    pub fn poll(&mut self, folder: &Path, t: i64) -> Changes {
        let Some(r) = &self.request else {
            if self.tried_at.is_none_or(|l| !(0..RETRY_S).contains(&(t - l))) {
                self.tried_at = Some(t);
                self.request = Request::start(folder);
            }
            return Changes::Unknown;
        };
        let mut out = HashSet::new();
        // more than one completed request per round only when changes keep coming while they are read
        for _ in 0..8 {
            match r.completed() {
                Ok(None) => break,
                Ok(Some(bytes)) => {
                    // SAFETY: the request completed, nobody writes into the buffer until `issue`.
                    let known = bytes > 0 && parse(unsafe { &*r.buffer }, bytes, &mut out);
                    if !r.issue() {
                        self.request = None;
                        return Changes::Unknown;
                    }
                    if !known {
                        return Changes::Unknown;
                    }
                }
                Err(()) => {
                    self.request = None;
                    return Changes::Unknown;
                }
            }
        }
        Changes::Known(out.into_iter().collect())
    }
}

/// FILE_NOTIFY_INFORMATION records: offset of the next one, action, length of the name in bytes, the name in UTF-16.
/// False when they do not fit (nothing of them may be trusted then).
fn parse(buffer: &[u32], bytes: usize, out: &mut HashSet<Change>) -> bool {
    // the last name may end in the middle of a unit
    let words = &buffer[..bytes.div_ceil(4).min(buffer.len())];
    let mut at = 0;
    loop {
        let Some(&[next, action, len]) = words.get(at..at + 3) else { return false };
        let units = len as usize / 2;
        let Some(name) = words.get(at + 3..at + 3 + units.div_ceil(2)) else { return false };
        let name: Vec<u16> = name.iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]).take(units).collect();
        if next % 4 != 0 {
            return false;
        }
        out.insert(Change { path: PathBuf::from(OsString::from_wide(&name)), entry: action != ACTION_MODIFIED });
        if next == 0 {
            return true;
        }
        at += next as usize / 4;
    }
}

// --- What a changed path means in an account folder ---

#[derive(Debug, PartialEq)]
pub enum Item {
    /// The main transcript of a session.
    Main(PathBuf),
    /// An agent transcript and the main transcript of its session.
    Agent { file: PathBuf, session: PathBuf },
    /// A folder of a session came, went or was renamed: its agents have to be looked up again.
    SessionFolder(PathBuf),
    /// Nothing the scanners read.
    Other,
    /// Only a listing tells what this means: a project folder or `projects` itself came, went or was renamed, or a
    /// program used a short 8.3 name.
    Unclear,
}

/// Below this depth agent transcripts are not looked for (the same limit as the folder walk).
const MAX_PARTS: usize = 10;

/// `projects`: the full path of that folder; `c.path` is relative to the account folder above it.
pub fn classify(projects: &Path, c: &Change) -> Item {
    let mut parts = c.path.components();
    if !parts.next().is_some_and(|p| p.as_os_str().eq_ignore_ascii_case("projects")) {
        return Item::Other;
    }
    let rest = parts.as_path();
    let parts: Vec<String> = rest.components().map(|p| p.as_os_str().to_string_lossy().into_owned()).collect();
    let full = || projects.join(rest);
    let transcript = parts.last().is_some_and(|n| n.ends_with(".jsonl"));
    let session = || {
        let mut s = projects.join(&parts[0]);
        s.push(format!("{}.jsonl", parts[1]));
        s
    };
    // a project folder may have a ~ of its own (C--Users-ALICE~1-work); then only the rest of the path tells
    if parts.iter().skip(1).any(|p| p.contains('~')) {
        return Item::Unclear;
    }
    match parts.len() {
        // a folder is also "written to" with every new file in it
        0 | 1 if c.entry => Item::Unclear,
        0 | 1 => Item::Other,
        2 if transcript => Item::Main(full()),
        2 if c.entry && rest.extension().is_none() => Item::SessionFolder(session()),
        2 => Item::Other,
        n if n > MAX_PARTS || !matches!(parts[2].as_str(), "subagents" | "workflows") => Item::Other,
        _ if transcript && parts.last().is_some_and(|n| n.starts_with("agent-")) => Item::Agent { file: full(), session: session() },
        _ if c.entry && rest.extension().is_none() => Item::SessionFolder(session()),
        _ => Item::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Polls until `done` (Windows may report a change a moment later); gives everything that came.
    fn collect(w: &mut Watch, dir: &Path, done: impl Fn(&HashSet<Change>) -> bool) -> HashSet<Change> {
        let (start, mut all) = (Instant::now(), HashSet::new());
        while start.elapsed() < Duration::from_secs(10) {
            match w.poll(dir, 0) {
                Changes::Known(v) => all.extend(v),
                Changes::Unknown => panic!("the watch lost changes"),
            }
            if done(&all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("not reported: {all:?}");
    }

    #[test]
    fn size_of_the_win32_structure() {
        assert_eq!(std::mem::size_of::<Overlapped>(), 32);
    }

    #[test]
    fn reports_writes_new_files_and_removals() {
        let dir = temp_dir("basic");
        std::fs::create_dir_all(dir.join("p")).unwrap();
        std::fs::write(dir.join("p").join("a.jsonl"), "1\n").unwrap();
        let mut w = Watch::default();
        assert_eq!(w.poll(&dir, 0), Changes::Unknown, "the first call only starts the watch");
        assert!(w.is_on());
        assert_eq!(w.poll(&dir, 0), Changes::Known(vec![]));
        {
            use std::io::Write;
            writeln!(std::fs::File::options().append(true).open(dir.join("p").join("a.jsonl")).unwrap(), "2").unwrap();
        }
        let file = Path::new("p").join("a.jsonl");
        collect(&mut w, &dir, |v| v.contains(&Change { path: file.clone(), entry: false }));
        std::fs::remove_file(dir.join(&file)).unwrap();
        std::fs::write(dir.join("p").join("\u{17e}lt\u{fd}.jsonl"), "").unwrap();
        let new = Path::new("p").join("\u{17e}lt\u{fd}.jsonl");
        collect(&mut w, &dir, |v| [&file, &new].iter().all(|p| v.contains(&Change { path: p.to_path_buf(), entry: true })));
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn too_many_changes_are_unknown_and_the_watch_goes_on() {
        let dir = temp_dir("flood");
        let mut w = Watch::default();
        w.poll(&dir, 0);
        for i in 0..1500 {
            std::fs::write(dir.join(format!("a rather long file name so that the buffer fills up quickly {i}.txt")), "").unwrap();
        }
        let start = Instant::now();
        while w.poll(&dir, 0) != Changes::Unknown {
            assert!(start.elapsed() < Duration::from_secs(10), "an overflow must not pass as known");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(w.is_on());
        // the rest of the flood, then one more change is known again
        while !matches!(w.poll(&dir, 0), Changes::Known(v) if v.is_empty()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::write(dir.join("after.txt"), "").unwrap();
        collect(&mut w, &dir, |v| v.contains(&Change { path: "after.txt".into(), entry: true }));
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_or_deleted_folder_is_tried_again_later() {
        let dir = temp_dir("gone");
        let inner = dir.join("projects");
        let mut w = Watch::default();
        assert_eq!(w.poll(&inner, 100), Changes::Unknown);
        assert!(!w.is_on());
        std::fs::create_dir_all(&inner).unwrap();
        w.poll(&inner, 130);
        assert!(!w.is_on(), "not every second");
        w.poll(&inner, 160);
        assert!(w.is_on());
        // the watch does not keep the folder from being deleted
        std::fs::remove_dir_all(&inner).unwrap();
        let start = Instant::now();
        while w.is_on() {
            w.poll(&inner, 161);
            assert!(start.elapsed() < Duration::from_secs(10), "the watch of a deleted folder ends");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::create_dir_all(&inner).unwrap();
        w.poll(&inner, 300);
        assert!(w.is_on());
        // a clock that went back does not block it
        let mut w = Watch { request: None, tried_at: Some(1000) };
        w.poll(&inner, 10);
        assert!(w.is_on());
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_are_read_and_broken_ones_refused() {
        let record = |next: u32, action: u32, name: &str| {
            let mut u: Vec<u16> = name.encode_utf16().collect();
            let len = u.len() as u32 * 2;
            u.resize(u.len().div_ceil(2) * 2, 0);
            let mut v = vec![next, action, len];
            v.extend(u.chunks(2).map(|c| c[0] as u32 | (c[1] as u32) << 16));
            v
        };
        let mut two = record(20, 3, "a\\bc");
        assert_eq!(two.len(), 5);
        two.extend(record(0, 1, "x"));
        let mut out = HashSet::new();
        assert!(parse(&two, two.len() * 4, &mut out));
        let want: HashSet<Change> = [Change { path: "a\\bc".into(), entry: false }, Change { path: "x".into(), entry: true }].into();
        assert_eq!(out, want);
        // a next record or a name outside of the buffer
        assert!(!parse(&record(400, 3, "a"), 16, &mut out));
        assert!(!parse(&[0, 3, 4000, 0], 16, &mut out));
        assert!(!parse(&[], 0, &mut out));
        assert!(!parse(&record(2, 3, "abc"), 20, &mut out), "an offset that would never get anywhere");
    }

    #[test]
    fn a_watched_folder_can_be_renamed_and_its_place_taken() {
        let dir = temp_dir("moved");
        let (account, other) = (dir.join(".claude"), dir.join(".claude-old"));
        std::fs::create_dir_all(account.join("projects").join("p")).unwrap();
        let mut w = Watch::default();
        w.poll(&account, 0);
        w.check_place();
        assert!(w.is_on());
        std::fs::rename(&account, &other).expect("a watched account folder can still be renamed");
        std::fs::create_dir_all(account.join("projects")).unwrap();
        w.check_place();
        assert!(!w.is_on(), "the watch does not follow the renamed folder");
        assert_eq!(w.poll(&account, 1), Changes::Unknown);
        std::fs::write(account.join("projects").join("new.txt"), "").unwrap();
        collect(&mut w, &account, |v| v.contains(&Change { path: r"projects\new.txt".into(), entry: true }));
        drop(w);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paths_in_an_account_folder() {
        let root = Path::new(r"C:\h\.claude\projects");
        let item = |p: &str, entry: bool| classify(root, &Change { path: Path::new("projects").join(p), entry });
        let session = || root.join("p").join("s1.jsonl");
        assert_eq!(item("p", true), Item::Unclear);
        assert_eq!(item("p", false), Item::Other, "a folder is written to with every new file in it");
        assert_eq!(item(r"p\s1.jsonl", false), Item::Main(session()));
        assert_eq!(item(r"p\s1.jsonl", true), Item::Main(session()));
        assert_eq!(item(r"p\s1", true), Item::SessionFolder(session()));
        assert_eq!(item(r"p\s1", false), Item::Other);
        assert_eq!(item(r"p\notes.md", true), Item::Other);
        let agent = r"p\s1\subagents\workflows\wf_1\agent-a.jsonl";
        assert_eq!(item(agent, false), Item::Agent { file: root.join(agent), session: session() });
        assert_eq!(item(r"p\s1\subagents\agent-a.meta.json", true), Item::Other);
        assert_eq!(item(r"p\s1\subagents\workflows\wf_1", true), Item::SessionFolder(session()));
        assert_eq!(item(r"p\s1\subagents\workflows\wf_1", false), Item::Other);
        assert_eq!(item(r"p\s1\tool-results\x.txt", true), Item::Other);
        assert_eq!(item(r"p\s1\tool-results\agent-x.jsonl", true), Item::Other);
        assert_eq!(item(r"p\s1\subagents\1\2\3\4\5\6\7\agent-a.jsonl", false), Item::Other, "deeper than the folder walk");
        // short names, and a project folder with its own ~
        assert_eq!(item(r"p\ABCDEF~1.JSO", false), Item::Unclear);
        assert_eq!(item(r"C--Users-ALICE~1-work\s1.jsonl", false), Item::Main(root.join(r"C--Users-ALICE~1-work\s1.jsonl")));
        // the rest of the account folder; `projects` itself renamed
        let whole = |p: &str, entry: bool| classify(root, &Change { path: p.into(), entry });
        assert_eq!(whole("settings.json", true), Item::Other);
        assert_eq!(whole(r"todos\p\s1.jsonl", true), Item::Other);
        assert_eq!(whole("projects", true), Item::Unclear);
        assert_eq!(whole("projects", false), Item::Other);
    }
}
