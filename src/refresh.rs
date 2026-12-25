// "Refresh limits now": runs the command of `limits_refresh_command` (config.json), for example a script that reads the
// limits some other way and appends them to the limits CSV. TrayHawk itself never reads tokens and has no network.
// The command is an array: the first item is the program, the rest are its arguments. It never goes through a shell:
// the program is a full path or a name found in PATH, and only a .exe or .com file (anything else is refused: a .bat or
// .cmd would run in cmd.exe; a name ending in a dot or a space is refused, because Windows drops those and `t.bat.` would
// run as `t.bat`), every argument is quoted for CommandLineToArgvW, and CreateProcessW gets the program path itself. The process
// has no window, gets TIMEOUT, then it and everything it started are ended (a job object). Run it off the UI thread.
use crate::ffi::{self, CloseHandle, HANDLE};
use crate::i18n::{self, Key, Lang};
use crate::launch::{find_in_path, quote_arg};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long the command may run.
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// Why a refresh did not end well.
#[derive(Clone, Debug, PartialEq)]
pub enum RefreshError {
    /// The program is neither a full path that exists nor a name in PATH.
    NotFound(String),
    /// Not a .exe or .com file (a .bat or .cmd would run through cmd.exe, other files through their association), or a
    /// file name ending in a dot or a space; refused.
    Script(String),
    /// A network (UNC) path such as `\\server\share\x.exe`; refused, as for thumbnails.
    Network(String),
    /// A NUL in the program or an argument.
    BadText,
    /// CreateProcessW failed (the Windows error text).
    Spawn(String),
    /// No job object (or the process could not be put in it): nothing runs, because it could not be ended with
    /// everything it starts.
    NoJob,
    /// The command ran longer than its time limit and was ended.
    TimedOut,
    /// The command ended with this exit code.
    Exit(u32),
}

impl RefreshError {
    /// The cause in the language of the interface (it goes into "Refreshing the limits failed: …").
    pub fn text_in(&self, lang: Lang) -> String {
        match self {
            RefreshError::NotFound(p) => i18n::tf(lang, Key::RefreshNotFound, &[p]),
            RefreshError::Script(p) => i18n::tf(lang, Key::RefreshScript, &[p]),
            RefreshError::Network(p) => i18n::tf(lang, Key::RefreshNetwork, &[p]),
            RefreshError::BadText => i18n::t(lang, Key::RefreshBadText).to_string(),
            RefreshError::Spawn(e) => i18n::tf(lang, Key::RefreshSpawn, &[e]),
            RefreshError::NoJob => i18n::t(lang, Key::RefreshNoJob).to_string(),
            RefreshError::TimedOut => i18n::t(lang, Key::RefreshTimedOut).to_string(),
            RefreshError::Exit(c) => i18n::tf(lang, Key::RefreshExit, &[&c.to_string()]),
        }
    }
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text_in(Lang::En))
    }
}

fn extension(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The last part of a path, after the last `\` or `/` (empty when the path ends with one).
fn file_name(program: &str) -> &str {
    program.rsplit(['\\', '/']).next().unwrap_or(program)
}

/// The program to start: a full path as it is (it must exist and be a .exe or .com file), otherwise a bare name looked
/// up in the absolute folders of PATH with the .COM and .EXE entries of PATHEXT (a name with .exe or .com only with that
/// extension). A relative path, a .bat, a .cmd, any other extension and a file name ending in a dot or a space are
/// refused (Windows drops trailing dots and spaces, so `run.bat.` and `run.bat ..` would open `run.bat`).
pub fn resolve_program(program: &str, path: &OsStr, pathext: Option<&str>, exists: &dyn Fn(&Path) -> bool) -> Result<PathBuf, RefreshError> {
    let program = program.trim();
    if program.is_empty() || program.contains('\0') {
        return Err(RefreshError::BadText);
    }
    let name = file_name(program);
    // a trailing dot or space (or a path that ends with a separator), or a `:` of an alternate stream in the name
    if name.is_empty() || name.ends_with(['.', ' ']) || name.contains(':') {
        return Err(RefreshError::Script(program.into()));
    }
    let p = Path::new(program);
    if matches!(extension(p).as_str(), "bat" | "cmd") {
        return Err(RefreshError::Script(program.into()));
    }
    // a network path (\\server\share\…, also \\?\UNC\…, `\/server/…` with mixed slashes and a mapped network drive) is
    // never started, as thumbnails never read one
    if crate::thumbnails::is_network_path(program) {
        return Err(RefreshError::Network(program.into()));
    }
    if p.is_absolute() {
        // a full path is started as it is, so only a program: .exe or .com, never .js, .ps1, .vbs and the like
        if !matches!(extension(p).as_str(), "exe" | "com") {
            return Err(RefreshError::Script(program.into()));
        }
        return if exists(p) { Ok(p.to_path_buf()) } else { Err(RefreshError::NotFound(program.into())) };
    }
    if program.contains(['\\', '/', ':']) {
        return Err(RefreshError::NotFound(program.into()));
    }
    let found = match extension(p).as_str() {
        e @ ("exe" | "com") => find_in_path(&program[..program.len() - 4], path, Some(&format!(".{e}")), exists),
        _ => {
            let exts: Vec<&str> =
                pathext.unwrap_or(".COM;.EXE").split(';').map(str::trim).filter(|e| e.eq_ignore_ascii_case(".exe") || e.eq_ignore_ascii_case(".com")).collect();
            let exts = if exts.is_empty() { ".COM;.EXE".to_string() } else { exts.join(";") };
            find_in_path(program, path, Some(&exts), exists)
        }
    };
    found.ok_or_else(|| RefreshError::NotFound(program.into()))
}

/// The command line CreateProcessW gets: the program and every argument quoted for CommandLineToArgvW.
pub fn command_line(program: &Path, args: &[String]) -> String {
    std::iter::once(quote_arg(&program.to_string_lossy())).chain(args.iter().map(|a| quote_arg(a))).collect::<Vec<_>>().join(" ")
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill: u32,
    flags: u32,
    show: u16,
    reserved2_len: u16,
    reserved2: *mut u8,
    std_in: isize,
    std_out: isize,
    std_err: isize,
}

#[repr(C)]
struct ProcessInformation {
    process: HANDLE,
    thread: HANDLE,
    pid: u32,
    tid: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateProcessW(
        app: *const u16,
        cmdline: *mut u16,
        pa: *const std::ffi::c_void,
        ta: *const std::ffi::c_void,
        inherit: i32,
        flags: u32,
        env: *const std::ffi::c_void,
        cwd: *const u16,
        si: *const StartupInfoW,
        pi: *mut ProcessInformation,
    ) -> i32;
    fn ResumeThread(thread: HANDLE) -> u32;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn TerminateProcess(h: HANDLE, code: u32) -> i32;
    fn GetExitCodeProcess(h: HANDLE, code: *mut u32) -> i32;
}

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const WAIT_OBJECT_0: u32 = 0;

/// Runs the command and waits for it (at most `timeout`). Ok(false): the command is empty, nothing ran; Ok(true): it
/// ended with exit code 0. Blocks: call it from a worker thread (`start`).
pub fn run(command: &[String], timeout: Duration) -> Result<bool, RefreshError> {
    let Some((program, args)) = command.split_first() else { return Ok(false) };
    if args.iter().any(|a| a.contains('\0')) {
        return Err(RefreshError::BadText);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = std::env::var("PATHEXT").ok();
    let exe = resolve_program(program, &path, pathext.as_deref(), &|p: &Path| p.is_file())?;
    let app: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut cmd: Vec<u16> = OsStr::new(&command_line(&exe, args)).encode_wide().chain(Some(0)).collect();
    let job = ffi::kill_on_close_job();
    // without a job nothing could end what the command starts: it does not run at all (fail closed)
    if job == 0 {
        return Err(RefreshError::NoJob);
    }
    // SAFETY: zeroed is valid for these plain C structs; the buffers live until the calls return; every handle is closed.
    unsafe {
        let mut si: StartupInfoW = std::mem::zeroed();
        si.cb = std::mem::size_of::<StartupInfoW>() as u32;
        let mut pi: ProcessInformation = std::mem::zeroed();
        let flags = ffi::CREATE_NO_WINDOW | CREATE_SUSPENDED;
        let ok = CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, flags, std::ptr::null(), std::ptr::null(), &si, &mut pi);
        if ok == 0 {
            let e = std::io::Error::last_os_error().to_string();
            CloseHandle(job);
            return Err(RefreshError::Spawn(e));
        }
        // in the job before it runs, so that whatever it starts is ended with it; if that fails, the suspended process
        // never runs a single instruction of its own: it is ended and nothing is reported as done
        if ffi::AssignProcessToJobObject(job, pi.process) == 0 {
            TerminateProcess(pi.process, 1);
            WaitForSingleObject(pi.process, 5000);
            CloseHandle(pi.thread);
            CloseHandle(pi.process);
            CloseHandle(job);
            return Err(RefreshError::NoJob);
        }
        ResumeThread(pi.thread);
        CloseHandle(pi.thread);
        let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        let result = if WaitForSingleObject(pi.process, ms) == WAIT_OBJECT_0 {
            let mut code = 0u32;
            GetExitCodeProcess(pi.process, &mut code);
            if code == 0 {
                Ok(true)
            } else {
                Err(RefreshError::Exit(code))
            }
        } else {
            TerminateProcess(pi.process, 1);
            WaitForSingleObject(pi.process, 5000);
            Err(RefreshError::TimedOut)
        };
        CloseHandle(pi.process);
        // closing the job ends what the command left running
        CloseHandle(job);
        result
    }
}

/// Runs the command on its own thread and hands the result to `done` there (for example: send it through a channel
/// and post a message to the window). An empty command calls `done(Ok(false))` at once without a thread.
pub fn start(command: Vec<String>, timeout: Duration, done: impl FnOnce(Result<bool, RefreshError>) + Send + 'static) {
    if command.is_empty() {
        done(Ok(false));
        return;
    }
    std::thread::spawn(move || done(run(&command, timeout)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[link(name = "shell32")]
    extern "system" {
        fn CommandLineToArgvW(cmd: *const u16, argc: *mut i32) -> *mut *mut u16;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    /// The arguments Windows itself reads from a command line.
    fn argv(cmdline: &str) -> Vec<String> {
        let w: Vec<u16> = cmdline.encode_utf16().chain(Some(0)).collect();
        let mut n = 0;
        // SAFETY: a NUL-terminated buffer; the result is freed with LocalFree.
        unsafe {
            let p = CommandLineToArgvW(w.as_ptr(), &mut n);
            assert!(!p.is_null());
            let mut out = Vec::new();
            for i in 0..n as usize {
                let a = *p.add(i);
                let mut len = 0;
                while *a.add(len) != 0 {
                    len += 1;
                }
                out.push(String::from_utf16_lossy(std::slice::from_raw_parts(a, len)));
            }
            LocalFree(p.cast());
            out
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn system32(exe: &str) -> Option<PathBuf> {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        Some(root.join("System32").join(exe)).filter(|p| p.is_file())
    }

    #[test]
    fn command_line_of_a_script() {
        let node = Path::new(r"C:\Program Files\nodejs\node.exe");
        let args = strings(&[r"C:\a b\x.mjs", "--force"]);
        let line = command_line(node, &args);
        assert_eq!(line, r#""C:\Program Files\nodejs\node.exe" "C:\a b\x.mjs" --force"#);
        assert_eq!(argv(&line), strings(&[r"C:\Program Files\nodejs\node.exe", r"C:\a b\x.mjs", "--force"]));
    }

    #[test]
    fn shell_characters_stay_literal_arguments() {
        let args = strings(&["a&b", "x | y", "%PATH%", "^&^|", "say \"hi\"", r"tail\", r"C:\dir with space\", "", "<in >out", "!x!"]);
        let line = command_line(Path::new(r"C:\Tools\tool.exe"), &args);
        let back = argv(&line);
        assert_eq!(back[0], r"C:\Tools\tool.exe");
        assert_eq!(&back[1..], args.as_slice(), "{line}");
    }

    #[test]
    fn program_lookup_without_shell() {
        let path = OsStr::new(r"C:\bin;relative;;C:\tools");
        let files = [r"C:\bin\node.exe", r"C:\tools\npm.cmd", r"C:\tools\npm", r"C:\tools\old.com", r"C:\x\run.bat", r"C:\x\app.exe"];
        // like the file system: any case
        let exists = |p: &Path| files.iter().any(|f| f.eq_ignore_ascii_case(&p.to_string_lossy()));
        let found = |r: Result<PathBuf, RefreshError>| r.map(|p| p.to_string_lossy().to_lowercase());
        let pathext = Some(".COM;.EXE;.BAT;.CMD;.JS");
        assert_eq!(found(resolve_program("node", path, pathext, &exists)), Ok(r"c:\bin\node.exe".into()));
        assert_eq!(found(resolve_program("node.exe", path, pathext, &exists)), Ok(r"c:\bin\node.exe".into()));
        assert_eq!(found(resolve_program("old", path, pathext, &exists)), Ok(r"c:\tools\old.com".into()));
        // npm is only npm.cmd (and a file without an extension): never through cmd.exe
        assert_eq!(resolve_program("npm", path, pathext, &exists), Err(RefreshError::NotFound("npm".into())));
        assert_eq!(resolve_program("npm.cmd", path, pathext, &exists), Err(RefreshError::Script("npm.cmd".into())));
        assert_eq!(resolve_program(r"C:\x\run.bat", path, pathext, &exists), Err(RefreshError::Script(r"C:\x\run.bat".into())));
        assert_eq!(resolve_program(r"C:\x\app.exe", path, pathext, &exists), Ok(PathBuf::from(r"C:\x\app.exe")));
        assert_eq!(resolve_program(r"C:\x\missing.exe", path, pathext, &exists), Err(RefreshError::NotFound(r"C:\x\missing.exe".into())));
        assert_eq!(resolve_program(r"x\app.exe", path, pathext, &exists), Err(RefreshError::NotFound(r"x\app.exe".into())), "a relative path is refused");
        assert_eq!(resolve_program("  ", path, pathext, &exists), Err(RefreshError::BadText));
        // without PATHEXT .COM and .EXE
        assert_eq!(found(resolve_program("node", path, None, &exists)), Ok(r"c:\bin\node.exe".into()));
        // a network path is refused even when it exists, before any file system call
        let anything = |_: &Path| true;
        for p in [
            r"\\server\share\app.exe",
            r"\\?\UNC\server\share\app.exe",
            "//server/share/app.exe",
            r"\/server/share/app.exe",
            r"/\server\share\app.exe",
            r"\\.\UNC\server\share\app.exe",
        ] {
            assert_eq!(resolve_program(p, path, pathext, &anything), Err(RefreshError::Network(p.into())), "{p}");
        }
    }

    #[test]
    fn error_texts_in_both_languages() {
        let e = RefreshError::Exit(3);
        assert_eq!(e.to_string(), "the command ended with exit code 3");
        assert_eq!(e.text_in(Lang::Sk), "pr\u{ed}kaz skon\u{10d}il s k\u{f3}dom 3");
        for e in [
            RefreshError::NotFound("x".into()),
            RefreshError::Script("x".into()),
            RefreshError::Network("x".into()),
            RefreshError::BadText,
            RefreshError::Spawn("x".into()),
            RefreshError::NoJob,
            RefreshError::TimedOut,
        ] {
            assert_ne!(e.text_in(Lang::Sk), e.text_in(Lang::En), "{e:?}");
            assert!(!e.text_in(Lang::Sk).contains("{}"), "{e:?}");
        }
    }

    #[test]
    fn only_exe_and_com_run_even_with_a_trailing_dot_or_space() {
        let path = OsStr::new(r"C:\bin");
        // Windows drops trailing dots and spaces, so every one of these names would open the file, as `is_file` does
        let files = [r"C:\x\run.bat", r"C:\x\s.js", r"C:\x\s.ps1", r"C:\x\s.vbs", r"C:\x\app.exe", r"C:\x\old.com", r"C:\bin\t.bat"];
        let exists = |p: &Path| {
            let s = p.to_string_lossy();
            files.iter().any(|f| f.eq_ignore_ascii_case(s.trim_end_matches(['.', ' '])))
        };
        let refused = |p: &str| assert_eq!(resolve_program(p, path, None, &exists), Err(RefreshError::Script(p.trim().into())), "{p:?}");
        for p in [
            r"C:\x\run.bat.",
            r"C:\x\run.bat ..",
            r"C:\x\run.bat . ",
            r"C:\x\run.bat...",
            r"C:\x\RUN.BAT",
            r"C:\x\run.Cmd",
            r"C:\x\s.js",
            r"C:\x\s.ps1",
            r"C:\x\s.vbs",
            r"C:\x\run",
            r"C:\x\app.exe.",
            r"C:\x\app.exe .",
            r"C:\x\app.exe\",
            r"C:\x\run.bat:x.exe",
            "t.bat.",
            "t.bat ..",
        ] {
            refused(p);
        }
        // a real program still runs, in any case
        for p in [r"C:\x\app.exe", r"C:\x\APP.EXE", r"C:\x\old.com", r"C:\x\Old.COM", r"  C:\x\app.exe  "] {
            assert_eq!(resolve_program(p, path, None, &exists), Ok(PathBuf::from(p.trim())), "{p:?}");
        }
    }

    #[test]
    fn empty_and_missing_commands() {
        let start = Instant::now();
        assert_eq!(run(&[], TIMEOUT), Ok(false), "an empty command runs nothing");
        assert!(matches!(run(&strings(&["trayhawk-no-such-program-x1"]), TIMEOUT), Err(RefreshError::NotFound(_))));
        assert!(matches!(run(&strings(&[r"C:\no\such\dir\tool.exe"]), TIMEOUT), Err(RefreshError::NotFound(_))));
        assert_eq!(run(&strings(&["x.exe", "a\0b"]), TIMEOUT), Err(RefreshError::BadText));
        assert!(start.elapsed() < Duration::from_secs(5));
        let (tx, rx) = std::sync::mpsc::channel();
        start_and_send(Vec::new(), tx.clone());
        assert_eq!(rx.recv().unwrap(), Ok(false));
    }

    fn start_and_send(cmd: Vec<String>, tx: std::sync::mpsc::Sender<Result<bool, RefreshError>>) {
        super::start(cmd, Duration::from_secs(20), move |r| {
            let _ = tx.send(r);
        });
    }

    #[test]
    fn exit_codes_and_the_time_limit() {
        // hostname.exe ends with 0, where.exe with 1 when it finds nothing (both only print)
        if let (Some(host), Some(w)) = (system32("hostname.exe"), system32("where.exe")) {
            assert_eq!(run(&[host.to_string_lossy().into_owned()], TIMEOUT), Ok(true));
            assert_eq!(run(&[w.to_string_lossy().into_owned(), "trayhawk-no-such-program-x1".into()], TIMEOUT), Err(RefreshError::Exit(1)));
            // on a worker thread, the result comes back
            let (tx, rx) = std::sync::mpsc::channel();
            start_and_send(vec![host.to_string_lossy().into_owned()], tx);
            assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), Ok(true));
        }
        // ping for 30 s ends after 1 s
        if let Some(ping) = system32("PING.EXE") {
            let t = Instant::now();
            let r = run(&[ping.to_string_lossy().into_owned(), "-n".into(), "30".into(), "127.0.0.1".into()], Duration::from_secs(1));
            assert_eq!(r, Err(RefreshError::TimedOut));
            assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        }
    }
}
