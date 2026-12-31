// Turning the limits and the waiting state on and off in <config folder>\settings.json (docs/limits.md).
// Only with the user's consent (`trayhawk-cli setup --dir <folder> --yes`, or the tray menu). The file is never rewritten
// as a whole: our hooks and the status line are inserted as text, so every other key, its order, the indentation, the
// line ends and a BOM stay as they were. A backup settings.json.trayhawk-backup-<time> is made first, and a record in
// <data>\setup\<fingerprint>.json lets Undo restore the exact bytes (or, after later edits by the user, remove only our
// entries). This is the only module that writes into a Claude config folder, and only settings.json and its backup. The
// hook for the messages is a part of its own (setup::messages): asked for, written and undone separately.
use crate::accounts::fingerprint;
use crate::json::{self, Member, Span, J};
use crate::statusline::{self, inside_claude_folder};
use std::io::Write;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The hook events TrayHawk listens to (docs/limits.md).
pub const EVENTS: [&str; 7] = ["Notification", "PermissionRequest", "UserPromptSubmit", "Stop", "StopFailure", "SessionStart", "SessionEnd"];
/// Notification types that mean "waiting".
pub const NOTIFICATION_MATCHER: &str = "permission_prompt|idle_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input";
/// Seconds Claude Code gives our hook (it needs a few milliseconds).
pub const HOOK_TIMEOUT_S: f64 = 5.0;
const SETTINGS: &str = "settings.json";
const BACKUP_PREFIX: &str = "settings.json.trayhawk-backup-";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

pub mod messages;

/// The shell Claude Code runs the status line command in: Git Bash when it finds one, otherwise PowerShell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Bash,
    PowerShell,
}

impl ShellKind {
    /// Like Claude Code: Git Bash when it is found, otherwise PowerShell.
    pub fn detect() -> ShellKind {
        let var = |n: &str| std::env::var(n).ok();
        let exists = |p: &Path| p.is_file();
        if statusline::find_bash(&var, &exists).is_some() {
            ShellKind::Bash
        } else {
            ShellKind::PowerShell
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            ShellKind::Bash => "bash",
            ShellKind::PowerShell => "powershell",
        }
    }
    pub fn parse(s: &str) -> Option<ShellKind> {
        match s.to_ascii_lowercase().as_str() {
            "bash" => Some(ShellKind::Bash),
            "powershell" => Some(ShellKind::PowerShell),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetupError {
    NotAFolder,
    Symlink,
    Unreadable(String),
    InvalidJson,
    NotAnObject(&'static str),
    UnsupportedStatusLine,
    NoCli,
    NoDataFolder,
    ChangedMeanwhile,
    Write(String),
    Verify(String),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupError::NotAFolder => write!(f, "the folder does not exist"),
            SetupError::Symlink => write!(f, "settings.json is a link; change it by hand (docs/limits.md)"),
            SetupError::Unreadable(e) => write!(f, "cannot read settings.json: {e}"),
            SetupError::InvalidJson => write!(f, "settings.json is not plain JSON (comments or a trailing comma?); change it by hand (docs/limits.md)"),
            SetupError::NotAnObject(what) => write!(f, "{what} in settings.json has an unexpected type; change it by hand (docs/limits.md)"),
            SetupError::UnsupportedStatusLine => write!(f, "statusLine in settings.json is not a command; change it by hand (docs/limits.md)"),
            SetupError::NoCli => write!(f, "trayhawk-cli.exe was not found next to trayhawk.exe"),
            SetupError::NoDataFolder => write!(f, "no data folder (TRAYHAWK_DATA_DIR or LOCALAPPDATA)"),
            SetupError::ChangedMeanwhile => write!(f, "settings.json changed meanwhile; nothing was written, try again"),
            SetupError::Write(e) => write!(f, "cannot write: {e}"),
            SetupError::Verify(e) => write!(f, "check failed, nothing was changed: {e}"),
        }
    }
}

/// What enabling would change.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub settings: PathBuf,
    pub existed: bool,
    pub original: Vec<u8>,
    pub new_bytes: Vec<u8>,
    /// Human readable list of the changes (English).
    pub changes: Vec<String>,
    pub already_on: bool,
    /// The exact text of the old statusLine value, when we wrap it.
    pub status_line_before: Option<String>,
    pub hooks_existed: bool,
    pub added_events: Vec<String>,
    /// The status line command after enabling.
    pub status_command: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EnableOutcome {
    Enabled { backup: Option<PathBuf> },
    AlreadyOn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoOutcome {
    RestoredExact,
    RemovedOurs,
    NothingToUndo,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetupStatus {
    Off,
    On,
    /// What is missing (event names, "statusLine").
    Partial(Vec<String>),
    /// "disableAllHooks": true; `ours`: some of our entries are there all the same (Undo must stay possible).
    HooksDisabled {
        ours: bool,
    },
}

impl SetupStatus {
    /// Something of ours is in settings.json, so the menu and the settings window offer Undo (On, Partial, and hooks
    /// switched off with our entries still there).
    pub fn has_ours(&self) -> bool {
        matches!(self, SetupStatus::On | SetupStatus::Partial(_) | SetupStatus::HooksDisabled { ours: true })
    }
}

/// One of the two things that are turned on and off on their own: which hook handlers belong to it, and whether the
/// status line does.
struct Part {
    ours: fn(&J) -> bool,
    status_line: bool,
}

/// The limits and the waiting alerts.
const LIMITS: Part = Part { ours: is_our_handler, status_line: true };

impl Part {
    fn in_group(&self, g: &J) -> bool {
        g.get("hooks").arr().iter().any(self.ours)
    }
    fn in_hooks(&self, v: &J) -> bool {
        match v.get("hooks") {
            J::Obj(m) => m.iter().flat_map(|(_, e)| e.arr()).any(|g| self.in_group(g)),
            _ => false,
        }
    }
    fn in_status_line(&self, v: &J) -> bool {
        self.status_line && v.get("statusLine").get("command").s().is_some_and(is_our_status_line)
    }
    /// Whether the text has anything of this part.
    fn in_text(&self, body: &str) -> bool {
        json::parse(body).is_some_and(|v| self.in_hooks(&v) || self.in_status_line(&v))
    }
}

// --- Quoting, base64, commands ---

/// A bash word in single quotes ('it'\''s').
pub fn quote_bash(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A PowerShell literal string in single quotes ('it''s').
pub fn quote_powershell(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64_with(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(alphabet[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// Base64 (RFC 4648, standard alphabet, with padding).
pub fn base64_encode(data: &[u8]) -> String {
    base64_with(data, B64, true)
}

/// Base64url (RFC 4648 section 5) without padding: only letters, digits, '-' and '_', so the word needs no quoting in
/// Git Bash or PowerShell, and Git Bash does not take it for a path (no '/').
pub fn base64url_encode(data: &[u8]) -> String {
    base64_with(data, B64URL, false)
}

/// Decodes base64, standard or url alphabet (what older versions wrote, and what this one writes), padding optional.
/// None for any other character.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.bytes() {
        let v = match b {
            b'-' => 62,
            b'_' => 63,
            b => B64.iter().position(|&x| x == b)? as u32,
        };
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits & 0xFF) as u8);
        }
    }
    (bits < 6).then_some(out)
}

/// FNV-1a 64 of the bytes as 16 hex digits (the same hash as the folder fingerprint).
pub fn fnv_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A word that Git Bash and PowerShell both take as it is, without quotes: ASCII letters, digits and `. _ - / : ~`,
/// starting with a letter or digit. Anything else (space, `' " $ & ; ( ) | < > `` ` ``, `@`, `,`, `#`, `[`, `{`,
/// non-ASCII) is refused.
fn shell_safe(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/:~".contains(&b))
}

/// A path as one word for both shells: forward slashes, no quotes. When the long path needs quoting, the folder part
/// goes through its 8.3 short name (`short`, normally GetShortPathNameW) and the last part stays as it is (so
/// `trayhawk-cli.exe` keeps its name). None when neither is safe, for example when 8.3 names are off on the volume.
pub fn path_word(p: &Path, short: &dyn Fn(&Path) -> Option<PathBuf>) -> Option<String> {
    let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let long = slash(p);
    if shell_safe(&long) {
        return Some(long);
    }
    let (parent, name) = (p.parent()?, p.file_name()?.to_string_lossy().into_owned());
    let name_safe = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b));
    let s = if name_safe { short(parent).map(|d| format!("{}/{name}", slash(&d).trim_end_matches('/'))) } else { short(p).map(|s| slash(&s)) };
    s.filter(|s| shell_safe(s))
}

/// The status line command that runs TrayHawk first and then the user's own command (if any), with GetShortPathNameW.
pub fn status_line_command(cli: &Path, dir: &Path, shell: ShellKind, then: Option<&str>) -> String {
    status_line_command_with(cli, dir, shell, then, &crate::ffi::short_path)
}

/// The status line command. Claude Code runs it in Git Bash when one is installed, otherwise in PowerShell, and that can
/// change after setup (Git for Windows installed or removed). So it is written in a form both shells read the same:
/// `C:/path/trayhawk-cli.exe statusline --config-dir C:/path/.claude [--then-shell <shell> --then-base64 <base64url>]`,
/// paths without quotes (8.3 names when needed). `--then-shell` is the shell the user's own command was written for.
/// Only when a path cannot be written that way (a space and no 8.3 names) the command is quoted for `shell`, and
/// `status()` reports it as partly on when Claude Code would use the other shell later (docs/limits.md).
pub fn status_line_command_with(cli: &Path, dir: &Path, shell: ShellKind, then: Option<&str>, short: &dyn Fn(&Path) -> Option<PathBuf>) -> String {
    let then = then.map(|t| format!(" --then-shell {} --then-base64 {}", shell.name(), base64url_encode(t.as_bytes()))).unwrap_or_default();
    if let (Some(c), Some(d)) = (path_word(cli, short), path_word(dir, short)) {
        return format!("{c} statusline --config-dir {d}{then}");
    }
    match shell {
        ShellKind::Bash => {
            let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
            format!("{} statusline --config-dir {}{then}", quote_bash(&slash(cli)), quote_bash(&slash(dir)))
        }
        ShellKind::PowerShell => {
            format!("& {} statusline --config-dir {}{then}", quote_powershell(&cli.to_string_lossy()), quote_powershell(&dir.to_string_lossy()))
        }
    }
}

/// The shell a status line command of ours only works in: Some for the quoted forms (`'…'` for bash, `& '…'` for
/// PowerShell), None for the form both shells read.
pub fn command_shell(cmd: &str) -> Option<ShellKind> {
    if cmd.starts_with("& ") {
        Some(ShellKind::PowerShell)
    } else if cmd.starts_with('\'') {
        Some(ShellKind::Bash)
    } else {
        None
    }
}

/// The `--then-shell` value of a status line command of ours.
fn then_shell_of(cmd: &str) -> Option<ShellKind> {
    let mut it = cmd.split_whitespace();
    it.by_ref().find(|w| *w == "--then-shell")?;
    it.next().and_then(ShellKind::parse)
}

/// Splits a bash command line into words ('…', "…", backslash escapes).
fn bash_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                for d in it.by_ref() {
                    if d == '\'' {
                        break;
                    }
                    cur.push(d);
                }
            }
            '"' => {
                in_word = true;
                while let Some(d) = it.next() {
                    match d {
                        '"' => break,
                        '\\' if matches!(it.peek(), Some('"' | '\\' | '$' | '`')) => cur.push(it.next().unwrap_or('\\')),
                        d => cur.push(d),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(d) = it.next() {
                    cur.push(d);
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// The user's command inside a status line command we wrote: `--then-base64 …` (base64url now, standard base64 from
/// older versions) or `--then '…'` (bash, older versions). None without one. Our flag comes before the user's command,
/// so the first of the two decides (the user's command may contain the other text).
pub fn then_from_command(cmd: &str) -> Option<String> {
    let b64 = cmd.find(" --then-base64 ");
    if let Some(i) = b64.filter(|&i| cmd.find(" --then ").is_none_or(|t| i < t)) {
        let b = cmd[i + 15..].split_whitespace().next()?;
        return base64_decode(b).and_then(|v| String::from_utf8(v).ok());
    }
    let words = bash_words(cmd);
    let i = words.iter().position(|w| w == "--then")?;
    words.get(i + 1).cloned()
}

/// A hook handler TrayHawk wrote: its command is trayhawk-cli.exe and its first argument "hook".
pub fn is_our_handler(h: &J) -> bool {
    let cmd = h.get("command").s().unwrap_or("").to_ascii_lowercase();
    (cmd.ends_with("\\trayhawk-cli.exe") || cmd.ends_with("/trayhawk-cli.exe")) && h.get("args").arr().first().and_then(J::s) == Some("hook")
}

/// A status line command TrayHawk wrote.
pub fn is_our_status_line(cmd: &str) -> bool {
    cmd.to_ascii_lowercase().contains("trayhawk-cli") && cmd.contains(" statusline")
}

fn group_has_ours(g: &J) -> bool {
    g.get("hooks").arr().iter().any(is_our_handler)
}

fn handler(cli: &Path, dir: &Path) -> J {
    J::Obj(vec![
        ("type".into(), J::Str("command".into())),
        ("command".into(), J::Str(cli.to_string_lossy().into_owned())),
        ("args".into(), J::Arr(vec![J::Str("hook".into()), J::Str("--config-dir".into()), J::Str(dir.to_string_lossy().into_owned())])),
        ("timeout".into(), J::Num(HOOK_TIMEOUT_S)),
    ])
}

fn group(event: &str, h: &J) -> J {
    let mut g = Vec::new();
    if event == "Notification" {
        g.push(("matcher".to_string(), J::Str(NOTIFICATION_MATCHER.into())));
    }
    g.push(("hooks".into(), J::Arr(vec![h.clone()])));
    J::Obj(g)
}

/// The text shown before asking for consent (English; the tray menu shows it in a message box).
pub fn consent_text(dir: &Path, plan: &Plan) -> String {
    let mut s = format!("TrayHawk will change {}:\n", plan.settings.display());
    for c in &plan.changes {
        s += &format!("- {c}\n");
    }
    if plan.existed {
        s += &format!("A backup {BACKUP_PREFIX}<time> is made in {} first.\n", dir.display());
    }
    s += "Takes effect in new Claude Code sessions. Undo restores the file.";
    s
}

// --- Text edits ---

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

fn apply_edits(t: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by(|a, b| b.start.cmp(&a.start).then(b.end.cmp(&a.end)));
    let mut out = t.to_string();
    for e in edits {
        out.replace_range(e.start..e.end, &e.text);
    }
    out
}

/// Indentation unit and line end of a settings text.
struct Style {
    unit: String,
    nl: &'static str,
}

fn detect_style(t: &str, members: &[Member]) -> Style {
    let nl = if t.contains("\r\n") { "\r\n" } else { "\n" };
    let unit = members
        .first()
        .and_then(|m| {
            let line_start = t[..m.key_start].rfind('\n').map(|i| i + 1)?;
            let ws = &t[line_start..m.key_start];
            (!ws.is_empty() && ws.chars().all(|c| c == ' ' || c == '\t')).then(|| ws.to_string())
        })
        .unwrap_or_else(|| "  ".into());
    Style { unit, nl }
}

/// Appends members at the end of the object between `open` and `close` (members are at indentation `level`).
fn append_members(open: usize, close: usize, members: &[Member], level: usize, new: &[(String, J)], st: &Style) -> Edit {
    let mut text = String::new();
    for (i, (k, v)) in new.iter().enumerate() {
        if !members.is_empty() || i > 0 {
            text.push(',');
        }
        text += st.nl;
        text += &st.unit.repeat(level);
        json::write_string(k, &mut text);
        text += ": ";
        text += &json::write_pretty(v, &st.unit, level, st.nl);
    }
    match members.last() {
        Some(m) => Edit { start: m.value.end, end: m.value.end, text },
        None => {
            text += st.nl;
            text += &st.unit.repeat(level.saturating_sub(1));
            Edit { start: open + 1, end: close, text }
        }
    }
}

/// Appends items at the end of the array between `open` and `close`.
fn append_items(open: usize, close: usize, items: &[Span], level: usize, new: &[J], st: &Style) -> Edit {
    let mut text = String::new();
    for (i, v) in new.iter().enumerate() {
        if !items.is_empty() || i > 0 {
            text.push(',');
        }
        text += st.nl;
        text += &st.unit.repeat(level);
        text += &json::write_pretty(v, &st.unit, level, st.nl);
    }
    match items.last() {
        Some(s) => Edit { start: s.end, end: s.end, text },
        None => {
            text += st.nl;
            text += &st.unit.repeat(level.saturating_sub(1));
            Edit { start: open + 1, end: close, text }
        }
    }
}

/// Removes the marked entries of a container (starts = where an entry begins, ends = where its value ends).
/// Not the last kept: from its start to the start of the next entry; at the end: from the end of the entry before;
/// all of them: everything between the brackets.
fn removal_edits(open: usize, close: usize, starts: &[usize], ends: &[usize], removed: &[bool]) -> Vec<Edit> {
    if !removed.iter().any(|r| *r) {
        return Vec::new();
    }
    if removed.iter().all(|r| *r) {
        return vec![Edit { start: open + 1, end: close, text: String::new() }];
    }
    let mut out = Vec::new();
    for i in (0..removed.len()).filter(|&i| removed[i]) {
        if removed[i + 1..].iter().any(|r| !*r) {
            out.push(Edit { start: starts[i], end: starts[i + 1], text: String::new() });
        } else {
            out.push(Edit { start: ends[i - 1], end: ends[i], text: String::new() });
        }
    }
    out
}

fn byte_at(t: &str, i: usize) -> u8 {
    t.as_bytes().get(i).copied().unwrap_or(0)
}

fn split_bom(bytes: &[u8]) -> Result<(&str, &str), SetupError> {
    let text = std::str::from_utf8(bytes).map_err(|_| SetupError::InvalidJson)?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    })
}

fn root_members(body: &str) -> Result<(J, usize, Vec<Member>, usize), SetupError> {
    let root = json::parse(body).ok_or(SetupError::InvalidJson)?;
    if !matches!(root, J::Obj(_)) {
        return Err(SetupError::NotAnObject("the top level"));
    }
    let open = body.len() - body.trim_start().len();
    let (members, close) = json::object_members(body, open).ok_or(SetupError::InvalidJson)?;
    Ok((root, open, members, close))
}

// --- Files ---

fn settings_path(dir: &Path) -> Result<PathBuf, SetupError> {
    if !dir.is_dir() {
        return Err(SetupError::NotAFolder);
    }
    let p = dir.join(SETTINGS);
    if let Ok(m) = std::fs::symlink_metadata(&p) {
        if m.file_type().is_symlink() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(SetupError::Symlink);
        }
    }
    Ok(p)
}

/// A settings.json larger than this is refused (Claude Code's own files are a few KB).
const MAX_SETTINGS: u64 = 4 * 1024 * 1024;

fn read_opt(p: &Path) -> Result<Option<Vec<u8>>, SetupError> {
    if std::fs::metadata(p).is_ok_and(|m| m.len() > MAX_SETTINGS) {
        return Err(SetupError::Unreadable(format!("larger than {} MB", MAX_SETTINGS / (1024 * 1024))));
    }
    match std::fs::read(p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(SetupError::Unreadable(e.to_string())),
    }
}

#[cfg(test)]
fn test_guard(p: &Path) {
    let root = std::env::temp_dir().join("trayhawk");
    assert!(p.starts_with(&root), "tests write only under {}: {}", root.display(), p.display());
}

/// The only writer into a Claude config folder: settings.json through a temporary file and a rename.
fn write_settings_atomic(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(test)]
    test_guard(dir);
    let tmp = dir.join(format!("{SETTINGS}.trayhawk-tmp-{}", std::process::id()));
    // flushed to disk before the rename: a power cut must not leave an empty settings.json
    let r = std::fs::File::create(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&tmp, dir.join(SETTINGS)));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Removes settings.json (Undo of a file TrayHawk created).
fn remove_settings(dir: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    test_guard(dir);
    std::fs::remove_file(dir.join(SETTINGS))
}

/// settings.json.trayhawk-backup-YYYYMMDD-HHMMSS (local time), -2, -3 … when the name is taken. Never overwrites;
/// the backup is read back and compared.
fn create_backup(dir: &Path, bytes: &[u8], now: i64) -> Result<PathBuf, SetupError> {
    #[cfg(test)]
    test_guard(dir);
    let c = crate::data::local_time(now);
    let base = format!("{BACKUP_PREFIX}{:04}{:02}{:02}-{:02}{:02}{:02}", c.year, c.month, c.day, c.h, c.m, c.s);
    for n in 1..1000 {
        let name = if n == 1 { base.clone() } else { format!("{base}-{n}") };
        let p = dir.join(&name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                f.write_all(bytes).and_then(|_| f.flush()).map_err(|e| SetupError::Write(e.to_string()))?;
                drop(f);
                if std::fs::read(&p).ok().as_deref() != Some(bytes) {
                    return Err(SetupError::Write("the backup does not match".into()));
                }
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(SetupError::Write(e.to_string())),
        }
    }
    Err(SetupError::Write("no free backup name".into()))
}

/// <data>\setup\<fingerprint of the folder>.json
pub fn record_path(data: &Path, dir: &Path) -> PathBuf {
    data.join("setup").join(format!("{}.json", fingerprint(dir)))
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Record {
    existed: bool,
    backup: Option<String>,
    original_fnv: String,
    original_len: u64,
    written_fnv: String,
    written_len: u64,
    status_line_before: Option<String>,
    hooks_existed: bool,
    added_events: Vec<String>,
    state: String,
}

fn record_json(r: &Record, dir: &Path, cli: &Path, shell: ShellKind, now: i64) -> String {
    let opt = |s: &Option<String>| s.clone().map(J::Str).unwrap_or(J::Null);
    json::write(&J::Obj(vec![
        ("version".into(), J::Num(1.0)),
        ("config_dir".into(), J::Str(dir.to_string_lossy().into_owned())),
        ("existed".into(), J::Bool(r.existed)),
        ("backup".into(), opt(&r.backup)),
        ("original_fnv".into(), J::Str(r.original_fnv.clone())),
        ("original_len".into(), J::Num(r.original_len as f64)),
        ("written_fnv".into(), J::Str(r.written_fnv.clone())),
        ("written_len".into(), J::Num(r.written_len as f64)),
        ("status_line_before".into(), opt(&r.status_line_before)),
        ("hooks_existed".into(), J::Bool(r.hooks_existed)),
        ("added_events".into(), J::Arr(r.added_events.iter().cloned().map(J::Str).collect())),
        ("cli".into(), J::Str(cli.to_string_lossy().into_owned())),
        ("shell".into(), J::Str(shell.name().into())),
        ("enabled_at".into(), J::Num(now as f64)),
        ("state".into(), J::Str(r.state.clone())),
    ]))
}

fn read_record(path: &Path) -> Option<Record> {
    let v = json::parse(json::strip_bom(&std::fs::read_to_string(path).ok()?))?;
    if v.get("version").as_i64() != Some(1) {
        return None;
    }
    let s = |k: &str| v.get(k).s().map(str::to_string);
    Some(Record {
        existed: v.get("existed").is_true(),
        backup: s("backup").filter(|b| b.starts_with(BACKUP_PREFIX) && !b.contains(['/', '\\'])),
        original_fnv: s("original_fnv")?,
        original_len: v.get("original_len").as_u64()?,
        written_fnv: s("written_fnv")?,
        written_len: v.get("written_len").as_u64()?,
        status_line_before: s("status_line_before"),
        hooks_existed: v.get("hooks_existed").is_true(),
        added_events: v.get("added_events").arr().iter().filter_map(|e| e.s().map(str::to_string)).collect(),
        state: s("state")?,
    })
}

// --- Enable ---

/// What enabling would write. Nothing is written here.
pub fn plan_enable(dir: &Path, cli: &Path, shell: ShellKind) -> Result<Plan, SetupError> {
    let settings = settings_path(dir)?;
    if !cli.is_file() {
        return Err(SetupError::NoCli);
    }
    let original = read_opt(&settings)?;
    let existed = original.is_some();
    let original = original.unwrap_or_default();
    let (bom, body) = split_bom(&original)?;
    let h = handler(cli, dir);
    let mut plan = Plan {
        settings: settings.clone(),
        existed,
        original: original.clone(),
        new_bytes: Vec::new(),
        changes: Vec::new(),
        already_on: false,
        status_line_before: None,
        hooks_existed: false,
        added_events: Vec::new(),
        status_command: String::new(),
    };
    let all_events = || J::Obj(EVENTS.iter().map(|e| (e.to_string(), J::Arr(vec![group(e, &h)]))).collect());
    let mut orig_cmd: Option<String> = None;
    let new_text = if body.trim().is_empty() {
        plan.status_command = status_line_command(cli, dir, shell, None);
        plan.added_events = EVENTS.iter().map(|e| e.to_string()).collect();
        plan.changes.push(format!("create {SETTINGS} with hooks for {} and a status line", EVENTS.join(", ")));
        let v = J::Obj(vec![
            ("hooks".into(), all_events()),
            ("statusLine".into(), J::Obj(vec![("type".into(), J::Str("command".into())), ("command".into(), J::Str(plan.status_command.clone()))])),
        ]);
        format!("{bom}{}\n", json::write_pretty(&v, "  ", 0, "\n"))
    } else {
        let (root, open, members, close) = root_members(body)?;
        let st = detect_style(body, &members);
        let mut edits = Vec::new();
        let mut root_new: Vec<(String, J)> = Vec::new();
        match members.iter().find(|m| m.key == "hooks") {
            None => {
                plan.added_events = EVENTS.iter().map(|e| e.to_string()).collect();
                plan.changes.push(format!("add \"hooks\" for {}", EVENTS.join(", ")));
                root_new.push(("hooks".into(), all_events()));
            }
            Some(m) => {
                plan.hooks_existed = true;
                if byte_at(body, m.value.start) != b'{' {
                    return Err(SetupError::NotAnObject("hooks"));
                }
                let (evs, ev_close) = json::object_members(body, m.value.start).ok_or(SetupError::InvalidJson)?;
                let mut hooks_new = Vec::new();
                for e in EVENTS {
                    match evs.iter().find(|x| x.key == e) {
                        None => {
                            plan.added_events.push(e.to_string());
                            plan.changes.push(format!("add hooks.{e}"));
                            hooks_new.push((e.to_string(), J::Arr(vec![group(e, &h)])));
                        }
                        Some(x) => {
                            if byte_at(body, x.value.start) != b'[' {
                                return Err(SetupError::NotAnObject("a hook event"));
                            }
                            if root.get("hooks").get(e).arr().iter().any(group_has_ours) {
                                // ours already; one that points to an old trayhawk-cli.exe or folder is replaced in place
                                let (groups, _) = json::array_items(body, x.value.start).ok_or(SetupError::InvalidJson)?;
                                for g in &groups {
                                    let Some((gm, _)) = json::object_members(body, g.start) else { continue };
                                    let Some(hm) = gm.iter().find(|m| m.key == "hooks").filter(|m| byte_at(body, m.value.start) == b'[') else { continue };
                                    let (hs, _) = json::array_items(body, hm.value.start).ok_or(SetupError::InvalidJson)?;
                                    for s in &hs {
                                        let hv = json::parse(&body[s.start..s.end]).ok_or(SetupError::InvalidJson)?;
                                        if is_our_handler(&hv) && handler_is_stale(&hv, cli, dir) {
                                            edits.push(Edit { start: s.start, end: s.end, text: json::write_pretty(&h, &st.unit, 5, st.nl) });
                                            plan.changes.push(format!("point the TrayHawk entry in hooks.{e} to this trayhawk-cli.exe"));
                                        }
                                    }
                                }
                                continue;
                            }
                            let (items, a_close) = json::array_items(body, x.value.start).ok_or(SetupError::InvalidJson)?;
                            plan.changes.push(format!("add a TrayHawk entry after your hooks.{e}"));
                            edits.push(append_items(x.value.start, a_close, &items, 3, &[group(e, &h)], &st));
                        }
                    }
                }
                if !hooks_new.is_empty() {
                    edits.push(append_members(m.value.start, ev_close, &evs, 2, &hooks_new, &st));
                }
            }
        }
        match members.iter().find(|m| m.key == "statusLine") {
            None => {
                plan.status_command = status_line_command(cli, dir, shell, None);
                plan.changes.push("add \"statusLine\" (TrayHawk keeps the usage limits)".into());
                root_new.push((
                    "statusLine".into(),
                    J::Obj(vec![("type".into(), J::Str("command".into())), ("command".into(), J::Str(plan.status_command.clone()))]),
                ));
            }
            Some(m) => {
                let sl = root.get("statusLine");
                let cmd = match (sl, sl.get("type").s(), sl.get("command")) {
                    (J::Obj(_), Some("command") | None, J::Str(c)) => c.clone(),
                    _ => return Err(SetupError::UnsupportedStatusLine),
                };
                if is_our_status_line(&cmd) {
                    // ours: rewrite it in place when it is not what we would write now (an older form, a form for one
                    // shell only, or trayhawk-cli.exe or the folder elsewhere); the user's command inside stays
                    let then = then_from_command(&cmd);
                    let want = status_line_command(cli, dir, then_shell_of(&cmd).unwrap_or(shell), then.as_deref());
                    if want != cmd {
                        let (sm, _) = json::object_members(body, m.value.start).ok_or(SetupError::InvalidJson)?;
                        let c = sm.iter().find(|x| x.key == "command").ok_or(SetupError::UnsupportedStatusLine)?;
                        let mut text = String::new();
                        json::write_string(&want, &mut text);
                        edits.push(Edit { start: c.value.start, end: c.value.end, text });
                        plan.changes
                            .push("update the TrayHawk status line command (to a form Git Bash and PowerShell both run, or to this trayhawk-cli.exe)".into());
                        orig_cmd = then;
                    }
                    plan.status_command = want;
                } else {
                    plan.status_line_before = Some(body[m.value.start..m.value.end].to_string());
                    plan.status_command = status_line_command(cli, dir, shell, Some(&cmd));
                    let (sm, _) = json::object_members(body, m.value.start).ok_or(SetupError::InvalidJson)?;
                    let c = sm.iter().find(|x| x.key == "command").ok_or(SetupError::UnsupportedStatusLine)?;
                    let mut text = String::new();
                    json::write_string(&plan.status_command, &mut text);
                    edits.push(Edit { start: c.value.start, end: c.value.end, text });
                    plan.changes.push("wrap your status line: TrayHawk runs first, then your command with the same input".into());
                    orig_cmd = Some(cmd);
                }
            }
        }
        if !root_new.is_empty() {
            edits.push(append_members(open, close, &members, 1, &root_new, &st));
        }
        plan.already_on = edits.is_empty();
        format!("{bom}{}", apply_edits(body, edits))
    };
    plan.new_bytes = new_text.into_bytes();
    if !plan.already_on {
        verify_enabled(body, &plan, orig_cmd.as_deref(), cli, dir)?;
    }
    Ok(plan)
}

/// The check before writing: other keys unchanged and in order, user hooks kept, one handler of ours per event,
/// the user's status line command recoverable.
fn verify_enabled(old_body: &str, plan: &Plan, orig_cmd: Option<&str>, cli: &Path, dir: &Path) -> Result<(), SetupError> {
    let bad = |s: &str| Err(SetupError::Verify(s.to_string()));
    let (_, new_body) = split_bom(&plan.new_bytes)?;
    let new = json::parse(new_body).ok_or_else(|| SetupError::Verify("the new text is not valid JSON".into()))?;
    let J::Obj(new_members) = &new else { return bad("the new text is not an object") };
    let old = if old_body.trim().is_empty() { J::Obj(vec![]) } else { json::parse(old_body).ok_or(SetupError::InvalidJson)? };
    let J::Obj(old_members) = &old else { return bad("the old text is not an object") };
    if new_members.len() < old_members.len() || new_members.iter().zip(old_members).any(|(a, b)| a.0 != b.0) {
        return bad("the order of the keys changed");
    }
    if new_members[old_members.len()..].iter().any(|(k, _)| k != "hooks" && k != "statusLine") {
        return bad("an unexpected key was added");
    }
    for (k, v) in old_members.iter().filter(|(k, _)| k != "hooks" && k != "statusLine") {
        if new.get(k) != v {
            return bad("another key changed");
        }
    }
    if let J::Obj(old_hooks) = old.get("hooks") {
        for (k, v) in old_hooks {
            // our own handlers may be replaced in place (an old location); everything of the user must stay
            let (v, n) = (&mask_ours(v), &mask_ours(new.get("hooks").get(k)));
            match (v, n) {
                (J::Arr(a), J::Arr(b)) if b.len() >= a.len() && b[..a.len()] == a[..] => {}
                _ if v == n => {}
                _ => return bad("a hook of the user changed"),
            }
        }
    }
    for e in EVENTS {
        let ours = new.get("hooks").get(e).arr().iter().flat_map(|g| g.get("hooks").arr()).filter(|h| is_our_handler(h)).count();
        if ours != 1 {
            return bad("an event does not have exactly one TrayHawk hook");
        }
    }
    let stale = match new.get("hooks") {
        J::Obj(m) => m.iter().flat_map(|(_, e)| e.arr()).flat_map(|g| g.get("hooks").arr()).any(|h| is_our_handler(h) && handler_is_stale(h, cli, dir)),
        _ => false,
    };
    if stale {
        return bad("a TrayHawk hook points to an old location");
    }
    let sl = new.get("statusLine");
    let cmd = sl.get("command").s().unwrap_or("");
    if !is_our_status_line(cmd) {
        return bad("the status line is not TrayHawk's");
    }
    if let Some(o) = orig_cmd {
        if then_from_command(cmd).as_deref() != Some(o) {
            return bad("the user's status line command cannot be recovered");
        }
        let without = |v: &J| match v {
            J::Obj(m) => m.iter().filter(|(k, _)| k != "command").cloned().collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        if without(sl) != without(old.get("statusLine")) {
            return bad("other status line fields changed");
        }
    }
    Ok(())
}

/// Enables after the user agreed. The data folder keeps the record for Undo.
pub fn enable(dir: &Path, cli: &Path, shell: ShellKind, data: &Path, now: i64) -> Result<EnableOutcome, SetupError> {
    enable_with(dir, cli, shell, data, now, &|| {})
}

/// `enable` with a hook right before settings.json is replaced (tests change the file there).
pub fn enable_with(dir: &Path, cli: &Path, shell: ShellKind, data: &Path, now: i64, before_replace: &dyn Fn()) -> Result<EnableOutcome, SetupError> {
    let write = Turn { dir, cli, shell, data, now, consented: None, before_replace };
    enable_inner(&write, &LIMITS, &record_path(data, dir), plan_enable(dir, cli, shell)?)
}

/// Enables exactly the plan the user agreed to (`consented`, shown in the consent dialog). When settings.json changed
/// while the dialog was open, nothing is written and the result is ChangedMeanwhile: ask again with a new plan.
pub fn enable_planned(dir: &Path, cli: &Path, shell: ShellKind, data: &Path, now: i64, consented: &Plan) -> Result<EnableOutcome, SetupError> {
    let write = Turn { dir, cli, shell, data, now, consented: Some(consented), before_replace: &|| {} };
    enable_inner(&write, &LIMITS, &record_path(data, dir), plan_enable(dir, cli, shell)?)
}

/// What every enabling needs besides its plan.
struct Turn<'a> {
    dir: &'a Path,
    cli: &'a Path,
    shell: ShellKind,
    data: &'a Path,
    now: i64,
    /// The plan the user agreed to; another one is not written.
    consented: Option<&'a Plan>,
    before_replace: &'a dyn Fn(),
}

fn enable_inner(w: &Turn, part: &Part, rp: &Path, plan: Plan) -> Result<EnableOutcome, SetupError> {
    let &Turn { dir, cli, shell, data, now, consented, before_replace } = w;
    if consented.is_some_and(|c| c.existed != plan.existed || c.original != plan.original || c.new_bytes != plan.new_bytes) {
        return Err(SetupError::ChangedMeanwhile);
    }
    if plan.already_on {
        return Ok(EnableOutcome::AlreadyOn);
    }
    if inside_claude_folder(data) {
        return Err(SetupError::Write("the data folder is inside a .claude folder".into()));
    }
    let backup = if plan.existed { Some(create_backup(dir, &plan.original, now)?) } else { None };
    let drop_backup = || {
        if let Some(b) = &backup {
            let _ = std::fs::remove_file(b);
        }
    };
    let mut rec = Record {
        existed: plan.existed,
        backup: backup.as_ref().and_then(|b| b.file_name()).map(|n| n.to_string_lossy().into_owned()),
        original_fnv: fnv_hex(&plan.original),
        original_len: plan.original.len() as u64,
        written_fnv: fnv_hex(&plan.new_bytes),
        written_len: plan.new_bytes.len() as u64,
        status_line_before: plan.status_line_before.clone(),
        hooks_existed: plan.hooks_existed,
        added_events: plan.added_events.clone(),
        state: "pending".into(),
    };
    // Enable again while some of our entries are still there (partly on): the record is completed, not replaced, so
    // Undo still knows the file from before the first Enable
    let prev = read_record(rp).filter(|r| r.state == "on");
    if let Some(p) = prev.filter(|_| split_bom(&plan.original).is_ok_and(|(_, b)| part.in_text(b))) {
        rec.status_line_before = plan.status_line_before.clone().or(p.status_line_before.clone());
        rec.hooks_existed = p.hooks_existed;
        let mut events = p.added_events.clone();
        events.extend(plan.added_events.iter().filter(|e| !p.added_events.contains(e)).cloned());
        rec.added_events = events;
        if first_original_still_holds(dir, part, &p, &rec, &plan.original) {
            rec.existed = p.existed;
            rec.backup = p.backup.clone();
            rec.original_fnv = p.original_fnv.clone();
            rec.original_len = p.original_len;
        }
    }
    let write_record = |rec: &Record| -> std::io::Result<()> {
        std::fs::create_dir_all(rp.parent().unwrap_or(data))?;
        statusline::write_atomic(rp, &record_json(rec, dir, cli, shell, now))
    };
    if let Err(e) = write_record(&rec) {
        drop_backup();
        return Err(SetupError::Write(format!("record: {e}")));
    }
    before_replace();
    // compare before writing: the file must still be what the plan was made from
    let now_bytes = read_opt(&plan.settings)?;
    if now_bytes.as_deref() != plan.existed.then_some(plan.original.as_slice()) {
        let _ = std::fs::remove_file(rp);
        drop_backup();
        return Err(SetupError::ChangedMeanwhile);
    }
    if let Err(e) = write_settings_atomic(dir, &plan.new_bytes) {
        let _ = std::fs::remove_file(rp);
        drop_backup();
        return Err(SetupError::Write(e.to_string()));
    }
    let restore = || {
        if plan.existed {
            let _ = write_settings_atomic(dir, &plan.original);
        } else {
            let _ = remove_settings(dir);
        }
        let _ = std::fs::remove_file(rp);
    };
    if std::fs::read(&plan.settings).ok() != Some(plan.new_bytes.clone()) {
        restore();
        return Err(SetupError::Verify("settings.json does not read back as written".into()));
    }
    rec.state = "on".into();
    if let Err(e) = write_record(&rec) {
        restore();
        return Err(SetupError::Write(format!("record: {e}")));
    }
    Ok(EnableOutcome::Enabled { backup })
}

/// True when the file before the first Enable (`prev`) is still what `current` is without our entries, so an exact
/// Undo to it loses nothing the user changed since. Otherwise Undo removes only our entries.
fn first_original_still_holds(dir: &Path, part: &Part, prev: &Record, rec: &Record, current: &[u8]) -> bool {
    let Ok((_, body)) = split_bom(current) else { return false };
    let Ok(Some(without)) = plan_remove(body, part, Some(rec)) else { return false };
    let Some(without) = json::parse(&without) else { return false };
    if !prev.existed {
        return without == J::Obj(vec![]);
    }
    let Some(first) = prev.backup.as_ref().and_then(|b| std::fs::read(dir.join(b)).ok()) else { return false };
    if fnv_hex(&first) != prev.original_fnv || first.len() as u64 != prev.original_len {
        return false;
    }
    match split_bom(&first) {
        Ok((_, t)) if t.trim().is_empty() => without == J::Obj(vec![]),
        Ok((_, t)) => json::parse(t) == Some(without),
        Err(_) => false,
    }
}

// --- Undo ---

/// The text without the hooks and the status line of `part`. None when nothing of it is there.
fn plan_remove(body: &str, part: &Part, rec: Option<&Record>) -> Result<Option<String>, SetupError> {
    let (root, open, members, close) = root_members(body)?;
    let mut edits = Vec::new();
    let mut root_removed = vec![false; members.len()];
    let mut found = false;
    let entries = |m: &[Member]| (m.iter().map(|x| x.key_start).collect::<Vec<_>>(), m.iter().map(|x| x.value.end).collect::<Vec<_>>());
    let spans = |s: &[Span]| (s.iter().map(|x| x.start).collect::<Vec<_>>(), s.iter().map(|x| x.end).collect::<Vec<_>>());
    if let Some(hi) = members.iter().position(|m| m.key == "hooks").filter(|&i| byte_at(body, members[i].value.start) == b'{') {
        let hv = members[hi].value;
        let (evs, ev_close) = json::object_members(body, hv.start).ok_or(SetupError::InvalidJson)?;
        let mut ev_removed = vec![false; evs.len()];
        let mut ev_edits = Vec::new();
        for (ei, ev) in evs.iter().enumerate() {
            if byte_at(body, ev.value.start) != b'[' {
                continue;
            }
            let (groups, g_close) = json::array_items(body, ev.value.start).ok_or(SetupError::InvalidJson)?;
            let mut g_removed = vec![false; groups.len()];
            let mut g_edits = Vec::new();
            for (gi, g) in groups.iter().enumerate() {
                let gv = json::parse(&body[g.start..g.end]).ok_or(SetupError::InvalidJson)?;
                let ours: Vec<bool> = gv.get("hooks").arr().iter().map(part.ours).collect();
                if !ours.iter().any(|o| *o) {
                    continue;
                }
                found = true;
                if ours.iter().all(|o| *o) {
                    g_removed[gi] = true;
                } else {
                    let (gm, _) = json::object_members(body, g.start).ok_or(SetupError::InvalidJson)?;
                    let hm = gm.iter().find(|x| x.key == "hooks").ok_or(SetupError::InvalidJson)?;
                    let (hs, h_close) = json::array_items(body, hm.value.start).ok_or(SetupError::InvalidJson)?;
                    let (s, e) = spans(&hs);
                    g_edits.extend(removal_edits(hm.value.start, h_close, &s, &e, &ours));
                }
            }
            let may_drop = rec.is_none_or(|r| r.added_events.contains(&ev.key));
            // an event we added and the user emptied by hand ("Stop": []) goes too, but only with the record
            let emptied = groups.is_empty() && rec.is_some_and(|r| r.added_events.contains(&ev.key));
            if (!groups.is_empty() && g_removed.iter().all(|r| *r) && may_drop) || emptied {
                ev_removed[ei] = true;
            } else {
                ev_edits.extend(g_edits);
                let (s, e) = spans(&groups);
                ev_edits.extend(removal_edits(ev.value.start, g_close, &s, &e, &g_removed));
            }
        }
        if !evs.is_empty() && ev_removed.iter().all(|r| *r) && rec.is_none_or(|r| !r.hooks_existed) {
            root_removed[hi] = true;
        } else {
            edits.extend(ev_edits);
            let (s, e) = entries(&evs);
            edits.extend(removal_edits(hv.start, ev_close, &s, &e, &ev_removed));
        }
    }
    if let Some(si) = members.iter().position(|m| m.key == "statusLine").filter(|_| part.status_line) {
        if let Some(cmd) = root.get("statusLine").get("command").s().filter(|c| is_our_status_line(c)) {
            found = true;
            let sv = members[si].value;
            let then = then_from_command(cmd);
            let before = rec.and_then(|r| r.status_line_before.clone());
            // the exact old text only while the rest of statusLine is as we left it; after the user changed padding,
            // refreshInterval or their own command, only "command" goes back to their command and their edits stay
            let without_command = |v: &J| match v {
                J::Obj(m) => m.iter().filter(|(k, _)| k != "command").cloned().collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let untouched = before
                .as_deref()
                .and_then(json::parse)
                .is_some_and(|b| without_command(&b) == without_command(root.get("statusLine")) && b.get("command").s() == then.as_deref());
            match before.filter(|_| untouched || then.is_none()) {
                Some(before) => edits.push(Edit { start: sv.start, end: sv.end, text: before }),
                None => match then {
                    Some(orig) => {
                        let (sm, _) = json::object_members(body, sv.start).ok_or(SetupError::InvalidJson)?;
                        let c = sm.iter().find(|x| x.key == "command").ok_or(SetupError::InvalidJson)?;
                        let mut text = String::new();
                        json::write_string(&orig, &mut text);
                        edits.push(Edit { start: c.value.start, end: c.value.end, text });
                    }
                    None => root_removed[si] = true,
                },
            }
        }
    }
    if !found {
        return Ok(None);
    }
    let (s, e) = entries(&members);
    edits.extend(removal_edits(open, close, &s, &e, &root_removed));
    let new = apply_edits(body, edits);
    // check: valid, nothing of ours left, every other key unchanged
    let v = json::parse(&new).ok_or_else(|| SetupError::Verify("the new text is not valid JSON".into()))?;
    let J::Obj(nm) = &v else { return Err(SetupError::Verify("the new text is not an object".into())) };
    if part.in_hooks(&v) || part.in_status_line(&v) {
        return Err(SetupError::Verify("a TrayHawk entry is left".into()));
    }
    let J::Obj(om) = &root else { return Err(SetupError::InvalidJson) };
    let keep = |m: &[(String, J)]| m.iter().filter(|(k, _)| k != "hooks" && k != "statusLine").cloned().collect::<Vec<_>>();
    if keep(om) != keep(nm) {
        return Err(SetupError::Verify("another key changed".into()));
    }
    Ok(Some(new))
}

/// What Undo would do, without doing it.
pub fn undo_preview(dir: &Path, data: &Path) -> Result<UndoOutcome, SetupError> {
    undo_inner(dir, &LIMITS, &record_path(data, dir), false)
}

/// Undo: the exact old bytes when settings.json did not change since enabling, otherwise only our entries are removed.
/// Backups stay.
pub fn undo(dir: &Path, data: &Path) -> Result<UndoOutcome, SetupError> {
    undo_inner(dir, &LIMITS, &record_path(data, dir), true)
}

fn undo_inner(dir: &Path, part: &Part, rp: &Path, apply: bool) -> Result<UndoOutcome, SetupError> {
    let settings = settings_path(dir)?;
    let rec = read_record(rp).filter(|r| r.state == "on");
    let current = read_opt(&settings)?;
    let unchanged = |cur: &Option<Vec<u8>>| -> Result<(), SetupError> {
        if &read_opt(&settings)? != cur {
            return Err(SetupError::ChangedMeanwhile);
        }
        Ok(())
    };
    // 1. exact
    if let (Some(r), Some(cur)) = (&rec, &current) {
        if fnv_hex(cur) == r.written_fnv && cur.len() as u64 == r.written_len {
            let backup = if r.existed {
                r.backup.as_ref().and_then(|b| std::fs::read(dir.join(b)).ok()).filter(|b| fnv_hex(b) == r.original_fnv && b.len() as u64 == r.original_len)
            } else {
                None
            };
            // the exact bytes must not bring our entries back (a record from enabling a partly on file): then remove ours
            let restores_ours = backup.as_ref().is_some_and(|b| split_bom(b).is_ok_and(|(_, t)| part.in_text(t)));
            if (r.existed && backup.is_none()) || restores_ours {
                // the backup is gone, changed or still has our entries: fall through to removing our entries
            } else {
                if apply {
                    unchanged(&current)?;
                    match backup {
                        Some(b) => write_settings_atomic(dir, &b).map_err(|e| SetupError::Write(e.to_string()))?,
                        None => remove_settings(dir).map_err(|e| SetupError::Write(e.to_string()))?,
                    }
                    let _ = std::fs::remove_file(rp);
                }
                return Ok(UndoOutcome::RestoredExact);
            }
        }
    }
    // 2. surgical
    let Some(cur) = &current else {
        if apply {
            let _ = std::fs::remove_file(rp);
        }
        return Ok(UndoOutcome::NothingToUndo);
    };
    let (bom, body) = split_bom(cur)?;
    match plan_remove(body, part, rec.as_ref())? {
        Some(new) => {
            if apply {
                unchanged(&current)?;
                write_settings_atomic(dir, format!("{bom}{new}").as_bytes()).map_err(|e| SetupError::Write(e.to_string()))?;
                let _ = std::fs::remove_file(rp);
            }
            Ok(UndoOutcome::RemovedOurs)
        }
        None => {
            if apply {
                let _ = std::fs::remove_file(rp);
            }
            Ok(UndoOutcome::NothingToUndo)
        }
    }
}

/// Splits a PowerShell command line into words ('…' with '' for a quote inside; nothing else is special here).
fn ps_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                while let Some(d) = it.next() {
                    if d != '\'' {
                        cur.push(d);
                    } else if it.peek() == Some(&'\'') {
                        it.next();
                        cur.push('\'');
                    } else {
                        break;
                    }
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// The exe and the `--config-dir` folder of a status line command of ours, as written (quotes removed).
fn command_paths(cmd: &str) -> Option<(String, String)> {
    let words = match command_shell(cmd) {
        Some(ShellKind::PowerShell) => ps_words(cmd.strip_prefix("& ")?),
        _ => bash_words(cmd),
    };
    let i = words.iter().position(|w| w == "--config-dir")?;
    Some((words.first()?.clone(), words.get(i + 1)?.clone()))
}

/// The same file or folder: slashes, case and 8.3 short parts do not matter.
fn same_path(written: &str, p: &Path) -> bool {
    let norm = |s: &str| {
        let pb = PathBuf::from(s.replace('/', "\\"));
        let pb = if s.contains('~') { crate::ffi::long_path(&pb).unwrap_or(pb) } else { pb };
        crate::accounts::normalize_dir(&pb).to_lowercase()
    };
    norm(written) == norm(&p.to_string_lossy())
}

/// An event's array of groups with each handler of ours replaced by null (to compare what belongs to the user).
fn mask_ours(v: &J) -> J {
    let J::Arr(groups) = v else { return v.clone() };
    J::Arr(
        groups
            .iter()
            .map(|g| match g {
                J::Obj(m) => J::Obj(
                    m.iter()
                        .map(|(k, v)| match v {
                            J::Arr(hs) if k == "hooks" => (k.clone(), J::Arr(hs.iter().map(|h| if is_our_handler(h) { J::Null } else { h.clone() }).collect())),
                            _ => (k.clone(), v.clone()),
                        })
                        .collect(),
                ),
                _ => g.clone(),
            })
            .collect(),
    )
}

/// A hook handler of ours that does not run `cli` with `--config-dir dir` (TrayHawk or the folder was moved).
fn handler_is_stale(h: &J, cli: &Path, dir: &Path) -> bool {
    let args = h.get("args").arr();
    !(h.get("command").s().is_some_and(|c| same_path(c, cli))
        && args.get(1).and_then(J::s) == Some("--config-dir")
        && args.get(2).and_then(J::s).is_some_and(|d| same_path(d, dir)))
}

/// Whether our hooks and status line are in settings.json, and whether they still work: written for the shell Claude
/// Code uses now (Git Bash when installed, otherwise PowerShell) and pointing to this trayhawk-cli.exe and folder.
pub fn status(dir: &Path, _data: &Path) -> SetupStatus {
    status_with(dir, ShellKind::detect(), cli_path().filter(|p| p.is_file()).as_deref())
}

/// `status` with the shell of now and our trayhawk-cli.exe given (None: the location is not checked).
pub fn status_with(dir: &Path, shell_now: ShellKind, cli: Option<&Path>) -> SetupStatus {
    let Some(text) = std::fs::read(dir.join(SETTINGS)).ok().and_then(|b| String::from_utf8(b).ok()) else { return SetupStatus::Off };
    let Some(v) = json::parse(json::strip_bom(&text)) else { return SetupStatus::Off };
    if v.get("disableAllHooks").is_true() {
        // a warning, but our entries may be there all the same: then Undo stays possible
        let body = json::strip_bom(&text);
        return SetupStatus::HooksDisabled { ours: LIMITS.in_text(body) };
    }
    let mut missing: Vec<String> = EVENTS.iter().filter(|e| !v.get("hooks").get(e).arr().iter().any(group_has_ours)).map(|e| e.to_string()).collect();
    let sl = v.get("statusLine").get("command").s().filter(|c| is_our_status_line(c));
    if missing.len() == EVENTS.len() && sl.is_none() {
        return SetupStatus::Off;
    }
    match sl {
        None => missing.push("statusLine".into()),
        Some(cmd) => {
            if let Some(k) = command_shell(cmd).filter(|k| *k != shell_now) {
                missing.push(format!("statusLine (written for {}, Claude Code now uses {})", k.name(), shell_now.name()));
            } else if let Some(cli) = cli {
                if !command_paths(cmd).is_some_and(|(exe, d)| same_path(&exe, cli) && same_path(&d, dir)) {
                    missing.push("statusLine (points to an old location)".into());
                }
            }
        }
    }
    if let (Some(cli), J::Obj(events)) = (cli, v.get("hooks")) {
        let stale = events.iter().flat_map(|(_, e)| e.arr()).flat_map(|g| g.get("hooks").arr()).any(|h| is_our_handler(h) && handler_is_stale(h, cli, dir));
        if stale {
            missing.push("hooks (point to an old location)".into());
        }
    }
    if missing.is_empty() {
        SetupStatus::On
    } else {
        SetupStatus::Partial(missing)
    }
}

// --- Command line ---

fn eprint(s: &str) {
    let _ = writeln!(std::io::stderr(), "{s}");
}

fn out(s: &str) {
    let mut o = std::io::stdout();
    let _ = writeln!(o, "{s}");
    let _ = o.flush();
}

/// The account folder. None (and the usage on stderr) when it is missing or an option is not one of `known`: a mistyped
/// --yes must not look like a dry run that was asked for.
fn dir_arg(args: &[String], usage: &str, known: &[(&str, bool)]) -> Option<PathBuf> {
    if let Some(problem) = crate::cli::bad_option(args, known) {
        eprint(&format!("{problem}\n{usage}"));
        return None;
    }
    let d = statusline::value(args, "--dir").filter(|d| !d.trim().is_empty()).map(PathBuf::from);
    if d.is_none() {
        eprint(usage);
    }
    d
}

/// trayhawk-cli.exe next to the running exe.
pub fn cli_path() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|d| d.join("trayhawk-cli.exe"))
}

/// `trayhawk-cli setup --dir <folder> [--shell bash|powershell] [--yes]`
pub fn run_setup(args: &[String]) -> i32 {
    let known = [("--dir", true), ("--shell", true), ("--yes", false)];
    let Some(dir) = dir_arg(args, "usage: trayhawk-cli setup --dir <folder> [--shell bash|powershell] [--yes]", &known) else { return 1 };
    let shell = match statusline::value(args, "--shell") {
        Some(s) => match ShellKind::parse(s) {
            Some(k) => k,
            None => {
                eprint("--shell is bash or powershell");
                return 1;
            }
        },
        None => ShellKind::detect(),
    };
    let Some(cli) = cli_path() else {
        eprint(&SetupError::NoCli.to_string());
        return 1;
    };
    if !args.iter().any(|a| a == "--yes") {
        return match plan_enable(&dir, &cli, shell) {
            Ok(p) if p.already_on => {
                out("Already enabled. Nothing was changed.");
                0
            }
            Ok(p) => {
                out(&consent_text(&dir, &p));
                out(&format!("Status line command ({}): {}", shell.name(), p.status_command));
                out("Nothing was changed. Run again with --yes to apply.");
                0
            }
            Err(e) => {
                eprint(&format!("Error: {e}"));
                1
            }
        };
    }
    let Some(data) = crate::limits::data_dir() else {
        eprint(&SetupError::NoDataFolder.to_string());
        return 1;
    };
    match enable(&dir, &cli, shell, &data, crate::data::now()) {
        Ok(EnableOutcome::AlreadyOn) => {
            out("Already enabled.");
            0
        }
        Ok(EnableOutcome::Enabled { backup }) => {
            let b = backup.as_ref().and_then(|b| b.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "none (the file was new)".into());
            out(&format!("Enabled for {}. Backup: {b}.", dir.display()));
            0
        }
        Err(e) => {
            eprint(&format!("Error: {e}"));
            1
        }
    }
}

/// `trayhawk-cli undo --dir <folder> [--yes]`
pub fn run_undo(args: &[String]) -> i32 {
    let Some(dir) = dir_arg(args, "usage: trayhawk-cli undo --dir <folder> [--yes]", &[("--dir", true), ("--yes", false)]) else { return 1 };
    let Some(data) = crate::limits::data_dir() else {
        eprint(&SetupError::NoDataFolder.to_string());
        return 1;
    };
    let yes = args.iter().any(|a| a == "--yes");
    let r = if yes { undo(&dir, &data) } else { undo_preview(&dir, &data) };
    match r {
        Ok(o) => {
            let s = match (o, yes) {
                (UndoOutcome::RestoredExact, true) => "Restored settings.json exactly as it was before.",
                (UndoOutcome::RemovedOurs, true) => "Removed TrayHawk's hooks and status line; your later changes stay.",
                (UndoOutcome::RestoredExact, false) => "Would restore settings.json exactly as it was before.",
                (UndoOutcome::RemovedOurs, false) => "Would remove TrayHawk's hooks and status line; your later changes stay.",
                (UndoOutcome::NothingToUndo, _) => "Nothing to undo.",
            };
            out(s);
            if !yes && o != UndoOutcome::NothingToUndo {
                out("Nothing was changed. Run again with --yes to apply.");
            }
            0
        }
        Err(e) => {
            eprint(&format!("Error: {e}"));
            1
        }
    }
}

/// `trayhawk-cli status --dir <folder>`
pub fn run_status(args: &[String]) -> i32 {
    let Some(dir) = dir_arg(args, "usage: trayhawk-cli status --dir <folder>", &[("--dir", true)]) else { return 1 };
    let data = crate::limits::data_dir().unwrap_or_default();
    match status(&dir, &data) {
        SetupStatus::On => out("on"),
        SetupStatus::Off => out("off"),
        SetupStatus::Partial(m) => out(&format!("partial: {}", m.join(", "))),
        SetupStatus::HooksDisabled { ours: false } => out("warning: \"disableAllHooks\" is true, hooks do not run"),
        SetupStatus::HooksDisabled { ours: true } => {
            out("warning: \"disableAllHooks\" is true, hooks do not run; TrayHawk's entries are there (undo removes them)")
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASIC: &str = include_str!("../tests/fixtures/settings-basic.json");
    const STATUS: &str = include_str!("../tests/fixtures/settings-statusline.json");
    const USER_HOOKS: &str = include_str!("../tests/fixtures/settings-user-hooks.json");
    const EMPTY_OBJECT: &str = include_str!("../tests/fixtures/settings-empty-object.json");
    const NOW: i64 = 1_796_670_000;

    struct Case {
        base: PathBuf,
        dir: PathBuf,
        cli: PathBuf,
        data: PathBuf,
    }

    impl Case {
        fn new(name: &str, settings: Option<&[u8]>) -> Case {
            let base = std::env::temp_dir().join("trayhawk").join(format!("test-setup-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let dir = base.join(".claude-x");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::create_dir_all(base.join("bin")).unwrap();
            let cli = base.join("bin").join("trayhawk-cli.exe");
            std::fs::write(&cli, b"stand-in").unwrap();
            if let Some(s) = settings {
                std::fs::write(dir.join(SETTINGS), s).unwrap();
            }
            Case { data: base.join("data"), base, dir, cli }
        }
        fn read(&self) -> Option<Vec<u8>> {
            std::fs::read(self.dir.join(SETTINGS)).ok()
        }
        fn text(&self) -> String {
            String::from_utf8(self.read().unwrap()).unwrap()
        }
        fn enable(&self, shell: ShellKind) -> Result<EnableOutcome, SetupError> {
            enable(&self.dir, &self.cli, shell, &self.data, NOW)
        }
        fn undo(&self) -> Result<UndoOutcome, SetupError> {
            undo(&self.dir, &self.data)
        }
        /// The state with this case's stand-in trayhawk-cli.exe as ours.
        fn status(&self) -> SetupStatus {
            status_with(&self.dir, ShellKind::detect(), Some(&self.cli))
        }
        fn command(&self) -> String {
            json::parse(json::strip_bom(&self.text())).unwrap().get("statusLine").get("command").s().unwrap().to_string()
        }
        fn backups(&self) -> usize {
            std::fs::read_dir(&self.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(BACKUP_PREFIX)).count()
        }
        fn names(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(&self.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        }
    }

    impl Drop for Case {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn keys(t: &str) -> Vec<String> {
        match json::parse(json::strip_bom(t)).unwrap() {
            J::Obj(m) => m.into_iter().map(|(k, _)| k).collect(),
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn enable_creates_missing_file_and_undo_removes_it() {
        let c = Case::new("missing", None);
        assert_eq!(c.enable(ShellKind::Bash).unwrap(), EnableOutcome::Enabled { backup: None });
        let t = c.text();
        assert!(t.starts_with("{\n  \"hooks\": {\n    \"Notification\": [\n      {\n        \"matcher\": ") && t.ends_with("}\n"), "{t}");
        assert_eq!(c.status(), SetupStatus::On);
        assert_eq!(c.backups(), 0);
        assert!(record_path(&c.data, &c.dir).exists());
        assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact);
        assert!(c.read().is_none());
        assert!(!record_path(&c.data, &c.dir).exists());
        assert_eq!(c.names(), Vec::<String>::new(), "no temporary file is left");
    }

    #[test]
    fn enable_keeps_other_keys_order_and_format() {
        let c = Case::new("format", Some(BASIC.as_bytes()));
        let plan = plan_enable(&c.dir, &c.cli, ShellKind::Bash).unwrap();
        assert!(!plan.already_on && plan.existed && !plan.hooks_existed);
        assert_eq!(plan.added_events.len(), 7);
        assert!(consent_text(&c.dir, &plan).contains("Undo restores the file."));
        assert_eq!(c.read().unwrap(), BASIC.as_bytes(), "a plan writes nothing");
        let EnableOutcome::Enabled { backup: Some(b) } = c.enable(ShellKind::Bash).unwrap() else { panic!() };
        assert_eq!(std::fs::read(&b).unwrap(), BASIC.as_bytes());
        let t = c.text();
        assert_eq!(keys(&t), ["$schema", "model", "permissions", "env", "hooks", "statusLine"]);
        // everything up to the end of the last old value is byte for byte the same, and the end is the same
        let cut = BASIC.rfind('}').unwrap();
        let last_value_end = BASIC[..cut].trim_end().len();
        assert_eq!(&t[..last_value_end], &BASIC[..last_value_end]);
        // the fixture may have CRLF (Git with core.autocrlf on a Windows runner); the edit keeps the file's line ending
        let nl = if BASIC.contains("\r\n") { "\r\n" } else { "\n" };
        assert!(t.ends_with(&format!("{nl}}}{nl}")), "{t}");
        assert!(t.contains(&format!(",{nl}  \"hooks\": {{{nl}    \"Notification\": [{nl}")), "{t}");
        assert_eq!(c.status(), SetupStatus::On);
    }

    #[test]
    fn enable_appends_after_user_hooks() {
        let c = Case::new("userhooks", Some(USER_HOOKS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        let v = json::parse(&c.text()).unwrap();
        let stop = v.get("hooks").get("Stop").arr();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0].get("hooks").arr()[0].get("command").s(), Some("echo done"), "the user's hook stays first");
        assert!(group_has_ours(&stop[1]));
        assert_eq!(v.get("hooks").get("PreToolUse"), json::parse(USER_HOOKS).unwrap().get("hooks").get("PreToolUse"));
        assert_eq!(keys(&c.text()), ["hooks", "model", "statusLine"]);
        let r = read_record(&record_path(&c.data, &c.dir)).unwrap();
        assert!(r.hooks_existed && !r.added_events.contains(&"Stop".to_string()) && r.added_events.len() == 6 && r.state == "on");
        let h = &v.get("hooks").get("Notification").arr()[0];
        assert_eq!(h.get("matcher").s(), Some(NOTIFICATION_MATCHER));
        let ours = &h.get("hooks").arr()[0];
        assert_eq!(ours.get("args").arr().iter().filter_map(J::s).collect::<Vec<_>>(), ["hook", "--config-dir", &*c.dir.to_string_lossy()]);
        assert_eq!(ours.get("timeout").as_i64(), Some(5));
        assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact);
        assert_eq!(c.read().unwrap(), USER_HOOKS.as_bytes());
    }

    #[test]
    fn status_line_wrapped_bash_keeps_padding_and_interval() {
        let c = Case::new("slbash", Some(STATUS.as_bytes()));
        let orig = json::parse(STATUS).unwrap().get("statusLine").get("command").s().unwrap().to_string();
        c.enable(ShellKind::Bash).unwrap();
        let t = c.text();
        let v = json::parse(&t).unwrap();
        let cmd = v.get("statusLine").get("command").s().unwrap();
        // one form for Git Bash and PowerShell: no quotes, forward slashes, the user's command in base64url
        let want = format!(
            "{} statusline --config-dir {} --then-shell bash --then-base64 {}",
            c.cli.to_string_lossy().replace('\\', "/"),
            c.dir.to_string_lossy().replace('\\', "/"),
            base64url_encode(orig.as_bytes())
        );
        assert_eq!(cmd, want);
        assert_eq!(command_shell(cmd), None);
        assert_eq!(then_from_command(cmd).as_deref(), Some(orig.as_str()));
        assert_eq!(v.get("statusLine").get("padding").as_i64(), Some(2));
        assert_eq!(v.get("statusLine").get("refreshInterval").as_i64(), Some(5));
        assert_eq!(keys(&t), ["model", "statusLine", "theme", "hooks"]);
        assert!(t.contains("\"theme\": \"dark\""));
        let r = read_record(&record_path(&c.data, &c.dir)).unwrap();
        assert!(r.status_line_before.unwrap().contains("refreshInterval"));
    }

    #[test]
    fn status_line_powershell_base64() {
        let c = Case::new("slps", Some(STATUS.as_bytes()));
        let orig = json::parse(STATUS).unwrap().get("statusLine").get("command").s().unwrap().to_string();
        c.enable(ShellKind::PowerShell).unwrap();
        let cmd = c.command();
        assert!(!cmd.starts_with('&') && !cmd.contains('\'') && cmd.contains("/bin/trayhawk-cli.exe statusline --config-dir "), "{cmd}");
        assert!(cmd.contains(" --then-shell powershell --then-base64 "));
        let b64 = cmd.rsplit(' ').next().unwrap();
        assert!(b64.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)), "base64url: {b64}");
        assert_eq!(then_from_command(&cmd).as_deref(), Some(orig.as_str()));
    }

    #[test]
    fn status_line_command_forms() {
        let no83 = |_: &Path| None;
        let short = |p: &Path| match p.to_string_lossy().as_ref() {
            r"C:\Program Files\Tray Hawk" => Some(PathBuf::from(r"C:\PROGRA~1\TRAYHA~1")),
            r"C:\Users\Ann Lee" => Some(PathBuf::from(r"C:\Users\ANNLEE~1")),
            r"D:\it's\x" => Some(PathBuf::from(r"D:\ITS~1\x")),
            r"E:\no 83" => Some(PathBuf::from(r"E:\no 83")),
            _ => None,
        };
        let cmd = |cli: &str, dir: &str, shell, then| status_line_command_with(Path::new(cli), Path::new(dir), shell, then, &short);
        // no space: as it is, forward slashes, no quotes, for both shells
        let a = cmd(r"C:\Tools\TrayHawk-0.1.0\trayhawk-cli.exe", r"C:\Users\ann\.claude", ShellKind::Bash, None);
        assert_eq!(a, "C:/Tools/TrayHawk-0.1.0/trayhawk-cli.exe statusline --config-dir C:/Users/ann/.claude");
        assert_eq!(a, cmd(r"C:\Tools\TrayHawk-0.1.0\trayhawk-cli.exe", r"C:\Users\ann\.claude", ShellKind::PowerShell, None));
        // a space: the folder through its 8.3 name, the exe keeps its name (is_our_status_line still sees it)
        let b = cmd(r"C:\Program Files\Tray Hawk\trayhawk-cli.exe", r"C:\Users\Ann Lee\.claude-work", ShellKind::PowerShell, Some("x"));
        assert_eq!(b, "C:/PROGRA~1/TRAYHA~1/trayhawk-cli.exe statusline --config-dir C:/Users/ANNLEE~1/.claude-work --then-shell powershell --then-base64 eA");
        assert!(is_our_status_line(&b) && command_shell(&b).is_none());
        // an apostrophe in a folder
        let c = cmd(r"D:\it's\x\trayhawk-cli.exe", r"C:\Users\ann\.claude", ShellKind::Bash, None);
        assert_eq!(c, "D:/ITS~1/x/trayhawk-cli.exe statusline --config-dir C:/Users/ann/.claude");
        // 8.3 names off (Windows gives the long name back) or no short name: quoted for the shell of now
        let d = cmd(r"E:\no 83\trayhawk-cli.exe", r"C:\it's", ShellKind::PowerShell, None);
        assert_eq!(d, r"& 'E:\no 83\trayhawk-cli.exe' statusline --config-dir 'C:\it''s'");
        assert_eq!(command_shell(&d), Some(ShellKind::PowerShell));
        let e = status_line_command_with(Path::new(r"C:\a b\trayhawk-cli.exe"), Path::new(r"C:\x"), ShellKind::Bash, Some("it's"), &no83);
        assert!(e.starts_with("'C:/a b/trayhawk-cli.exe' statusline --config-dir 'C:/x' --then-shell bash --then-base64 "), "{e}");
        assert_eq!(command_shell(&e), Some(ShellKind::Bash));
        assert_eq!(then_from_command(&e).as_deref(), Some("it's"));
        // characters either shell would read differently are never left unquoted
        for bad in
            ["C:\\a&b", "C:\\a;b", "C:\\a$b", "C:\\a`b", "C:\\a(b)", "C:\\a|b", "C:\\a<b>", "C:\\a\"b", "C:\\a,b", "C:\\a@b", "C:\\a#b", "C:\\a{b}", "C:\\ñ"]
        {
            assert_eq!(path_word(Path::new(bad), &no83), None, "{bad}");
        }
        assert_eq!(path_word(Path::new(r"C:\Users\RUNNER~1\x"), &no83).as_deref(), Some("C:/Users/RUNNER~1/x"));
    }

    #[test]
    fn then_round_trip_old_and_new_forms() {
        for s in TRICKY.iter().copied().chain(["/usr/bin/env bash ~/sl.sh", "a --then-base64 b", "x --then 'y'", "+/+/?>>"]) {
            let cmd = status_line_command(Path::new(r"C:\T\trayhawk-cli.exe"), Path::new(r"C:\x"), ShellKind::Bash, Some(s));
            let b64 = cmd.rsplit(' ').next().unwrap();
            assert!(!b64.contains(['/', '+', '=']), "{cmd}");
            assert_eq!(then_from_command(&cmd).as_deref(), Some(s), "{cmd}");
            // what 0.1.0 wrote: bash `--then '…'`, PowerShell standard base64
            let old_bash = format!("'C:/T/trayhawk-cli.exe' statusline --config-dir 'C:/x' --then-shell bash --then {}", quote_bash(s));
            assert_eq!(then_from_command(&old_bash).as_deref(), Some(s), "{old_bash}");
            let old_ps =
                format!("& 'C:\\T\\trayhawk-cli.exe' statusline --config-dir 'C:\\x' --then-shell powershell --then-base64 {}", base64_encode(s.as_bytes()));
            assert_eq!(then_from_command(&old_ps).as_deref(), Some(s), "{old_ps}");
            // the status line subcommand reads both alphabets too
            let args: Vec<String> = ["--then-base64", b64].iter().map(|a| a.to_string()).collect();
            assert_eq!(statusline::then_command(&args).unwrap().as_deref(), Some(s));
        }
        assert_eq!(base64_decode("-_8").unwrap(), base64_decode("+/8").unwrap());
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn status_knows_old_and_new_forms() {
        let c = Case::new("forms", Some(STATUS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        let new = c.command();
        let orig = json::parse(STATUS).unwrap().get("statusLine").get("command").s().unwrap().to_string();
        for now in [ShellKind::Bash, ShellKind::PowerShell] {
            assert_eq!(status_with(&c.dir, now, Some(&c.cli)), SetupStatus::On, "the new form works in both shells");
        }
        let set = |cmd: &str| {
            let t = c.text().replace(&json::write(&J::Str(new.clone())), &json::write(&J::Str(cmd.to_string())));
            std::fs::write(c.dir.join(SETTINGS), t).unwrap();
        };
        let slash = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let old_bash =
            format!("{} statusline --config-dir {} --then-shell bash --then {}", quote_bash(&slash(&c.cli)), quote_bash(&slash(&c.dir)), quote_bash(&orig));
        set(&old_bash);
        assert_eq!(status_with(&c.dir, ShellKind::Bash, Some(&c.cli)), SetupStatus::On);
        let SetupStatus::Partial(m) = status_with(&c.dir, ShellKind::PowerShell, Some(&c.cli)) else { panic!() };
        assert_eq!(m, ["statusLine (written for bash, Claude Code now uses powershell)"]);
        let old_ps = format!(
            "& {} statusline --config-dir {} --then-shell powershell --then-base64 {}",
            quote_powershell(&c.cli.to_string_lossy()),
            quote_powershell(&c.dir.to_string_lossy()),
            base64_encode(orig.as_bytes())
        );
        let t = c.text().replace(&json::write(&J::Str(old_bash.clone())), &json::write(&J::Str(old_ps.clone())));
        std::fs::write(c.dir.join(SETTINGS), t).unwrap();
        assert_eq!(status_with(&c.dir, ShellKind::PowerShell, Some(&c.cli)), SetupStatus::On);
        assert!(matches!(status_with(&c.dir, ShellKind::Bash, Some(&c.cli)), SetupStatus::Partial(_)));
        // Enable rewrites an old form in place, the user's command stays; Undo still gives the file back
        assert!(matches!(c.enable(ShellKind::Bash).unwrap(), EnableOutcome::Enabled { .. }));
        // the user's command keeps the shell it was written for
        assert_eq!(c.command(), status_line_command(&c.cli, &c.dir, ShellKind::PowerShell, Some(&orig)));
        assert_eq!(command_shell(&c.command()), None);
        assert_eq!(c.status(), SetupStatus::On);
        assert_eq!(c.enable(ShellKind::PowerShell).unwrap(), EnableOutcome::AlreadyOn);
        assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact);
        assert_eq!(c.read().unwrap(), STATUS.as_bytes());
    }

    #[test]
    fn undo_keeps_later_status_line_edits() {
        // podklad 3.6: the user changes padding after Enable; Undo gives their command back and keeps the new padding
        let c = Case::new("sledit", Some(STATUS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        let t = c.text();
        assert!(t.contains("\"padding\": 2"));
        std::fs::write(c.dir.join(SETTINGS), t.replace("\"padding\": 2", "\"padding\": 4")).unwrap();
        assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs);
        let v = json::parse(&c.text()).unwrap();
        let sl = v.get("statusLine");
        let orig = json::parse(STATUS).unwrap();
        assert_eq!(sl.get("command"), orig.get("statusLine").get("command"));
        assert_eq!((sl.get("padding").as_i64(), sl.get("refreshInterval").as_i64()), (Some(4), Some(5)));
        // untouched statusLine but another key changed: the exact old text of statusLine comes back
        let c = Case::new("sledit2", Some(STATUS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        std::fs::write(c.dir.join(SETTINGS), c.text().replace("\"theme\": \"dark\"", "\"theme\": \"light\"")).unwrap();
        assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs);
        assert_eq!(c.text(), STATUS.replace("\"theme\": \"dark\"", "\"theme\": \"light\""));
    }

    #[test]
    fn enable_writes_only_the_plan_the_user_saw() {
        // podklad 3.4: settings.json changes while the consent dialog is open
        let c = Case::new("consent", Some(BASIC.as_bytes()));
        let seen = plan_enable(&c.dir, &c.cli, ShellKind::Bash).unwrap();
        std::fs::write(c.dir.join(SETTINGS), BASIC.replacen('{', "{\"model2\": 1,", 1)).unwrap();
        assert_eq!(enable_planned(&c.dir, &c.cli, ShellKind::Bash, &c.data, NOW, &seen), Err(SetupError::ChangedMeanwhile));
        assert_eq!(c.backups(), 0);
        assert!(!record_path(&c.data, &c.dir).exists());
        assert!(c.text().starts_with("{\"model2\": 1,"), "nothing written");
        let again = plan_enable(&c.dir, &c.cli, ShellKind::Bash).unwrap();
        assert!(matches!(enable_planned(&c.dir, &c.cli, ShellKind::Bash, &c.data, NOW, &again).unwrap(), EnableOutcome::Enabled { .. }));
        assert_eq!(c.status(), SetupStatus::On);
    }

    #[test]
    fn status_sees_an_old_location() {
        let c = Case::new("moved", Some(BASIC.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        assert_eq!(c.status(), SetupStatus::On);
        let moved = c.base.join("v2").join("trayhawk-cli.exe");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::write(&moved, b"stand-in").unwrap();
        let SetupStatus::Partial(m) = status_with(&c.dir, ShellKind::Bash, Some(&moved)) else { panic!() };
        assert_eq!(m, ["statusLine (points to an old location)", "hooks (point to an old location)"]);
        assert!(status_with(&c.dir, ShellKind::Bash, Some(&moved)).has_ours(), "Undo is offered");
        // Enable from the new place replaces our entries in place, nothing is added twice
        let plan = plan_enable(&c.dir, &moved, ShellKind::Bash).unwrap();
        assert!(!plan.already_on && plan.added_events.is_empty(), "{:?}", plan.changes);
        assert!(matches!(enable(&c.dir, &moved, ShellKind::Bash, &c.data, NOW).unwrap(), EnableOutcome::Enabled { .. }));
        assert_eq!(status_with(&c.dir, ShellKind::Bash, Some(&moved)), SetupStatus::On);
        assert!(matches!(status_with(&c.dir, ShellKind::Bash, Some(&c.cli)), SetupStatus::Partial(_)));
        assert_eq!(enable(&c.dir, &moved, ShellKind::Bash, &c.data, NOW).unwrap(), EnableOutcome::AlreadyOn);
        assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact);
        assert_eq!(c.read().unwrap(), BASIC.as_bytes());
        // the same with a user's hook in the same group and a 4-space CRLF file: the user's hook stays first
        let c = Case::new("moved4", Some(USER_HOOKS.replace("  ", "    ").replace('\n', "\r\n").as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        let moved = c.base.join("v2").join("trayhawk-cli.exe");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::write(&moved, b"stand-in").unwrap();
        enable(&c.dir, &moved, ShellKind::Bash, &c.data, NOW).unwrap();
        let t = c.text();
        assert!(!t.replace("\r\n", "").contains('\n'), "CRLF stays");
        let v = json::parse(&t).unwrap();
        assert_eq!(v.get("hooks").get("Stop").arr()[0].get("hooks").arr()[0].get("command").s(), Some("echo done"));
        assert_eq!(status_with(&c.dir, ShellKind::Bash, Some(&moved)), SetupStatus::On);
        assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact);
    }

    #[test]
    fn enable_twice_is_idempotent() {
        let c = Case::new("twice", Some(USER_HOOKS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        let once = c.read().unwrap();
        assert_eq!(c.enable(ShellKind::Bash).unwrap(), EnableOutcome::AlreadyOn);
        assert_eq!(c.enable(ShellKind::PowerShell).unwrap(), EnableOutcome::AlreadyOn);
        assert_eq!(c.read().unwrap(), once);
        assert_eq!(c.backups(), 1);
    }

    fn variants() -> Vec<(&'static str, Vec<u8>)> {
        let crlf4 = |s: &str| s.replace("  ", "    ").replace('\n', "\r\n");
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(crlf4(STATUS).as_bytes());
        let uni = "{\r\n    \"env\": {\"NAME\": \"ñ ü 中 😀\"},\r\n    \"hooks\": {}\r\n}".to_string();
        vec![
            ("basic", BASIC.as_bytes().to_vec()),
            ("status", STATUS.as_bytes().to_vec()),
            ("userhooks", USER_HOOKS.as_bytes().to_vec()),
            ("emptyobj", EMPTY_OBJECT.as_bytes().to_vec()),
            ("compact", br#"{"a":1,"statusLine":{"command":"x"}}"#.to_vec()),
            ("bomcrlf", bom),
            ("userhooks4", crlf4(USER_HOOKS).into_bytes()),
            ("unicode", uni.into_bytes()),
            ("blank", b"  \n".to_vec()),
        ]
    }

    #[test]
    fn undo_exact_bytes_every_fixture() {
        for (name, bytes) in variants() {
            let c = Case::new(&format!("exact-{name}"), Some(&bytes));
            c.enable(ShellKind::Bash).unwrap_or_else(|e| panic!("{name}: {e}"));
            let t = c.text();
            assert_eq!(c.status(), SetupStatus::On, "{name}");
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                assert!(t.starts_with('\u{feff}'), "{name}: the BOM stays");
            }
            if name.ends_with('4') || name == "bomcrlf" {
                assert!(!t.replace("\r\n", "").contains('\n'), "{name}: CRLF everywhere");
                assert!(t.contains("\r\n    \"hooks\": {") || t.contains("\r\n        \"Notification\""), "{name}: 4 spaces\n{t}");
            }
            assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact, "{name}");
            assert_eq!(c.read().unwrap(), bytes, "{name}");
        }
    }

    #[test]
    fn undo_without_record() {
        for (name, bytes) in variants().into_iter().filter(|(n, _)| !matches!(*n, "blank" | "unicode" | "emptyobj")) {
            let c = Case::new(&format!("norec-{name}"), Some(&bytes));
            c.enable(ShellKind::Bash).unwrap();
            std::fs::remove_file(record_path(&c.data, &c.dir)).unwrap();
            assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs, "{name}");
            assert_eq!(String::from_utf8_lossy(&c.read().unwrap()), String::from_utf8_lossy(&bytes), "{name}");
            assert_eq!(c.undo().unwrap(), UndoOutcome::NothingToUndo, "{name}");
        }
    }

    #[test]
    fn undo_after_user_edit_keeps_user_change() {
        for (name, bytes) in variants() {
            let c = Case::new(&format!("edit-{name}"), Some(&bytes));
            c.enable(ShellKind::PowerShell).unwrap();
            // the user adds a key at the start after enabling
            let t = c.text();
            let at = t.find('{').unwrap() + 1;
            let edited = format!("{}\"added\": true,{}", &t[..at], &t[at..]);
            std::fs::write(c.dir.join(SETTINGS), &edited).unwrap();
            assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs, "{name}");
            let after = c.text();
            assert_eq!(c.status(), SetupStatus::Off, "{name}");
            let v = json::parse(json::strip_bom(&after)).unwrap();
            assert!(v.get("added").is_true(), "{name}");
            let orig = json::parse(json::strip_bom(std::str::from_utf8(&bytes).unwrap())).unwrap_or(J::Obj(vec![]));
            let J::Obj(om) = orig else { panic!() };
            for (k, val) in &om {
                assert_eq!(v.get(k), val, "{name}: {k}");
            }
            assert_eq!(keys(&after).len(), om.len() + 1, "{name}: {after}");
        }
    }

    #[test]
    fn invalid_inputs_refused_nothing_written() {
        let cases: [(&str, &str); 6] = [
            ("comma", "{\"a\": 1,}"),
            ("comment", "{\n  // note\n  \"a\": 1\n}"),
            ("hooksarray", "{\"hooks\": []}"),
            ("slstring", "{\"statusLine\": \"echo hi\"}"),
            ("array", "[]"),
            ("eventobj", "{\"hooks\": {\"Stop\": {}}}"),
        ];
        for (name, text) in cases {
            let c = Case::new(&format!("bad-{name}"), Some(text.as_bytes()));
            assert!(c.enable(ShellKind::Bash).is_err(), "{name}");
            assert_eq!(c.read().unwrap(), text.as_bytes(), "{name}");
            assert_eq!(c.names(), [SETTINGS], "{name}: no backup or temporary file");
            assert!(!record_path(&c.data, &c.dir).exists());
        }
        let c = Case::new("nocli", Some(BASIC.as_bytes()));
        std::fs::remove_file(&c.cli).unwrap();
        assert_eq!(c.enable(ShellKind::Bash), Err(SetupError::NoCli));
        assert_eq!(enable(&c.base.join("missing"), &c.cli, ShellKind::Bash, &c.data, NOW), Err(SetupError::NotAFolder));
        let mut huge = b"{}".to_vec();
        huge.resize(MAX_SETTINGS as usize + 1, b' ');
        let c = Case::new("huge", Some(huge.as_slice()));
        assert!(matches!(c.enable(ShellKind::Bash), Err(SetupError::Unreadable(_))));
        assert_eq!(c.names(), [SETTINGS], "huge: no backup or temporary file");
    }

    #[test]
    fn symlink_refused() {
        let c = Case::new("symlink", None);
        let target = c.base.join("real.json");
        std::fs::write(&target, BASIC).unwrap();
        if let Err(e) = std::os::windows::fs::symlink_file(&target, c.dir.join(SETTINGS)) {
            println!("symlink_refused: cannot create a link without the right ({e}), skipped");
            return;
        }
        assert_eq!(c.enable(ShellKind::Bash), Err(SetupError::Symlink));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), BASIC);
    }

    #[test]
    fn changed_meanwhile_aborts() {
        let c = Case::new("meanwhile", Some(BASIC.as_bytes()));
        let path = c.dir.join(SETTINGS);
        let r = enable_with(&c.dir, &c.cli, ShellKind::Bash, &c.data, NOW, &|| std::fs::write(&path, "{\"model\": \"haiku\"}").unwrap());
        assert_eq!(r, Err(SetupError::ChangedMeanwhile));
        assert_eq!(c.text(), "{\"model\": \"haiku\"}");
        assert_eq!(c.backups(), 0);
        assert!(!record_path(&c.data, &c.dir).exists());
    }

    #[test]
    fn record_failure_rolls_back() {
        let c = Case::new("record", Some(BASIC.as_bytes()));
        std::fs::write(&c.data, "a file, not a folder").unwrap();
        assert!(matches!(c.enable(ShellKind::Bash), Err(SetupError::Write(_))));
        assert_eq!(c.read().unwrap(), BASIC.as_bytes());
        assert_eq!(c.backups(), 0);
    }

    #[test]
    fn backup_name_unique() {
        let c = Case::new("backup", None);
        let a = create_backup(&c.dir, b"one", NOW).unwrap();
        let b = create_backup(&c.dir, b"two", NOW).unwrap();
        assert_ne!(a, b);
        assert!(b.to_string_lossy().ends_with("-2"));
        assert_eq!(std::fs::read(&a).unwrap(), b"one");
        assert!(a.file_name().unwrap().to_string_lossy().starts_with(BACKUP_PREFIX));
    }

    const TRICKY: [&str; 8] = ["plain", "it's", "a \"b\"", "$HOME and `pwd`", r"C:\Users\x\y.sh", "two  spaces", "ñ ü 中 😀", "'"];

    #[test]
    fn quote_bash_round_trip() {
        for s in TRICKY {
            assert_eq!(bash_words(&quote_bash(s)), vec![s.to_string()], "{s}");
            let cmd = status_line_command(Path::new(r"C:\Program Files\T\trayhawk-cli.exe"), Path::new(r"C:\Users\x\.claude"), ShellKind::Bash, Some(s));
            assert_eq!(then_from_command(&cmd).as_deref(), Some(s), "{cmd}");
        }
        assert_eq!(bash_words(r#"a "b c" d\ e 'f'"g""#), ["a", "b c", "d e", "fg"]);
        assert_eq!(then_from_command("'x' statusline --config-dir 'y'"), None);
    }

    /// PowerShell's rule for '…' literals, for the test.
    fn ps_unquote(s: &str) -> Option<String> {
        let inner = s.strip_prefix('\'')?.strip_suffix('\'')?;
        if inner.replace("''", "").contains('\'') {
            return None;
        }
        Some(inner.replace("''", "'"))
    }

    #[test]
    fn quote_powershell_round_trip() {
        for s in TRICKY {
            assert_eq!(ps_unquote(&quote_powershell(s)).as_deref(), Some(s), "{s}");
            let cmd = status_line_command(Path::new(r"C:\T\trayhawk-cli.exe"), Path::new(r"C:\x"), ShellKind::PowerShell, Some(s));
            assert_eq!(then_from_command(&cmd).as_deref(), Some(s), "{cmd}");
        }
    }

    #[test]
    fn base64_vectors() {
        for (plain, coded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64_encode(plain.as_bytes()), coded);
            assert_eq!(base64_decode(coded).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64_decode("Zg").unwrap(), b"f");
        assert!(base64_decode("Z").is_none());
        assert!(base64_decode("Zm9v!").is_none());
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&all)).unwrap(), all);
    }

    #[test]
    fn status_reports_partial_and_disabled() {
        let c = Case::new("status", Some(USER_HOOKS.as_bytes()));
        assert_eq!(c.status(), SetupStatus::Off);
        c.enable(ShellKind::Bash).unwrap();
        assert_eq!(c.status(), SetupStatus::On);
        // the user removed the Stop entries and the status line by hand
        let mut v = json::parse(&c.text()).unwrap();
        if let J::Obj(m) = &mut v {
            m.retain(|(k, _)| k != "statusLine");
            if let Some((_, J::Obj(h))) = m.iter_mut().find(|(k, _)| k == "hooks") {
                h.retain(|(k, _)| k != "Stop");
            }
        }
        std::fs::write(c.dir.join(SETTINGS), json::write(&v)).unwrap();
        assert_eq!(c.status(), SetupStatus::Partial(vec!["Stop".into(), "statusLine".into()]));
        // "disableAllHooks" with our entries still there: a warning, and Undo is still offered (podklad 3.5)
        let mut v = json::parse(&c.text()).unwrap();
        if let J::Obj(m) = &mut v {
            m.push(("disableAllHooks".into(), J::Bool(true)));
        }
        std::fs::write(c.dir.join(SETTINGS), json::write(&v)).unwrap();
        assert_eq!(c.status(), SetupStatus::HooksDisabled { ours: true });
        assert!(c.status().has_ours());
        assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs);
        assert_eq!(c.status(), SetupStatus::HooksDisabled { ours: false });
        assert!(!c.status().has_ours());
        std::fs::write(c.dir.join(SETTINGS), "{\"disableAllHooks\": true}").unwrap();
        assert_eq!(c.status(), SetupStatus::HooksDisabled { ours: false });
        assert_eq!(status(&c.base.join("none"), &c.data), SetupStatus::Off);
    }

    /// Removes hooks.<event> by hand, as a user could in /hooks; `extra` adds a key of the user's at the end.
    fn remove_event_by_hand(c: &Case, event: &str, extra: bool) {
        let t = c.text();
        let mut v = json::parse(json::strip_bom(&t)).unwrap();
        if let J::Obj(m) = &mut v {
            if let Some((_, J::Obj(h))) = m.iter_mut().find(|(k, _)| k == "hooks") {
                h.retain(|(k, _)| k != event);
            }
            if extra {
                m.push(("added".into(), J::Bool(true)));
            }
        }
        std::fs::write(c.dir.join(SETTINGS), json::write(&v)).unwrap();
    }

    #[test]
    fn partial_enable_again_then_undo_restores_original_bytes() {
        for (name, bytes) in variants() {
            for shell in [ShellKind::Bash, ShellKind::PowerShell] {
                let c = Case::new(&format!("partial-{name}-{}", shell.name()), Some(&bytes));
                c.enable(shell).unwrap();
                remove_event_by_hand(&c, "SessionEnd", false);
                assert!(matches!(c.status(), SetupStatus::Partial(ref m) if m == &["SessionEnd".to_string()]), "{name}");
                assert!(c.status().has_ours(), "{name}: partly on offers Undo");
                assert!(matches!(c.enable(shell).unwrap(), EnableOutcome::Enabled { .. }), "{name}");
                assert_eq!(c.status(), SetupStatus::On, "{name}");
                assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact, "{name}");
                assert_eq!(c.status(), SetupStatus::Off, "{name}");
                assert_eq!(c.read().unwrap(), bytes, "{name}: the bytes from before the first Enable");
            }
        }
        // a file that did not exist
        let c = Case::new("partial-missing", None);
        c.enable(ShellKind::Bash).unwrap();
        remove_event_by_hand(&c, "Stop", false);
        c.enable(ShellKind::Bash).unwrap();
        assert_eq!(c.undo().unwrap(), UndoOutcome::RestoredExact);
        assert!(c.read().is_none());
    }

    #[test]
    fn partial_undo_directly_removes_everything() {
        for (name, bytes) in variants() {
            let c = Case::new(&format!("partundo-{name}"), Some(&bytes));
            c.enable(ShellKind::Bash).unwrap();
            remove_event_by_hand(&c, "Notification", false);
            assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs, "{name}");
            assert_eq!(c.status(), SetupStatus::Off, "{name}");
        }
    }

    #[test]
    fn partial_enable_again_keeps_user_edits() {
        let c = Case::new("partial-edit", Some(STATUS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        remove_event_by_hand(&c, "Stop", true);
        c.enable(ShellKind::Bash).unwrap();
        assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs, "the user's later key must not be lost by an exact restore");
        assert_eq!(c.status(), SetupStatus::Off);
        let v = json::parse(&c.text()).unwrap();
        assert!(v.get("added").is_true());
        assert_eq!(v.get("statusLine"), json::parse(STATUS).unwrap().get("statusLine"), "the user's status line comes back");
    }

    #[test]
    fn undo_never_restores_our_entries() {
        // a record made from a partly on file (as an older TrayHawk wrote it): the exact bytes would bring ours back
        let c = Case::new("noours", Some(USER_HOOKS.as_bytes()));
        c.enable(ShellKind::Bash).unwrap();
        remove_event_by_hand(&c, "Stop", false);
        std::fs::remove_file(record_path(&c.data, &c.dir)).unwrap();
        c.enable(ShellKind::Bash).unwrap();
        assert_eq!(undo_preview(&c.dir, &c.data).unwrap(), UndoOutcome::RemovedOurs);
        assert_eq!(c.undo().unwrap(), UndoOutcome::RemovedOurs);
        assert_eq!(c.status(), SetupStatus::Off);
        assert_eq!(json::parse(&c.text()).unwrap().get("hooks").get("PreToolUse"), json::parse(USER_HOOKS).unwrap().get("hooks").get("PreToolUse"));
    }
}
