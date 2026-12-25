// `trayhawk statusline [--then "<command>"] [--then-shell auto|cmd|bash|powershell]`
// Claude Code runs the status line command with a JSON document on stdin (https://code.claude.com/docs/en/statusline).
// We keep the usage limits, session id, model and session cost in <data>\limits\<fingerprint of the config folder>.json
// for the window, then either print one short line or run the user's own status line command with the same stdin and pass
// its output and exit code through. Nothing here may break the user's status line: every error is only logged.
// Nothing is ever written into a .claude* folder.
use crate::accounts::fingerprint;
use crate::data::now;
use crate::ffi;
use crate::json::{self, J};
use crate::limits::{data_dir, limits_dir};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Largest stdin we keep (the rest is read and dropped).
pub const MAX_INPUT: u64 = 1 << 20;
/// The user's command gets this long, then it is killed and our short line is printed.
pub const THEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Another limit in whole seconds, 1 to 600 (a slow PC, the tests).
const THEN_TIMEOUT_VAR: &str = "TRAYHAWK_THEN_SECONDS";

fn then_timeout(var: Option<&str>) -> Duration {
    var.and_then(|v| v.trim().parse().ok()).filter(|s| (1..=600).contains(s)).map(Duration::from_secs).unwrap_or(THEN_TIMEOUT)
}

/// How long the pipes of `--then` are read after the command itself has ended.
const PIPE_GRACE: Duration = Duration::from_millis(200);
/// Error log next to the limit files (overwritten, at most this many bytes).
pub const ERROR_FILE: &str = "statusline-error.txt";
const ERROR_MAX: usize = 4096;

/// One rate limit window as Claude Code sends it.
#[derive(Clone, Debug, PartialEq)]
pub struct RateWindow {
    pub percent: f64,
    pub resets_at: Option<i64>,
}

/// The fields of the status line JSON that TrayHawk keeps; everything else is ignored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusInput {
    pub session_id: Option<String>,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub cost_usd: Option<f64>,
    pub five_hour: Option<RateWindow>,
    pub seven_day: Option<RateWindow>,
}

fn time_value(v: &J) -> Option<i64> {
    match v {
        J::Num(n) if n.is_finite() => Some(n.round() as i64),
        J::Str(s) => s.trim().parse::<i64>().ok().or_else(|| crate::data::unix_from_iso(s.trim())),
        _ => None,
    }
}

fn rate_window(v: &J) -> Option<RateWindow> {
    let percent = v.get("used_percentage").n().filter(|p| p.is_finite())?;
    Some(RateWindow { percent, resets_at: time_value(v.get("resets_at")) })
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Parses the status line JSON (UTF-8, an optional BOM). None when it is not a JSON object.
pub fn parse_input(bytes: &[u8]) -> Option<StatusInput> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    let v = json::parse(text.trim())?;
    if !matches!(v, J::Obj(_)) {
        return None;
    }
    let model = v.get("model");
    let (model_id, model_name) = match model {
        J::Str(s) => (non_empty(Some(s)), non_empty(Some(s))),
        _ => (non_empty(model.get("id").s()), non_empty(model.get("display_name").s())),
    };
    let rl = v.get("rate_limits");
    Some(StatusInput {
        session_id: non_empty(v.get("session_id").s()),
        model_id,
        model_name,
        cost_usd: v.get("cost").get("total_cost_usd").n().filter(|c| c.is_finite()),
        five_hour: rate_window(rl.get("five_hour")),
        seven_day: rate_window(rl.get("seven_day")),
    })
}

/// The new limits file (format version 1, docs/limits.md) from the old one and the input. A window that is in the input
/// replaces the old one and gets updated_at = now; a missing window stays from the old file (the window shows it as reset
/// once its resets_at has passed). Session, model and cost are replaced when the input has them.
pub fn merge(old: Option<&J>, input: &StatusInput, config_dir: &str, now: i64) -> String {
    let empty = J::Null;
    let old = old.filter(|o| matches!(o, J::Obj(_))).unwrap_or(&empty);
    let mut out: Vec<(String, J)> =
        vec![("version".into(), J::Num(1.0)), ("config_dir".into(), J::Str(config_dir.to_string())), ("written_at".into(), J::Num(now as f64))];
    let mut text = |key: &str, new: &Option<String>| {
        if let Some(v) = new.clone().map(J::Str).or_else(|| old.get(key).s().map(|s| J::Str(s.to_string()))) {
            out.push((key.to_string(), v));
        }
    };
    text("session_id", &input.session_id);
    text("model_id", &input.model_id);
    text("model_name", &input.model_name);
    if let Some(c) = input.cost_usd.or_else(|| old.get("session_cost_usd").n()) {
        out.push(("session_cost_usd".into(), J::Num(c)));
    }
    for (key, w) in [("five_hour", &input.five_hour), ("seven_day", &input.seven_day)] {
        let v = match w {
            Some(w) => {
                let mut o = vec![("used_percentage".to_string(), J::Num(w.percent))];
                if let Some(r) = w.resets_at {
                    o.push(("resets_at".into(), J::Num(r as f64)));
                }
                o.push(("updated_at".into(), J::Num(now as f64)));
                Some(J::Obj(o))
            }
            None => Some(old.get(key).clone()).filter(|o| matches!(o, J::Obj(_))),
        };
        if let Some(v) = v {
            out.push((key.to_string(), v));
        }
    }
    json::write(&J::Obj(out))
}

/// A path inside a .claude* folder (any part of it starts with ".claude", any case). We never write there.
pub fn inside_claude_folder(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str().to_string_lossy().to_lowercase().starts_with(".claude"))
}

/// Writes a file atomically: <file>.tmp-<pid>, then a rename over the old file (MoveFileExW with replace on Windows).
/// A path inside a .claude* folder is refused.
pub fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if inside_claude_folder(path) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refusing to write inside a .claude folder"));
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Percent for the short line: at most one decimal, without a trailing ".0" ("23.5", "41").
pub fn format_percent(p: f64) -> String {
    let s = format!("{p:.1}");
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// The short line printed without --then (and when the user's command fails): "Opus | 5h 23.5% | 7d 41.2%".
/// No colours and no words that would need translating.
pub fn short_line(input: Option<&StatusInput>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(i) = input {
        if let Some(m) = &i.model_name {
            parts.push(m.clone());
        }
        if let Some(w) = &i.five_hour {
            parts.push(format!("5h {}%", format_percent(w.percent)));
        }
        if let Some(w) = &i.seven_day {
            parts.push(format!("7d {}%", format_percent(w.percent)));
        }
    }
    if parts.is_empty() {
        "TrayHawk".into()
    } else {
        parts.join(" | ")
    }
}

/// How the user's own status line command is started.
#[derive(Clone, Debug, PartialEq)]
pub enum Shell {
    Cmd,
    Bash(PathBuf),
    PowerShell,
}

/// Git Bash: CLAUDE_CODE_GIT_BASH_PATH, then PATH (without the WSL launcher in System32), then %ProgramFiles%\Git\bin.
pub fn find_bash(var: &dyn Fn(&str) -> Option<String>, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    if let Some(p) = var("CLAUDE_CODE_GIT_BASH_PATH").map(PathBuf::from).filter(|p| exists(p)) {
        return Some(p);
    }
    for dir in var("PATH").unwrap_or_default().split(';').map(str::trim).filter(|d| !d.is_empty()) {
        let p = Path::new(dir.trim_matches('"')).join("bash.exe");
        if p.to_string_lossy().to_lowercase().ends_with(r"\system32\bash.exe") {
            continue;
        }
        if exists(&p) {
            return Some(p);
        }
    }
    var("ProgramFiles").map(|pf| Path::new(&pf).join("Git").join("bin").join("bash.exe")).filter(|p| exists(p))
}

/// The shell for --then. auto: Git Bash when we were started from it (MSYSTEM is set) and bash.exe is found, otherwise cmd.
/// bash without a bash.exe falls back to cmd.
pub fn choose_shell(setting: &str, var: &dyn Fn(&str) -> Option<String>, exists: &dyn Fn(&Path) -> bool) -> Shell {
    match setting.to_ascii_lowercase().as_str() {
        "cmd" => Shell::Cmd,
        "powershell" => Shell::PowerShell,
        "bash" => find_bash(var, exists).map(Shell::Bash).unwrap_or(Shell::Cmd),
        _ => {
            if var("MSYSTEM").is_some_and(|m| !m.is_empty()) {
                find_bash(var, exists).map(Shell::Bash).unwrap_or(Shell::Cmd)
            } else {
                Shell::Cmd
            }
        }
    }
}

/// The command line for a shell.
fn command_for(shell: &Shell, cmd: &str) -> Command {
    match shell {
        Shell::Cmd => {
            let comspec = std::env::var_os("ComSpec").filter(|v| !v.is_empty()).unwrap_or_else(|| "cmd.exe".into());
            let mut c = Command::new(comspec);
            // /S with outer quotes: cmd takes the text between them exactly as written
            c.raw_arg(format!("/D /S /C \"{cmd}\""));
            c
        }
        Shell::Bash(bash) => {
            let mut c = Command::new(bash);
            c.arg("-c").arg(cmd);
            c
        }
        Shell::PowerShell => {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-Command", cmd]);
            c
        }
    }
}

/// Output of the user's command.
pub struct ThenOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs the user's command with `input` on its stdin inside a kill-on-close job. None when it cannot start or does not
/// finish within `timeout` (it is killed then).
pub fn run_then(cmd: &str, shell: &Shell, input: &[u8], timeout: Duration) -> Option<ThenOutput> {
    let mut c = command_for(shell, cmd);
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(ffi::CREATE_NO_WINDOW);
    let mut child = c.spawn().ok()?;
    let job = ffi::kill_on_close_job();
    if job != 0 {
        unsafe { ffi::AssignProcessToJobObject(job, child.as_raw_handle() as ffi::HANDLE) };
    }
    let deadline = Instant::now() + timeout;
    if let Some(mut stdin) = child.stdin.take() {
        let data = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        });
    }
    // both pipes are read off this thread; a grandchild that keeps a pipe open cannot hold us past the deadline
    let (tx, rx) = std::sync::mpsc::channel::<(bool, Vec<u8>)>();
    fn pump(mut r: impl Read + Send + 'static, is_err: bool, tx: std::sync::mpsc::Sender<(bool, Vec<u8>)>) {
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 || tx.send((is_err, buf[..n].to_vec())).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(o) = child.stdout.take() {
        pump(o, false, tx.clone());
    }
    if let Some(e) = child.stderr.take() {
        pump(e, true, tx.clone());
    }
    drop(tx);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut timed_out = false;
    // once the command has ended, its pipes get PIPE_GRACE more: a process it left in the background (`git fetch &`)
    // may keep them open, and its output must not cost the whole timeout
    let mut exited: Option<i32> = None;
    let mut grace: Option<Instant> = None;
    loop {
        let until = grace.unwrap_or(deadline);
        let now = Instant::now();
        if now >= until {
            timed_out = grace.is_none();
            break;
        }
        match rx.recv_timeout((until - now).min(Duration::from_millis(20))) {
            Ok((false, b)) => stdout.extend_from_slice(&b),
            Ok((true, b)) => stderr.extend_from_slice(&b),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if exited.is_none() {
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some(status.code().unwrap_or(0));
                grace = Some(Instant::now() + PIPE_GRACE);
            }
        }
    }
    let code = loop {
        if timed_out {
            break None;
        }
        if exited.is_some() {
            break exited;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status.code().unwrap_or(0)),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => break None,
        }
    };
    if code.is_none() {
        let _ = child.kill();
    }
    if job != 0 {
        // closing the job also ends whatever the command left running
        unsafe { ffi::CloseHandle(job) };
    }
    code.map(|code| ThenOutput { code, stdout, stderr })
}

/// Config folder of the running Claude Code: CLAUDE_CONFIG_DIR, otherwise %USERPROFILE%\.claude.
pub fn config_dir() -> Option<PathBuf> {
    let env = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    env("CLAUDE_CONFIG_DIR").or_else(|| env("USERPROFILE").map(|h| h.join(".claude")))
}

/// Keeps the input in the limits file of the config folder (`--config-dir` wins over the environment).
fn record(input: Option<&StatusInput>, data: Option<&Path>, cfg: Option<PathBuf>) -> Result<(), String> {
    let input = input.ok_or("stdin is not a status line JSON object")?;
    let data = data.ok_or("no data folder (TRAYHAWK_DATA_DIR or LOCALAPPDATA)")?;
    let cfg = cfg.or_else(config_dir).ok_or("no config folder (CLAUDE_CONFIG_DIR or USERPROFILE)")?;
    let dir = limits_dir(data);
    if inside_claude_folder(&dir) {
        return Err(format!("refusing to write inside a .claude folder: {}", dir.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.json", fingerprint(&cfg)));
    let old = std::fs::read_to_string(&path).ok().and_then(|t| json::parse(json::strip_bom(&t)));
    let text = merge(old.as_ref(), input, &cfg.to_string_lossy(), now());
    write_atomic(&path, &text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// One line with the time into <data>\<file> (overwritten, at most 4 kB). Failures are ignored.
pub fn log_error(data: Option<&Path>, file: &str, message: &str) {
    let Some(data) = data else { return };
    if inside_claude_folder(data) || std::fs::create_dir_all(data).is_err() {
        return;
    }
    let mut line = format!("{} {message}\n", now());
    if line.len() > ERROR_MAX {
        let mut cut = ERROR_MAX;
        while !line.is_char_boundary(cut) {
            cut -= 1;
        }
        line.truncate(cut);
    }
    let _ = std::fs::write(data.join(file), line);
}

/// The `--config-dir` folder as the window knows it: setup may write it with forward slashes and 8.3 short parts
/// (`C:/Users/ANNLEE~1/.claude`, so Git Bash and PowerShell both read it), and the limits file is named after the long form.
pub fn config_dir_arg(d: &str) -> PathBuf {
    let p = PathBuf::from(d.replace('/', "\\"));
    if d.contains('~') {
        ffi::long_path(&p).unwrap_or(p)
    } else {
        p
    }
}

/// The value after `name` in the arguments.
pub fn value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// The user's command: `--then "<command>"`, or `--then-base64 <UTF-8 in base64>` (what setup writes for PowerShell,
/// whose argument quoting would break the quotes inside). Err = bad base64 or not UTF-8.
pub fn then_command(args: &[String]) -> Result<Option<String>, String> {
    if let Some(b) = value(args, "--then-base64") {
        let bytes = crate::setup::base64_decode(b).ok_or("--then-base64 is not valid base64")?;
        return String::from_utf8(bytes).map(Some).map_err(|_| "--then-base64 is not UTF-8".into());
    }
    Ok(value(args, "--then").map(str::to_string))
}

/// The subcommand. `args` are the arguments after "statusline". Returns the exit code.
pub fn run(args: &[String]) -> i32 {
    // stdin first: when it is missing (started by hand) the read ends at once
    let mut input = Vec::new();
    let mut stdin = io::stdin();
    let _ = (&mut stdin).take(MAX_INPUT).read_to_end(&mut input);
    let _ = io::copy(&mut stdin, &mut io::sink());
    if input.starts_with(&[0xEF, 0xBB, 0xBF]) {
        input.drain(..3);
    }
    if ffi::stdout_missing() {
        ffi::attach_parent_console();
    }
    let parsed = parse_input(&input);
    let data = data_dir();
    let cfg = value(args, "--config-dir").filter(|d| !d.trim().is_empty()).map(config_dir_arg);
    if let Err(e) = record(parsed.as_ref(), data.as_deref(), cfg) {
        log_error(data.as_deref(), ERROR_FILE, &e);
    }
    let mut out = io::stdout();
    let short = |out: &mut io::Stdout| {
        let _ = writeln!(out, "{}", short_line(parsed.as_ref()));
        let _ = out.flush();
    };
    let then = then_command(args).unwrap_or_else(|e| {
        log_error(data.as_deref(), ERROR_FILE, &e);
        None
    });
    let Some(cmd) = then.as_deref().filter(|c| !c.trim().is_empty()) else {
        short(&mut out);
        return 0;
    };
    let var = |n: &str| std::env::var(n).ok();
    let exists = |p: &Path| p.is_file();
    let shell = choose_shell(value(args, "--then-shell").unwrap_or("auto"), &var, &exists);
    match run_then(cmd, &shell, &input, then_timeout(var(THEN_TIMEOUT_VAR).as_deref())) {
        Some(o) => {
            let _ = out.write_all(&o.stdout);
            let _ = out.flush();
            let mut err = io::stderr();
            let _ = err.write_all(&o.stderr);
            let _ = err.flush();
            o.code
        }
        None => {
            log_error(data.as_deref(), ERROR_FILE, &format!("--then failed to start or timed out: {}", crate::data::mask(cmd)));
            short(&mut out);
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::limits_from_status_file;

    const FULL: &str = include_str!("../tests/fixtures/statusline-full.json");
    const NO_LIMITS: &str = include_str!("../tests/fixtures/statusline-no-limits.json");
    const FIVE_HOUR_ONLY: &str = include_str!("../tests/fixtures/statusline-five-hour-only.json");

    #[test]
    fn parse_input_fixtures() {
        let f = parse_input(FULL.as_bytes()).unwrap();
        assert_eq!(f.session_id.as_deref(), Some("abc123"));
        assert_eq!((f.model_id.as_deref(), f.model_name.as_deref()), (Some("claude-opus-5-5"), Some("Opus")));
        assert_eq!(f.cost_usd, Some(0.01234));
        assert_eq!(f.five_hour, Some(RateWindow { percent: 23.5, resets_at: Some(1_738_425_600) }));
        assert_eq!(f.seven_day, Some(RateWindow { percent: 41.2, resets_at: Some(1_738_857_600) }));
        let n = parse_input(NO_LIMITS.as_bytes()).unwrap();
        assert!(n.five_hour.is_none() && n.seven_day.is_none());
        assert_eq!(n.model_name.as_deref(), Some("Sonnet"));
        let h = parse_input(FIVE_HOUR_ONLY.as_bytes()).unwrap();
        assert_eq!(h.five_hour.as_ref().map(|w| w.percent), Some(61.0));
        assert!(h.seven_day.is_none());
        // BOM, garbage, not an object
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(FULL.as_bytes());
        assert_eq!(parse_input(&bom), Some(f));
        assert_eq!(parse_input(b"not json"), None);
        assert_eq!(parse_input(b"[1,2]"), None);
        assert_eq!(parse_input(b""), None);
    }

    #[test]
    fn merge_keeps_missing_windows() {
        let full = parse_input(FULL.as_bytes()).unwrap();
        let first = merge(None, &full, r"C:\Users\Alice\.claude", 1000);
        let v = json::parse(&first).unwrap();
        assert_eq!(v.get("version").as_i64(), Some(1));
        assert_eq!(v.get("config_dir").s(), Some(r"C:\Users\Alice\.claude"));
        assert_eq!(v.get("written_at").as_i64(), Some(1000));
        assert_eq!(v.get("session_cost_usd").n(), Some(0.01234));
        assert_eq!(v.get("five_hour").get("updated_at").as_i64(), Some(1000));
        assert_eq!(v.get("seven_day").get("resets_at").as_i64(), Some(1_738_857_600));
        // later: only the five-hour window comes, the seven-day one stays from the old file with its old time
        let later = merge(Some(&v), &parse_input(FIVE_HOUR_ONLY.as_bytes()).unwrap(), r"C:\Users\Alice\.claude", 2000);
        let w = json::parse(&later).unwrap();
        assert_eq!(w.get("five_hour").get("used_percentage").n(), Some(61.0));
        assert_eq!(w.get("five_hour").get("updated_at").as_i64(), Some(2000));
        assert_eq!(w.get("seven_day").get("used_percentage").n(), Some(41.2));
        assert_eq!(w.get("seven_day").get("updated_at").as_i64(), Some(1000));
        assert_eq!(w.get("session_id").s(), Some("abc124"));
        assert_eq!(w.get("model_name").s(), Some("Haiku"));
        // no limits in the input (API key): both windows stay, written_at moves
        let api = merge(Some(&w), &parse_input(NO_LIMITS.as_bytes()).unwrap(), r"C:\Users\Alice\.claude", 3000);
        let a = json::parse(&api).unwrap();
        assert_eq!(a.get("written_at").as_i64(), Some(3000));
        assert_eq!(a.get("five_hour").get("updated_at").as_i64(), Some(2000));
        // the window reads what we write
        let l = limits_from_status_file(&api);
        assert_eq!(l.five_hour.unwrap().measured_at, Some(2000));
        assert_eq!(l.seven_day.unwrap().percent, 41.2);
        // a broken old file is ignored
        let fresh = merge(Some(&J::Str("x".into())), &StatusInput::default(), "C:\\c", 5);
        assert_eq!(fresh, r#"{"version":1,"config_dir":"C:\\c","written_at":5}"#);
    }

    #[test]
    fn fingerprint_of_one_folder_in_any_form() {
        let a = fingerprint(Path::new(r"C:\Users\Alice\.claude"));
        assert_eq!(a, fingerprint(Path::new("c:/users/alice/.claude/")));
        assert_eq!(a, fingerprint(Path::new(r"\\?\C:\Users\Alice\.claude")));
        assert_eq!(a, fingerprint(Path::new(r"C:\Users\Alice\\.claude")));
        assert_ne!(a, fingerprint(Path::new(r"C:\Users\Alice\.claude-work")));
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn write_atomic_and_claude_guard() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("x.json");
        write_atomic(&p, "one").unwrap();
        write_atomic(&p, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, vec!["x.json".to_string()], "no .tmp file stays");
        let inside = d.join(".claude-x").join("limits").join("y.json");
        assert!(write_atomic(&inside, "z").is_err());
        assert!(!d.join(".claude-x").exists());
        assert!(inside_claude_folder(Path::new(r"C:\Users\Alice\.Claude\limits")));
        assert!(!inside_claude_folder(Path::new(r"C:\Users\Alice\AppData\Local\TrayHawk\limits")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn short_line_and_percent() {
        assert_eq!(short_line(parse_input(FULL.as_bytes()).as_ref()), "Opus | 5h 23.5% | 7d 41.2%");
        assert_eq!(short_line(parse_input(FIVE_HOUR_ONLY.as_bytes()).as_ref()), "Haiku | 5h 61%");
        assert_eq!(short_line(parse_input(NO_LIMITS.as_bytes()).as_ref()), "Sonnet");
        assert_eq!(short_line(parse_input(br#"{"rate_limits":{"seven_day":{"used_percentage":7.25}}}"#).as_ref()), "7d 7.2%");
        assert_eq!(short_line(None), "TrayHawk");
        assert_eq!(format_percent(100.0), "100");
    }

    #[test]
    fn shell_choice() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |n: &str| pairs.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string());
        let have = |list: &'static [&'static str]| move |p: &Path| list.iter().any(|x| Path::new(x) == p);
        const GIT: &str = r"C:\Program Files\Git\bin\bash.exe";
        // auto outside Git Bash: cmd, even when bash exists
        assert_eq!(choose_shell("auto", &env(&[("ProgramFiles", r"C:\Program Files")]), &have(&[GIT])), Shell::Cmd);
        // auto inside Git Bash: bash from PATH, the WSL launcher in System32 is skipped
        let e = env(&[("MSYSTEM", "MINGW64"), ("PATH", r"C:\Windows\System32;C:\Tools\Git\usr\bin")]);
        let found = have(&[r"C:\Windows\System32\bash.exe", r"C:\Tools\Git\usr\bin\bash.exe"]);
        assert_eq!(choose_shell("auto", &e, &found), Shell::Bash(PathBuf::from(r"C:\Tools\Git\usr\bin\bash.exe")));
        // CLAUDE_CODE_GIT_BASH_PATH wins, Program Files is the last resort
        let e = env(&[("MSYSTEM", "MINGW64"), ("CLAUDE_CODE_GIT_BASH_PATH", r"D:\git\bin\bash.exe"), ("ProgramFiles", r"C:\Program Files")]);
        assert_eq!(choose_shell("auto", &e, &have(&[r"D:\git\bin\bash.exe", GIT])), Shell::Bash(PathBuf::from(r"D:\git\bin\bash.exe")));
        assert_eq!(choose_shell("bash", &env(&[("ProgramFiles", r"C:\Program Files")]), &have(&[GIT])), Shell::Bash(PathBuf::from(GIT)));
        // bash wanted but missing: cmd; explicit choices
        assert_eq!(choose_shell("bash", &env(&[]), &have(&[])), Shell::Cmd);
        assert_eq!(choose_shell("auto", &env(&[("MSYSTEM", "MINGW64")]), &have(&[])), Shell::Cmd);
        assert_eq!(choose_shell("cmd", &env(&[("MSYSTEM", "MINGW64")]), &have(&[GIT])), Shell::Cmd);
        assert_eq!(choose_shell("PowerShell", &env(&[]), &have(&[])), Shell::PowerShell);
    }

    #[test]
    fn then_timeout_setting() {
        for v in [None, Some(""), Some("0"), Some("601"), Some("-5"), Some("soon")] {
            assert_eq!(then_timeout(v), THEN_TIMEOUT, "{v:?}");
        }
        assert_eq!(then_timeout(Some(" 120 ")), Duration::from_secs(120));
    }

    #[test]
    fn run_then_with_cmd() {
        let o = run_then("exit 3", &Shell::Cmd, b"", Duration::from_secs(900)).unwrap();
        assert_eq!(o.code, 3);
        let o = run_then("findstr ^^", &Shell::Cmd, b"line one\r\nline two\r\n", Duration::from_secs(900)).unwrap();
        assert_eq!((o.code, o.stdout.as_slice()), (0, b"line one\r\nline two\r\n".as_slice()));
        // too slow: killed, None (the limits here are wide, so that a busy PC does not fail the test)
        let start = Instant::now();
        assert!(run_then("ping -n 60 127.0.0.1 >nul", &Shell::Cmd, b"", Duration::from_millis(300)).is_none());
        assert!(start.elapsed() < Duration::from_secs(40));
    }

    #[test]
    fn then_ends_with_the_command_not_with_its_background_process() {
        // the command starts a process in the background that keeps stderr open for about 20 minutes (cmd itself may need
        // long to start on a busy PC)
        let start = Instant::now();
        let o = run_then("start /b ping -n 1200 127.0.0.1 >nul & echo done", &Shell::Cmd, b"", Duration::from_secs(900))
            .expect("the output of the command, not a timeout");
        assert_eq!(o.code, 0);
        assert!(String::from_utf8_lossy(&o.stdout).contains("done"));
        assert!(start.elapsed() < Duration::from_secs(900), "{:?}", start.elapsed());
    }

    #[test]
    fn config_dir_arg_long_form() {
        assert_eq!(config_dir_arg("C:/Users/ann/.claude"), PathBuf::from(r"C:\Users\ann\.claude"));
        // a real 8.3 name, when the volume of TEMP has them
        let base = std::env::temp_dir().join("trayhawk").join(format!("test-long-{}", std::process::id()));
        let dir = base.join("Ann Lee").join(".claude-work");
        std::fs::create_dir_all(&dir).unwrap();
        let short = ffi::short_path(&dir).unwrap();
        if short != dir {
            let written = short.to_string_lossy().replace('\\', "/");
            assert_eq!(fingerprint(&config_dir_arg(&written)), fingerprint(&dir), "{written}");
        } else {
            println!("config_dir_arg_long_form: no 8.3 names on this volume, skipped");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
