// A running process of this user: when it began, its program, command line and environment, and its end. Used for the
// Claude Code process of a session and for what it started (crate::notes, crate::interrupt, crate::steps). An environment is
// read only for "Send now": that of the session goes straight into the process that takes its place, of that of a shell only
// the command is looked at, and none is ever kept or shown.
use crate::ffi::{CloseHandle, HANDLE};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

const TERMINATE: u32 = 0x0001;
const VM_READ: u32 = 0x0010;
const QUERY_LIMITED: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const STILL_ACTIVE: u32 = 259;
/// More than Windows allows for an environment or a command line of ours is not read.
const MAX_READ: usize = 1 << 20;

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> HANDLE;
    fn GetProcessTimes(h: HANDLE, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetExitCodeProcess(h: HANDLE, code: *mut u32) -> i32;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn TerminateProcess(h: HANDLE, code: u32) -> i32;
    fn QueryFullProcessImageNameW(h: HANDLE, flags: u32, name: *mut u16, len: *mut u32) -> i32;
    fn ReadProcessMemory(h: HANDLE, at: usize, to: *mut u8, len: usize, read: *mut usize) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut Entry) -> i32;
    fn Process32NextW(snapshot: HANDLE, entry: *mut Entry) -> i32;
    fn CreateMutexW(attributes: *const std::ffi::c_void, owner: i32, name: *const u16) -> HANDLE;
    fn ReleaseMutex(h: HANDLE) -> i32;
    fn FreeConsole() -> i32;
    fn GetConsoleProcessList(list: *mut u32, room: u32) -> u32;
    fn SetConsoleCtrlHandler(handler: usize, add: i32) -> i32;
}
#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(h: HANDLE, class: u32, info: *mut u8, len: u32, needed: *mut u32) -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn CommandLineToArgvW(cmd: *const u16, argc: *mut i32) -> *mut *mut u16;
}
#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

/// PROCESSENTRY32W
#[repr(C)]
struct Entry {
    size: u32,
    usage: u32,
    pid: u32,
    heap: usize,
    module: u32,
    threads: u32,
    parent: u32,
    priority: i32,
    flags: u32,
    exe: [u16; 260],
}

/// An open process: as long as this lives, its number is not given to another one.
pub struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Process {
    fn open(pid: u32, access: u32) -> Option<Process> {
        let h = unsafe { OpenProcess(access, 0, pid) };
        (h != 0).then_some(Process(h))
    }

    /// The process with this number, to look at.
    pub fn look(pid: u32) -> Option<Process> {
        Process::open(pid, QUERY_LIMITED)
    }

    /// The process with this number that began at `start`, to read its environment and to end it.
    pub fn hold(pid: u32, start: u64) -> Option<Process> {
        Process::open(pid, TERMINATE | VM_READ | QUERY_LIMITED | SYNCHRONIZE).filter(|p| p.start() == Some(start))
    }

    /// When it began (Windows file time); None: it has ended.
    pub fn start(&self) -> Option<u64> {
        let (mut t, mut code) = ([0u64; 4], 0);
        let [a, b, c, d] = &mut t;
        let ok = unsafe { GetProcessTimes(self.0, a, b, c, d) != 0 && GetExitCodeProcess(self.0, &mut code) != 0 };
        (ok && code == STILL_ACTIVE).then_some(t[0])
    }

    /// The program it runs.
    pub fn image(&self) -> Option<PathBuf> {
        let mut b = vec![0u16; 32768];
        let mut n = b.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(self.0, 0, b.as_mut_ptr(), &mut n) } != 0;
        ok.then(|| OsString::from_wide(&b[..n as usize]).into())
    }

    /// Its command line as arguments, the program first.
    pub fn arguments(&self) -> Option<Vec<String>> {
        split(&self.line()?)
    }

    /// Its command line as it was given.
    pub fn command_line(&self) -> Option<String> {
        self.line().map(|l| String::from_utf16_lossy(&l[..l.len() - 1]))
    }

    /// The same with a NUL at the end.
    fn line(&self) -> Option<Vec<u16>> {
        const COMMAND_LINE: u32 = 60;
        // UNICODE_STRING (length in bytes, room, pointer) and the text behind it; u64 for the alignment
        let mut b = vec![0u64; 9000];
        let mut needed = 0;
        let ok = unsafe { NtQueryInformationProcess(self.0, COMMAND_LINE, b.as_mut_ptr().cast(), (b.len() * 8) as u32, &mut needed) } >= 0;
        if !ok {
            return None;
        }
        let words: Vec<u16> = b.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>().chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let len = words[0] as usize / 2;
        Some(words.get(8..8 + len)?.iter().copied().chain(Some(0)).collect())
    }

    /// Its environment as it is now (Process::hold).
    pub fn environment(&self) -> Option<Vec<(OsString, OsString)>> {
        const BASIC: u32 = 0;
        // 64-bit Windows: the block of the process, its parameters, and in them the environment and its size in bytes
        const PARAMETERS: usize = 0x20;
        const ENVIRONMENT: usize = 0x80;
        const ENVIRONMENT_SIZE: usize = 0x3F0;
        let mut basic = [0usize; 6];
        let len = std::mem::size_of_val(&basic) as u32;
        if unsafe { NtQueryInformationProcess(self.0, BASIC, basic.as_mut_ptr().cast(), len, std::ptr::null_mut()) } < 0 {
            return None;
        }
        let number = |at: usize| self.read(at, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()) as usize);
        let parameters = number(basic[1] + PARAMETERS)?;
        let size = number(parameters + ENVIRONMENT_SIZE)?;
        let bytes = self.read(number(parameters + ENVIRONMENT)?, size)?;
        let words: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let mut out = Vec::new();
        for one in words.split(|&w| w == 0).take_while(|w| !w.is_empty()) {
            // "=C:=C:\x" is a variable with the name "=C:"
            let eq = one.iter().skip(1).position(|&w| w == b'=' as u16)? + 1;
            out.push((OsString::from_wide(&one[..eq]), OsString::from_wide(&one[eq + 1..])));
        }
        (!out.is_empty()).then_some(out)
    }

    /// The process that started it.
    fn parent(&self) -> Option<u32> {
        let mut basic = [0usize; 6];
        let len = std::mem::size_of_val(&basic) as u32;
        let ok = unsafe { NtQueryInformationProcess(self.0, 0, basic.as_mut_ptr().cast(), len, std::ptr::null_mut()) } >= 0;
        ok.then_some(basic[5] as u32)
    }

    fn read(&self, at: usize, len: usize) -> Option<Vec<u8>> {
        if at == 0 || len == 0 || len > MAX_READ {
            return None;
        }
        let mut b = vec![0u8; len];
        let mut n = 0;
        let ok = unsafe { ReadProcessMemory(self.0, at, b.as_mut_ptr(), len, &mut n) } != 0;
        (ok && n == len).then_some(b)
    }

    /// Whether it has ended, waiting at most so long.
    pub fn ended(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, ms) == 0 }
    }

    /// Ends this one process with an exit code and waits until it is gone: on a busy computer that can take long, but what
    /// Windows accepted does happen. One that ended by itself is fine too.
    pub fn end(&self, code: u32) -> Result<(), String> {
        let ok = unsafe { TerminateProcess(self.0, code) } != 0;
        let error = if ok { std::io::ErrorKind::TimedOut.into() } else { std::io::Error::last_os_error() };
        if self.ended(if ok { 60_000 } else { 0 }) {
            return Ok(());
        }
        Err(error.to_string())
    }
}

fn split(line: &[u16]) -> Option<Vec<String>> {
    debug_assert_eq!(line.last(), Some(&0));
    let mut n = 0;
    let mut out = Vec::new();
    unsafe {
        let p = CommandLineToArgvW(line.as_ptr(), &mut n);
        if p.is_null() {
            return None;
        }
        for i in 0..n as usize {
            let a = *p.add(i);
            let len = (0..).take_while(|&k| *a.add(k) != 0).count();
            out.push(String::from_utf16_lossy(std::slice::from_raw_parts(a, len)));
        }
        LocalFree(p.cast());
    }
    Some(out)
}

/// The right to end or start the process of a session. One thread has it at a time, in all TrayHawks of the user; Windows
/// takes it back when the program ends. Dropped by the thread that got it.
pub struct Turn(HANDLE);

impl Drop for Turn {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

/// Waits at most so long for the turn of a session (its id has only letters, digits, - and _).
pub fn turn(session: &str, ms: u32) -> Option<Turn> {
    const ABANDONED: u32 = 0x80;
    let name: Vec<u16> = format!("Local\\TrayHawk-session-{session}").encode_utf16().chain(Some(0)).collect();
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if h == 0 {
        return None;
    }
    if matches!(unsafe { WaitForSingleObject(h, ms) }, 0 | ABANDONED) {
        return Some(Turn(h));
    }
    unsafe { CloseHandle(h) };
    None
}

/// Whether a Claude Code process was started for this session, also one that has not said so in its account folder yet.
/// `but`: the process that is known to have it (0: none), and the one that started that.
pub fn started_for(session: &str, but: u32) -> bool {
    let all = all();
    let above = all.iter().find(|p| p.0 == but && but != 0).map(|p| p.1);
    all.iter().filter(|(pid, _, exe)| *pid != but && Some(*pid) != above && exe.to_lowercase().starts_with("claude")).any(|(pid, _, _)| {
        let args = Process::look(*pid).filter(|p| p.start().is_some()).and_then(|p| p.arguments()).unwrap_or_default();
        goes_on_with(&args, session)
    })
}

/// Whether these arguments of Claude Code name the session to go on with. One that is only spoken of in a prompt is not meant.
fn goes_on_with(args: &[String], session: &str) -> bool {
    const NAMES: [&str; 3] = ["--resume", "-r", "--session-id"];
    let is_it = |v: &str| v == session || v.rsplit(['/', '\\']).next().and_then(|f| f.strip_suffix(".jsonl")) == Some(session);
    let after = args.windows(2).any(|w| NAMES.contains(&w[0].as_str()) && is_it(&w[1]));
    let joined = args.iter().filter_map(|a| a.split_once('=')).any(|(n, v)| NAMES.contains(&n) && is_it(v));
    (after || joined) && !args.iter().any(|a| a == "--fork-session")
}

/// Every process: number, number of its parent, program.
fn all() -> Vec<(u32, u32, String)> {
    const PROCESSES: u32 = 2;
    let mut all: Vec<(u32, u32, String)> = Vec::new();
    unsafe {
        let s = CreateToolhelp32Snapshot(PROCESSES, 0);
        if s == -1 {
            return Vec::new();
        }
        let mut e: Entry = std::mem::zeroed();
        e.size = std::mem::size_of::<Entry>() as u32;
        let mut more = Process32FirstW(s, &mut e) != 0;
        while more {
            let len = e.exe.iter().position(|&c| c == 0).unwrap_or(e.exe.len());
            all.push((e.pid, e.parent, String::from_utf16_lossy(&e.exe[..len])));
            more = Process32NextW(s, &mut e) != 0;
        }
        CloseHandle(s);
    }
    all
}

/// The processes a process started, and those they started, that run now: number, start and program ("python.exe").
pub fn descendants(pid: u32) -> Vec<(u32, u64, String)> {
    let all = all();
    let start = |pid: u32| Process::look(pid).and_then(|p| p.start());
    let Some(first) = start(pid) else { return Vec::new() };
    let mut out: Vec<(u32, u64, String)> = Vec::new();
    let mut parents = vec![(pid, first)];
    while let Some((parent, since)) = parents.pop() {
        for (p, _, exe) in all.iter().filter(|(p, up, _)| *up == parent && *p != parent) {
            // the number of a parent that ended can belong to another program by now: a child is never older
            let Some(at) = start(*p).filter(|&at| at >= since) else { continue };
            if !out.iter().any(|o| o.0 == *p) {
                out.push((*p, at, exe.clone()));
                parents.push((*p, at));
            }
        }
    }
    out
}

/// The processes a process (that began then) started itself and that run now.
pub fn children(pid: u32, since: u64) -> Vec<(u32, u64, String)> {
    let own = all().into_iter().filter(|(p, up, _)| *up == pid && *p != pid);
    own.filter_map(|(p, _, exe)| Some((p, Process::look(p)?.start().filter(|&at| at >= since)?, exe))).collect()
}

/// The console of another program, for a moment: a process has one at most, so one thread at a time, and none when this
/// program has a console itself.
struct Console(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Console {
    fn of(pid: u32) -> Option<Console> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if unsafe { crate::ffi::AttachConsole(pid) } == 0 {
            return None;
        }
        // Ctrl+C in that console is not meant for this program
        unsafe { SetConsoleCtrlHandler(0, 1) };
        Some(Console(one))
    }

    /// The programs that use it now, without this one.
    fn programs(&self) -> Vec<u32> {
        let mut b = vec![0u32; 256];
        loop {
            let n = unsafe { GetConsoleProcessList(b.as_mut_ptr(), b.len() as u32) } as usize;
            if n <= b.len() {
                b.truncate(n);
                break;
            }
            b.resize(n + 64, 0);
        }
        b.retain(|p| *p != std::process::id());
        b
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        unsafe {
            FreeConsole();
            SetConsoleCtrlHandler(0, 0);
        }
    }
}

/// A program with everything it started, held: their numbers cannot pass to others until this is dropped. Who started whom
/// does not tell it all: Git Bash replaces a process by another one, and what that starts has a parent that is gone. But
/// the shells of a step without a window have a console of their own, and all of them use it.
pub struct Tree {
    held: Vec<(u32, u64, String, Process)>,
    /// Programs that are not of this tree.
    others: Vec<u32>,
    /// One of the tree in whose console the most is found: that of the first shell that has one.
    in_console: Option<u32>,
}

impl Tree {
    /// `others`: programs that are not of this tree. TrayHawk itself is never in one, also when the tree started it.
    pub fn hold(root: u32, start: u64, exe: &str, others: &[u32]) -> Option<Tree> {
        let mut t = Tree { held: vec![(root, start, exe.to_string(), Process::hold(root, start)?)], others: others.to_vec(), in_console: None };
        t.renew();
        Some(t)
    }

    /// Takes in what the tree has started since.
    pub fn renew(&mut self) {
        self.grow(&[]);
        let mut seen = Vec::new();
        // what is found in a console can have another one in turn
        for _ in 0..10 {
            let users = self.console_users(&mut seen);
            if users.is_empty() || !self.grow(&users) {
                break;
            }
        }
    }

    /// The programs in a console, None when it is not one of this tree alone: another program uses it, or one that is older
    /// than the tree, for which it was there before.
    fn own(&self, c: &Console) -> Option<Vec<u32>> {
        let users = c.programs();
        let older = |p: &u32| Process::look(*p).and_then(|p| p.start()).is_some_and(|at| at < self.held[0].1);
        (!users.iter().any(|p| self.others.contains(p) || older(p))).then_some(users)
    }

    /// The programs in the consoles of the held ones that were not looked at yet (`seen`).
    fn console_users(&mut self, seen: &mut Vec<u32>) -> Vec<u32> {
        let mut out = Vec::new();
        for pid in self.held.iter().map(|h| h.0).collect::<Vec<_>>() {
            if seen.contains(&pid) {
                continue;
            }
            seen.push(pid);
            // the shell that Claude Code starts has none itself, the one behind it makes one
            if let Some(users) = Console::of(pid).and_then(|c| self.own(&c)) {
                self.in_console.get_or_insert(pid);
                seen.extend(&users);
                out.extend(users);
            }
        }
        out
    }

    /// Its programs, the root first: number, start and program.
    pub fn programs(&self) -> impl Iterator<Item = (u32, u64, &str)> + Clone {
        self.held.iter().map(|h| (h.0, h.1, h.2.as_str()))
    }

    pub fn has(&self, pid: u32) -> bool {
        self.held.iter().any(|p| p.0 == pid)
    }

    /// Takes in what the held programs have started since, and who uses their console. Parents stand before their children:
    /// they are older. True when there was something new.
    fn grow(&mut self, console: &[u32]) -> bool {
        let all = all();
        let before = self.held.len();
        loop {
            let mut new = Vec::new();
            for (pid, up, exe) in &all {
                if *pid == std::process::id() || self.has(*pid) {
                    continue;
                }
                let since = self.held.iter().find(|h| h.0 == *up).map(|h| h.1);
                let uses = console.contains(pid);
                if since.is_none() && !uses {
                    continue;
                }
                let Some(p) = Process::open(*pid, TERMINATE | VM_READ | QUERY_LIMITED | SYNCHRONIZE) else { continue };
                // now that it is held: is it still the one from the list?
                let Some(at) = p.start().filter(|_| p.parent() == Some(*up)) else { continue };
                if uses || since.is_some_and(|s| at >= s) {
                    new.push((*pid, at, exe.clone(), p));
                }
            }
            if new.is_empty() {
                break;
            }
            new.sort_by_key(|n| n.1);
            self.held.extend(new);
        }
        self.held.len() > before
    }

    /// Ends them all, a parent before its children, so that a shell does not go on to its next command, and also what they
    /// start in the meantime. Returns those that could not be ended.
    pub fn end(mut self, code: u32) -> Vec<(u32, u64, String)> {
        // as long as this program uses the console it stays, and shows who is left
        let console = self.in_console.and_then(Console::of).filter(|c| self.own(c).is_some());
        let mut from = 0;
        for _ in 0..50 {
            let accepted: Vec<bool> = self.held[from..].iter().map(|(.., p)| unsafe { TerminateProcess(p.0, code) != 0 }).collect();
            // one that is on its way out can still have a child. Windows ends for certain what it accepted, only on a busy
            // computer not at once: said to be running still, it would be told wrongly
            let begin = std::time::Instant::now();
            for ((.., p), accepted) in self.held[from..].iter().zip(accepted) {
                let most: u32 = if accepted { 20_000 } else { 3000 };
                p.ended(most.saturating_sub(begin.elapsed().as_millis() as u32));
            }
            from = self.held.len();
            if !self.grow(&console.as_ref().map_or(Vec::new(), Console::programs)) {
                break;
            }
        }
        self.held.into_iter().filter(|(.., p)| !p.ended(0)).map(|(pid, start, exe, _)| (pid, start, exe)).collect()
    }
}

/// Whether the process with this number is still the one that began then.
pub fn still(pid: u32, start: u64) -> bool {
    Process::look(pid).and_then(|p| p.start()) == Some(start)
}

/// The value of a variable, whatever the case of its name.
pub fn variable<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsStr> {
    env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_os_str()).filter(|v| v.encode_wide().next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    /// A program that waits on its input: `cmd /c more`-like, without a window.
    fn waiting(args: &[&str], env: &[(&str, &str)]) -> std::process::Child {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        Command::new(cmd)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(crate::ffi::CREATE_NO_WINDOW)
            .spawn()
            .unwrap()
    }

    #[test]
    fn a_session_has_one_turn_at_a_time() {
        let id = format!("test-{}", std::process::id());
        let first = turn(&id, 0).unwrap();
        // the same thread could have it twice, another one waits
        let other = |ms: u32| std::thread::scope(|s| s.spawn(|| turn(&id, ms).is_some()).join().unwrap());
        assert!(!other(50));
        assert!(std::thread::scope(|s| s.spawn(|| turn(&format!("{id}-b"), 0).is_some()).join().unwrap()), "another session");
        drop(first);
        assert!(other(0) && other(0));
        assert!(!started_for(&id, 0));
    }

    #[test]
    fn a_session_that_is_only_spoken_of_is_not_run() {
        let is = |args: &[&str]| goes_on_with(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>(), "abc-1");
        assert!(is(&["claude", "-p", "--resume", "abc-1"]) && is(&["claude", "-r", "abc-1", "x"]) && is(&["claude", "--session-id=abc-1"]));
        assert!(is(&["claude", "--resume", "C:\\x\\abc-1.jsonl"]));
        assert!(!is(&["claude", "-p", "Look at C:/x/abc-1.jsonl"]) && !is(&["claude", "-p", "abc-1"]) && !is(&["claude", "-p", "why=abc-1"]));
        assert!(!is(&["claude", "--resume", "abc-12"]) && !is(&["claude", "--resume", "abc-1", "--fork-session"]));
    }

    #[test]
    fn a_program_ends_with_all_it_started() {
        // a shell that starts another one, and would go on to its next command
        let done = std::env::temp_dir().join("trayhawk").join(format!("tree-{}.txt", std::process::id()));
        std::fs::create_dir_all(done.parent().unwrap()).unwrap();
        let mut c = waiting(&["/c", "cmd.exe", "/k", "&", "echo", "x>", &done.to_string_lossy()], &[]);
        let mut other = waiting(&["/k"], &[]);
        let begin = std::time::Instant::now();
        while descendants(c.id()).iter().filter(|d| d.2.eq_ignore_ascii_case("cmd.exe")).count() == 0 {
            assert!(begin.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let start = Process::look(c.id()).unwrap().start().unwrap();
        let inner = descendants(c.id());
        let me = Process::look(std::process::id()).unwrap().start().unwrap();
        assert!(children(std::process::id(), me).iter().any(|p| (p.0, p.1) == (c.id(), start)));
        assert!(Tree::hold(other.id(), 1, "cmd.exe", &[]).is_none(), "one that began at another time is not held");
        let tree = Tree::hold(c.id(), start, "cmd.exe", &[]).unwrap();
        assert!(tree.has(c.id()) && inner.iter().all(|d| tree.has(d.0)) && !tree.has(other.id()));
        assert_eq!(tree.end(1), []);
        assert!(inner.iter().all(|d| !still(d.0, d.1)) && !done.exists());
        assert_eq!(c.wait().unwrap().code(), Some(1));
        assert!(other.try_wait().unwrap().is_none());
        other.kill().unwrap();
        let _ = other.wait();
    }

    #[test]
    fn a_process_is_read_and_ended() {
        let mut c = waiting(&["/k", "rem", "a b", "\u{10d}au", ""], &[("TRAYHAWK_TEST", "\u{13e}\u{161}\u{10d} = 1"), ("TRAYHAWK_EMPTY", "")]);
        let pid = c.id();
        let look = Process::look(pid).unwrap();
        let start = look.start().unwrap();
        assert!(look.image().unwrap().to_string_lossy().to_lowercase().ends_with("cmd.exe"));
        assert_eq!(look.arguments().unwrap()[1..], ["/k", "rem", "a b", "\u{10d}au", ""]);
        assert!(look.environment().is_none(), "looking is not reading");
        assert!(Process::hold(pid, start + 1).is_none(), "another process");
        let p = Process::hold(pid, start).unwrap();
        // the environment stands there from the first moment
        let env = p.environment().unwrap();
        assert_eq!(variable(&env, "trayhawk_test"), Some(OsStr::new("\u{13e}\u{161}\u{10d} = 1")));
        assert_eq!(variable(&env, "TRAYHAWK_EMPTY"), None);
        assert!(still(pid, start) && !p.ended(0));
        assert!(descendants(std::process::id()).iter().any(|d| d.0 == pid && d.1 == start && d.2.eq_ignore_ascii_case("cmd.exe")));
        assert_eq!(p.end(98), Ok(()));
        assert!(!still(pid, start) && p.start().is_none());
        assert_eq!(p.end(98), Ok(()), "gone already");
        assert_eq!(c.wait().unwrap().code(), Some(98));
    }
}
