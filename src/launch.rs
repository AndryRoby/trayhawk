// Opening Claude Code in a terminal for one account (Add account…, Open Claude Code in the settings and in the menu on
// an account header). Claude Code keeps one account per configuration folder (CLAUDE_CONFIG_DIR); TrayHawk only starts
// a terminal with that variable set. It never reads credentials or tokens, and nothing typed by the user is ever
// pasted into script text: the folder path goes in as a PowerShell literal inside a base64 encoded script (Windows
// Terminal) or in the environment block of the new process (PowerShell alone), and every command line argument is
// quoted for CommandLineToArgvW. The account name itself is checked by crate::accounts::validate_account_name first.
use crate::accounts::{self, NameError};
use crate::config::Config;
use crate::config_write::{self, ConfigEdit};
use crate::i18n::{self, Key, Lang};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Why a terminal was not started.
#[derive(Clone, Debug, PartialEq)]
pub enum LaunchError {
    /// `claude` is not in PATH: the window shows a short how-to instead.
    ClaudeNotFound,
    /// Neither Windows Terminal nor PowerShell was found.
    NoTerminal,
    /// A path or value with a NUL or another control character (never passed on).
    BadText,
    /// The account folder is not a full path (a relative path in config.json).
    Relative,
    /// CreateProcessW failed (the Windows error text).
    Spawn(String),
}

/// Set for the terminal, so that cmd.exe never runs a `claude` from the working folder.
const NO_CWD_EXE: &str = "NoDefaultCurrentDirectoryInExePath";

impl LaunchError {
    pub fn message_in(&self, lang: Lang) -> String {
        match self {
            LaunchError::ClaudeNotFound => i18n::t(lang, Key::ClaudeNotFound).to_string(),
            LaunchError::NoTerminal => i18n::tf(lang, Key::LaunchFailed, &["no Windows Terminal or PowerShell"]),
            LaunchError::BadText => i18n::tf(lang, Key::LaunchFailed, &["invalid character in a path"]),
            LaunchError::Relative => i18n::tf(lang, Key::LaunchFailed, &["the account folder must be a full path"]),
            LaunchError::Spawn(e) => i18n::tf(lang, Key::LaunchFailed, &[e]),
        }
    }
    pub fn message(&self) -> String {
        self.message_in(i18n::lang())
    }
}

/// The terminal a launch goes through.
#[derive(Clone, Debug, PartialEq)]
pub enum Terminal {
    /// Windows Terminal (wt.exe, found in PATH; usually an app execution alias).
    Wt { wt: PathBuf, powershell: PathBuf },
    /// Windows PowerShell in a new console.
    PowerShell(PathBuf),
}

/// What runs in the terminal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Program {
    Claude,
    /// Test only: `cmd /c echo %CLAUDE_CONFIG_DIR%` into trayhawk-probe.txt in the working folder, then exit.
    Probe,
}

/// One planned CreateProcessW call.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub cmdline: String,
    /// Environment block (UTF-16, sorted, double NUL at the end).
    pub env: Vec<u16>,
    pub cwd: PathBuf,
    pub new_console: bool,
}

/// One argument for CommandLineToArgvW (and the C runtime): no quotes when it has no space, tab or quote; otherwise
/// in quotes, with backslashes before a quote doubled plus one and backslashes at the end doubled.
pub fn quote_arg(s: &str) -> String {
    if !s.is_empty() && !s.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return s.to_string();
    }
    let mut out = String::from('"');
    let mut slashes = 0usize;
    for c in s.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(slashes * 2));
    out.push('"');
    out
}

/// An argument for wt.exe: `;` separates wt commands, a literal one is written `\;`.
pub fn quote_wt_arg(s: &str) -> String {
    quote_arg(&s.replace(';', "\\;"))
}

/// A PowerShell single-quoted literal. PowerShell also ends such a string at the typographic quotes U+2018, U+2019,
/// U+201A and U+201B, so they are doubled like `'`. Control characters (NUL, new line…) are refused.
pub fn ps_literal(s: &str) -> Result<String, LaunchError> {
    if s.chars().any(|c| c.is_control()) {
        return Err(LaunchError::BadText);
    }
    let mut out = String::from('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    Ok(out)
}

/// Finds `name` with one of the PATHEXT extensions in the absolute folders of PATH (empty and relative entries are
/// skipped, so the current folder is never searched).
pub fn find_in_path(name: &str, path: &OsStr, pathext: Option<&str>, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let exts: Vec<String> = pathext
        .filter(|p| !p.trim().is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .map(|e| e.trim().to_string())
        .filter(|e| e.starts_with('.'))
        .collect();
    for dir in std::env::split_paths(path) {
        let d = PathBuf::from(dir.to_string_lossy().trim().trim_matches('"'));
        if d.as_os_str().is_empty() || !d.is_absolute() {
            continue;
        }
        for e in &exts {
            let p = d.join(format!("{name}{e}"));
            if exists(&p) {
                return Some(p);
            }
        }
    }
    None
}

/// Windows Terminal when wt.exe is in PATH (an app alias is a reparse point, so `exists` should not follow links),
/// otherwise Windows PowerShell from %SystemRoot% (never from PATH).
pub fn pick_terminal(path: &OsStr, system_root: &Path, exists: &dyn Fn(&Path) -> bool) -> Option<Terminal> {
    let ps = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    if !exists(&ps) {
        return None;
    }
    match find_in_path("wt", path, Some(".exe"), exists) {
        Some(wt) => Some(Terminal::Wt { wt, powershell: ps }),
        None => Some(Terminal::PowerShell(ps)),
    }
}

/// PowerShell -EncodedCommand text: base64 of the UTF-16LE script.
pub fn encode_script(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    crate::setup::base64_encode(&bytes)
}

/// The script for Windows Terminal: sets (or removes, for the default .claude) CLAUDE_CONFIG_DIR, goes to `cwd` and
/// runs the program. The path is only ever a PowerShell literal.
pub fn wt_script(account: Option<&Path>, cwd: &Path, program: Program) -> Result<String, LaunchError> {
    let mut s = String::new();
    match account {
        Some(d) => s.push_str(&format!("$env:CLAUDE_CONFIG_DIR = {}\n", ps_literal(&d.to_string_lossy())?)),
        None => s.push_str("Remove-Item Env:CLAUDE_CONFIG_DIR -ErrorAction SilentlyContinue\n"),
    }
    s.push_str(&format!("Set-Location -LiteralPath {}\n", ps_literal(&cwd.to_string_lossy())?));
    s.push_str(&format!("$env:{NO_CWD_EXE} = '1'\n"));
    s.push_str(program_line(program));
    Ok(s)
}

fn program_line(program: Program) -> &'static str {
    match program {
        // Through cmd, which resolves claude.exe or claude.cmd from PATHEXT. A bare `claude` in PowerShell picks npm's
        // claude.ps1 first, and Windows PowerShell with the Restricted policy refuses to run it.
        Program::Claude => "cmd.exe /d /c claude\n",
        Program::Probe => "cmd.exe /d /u /c 'echo %CLAUDE_CONFIG_DIR%>trayhawk-probe.txt'\nexit\n",
    }
}

/// The environment of the process with CLAUDE_CONFIG_DIR set to `value` (None removes it, also when TrayHawk itself
/// inherited it). Names compare without case; the block is sorted by upper-case name and ends with two NULs.
pub fn env_block(base: Vec<(OsString, OsString)>, name: &str, value: Option<&OsStr>) -> Result<Vec<u16>, LaunchError> {
    let up = |s: &OsStr| s.to_string_lossy().to_uppercase();
    let mut vars: Vec<(OsString, OsString)> = base.into_iter().filter(|(k, _)| up(k) != name.to_uppercase()).collect();
    if let Some(v) = value {
        vars.push((name.into(), v.to_os_string()));
    }
    vars.sort_by_key(|(k, _)| up(k));
    let mut out = Vec::new();
    for (k, v) in vars {
        let (k16, v16): (Vec<u16>, Vec<u16>) = (k.encode_wide().collect(), v.encode_wide().collect());
        if k16.is_empty() || k16.contains(&0) || v16.contains(&0) {
            return Err(LaunchError::BadText);
        }
        out.extend(k16);
        out.push(b'=' as u16);
        out.extend(v16);
        out.push(0);
    }
    out.push(0);
    if out.len() == 1 {
        out.push(0);
    }
    Ok(out)
}

/// The full plan of a launch: the command line (built from fixed text and quoted arguments only), the environment and
/// the working folder. `account` None is the default %USERPROFILE%\.claude (no CLAUDE_CONFIG_DIR).
pub fn plan(term: &Terminal, account: Option<&Path>, cwd: &Path, program: Program, base_env: Vec<(OsString, OsString)>) -> Result<Launch, LaunchError> {
    // the same rule for both terminals: no control character in the folder
    if account.is_some_and(|d| d.to_string_lossy().chars().any(char::is_control)) {
        return Err(LaunchError::BadText);
    }
    // a relative folder would be read against TrayHawk's folder but used by Claude Code against the home folder
    if account.is_some_and(|d| !d.is_absolute()) {
        return Err(LaunchError::Relative);
    }
    // cmd.exe must not pick a claude.bat from the working folder before the one in PATH
    let mut base_env = base_env;
    base_env.retain(|(k, _)| !k.eq_ignore_ascii_case(NO_CWD_EXE));
    base_env.push((NO_CWD_EXE.into(), "1".into()));
    let env = env_block(base_env, "CLAUDE_CONFIG_DIR", account.map(|d| d.as_os_str()))?;
    if cwd.to_string_lossy().chars().any(|c| c.is_control()) {
        return Err(LaunchError::BadText);
    }
    let cmdline = match term {
        Terminal::Wt { wt, powershell } => {
            let b64 = encode_script(&wt_script(account, cwd, program)?);
            let mut args = vec![wt.to_string_lossy().into_owned(), "-w".into(), "new".into(), "new-tab".into(), powershell.to_string_lossy().into_owned()];
            if program == Program::Claude {
                args.push("-NoExit".into());
            }
            args.extend(["-NoProfile".into(), "-EncodedCommand".into(), b64]);
            args.iter().map(|a| quote_wt_arg(a)).collect::<Vec<_>>().join(" ")
        }
        Terminal::PowerShell(ps) => {
            let tail = match program {
                Program::Claude => "-NoExit -NoProfile -Command cmd.exe /d /c claude".to_string(),
                Program::Probe => format!("-NoProfile -EncodedCommand {}", encode_script(program_line(program))),
            };
            format!("{} {tail}", quote_arg(&ps.to_string_lossy()))
        }
    };
    Ok(Launch { cmdline, env, cwd: cwd.to_path_buf(), new_console: matches!(term, Terminal::PowerShell(_)) })
}

#[repr(C)]
pub(crate) struct StartupInfoW {
    pub cb: u32,
    pub reserved: *mut u16,
    pub desktop: *mut u16,
    pub title: *mut u16,
    pub x: u32,
    pub y: u32,
    pub x_size: u32,
    pub y_size: u32,
    pub x_chars: u32,
    pub y_chars: u32,
    pub fill: u32,
    pub flags: u32,
    pub show: u16,
    pub reserved2_len: u16,
    pub reserved2: *mut u8,
    pub std_in: isize,
    pub std_out: isize,
    pub std_err: isize,
}

#[repr(C)]
pub(crate) struct ProcessInformation {
    pub process: isize,
    pub thread: isize,
    pub pid: u32,
    pub tid: u32,
}

#[link(name = "kernel32")]
extern "system" {
    pub(crate) fn CreateProcessW(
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
}

const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;

/// Starts the planned process (no handles inherited, no standard handles passed) and closes its handles at once.
pub fn spawn(l: &Launch) -> Result<(), LaunchError> {
    if l.new_console && !crate::ffi::may_show("a terminal") {
        return Ok(());
    }
    let mut cmd: Vec<u16> = OsStr::new(&l.cmdline).encode_wide().chain(Some(0)).collect();
    let cwd: Vec<u16> = l.cwd.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: zeroed is valid for these plain C structs; the buffers live until the call returns.
    unsafe {
        let mut si: StartupInfoW = std::mem::zeroed();
        si.cb = std::mem::size_of::<StartupInfoW>() as u32;
        let mut pi: ProcessInformation = std::mem::zeroed();
        let flags = CREATE_UNICODE_ENVIRONMENT | if l.new_console { CREATE_NEW_CONSOLE } else { 0 };
        let ok =
            CreateProcessW(std::ptr::null(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, flags, l.env.as_ptr().cast(), cwd.as_ptr(), &si, &mut pi);
        if ok == 0 {
            return Err(LaunchError::Spawn(std::io::Error::last_os_error().to_string()));
        }
        crate::ffi::CloseHandle(pi.thread);
        crate::ffi::CloseHandle(pi.process);
    }
    Ok(())
}

/// Opens Claude Code for an account folder (None: the default .claude) in a new terminal in `home`. Without `claude`
/// in PATH nothing is started (LaunchError::ClaudeNotFound, the caller shows the how-to).
pub fn open_claude(account: Option<&Path>, home: &Path) -> Result<(), LaunchError> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = std::env::var("PATHEXT").ok();
    let is_file = |p: &Path| p.is_file();
    if find_in_path("claude", &path, pathext.as_deref(), &is_file).is_none() {
        return Err(LaunchError::ClaudeNotFound);
    }
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let link_exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let term = pick_terminal(&path, &root, &link_exists).ok_or(LaunchError::NoTerminal)?;
    let l = plan(&term, account, home, Program::Claude, std::env::vars_os().collect())?;
    spawn(&l)
}

/// The account of a folder for a launch: None for home\.claude (the default, no CLAUDE_CONFIG_DIR).
pub fn account_arg<'a>(dir: &'a Path, home: Option<&Path>) -> Option<&'a Path> {
    match home {
        Some(h) if accounts::normalize_dir(&h.join(".claude")) == accounts::normalize_dir(dir) => None,
        _ => Some(dir),
    }
}

/// Why Add account… stopped. Except for a bad name (refused before anything), config.json is left untouched.
#[derive(Clone, Debug, PartialEq)]
pub enum AddError {
    Name(NameError),
    Exists(String),
    Folder(String, String),
    Launch(LaunchError),
    Save(String),
}

impl AddError {
    pub fn message_in(&self, lang: Lang) -> String {
        let nothing = i18n::t(lang, Key::NothingSaved);
        match self {
            AddError::Name(NameError::Bad) => i18n::t(lang, Key::AddBadName).to_string(),
            AddError::Name(NameError::Reserved(n)) => i18n::tf(lang, Key::AddReserved, &[n]),
            AddError::Exists(n) => i18n::tf(lang, Key::AddExists, &[n]),
            AddError::Folder(p, e) => format!("{} {nothing}", i18n::tf(lang, Key::AddFolderFailed, &[p, e])),
            AddError::Launch(e) => format!("{} {nothing}", e.message_in(lang)),
            AddError::Save(e) => e.clone(),
        }
    }
}

/// Add account…: checks the name, creates home\.claude-<name>, opens the terminal through `launcher`, and only when all
/// of that worked writes the account into config.json (one write, with a backup). On a failure a folder created here
/// and still empty is removed again (remove_dir, never recursively) and config.json is not touched.
pub fn add_account_in(
    home: &Path,
    config_path: &Path,
    config: &Config,
    name: &str,
    launcher: &mut dyn FnMut(&Path) -> Result<(), LaunchError>,
) -> Result<PathBuf, AddError> {
    let name = accounts::validate_account_name(name).map_err(AddError::Name)?;
    let dir = accounts::new_account_dir(home, &name);
    let key = accounts::normalize_dir(&dir);
    if config.accounts.iter().any(|a| !a.hidden && accounts::normalize_dir(&a.path) == key) {
        return Err(AddError::Exists(dir.to_string_lossy().into_owned()));
    }
    // the order is decided on the file as it is at the write, not on the copy read when Settings opened
    let edits = |d: &Path| vec![ConfigEdit::AddAccount(d.to_path_buf()), ConfigEdit::AppendOrder(d.to_path_buf())];
    // a save that would fail (invalid or locked config.json) is found before anything is created or started
    let save_error = |e: config_write::WriteError| AddError::Save(format!("{e} {}", i18n::tr(Key::NothingSaved)));
    config_write::check_all(config_path, &edits(&dir)).map_err(save_error)?;
    let (dir, created) = accounts::create_account_dir(home, &name).map_err(|e| AddError::Folder(dir.to_string_lossy().into_owned(), e))?;
    let undo = |dir: &Path| {
        if created {
            let _ = std::fs::remove_dir(dir);
        }
    };
    if let Err(e) = launcher(&dir) {
        undo(&dir);
        return Err(AddError::Launch(e));
    }
    config_write::apply_all(config_path, &edits(&dir)).map_err(|e| AddError::Save(e.to_string()))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::J;

    #[link(name = "shell32")]
    extern "system" {
        fn CommandLineToArgvW(cmd: *const u16, argc: *mut i32) -> *mut *mut u16;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    /// The arguments Windows itself reads from a command line (CommandLineToArgvW).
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

    fn decode_b64_utf16(b64: &str) -> String {
        let bytes = crate::setup::base64_decode(b64).unwrap();
        let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16(&units).unwrap()
    }

    const PROBE: &str = "C:\\Users\\J\u{e1}n Nov\u{e1}k\\probe \u{10d} 1\\.claude-o\u{2019}neil";

    #[test]
    fn quote_arg_rules() {
        let cases = [
            "",
            "plain",
            "a b",
            "a\"b",
            "a\\\"b",
            "trailing\\",
            "trail space\\",
            "a\\\\b c\\\\",
            "C:\\Users\\J\u{e1}n Nov\u{e1}k\\.claude-work",
            PROBE,
            "tab\there",
        ];
        for s in cases {
            // first argument is the program name (parsed by other rules), so a fixed one goes first
            let line = format!("x.exe {}", quote_arg(s));
            assert_eq!(argv(&line), vec!["x.exe".to_string(), s.to_string()], "{s} -> {line}");
        }
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("C:\\x"), "C:\\x");
        assert_eq!(quote_arg("a b\\"), "\"a b\\\\\"");
        assert_eq!(quote_arg("a\"b"), "\"a\\\"b\"");
    }

    #[test]
    fn quote_wt_semicolon() {
        assert_eq!(quote_wt_arg("a;b"), "a\\;b");
        assert_eq!(quote_wt_arg("a b;c"), "\"a b\\;c\"");
    }

    #[test]
    fn ps_literal_unicode_quotes() {
        assert_eq!(ps_literal("a'b").unwrap(), "'a''b'");
        assert_eq!(ps_literal("o’neil ‘x‛ ‚y").unwrap(), "'o’’neil ‘‘x‛‛ ‚‚y'");
        assert_eq!(ps_literal("C:\\J\u{e1}n Nov\u{e1}k\\$env:x `n").unwrap(), "'C:\\J\u{e1}n Nov\u{e1}k\\$env:x `n'");
        assert_eq!(ps_literal("a\nb"), Err(LaunchError::BadText));
        assert_eq!(ps_literal("a\0b"), Err(LaunchError::BadText));
    }

    #[test]
    fn find_in_path_pathext() {
        let root = std::env::temp_dir().join("trayhawk").join(format!("path-{}", std::process::id()));
        let bin = root.join("bin \u{10d} 1");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("claude.CMD"), b"@echo off").unwrap();
        let path = std::env::join_paths([PathBuf::from(""), PathBuf::from("relative"), root.join("none"), bin.clone()]).unwrap();
        let is_file = |p: &Path| p.is_file();
        let found = find_in_path("claude", &path, Some(".COM;.EXE;.BAT;.CMD"), &is_file).unwrap();
        assert!(found.to_string_lossy().to_lowercase().ends_with("claude.cmd"), "{found:?}");
        assert!(find_in_path("claude", &path, Some(".EXE"), &is_file).is_none());
        // without PATHEXT the default list is used
        assert!(find_in_path("claude", &path, None, &is_file).is_some());
        // a relative entry is never searched, even when the file is there
        let rel = std::env::join_paths([PathBuf::from("bin \u{10d} 1")]).unwrap();
        assert!(find_in_path("claude", &rel, None, &|p: &Path| root.join(p).is_file()).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pick_terminal_wt_or_powershell() {
        let ps = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        let wt = PathBuf::from("C:\\Users\\J\u{e1}n\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe");
        let path = std::env::join_paths([PathBuf::from("C:\\Users\\J\u{e1}n\\AppData\\Local\\Microsoft\\WindowsApps")]).unwrap();
        let both = |p: &Path| p == ps || p == wt;
        assert_eq!(pick_terminal(&path, Path::new(r"C:\Windows"), &both), Some(Terminal::Wt { wt: wt.clone(), powershell: ps.clone() }));
        let only_ps = |p: &Path| p == ps;
        assert_eq!(pick_terminal(&path, Path::new(r"C:\Windows"), &only_ps), Some(Terminal::PowerShell(ps.clone())));
        assert_eq!(pick_terminal(&path, Path::new(r"C:\Windows"), &|_: &Path| false), None);
    }

    fn base() -> Vec<(OsString, OsString)> {
        vec![
            ("Path".into(), "C:\\bin".into()),
            ("claude_config_dir".into(), "C:\\old".into()),
            ("=C:".into(), "C:\\x".into()),
            ("ALLUSERSPROFILE".into(), "C:\\ProgramData".into()),
        ]
    }

    fn env_vars(block: &[u16]) -> Vec<String> {
        String::from_utf16(block).unwrap().split('\0').filter(|s| !s.is_empty()).map(String::from).collect()
    }

    #[test]
    fn env_block_sorted_merged() {
        let b = env_block(base(), "CLAUDE_CONFIG_DIR", Some(OsStr::new(PROBE))).unwrap();
        assert!(b.ends_with(&[0, 0]));
        assert_eq!(
            env_vars(&b),
            vec!["=C:=C:\\x".to_string(), "ALLUSERSPROFILE=C:\\ProgramData".into(), format!("CLAUDE_CONFIG_DIR={PROBE}"), "Path=C:\\bin".into()]
        );
        let none = env_block(base(), "CLAUDE_CONFIG_DIR", None).unwrap();
        assert!(!env_vars(&none).iter().any(|v| v.to_uppercase().starts_with("CLAUDE_CONFIG_DIR=")));
        assert_eq!(env_block(base(), "CLAUDE_CONFIG_DIR", Some(OsStr::new("a\0b"))), Err(LaunchError::BadText));
        assert_eq!(env_block(Vec::new(), "X", None).unwrap(), vec![0, 0]);
    }

    fn wt() -> Terminal {
        Terminal::Wt {
            wt: "C:\\Users\\J\u{e1}n\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe".into(),
            powershell: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into(),
        }
    }

    #[test]
    fn plan_wt_exact_and_decoded() {
        let home = Path::new("C:\\Users\\J\u{e1}n Nov\u{e1}k");
        let l = plan(&wt(), Some(Path::new(PROBE)), home, Program::Claude, base()).unwrap();
        let script = "$env:CLAUDE_CONFIG_DIR = 'C:\\Users\\J\u{e1}n Nov\u{e1}k\\probe \u{10d} 1\\.claude-o\u{2019}\u{2019}neil'\nSet-Location -LiteralPath 'C:\\Users\\J\u{e1}n Nov\u{e1}k'\n$env:NoDefaultCurrentDirectoryInExePath = '1'\ncmd.exe /d /c claude\n";
        let b64 = encode_script(script);
        assert_eq!(
            l.cmdline,
            format!(
                "C:\\Users\\J\u{e1}n\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe -w new new-tab C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -NoExit -NoProfile -EncodedCommand {b64}"
            )
        );
        let args = argv(&l.cmdline);
        assert_eq!(args.len(), 9);
        assert_eq!(args[0], "C:\\Users\\J\u{e1}n\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe");
        assert_eq!(decode_b64_utf16(&args[8]), script);
        // nothing typed by the user is in the command line itself, only base64
        assert!(!l.cmdline.contains("probe") && !l.cmdline.contains("neil") && !l.cmdline.contains(';'));
        assert!(!l.new_console);
        assert_eq!(l.cwd, home);
    }

    #[test]
    fn plan_powershell_env_not_in_cmdline() {
        let ps = Terminal::PowerShell(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into());
        let home = Path::new("C:\\Users\\J\u{e1}n Nov\u{e1}k");
        let l = plan(&ps, Some(Path::new(PROBE)), home, Program::Claude, base()).unwrap();
        assert_eq!(l.cmdline, r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -NoExit -NoProfile -Command cmd.exe /d /c claude");
        assert!(env_vars(&l.env).contains(&format!("CLAUDE_CONFIG_DIR={PROBE}")));
        assert_eq!(l.cwd, home);
        assert!(l.new_console);
        // a path with a space is quoted for CreateProcessW
        let spaced = Terminal::PowerShell(r"C:\Program Files\PS\powershell.exe".into());
        let l = plan(&spaced, None, home, Program::Claude, base()).unwrap();
        assert_eq!(argv(&l.cmdline)[0], r"C:\Program Files\PS\powershell.exe");
    }

    #[test]
    fn plan_default_account_removes_var() {
        let home = Path::new("C:\\Users\\J\u{e1}n Nov\u{e1}k");
        for t in [wt(), Terminal::PowerShell(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into())] {
            let l = plan(&t, None, home, Program::Claude, base()).unwrap();
            assert!(!env_vars(&l.env).iter().any(|v| v.to_uppercase().starts_with("CLAUDE_CONFIG_DIR=")), "{t:?}");
            // cmd.exe does not look for claude in the working folder, in both terminals
            assert!(env_vars(&l.env).contains(&"NoDefaultCurrentDirectoryInExePath=1".to_string()), "{t:?}");
            // a control character or a relative folder is refused in both terminals, nothing is planned
            assert_eq!(plan(&t, Some(Path::new("C:\\a\nb")), home, Program::Claude, base()), Err(LaunchError::BadText), "{t:?}");
            assert_eq!(plan(&t, Some(Path::new("C:\\a\tb")), home, Program::Claude, base()), Err(LaunchError::BadText), "{t:?}");
            assert_eq!(plan(&t, Some(Path::new(".claude-x")), home, Program::Claude, base()), Err(LaunchError::Relative), "{t:?}");
            if matches!(t, Terminal::Wt { .. }) {
                let args = argv(&l.cmdline);
                let script = decode_b64_utf16(args.last().unwrap());
                assert!(script.starts_with("Remove-Item Env:CLAUDE_CONFIG_DIR -ErrorAction SilentlyContinue\n"));
                assert!(script.contains("$env:NoDefaultCurrentDirectoryInExePath = '1'\n"), "{script}");
            }
        }
        let home_dir = Path::new("C:\\Users\\J\u{e1}n");
        assert_eq!(account_arg(&home_dir.join(".claude"), Some(home_dir)), None);
        assert_eq!(account_arg(&home_dir.join(".claude-work"), Some(home_dir)), Some(home_dir.join(".claude-work").as_path()));
        // a control character in the folder is refused, nothing is planned
        assert_eq!(plan(&wt(), Some(Path::new("C:\\a\nb")), home, Program::Claude, base()), Err(LaunchError::BadText));
    }

    fn temp_home(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join("trayhawk").join(format!("add-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("J\u{e1}n Nov\u{e1}k");
        std::fs::create_dir_all(&home).unwrap();
        let cfg = root.join("config.json");
        (root, home, cfg)
    }

    #[test]
    fn add_account_failures_write_nothing() {
        let (root, home, cfg) = temp_home("fail");
        let before = "{\n  \"accounts\": []\n}\n";
        std::fs::write(&cfg, before).unwrap();
        let config = crate::config::parse(before).unwrap();
        // the launcher fails: the folder created here is removed again, config.json keeps its bytes
        let e = add_account_in(&home, &cfg, &config, "work", &mut |_| Err(LaunchError::Spawn("nope".into()))).unwrap_err();
        assert_eq!(e, AddError::Launch(LaunchError::Spawn("nope".into())));
        assert!(e.message_in(Lang::En).ends_with("Nothing was saved."));
        assert!(!home.join(".claude-work").exists());
        // claude not in PATH: the same
        let e = add_account_in(&home, &cfg, &config, "work", &mut |_| Err(LaunchError::ClaudeNotFound)).unwrap_err();
        assert!(e.message_in(Lang::Sk).starts_with("Claude Code sa v PATH nena\u{161}iel."));
        assert!(!home.join(".claude-work").exists());
        // an existing folder stays (it was not ours to remove)
        std::fs::create_dir(home.join(".claude-old")).unwrap();
        let _ = add_account_in(&home, &cfg, &config, "old", &mut |_| Err(LaunchError::NoTerminal)).unwrap_err();
        assert!(home.join(".claude-old").is_dir());
        // home is a file: the folder cannot be created, the launcher is never called
        let file_home = root.join("file-home");
        std::fs::write(&file_home, b"x").unwrap();
        let mut called = false;
        let e = add_account_in(&file_home, &cfg, &config, "work", &mut |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(e, AddError::Folder(..)) && !called);
        // a bad name is refused before anything
        let e = add_account_in(&home, &cfg, &config, "../x", &mut |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(e, AddError::Name(NameError::Bad));
        assert!(!called);
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), before);
        assert!(!cfg.with_extension("json.bak").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_account_ok_writes_once() {
        let (root, home, cfg) = temp_home("ok");
        let other = home.join(".claude-a");
        let text = format!(
            "{{\n  \"account_order\": \"manual\",\n  \"accounts\": [{{ \"path\": {}, \"order\": 30 }}]\n}}\n",
            crate::json::write(&J::Str(other.to_string_lossy().into()))
        );
        std::fs::write(&cfg, &text).unwrap();
        let config = crate::config::parse(&text).unwrap();
        let mut seen = Vec::new();
        let dir = add_account_in(&home, &cfg, &config, " work ", &mut |d| {
            seen.push(d.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(dir, home.join(".claude-work"));
        assert_eq!(seen, vec![dir.clone()]);
        assert!(dir.is_dir() && !dir.join("projects").exists());
        let (c, err) = crate::config::load(&cfg);
        assert!(err.is_none());
        let a = c.accounts.iter().find(|a| accounts::normalize_dir(&a.path) == accounts::normalize_dir(&dir)).unwrap();
        assert!(a.order_set && a.order == 40, "{}", a.order);
        // the same name again: already in TrayHawk, nothing launched
        let config = crate::config::load(&cfg).0;
        let e = add_account_in(&home, &cfg, &config, "work", &mut |_| panic!("no launch")).unwrap_err();
        assert!(matches!(e, AddError::Exists(_)));
        // the window shows it at once, without projects
        let found = accounts::find_accounts_with(Some(&home), None, &config, &mut |_| None);
        assert!(found.iter().any(|u| u.dir == dir && u.is_new));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_account_invalid_config_starts_nothing() {
        let (root, home, cfg) = temp_home("invalid");
        let config = crate::config::parse("{}").unwrap();
        std::fs::write(&cfg, "{ \"accounts\": [").unwrap();
        let mut called = false;
        let e = add_account_in(&home, &cfg, &config, "work", &mut |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(&e, AddError::Save(m) if m.ends_with("Nothing was saved.")), "{e:?}");
        assert!(!called, "no terminal for an account that cannot be saved");
        assert!(!home.join(".claude-work").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_account_order_from_the_file_now() {
        let (root, home, cfg) = temp_home("fresh");
        let path = |n: &str| crate::json::write(&J::Str(home.join(n).to_string_lossy().into()));
        // the copy read by Settings: one account with order 30, manual
        let old = format!("{{\"account_order\": \"manual\", \"accounts\": [{{\"path\": {}, \"order\": 30}}]}}\n", path(".claude-a"));
        let config = crate::config::parse(&old).unwrap();
        // on disk meanwhile a second account with order 50
        let now = format!(
            "{{\"account_order\": \"manual\", \"accounts\": [{{\"path\": {}, \"order\": 30}}, {{\"path\": {}, \"order\": 50}}]}}\n",
            path(".claude-a"),
            path(".claude-b")
        );
        std::fs::write(&cfg, &now).unwrap();
        let dir = add_account_in(&home, &cfg, &config, "work", &mut |_| Ok(())).unwrap();
        let order = |c: &Config| c.accounts.iter().find(|a| accounts::normalize_dir(&a.path) == accounts::normalize_dir(&dir)).map(|a| (a.order_set, a.order));
        assert_eq!(order(&crate::config::load(&cfg).0), Some((true, 60)));
        // the file was switched to the automatic order meanwhile: the new account gets no order
        std::fs::write(&cfg, format!("{{\"accounts\": [{{\"path\": {}, \"order\": 30}}]}}\n", path(".claude-a"))).unwrap();
        let dir = add_account_in(&home, &cfg, &config, "next", &mut |_| Ok(())).unwrap();
        let order = |c: &Config| c.accounts.iter().find(|a| accounts::normalize_dir(&a.path) == accounts::normalize_dir(&dir)).map(|a| a.order_set);
        assert_eq!(order(&crate::config::load(&cfg).0), Some(false));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Starts a real terminal once with a harmless command that writes CLAUDE_CONFIG_DIR into a file under
    /// %TEMP%\trayhawk (never claude). Run by hand: TRAYHAWK_LIVE_PROBE=1 cargo test --release -- --ignored live_terminal_probe
    #[test]
    #[ignore]
    fn live_terminal_probe() {
        if std::env::var("TRAYHAWK_LIVE_PROBE").ok().as_deref() != Some("1") {
            return;
        }
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let link_exists = |p: &Path| std::fs::symlink_metadata(p).is_ok();
        let term = pick_terminal(&path, &root, &link_exists).unwrap();
        let mut terms = vec![term.clone()];
        if let Terminal::Wt { powershell, .. } = &term {
            terms.push(Terminal::PowerShell(powershell.clone()));
        }
        for (k, t) in terms.iter().enumerate() {
            let dir = std::env::temp_dir().join("trayhawk").join(format!("probe \u{10d} 1 {k}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let value = dir.join(".claude-o’neil");
            let l = plan(t, Some(&value), &dir, Program::Probe, std::env::vars_os().collect()).unwrap();
            spawn(&l).unwrap();
            let file = dir.join("trayhawk-probe.txt");
            let mut got = None;
            for _ in 0..200 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Ok(b) = std::fs::read(&file) {
                    let units: Vec<u16> = b.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    let s = String::from_utf16_lossy(&units);
                    if s.ends_with("\r\n") {
                        got = Some(s.trim_end().to_string());
                        break;
                    }
                }
            }
            let kind = if matches!(t, Terminal::Wt { .. }) { "wt" } else { "powershell" };
            println!("probe {kind}: {got:?}");
            assert_eq!(got.as_deref(), Some(value.to_string_lossy().as_ref()), "{kind}");
        }
    }
}
