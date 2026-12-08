// `trayhawk-cli hook [--config-dir <folder>]`: Claude Code runs it for a few hook events (https://code.claude.com/docs/en/hooks)
// with the event JSON on stdin. We keep one short line per event in <data>\events\<fingerprint of the config folder>.jsonl:
// the session id, the event name, the notification type and the time. Nothing else from the input (no message, prompt,
// tool input or path) is read into a value or kept. The window reads these lines and shows "waiting for approval" or
// "waiting for your reply". The hook always exits 0 and prints nothing, so it can never block or slow Claude Code.
use crate::accounts::fingerprint;
use crate::json::{self, J};
use crate::limits::data_dir;
use crate::statusline::{config_dir, inside_claude_folder, log_error, value};
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Largest stdin we look at (the rest is read and dropped).
pub const MAX_HOOK_INPUT: u64 = 8 << 20;
/// An events file above this size is renamed to <name>.jsonl.1 before the next line.
pub const MAX_EVENTS_FILE: u64 = 256 << 10;
/// Error log of the hook inside the data folder (overwritten, at most 4 kB).
pub const HOOK_ERROR_FILE: &str = "hook-error.txt";
/// The window reads at most this much of an events file the first time.
pub const FIRST_READ: u64 = 64 << 10;
/// A wait older than this is not shown any more.
pub const WAIT_MAX_MS: i64 = 24 * 3600 * 1000;
/// Transcript writes this long after the prompt (or later) mean it was answered (transcript times are whole seconds).
pub const ANSWER_SLACK_MS: i64 = 2000;

/// One hook event as we keep it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookEvent {
    pub time_ms: i64,
    pub session_id: String,
    pub event: String,
    pub notification_type: Option<String>,
    pub agent_id: Option<String>,
}

/// What a session waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wait {
    /// A permission prompt (PermissionRequest, Notification permission_prompt).
    Approval,
    /// Claude is idle or asks a question (idle_prompt, elicitation dialogs, agent_needs_input).
    Reply,
}

/// The waiting state of one session from its events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionWait {
    pub wait: Option<Wait>,
    /// When the current wait began (ms).
    pub since_ms: i64,
    /// Time of the newest event applied (ms).
    pub last_ms: i64,
    pub ended: bool,
}

/// Only [A-Za-z0-9_-], 1 to `max` characters.
fn valid_id(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The hook JSON from stdin (UTF-8, an optional BOM). None without a valid session_id or hook_event_name.
/// A notification type or agent id with other characters is dropped.
pub fn parse_hook_input(bytes: &[u8], time_ms: i64) -> Option<HookEvent> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = String::from_utf8_lossy(bytes);
    let mut v = json::top_level_strings(&text, &["session_id", "hook_event_name", "notification_type", "agent_id"]).into_iter();
    let (session_id, event, kind, agent) = (v.next()??, v.next()??, v.next()?, v.next()?);
    if !valid_id(&session_id, 128) || !valid_id(&event, 64) {
        return None;
    }
    Some(HookEvent { time_ms, session_id, event, notification_type: kind.filter(|k| valid_id(k, 64)), agent_id: agent.filter(|a| valid_id(a, 128)) })
}

/// The line kept for an event (format version 1, compact JSON, no newline).
pub fn event_line(e: &HookEvent) -> String {
    let mut o = vec![
        ("v".to_string(), J::Num(1.0)),
        ("time_ms".into(), J::Num(e.time_ms as f64)),
        ("session_id".into(), J::Str(e.session_id.clone())),
        ("hook_event_name".into(), J::Str(e.event.clone())),
    ];
    if let Some(k) = &e.notification_type {
        o.push(("notification_type".into(), J::Str(k.clone())));
    }
    if let Some(a) = &e.agent_id {
        o.push(("agent_id".into(), J::Str(a.clone())));
    }
    json::write(&J::Obj(o))
}

/// Reads a line of an events file. None for a broken line or another format version.
pub fn parse_event_line(line: &str) -> Option<HookEvent> {
    let v = json::parse(line.trim())?;
    if v.get("v").as_i64() != Some(1) {
        return None;
    }
    let text = |k: &str| v.get(k).s().map(str::to_string);
    let (session_id, event) = (text("session_id")?, text("hook_event_name")?);
    if !valid_id(&session_id, 128) || !valid_id(&event, 64) {
        return None;
    }
    Some(HookEvent { time_ms: v.get("time_ms").as_i64()?, session_id, event, notification_type: text("notification_type"), agent_id: text("agent_id") })
}

/// <data>\events
pub fn events_dir(data: &Path) -> PathBuf {
    data.join("events")
}

/// <data>\events\<fingerprint>.jsonl
pub fn events_path(data: &Path, config_dir: &Path) -> PathBuf {
    events_dir(data).join(format!("{}.jsonl", fingerprint(config_dir)))
}

/// Appends one line with a single write (concurrent hooks keep whole lines). A file above `max` is renamed to
/// <name>.1 first (replacing an older one). A path inside a .claude* folder is refused.
pub fn append_event(path: &Path, line: &str, max: u64) -> io::Result<()> {
    if inside_claude_folder(path) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refusing to write inside a .claude folder"));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).map(|m| m.len() > max).unwrap_or(false) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        // another hook may have renamed it a moment ago: that is fine
        let _ = std::fs::rename(path, PathBuf::from(old));
    }
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path)?;
    f.write_all(format!("{line}\n").as_bytes())
}

/// Applies an event to the state of its session. An event older than the newest one applied is ignored.
pub fn apply(s: &mut SessionWait, e: &HookEvent) {
    if e.time_ms < s.last_ms {
        return;
    }
    s.last_ms = e.time_ms;
    let start = |s: &mut SessionWait, w: Wait| {
        if s.wait != Some(w) {
            s.wait = Some(w);
            s.since_ms = e.time_ms;
        }
    };
    match (e.event.as_str(), e.notification_type.as_deref()) {
        ("PermissionRequest", _) | ("Notification", Some("permission_prompt")) => start(s, Wait::Approval),
        ("Notification", Some("idle_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input")) => {
            // the permission prompt of the same round stays a wait for approval
            if s.wait != Some(Wait::Approval) {
                start(s, Wait::Reply);
            }
        }
        ("UserPromptSubmit" | "SessionStart" | "Stop" | "StopFailure", _) => {
            s.wait = None;
            s.ended = false;
        }
        ("SessionEnd", _) => {
            s.wait = None;
            s.ended = true;
        }
        _ => {}
    }
}

/// The wait to show: none when the transcript (or an agent's) was written after the prompt (answered), or after a day.
pub fn effective_wait(s: &SessionWait, transcript_end_s: i64, now_s: i64) -> Option<Wait> {
    let w = s.wait?;
    if transcript_end_s.saturating_mul(1000) > s.since_ms + ANSWER_SLACK_MS {
        return None;
    }
    if now_s.saturating_mul(1000) - s.since_ms > WAIT_MAX_MS {
        return None;
    }
    Some(w)
}

#[derive(Default)]
struct AccountLog {
    read: bool,
    offset: u64,
    partial: Vec<u8>,
    sessions: HashMap<String, SessionWait>,
}

/// The waiting states of all sessions, read from the events files incrementally (once per window tick).
#[derive(Default)]
pub struct EventLog {
    accounts: HashMap<String, AccountLog>,
}

impl EventLog {
    /// Reads what was appended since the last call. Returns true when a state changed.
    pub fn refresh(&mut self, data: Option<&Path>, account_ids: &[String]) -> bool {
        let Some(data) = data else { return false };
        self.accounts.retain(|id, _| account_ids.contains(id));
        let mut changed = false;
        for id in account_ids {
            let path = events_dir(data).join(format!("{id}.jsonl"));
            let log = self.accounts.entry(id.clone()).or_default();
            changed |= log.refresh(&path);
        }
        changed
    }

    pub fn get(&self, account_id: &str, session_id: &str) -> Option<&SessionWait> {
        self.accounts.get(account_id)?.sessions.get(session_id)
    }
}

impl AccountLog {
    fn refresh(&mut self, path: &Path) -> bool {
        let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else { return false };
        let mut skip_first = false;
        if !self.read {
            self.read = true;
            if len > FIRST_READ {
                self.offset = len - FIRST_READ;
                skip_first = true;
            }
        } else if len < self.offset {
            // the file was rotated: the new one is read from its start
            self.offset = 0;
            self.partial.clear();
        }
        if len == self.offset {
            return false;
        }
        let Ok(mut f) = std::fs::File::open(path) else { return false };
        let mut fresh = Vec::new();
        if f.seek(SeekFrom::Start(self.offset)).is_err() || f.take(len - self.offset).read_to_end(&mut fresh).is_err() {
            return false;
        }
        self.offset += fresh.len() as u64;
        let mut buf = std::mem::take(&mut self.partial);
        buf.extend_from_slice(&fresh);
        let mut rest: &[u8] = &buf;
        if skip_first {
            // the first line read from the middle of the file is incomplete
            match rest.iter().position(|&b| b == b'\n') {
                Some(i) => rest = &rest[i + 1..],
                None => rest = &[],
            }
        }
        let mut changed = false;
        while let Some(i) = rest.iter().position(|&b| b == b'\n') {
            if let Some(e) = std::str::from_utf8(&rest[..i]).ok().and_then(parse_event_line) {
                let s = self.sessions.entry(e.session_id.clone()).or_default();
                let before = s.clone();
                apply(s, &e);
                changed |= *s != before;
            }
            rest = &rest[i + 1..];
        }
        // a line without its newline yet waits for the next round
        self.partial = rest.to_vec();
        changed
    }
}

fn now_ms() -> i64 {
    if let Some(t) = std::env::var("TRAYHAWK_NOW").ok().and_then(|v| v.trim().parse::<i64>().ok()) {
        return t.saturating_mul(1000);
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The events that `apply` uses. Any other event is dropped without writing anything.
pub const KNOWN_EVENTS: [&str; 7] = ["Notification", "PermissionRequest", "UserPromptSubmit", "Stop", "StopFailure", "SessionStart", "SessionEnd"];

fn record(input: &[u8], args: &[String], data: Option<&Path>) -> Result<(), String> {
    let e = parse_hook_input(input, now_ms()).ok_or("stdin is not a hook JSON object with session_id and hook_event_name")?;
    if !KNOWN_EVENTS.contains(&e.event.as_str()) {
        return Ok(());
    }
    let data = data.ok_or("no data folder (TRAYHAWK_DATA_DIR or LOCALAPPDATA)")?;
    let cfg = value(args, "--config-dir")
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .or_else(config_dir)
        .ok_or("no config folder (--config-dir, CLAUDE_CONFIG_DIR or USERPROFILE)")?;
    let path = events_path(data, &cfg);
    append_event(&path, &event_line(&e), MAX_EVENTS_FILE).map_err(|err| format!("cannot write {}: {err}", path.display()))
}

/// The subcommand. `args` are the arguments after "hook". Always returns 0 and prints nothing: on stdout Claude Code
/// would read our output as a decision for some events.
pub fn run(args: &[String]) -> i32 {
    // a bug must never block Claude Code: on a panic leave at once with 0 (the release profile aborts on panic)
    std::panic::set_hook(Box::new(|_| std::process::exit(0)));
    let mut input = Vec::new();
    let mut stdin = io::stdin();
    let _ = (&mut stdin).take(MAX_HOOK_INPUT).read_to_end(&mut input);
    let _ = io::copy(&mut stdin, &mut io::sink());
    let data = data_dir();
    if let Err(e) = record(&input, args, data.as_deref()) {
        log_error(data.as_deref(), HOOK_ERROR_FILE, &crate::data::mask(&e));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURES: [(&str, &str, Option<&str>); 6] = [
        (include_str!("../tests/fixtures/hook-permission-request.json"), "PermissionRequest", None),
        (include_str!("../tests/fixtures/hook-notification-permission.json"), "Notification", Some("permission_prompt")),
        (include_str!("../tests/fixtures/hook-notification-idle.json"), "Notification", Some("idle_prompt")),
        (include_str!("../tests/fixtures/hook-stop.json"), "Stop", None),
        (include_str!("../tests/fixtures/hook-user-prompt.json"), "UserPromptSubmit", None),
        (include_str!("../tests/fixtures/hook-session-end.json"), "SessionEnd", None),
    ];

    fn ev(t: i64, event: &str, kind: Option<&str>) -> HookEvent {
        HookEvent { time_ms: t, session_id: "s1".into(), event: event.into(), notification_type: kind.map(str::to_string), agent_id: None }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-hooks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn parse_every_fixture() {
        for (text, event, kind) in FIXTURES {
            let e = parse_hook_input(text.as_bytes(), 7).unwrap_or_else(|| panic!("{event}"));
            assert_eq!(e.session_id, "4f9c2a1e-7b3d-4c8e-9a10-2d5e6f7a8b9c");
            assert_eq!((e.event.as_str(), e.notification_type.as_deref(), e.time_ms), (event, kind, 7));
        }
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(FIXTURES[0].0.as_bytes());
        assert_eq!(parse_hook_input(&bom, 7), parse_hook_input(FIXTURES[0].0.as_bytes(), 7));
        assert!(parse_hook_input(b"not json", 1).is_none());
        assert!(parse_hook_input(br#"{"session_id":"a"}"#, 1).is_none());
        assert!(parse_hook_input(br#"{"hook_event_name":"Stop"}"#, 1).is_none());
    }

    #[test]
    fn line_keeps_no_message_or_prompt() {
        for (text, _, _) in FIXTURES {
            let line = event_line(&parse_hook_input(text.as_bytes(), 1_796_669_980_000).unwrap());
            assert!(!line.contains("Claude needs your permission"), "{line}");
            assert!(!line.contains("secret plan") && !line.contains("demo-app") && !line.contains("transcript"), "{line}");
            assert!(line.len() < 512 && !line.contains('\n'));
        }
        let e = parse_hook_input(FIXTURES[1].0.as_bytes(), 1_796_669_980_000).unwrap();
        assert_eq!(
            event_line(&e),
            r#"{"v":1,"time_ms":1796669980000,"session_id":"4f9c2a1e-7b3d-4c8e-9a10-2d5e6f7a8b9c","hook_event_name":"Notification","notification_type":"permission_prompt"}"#
        );
    }

    #[test]
    fn unknown_event_is_dropped() {
        let d = temp("unknown");
        let args = vec!["--config-dir".to_string(), d.join("cfg").to_string_lossy().into_owned()];
        let events = events_dir(&d);
        assert_eq!(record(br#"{"session_id":"s1","hook_event_name":"Banana"}"#, &args, Some(&d)), Ok(()));
        assert!(!events.exists());
        assert_eq!(record(br#"{"session_id":"s1","hook_event_name":"Stop"}"#, &args, Some(&d)), Ok(()));
        assert!(events_path(&d, &d.join("cfg")).is_file());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn line_round_trip() {
        let mut e = ev(1_796_669_980_123, "Notification", Some("idle_prompt"));
        e.agent_id = Some("agent-7_x".into());
        assert_eq!(parse_event_line(&event_line(&e)), Some(e.clone()));
        e.notification_type = None;
        e.agent_id = None;
        assert_eq!(parse_event_line(&event_line(&e)), Some(e));
        assert!(parse_event_line(r#"{"v":2,"time_ms":1,"session_id":"a","hook_event_name":"Stop"}"#).is_none());
        assert!(parse_event_line(r#"{"v":1,"session_id":"a","hook_event_name":"Stop"}"#).is_none());
        assert!(parse_event_line("{broken").is_none());
    }

    #[test]
    fn rejects_bad_ids() {
        let input = |sid: &str, event: &str| {
            format!(r#"{{"session_id":{},"hook_event_name":{}}}"#, json::write(&J::Str(sid.into())), json::write(&J::Str(event.into())))
        };
        assert!(parse_hook_input(input("ok_ID-1", "Stop").as_bytes(), 1).is_some());
        for bad in ["a\"b", "a/b", "a\\b", "..", "a b", "", &"x".repeat(200), "\u{e9}"] {
            assert!(parse_hook_input(input(bad, "Stop").as_bytes(), 1).is_none(), "{bad}");
            assert!(parse_hook_input(input("s", bad).as_bytes(), 1).is_none(), "{bad}");
        }
        assert!(parse_hook_input(input(&"x".repeat(128), &"y".repeat(64)).as_bytes(), 1).is_some());
        assert!(parse_hook_input(input("s", &"y".repeat(65)).as_bytes(), 1).is_none());
        let e = parse_hook_input(br#"{"session_id":"s","hook_event_name":"Notification","notification_type":"x/../y"}"#, 1).unwrap();
        assert_eq!(e.notification_type, None);
    }

    #[test]
    fn append_rotates_at_cap() {
        let d = temp("rotate");
        let p = d.join("events").join("f.jsonl");
        append_event(&p, "one", 10).unwrap();
        append_event(&p, "two", 10).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "one\ntwo\n");
        // 8 bytes: not above the cap yet
        append_event(&p, "three", 7).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "three\n");
        assert_eq!(std::fs::read_to_string(d.join("events").join("f.jsonl.1")).unwrap(), "one\ntwo\n");
        append_event(&p, "four", 3).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("events").join("f.jsonl.1")).unwrap(), "three\n", "an older .1 is replaced");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn append_refuses_claude_folder() {
        let d = temp("claude");
        let p = d.join(".claude-x").join("events").join("f.jsonl");
        assert!(append_event(&p, "x", MAX_EVENTS_FILE).is_err());
        assert!(!d.join(".claude-x").exists());
        assert!(events_path(Path::new(r"C:\Users\Alice\AppData\Local\TrayHawk"), Path::new(r"C:\Users\Alice\.claude"))
            .ends_with(format!("events\\{}.jsonl", fingerprint(Path::new(r"c:/users/alice/.claude")))));
    }

    #[test]
    fn parallel_appends_stay_whole_lines() {
        let d = temp("parallel");
        let p = d.join("events").join("f.jsonl");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|k| {
                let p = p.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        let mut e = ev(1000 + i, "Stop", None);
                        e.session_id = format!("t{k}-{i}-{}", "x".repeat(60));
                        append_event(&p, &event_line(&e), MAX_EVENTS_FILE).unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        let text = std::fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 400);
        assert!(lines.iter().all(|l| parse_event_line(l).is_some()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn state_table() {
        let cases: [(&str, Option<&str>, Option<Wait>, bool); 13] = [
            ("PermissionRequest", None, Some(Wait::Approval), false),
            ("Notification", Some("permission_prompt"), Some(Wait::Approval), false),
            ("Notification", Some("idle_prompt"), Some(Wait::Reply), false),
            ("Notification", Some("elicitation_dialog"), Some(Wait::Reply), false),
            ("Notification", Some("elicitation_url_dialog"), Some(Wait::Reply), false),
            ("Notification", Some("agent_needs_input"), Some(Wait::Reply), false),
            ("Notification", Some("auth_success"), Some(Wait::Reply), false),
            ("Notification", None, Some(Wait::Reply), false),
            ("UserPromptSubmit", None, None, false),
            ("SessionStart", None, None, false),
            ("Stop", None, None, false),
            ("StopFailure", None, None, false),
            ("SessionEnd", None, None, true),
        ];
        for (event, kind, want, ended) in cases {
            // from a wait for a reply that began at 100
            let mut s = SessionWait { wait: Some(Wait::Reply), since_ms: 100, last_ms: 100, ended: false };
            apply(&mut s, &ev(200, event, kind));
            assert_eq!((s.wait, s.ended, s.last_ms), (want, ended, 200), "{event} {kind:?}");
            let since = if want == Some(Wait::Approval) { 200 } else { 100 };
            if want.is_some() {
                assert_eq!(s.since_ms, since, "{event} {kind:?}");
            }
        }
        // the same wait again keeps its start; a permission prompt of the same round stays approval
        let mut s = SessionWait::default();
        apply(&mut s, &ev(10, "PermissionRequest", None));
        apply(&mut s, &ev(6010, "Notification", Some("permission_prompt")));
        apply(&mut s, &ev(7000, "Notification", Some("idle_prompt")));
        assert_eq!((s.wait, s.since_ms), (Some(Wait::Approval), 10));
    }

    #[test]
    fn older_event_never_overwrites_newer() {
        let (a, b) = (ev(100, "PermissionRequest", None), ev(200, "Stop", None));
        let mut s = SessionWait::default();
        apply(&mut s, &a);
        apply(&mut s, &b);
        assert_eq!(s.wait, None);
        let mut s = SessionWait::default();
        apply(&mut s, &b);
        apply(&mut s, &a);
        assert_eq!((s.wait, s.last_ms), (None, 200));
    }

    #[test]
    fn wait_cleared_by_transcript_activity() {
        let s = SessionWait { wait: Some(Wait::Approval), since_ms: 1_000_000, last_ms: 1_000_000, ended: false };
        // the prompt itself is written within the same second or two
        assert_eq!(effective_wait(&s, 1000, 1010), Some(Wait::Approval));
        assert_eq!(effective_wait(&s, 1002, 1010), Some(Wait::Approval));
        assert_eq!(effective_wait(&s, 1003, 1010), None);
        assert_eq!(effective_wait(&SessionWait::default(), 0, 1010), None);
    }

    #[test]
    fn wait_expires_after_a_day() {
        let s = SessionWait { wait: Some(Wait::Reply), since_ms: 1_000_000, last_ms: 1_000_000, ended: false };
        assert_eq!(effective_wait(&s, 990, 1000 + 86_400), Some(Wait::Reply));
        assert_eq!(effective_wait(&s, 990, 1001 + 86_400), None);
    }

    #[test]
    fn event_log_incremental_partial_and_rotation() {
        let d = temp("log");
        let id = "00112233aabbccdd".to_string();
        let p = events_dir(&d).join(format!("{id}.jsonl"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut log = EventLog::default();
        assert!(!log.refresh(Some(&d), std::slice::from_ref(&id)), "no file yet");
        let line = |e: &HookEvent| event_line(e) + "\n";
        std::fs::write(&p, line(&ev(100, "UserPromptSubmit", None)) + &line(&ev(200, "PermissionRequest", None))).unwrap();
        assert!(log.refresh(Some(&d), std::slice::from_ref(&id)));
        assert_eq!(log.get(&id, "s1").map(|s| (s.wait, s.since_ms)), Some((Some(Wait::Approval), 200)));
        assert!(!log.refresh(Some(&d), std::slice::from_ref(&id)), "nothing new");
        // half a line: waits for its newline
        let stop = line(&ev(300, "Stop", None));
        let (a, b) = stop.split_at(20);
        std::fs::OpenOptions::new().append(true).open(&p).unwrap().write_all(a.as_bytes()).unwrap();
        assert!(!log.refresh(Some(&d), std::slice::from_ref(&id)));
        assert_eq!(log.get(&id, "s1").unwrap().wait, Some(Wait::Approval));
        std::fs::OpenOptions::new().append(true).open(&p).unwrap().write_all((b.to_string() + "garbage\n").as_bytes()).unwrap();
        assert!(log.refresh(Some(&d), std::slice::from_ref(&id)));
        assert_eq!(log.get(&id, "s1").unwrap().wait, None);
        // rotation: a shorter new file is read from its start
        std::fs::write(&p, line(&ev(400, "Notification", Some("idle_prompt")))).unwrap();
        assert!(log.refresh(Some(&d), std::slice::from_ref(&id)));
        assert_eq!(log.get(&id, "s1").unwrap().wait, Some(Wait::Reply));
        // a big file the first time: only its end is read, the cut line is dropped
        let mut big = String::new();
        let mut t = 1000;
        while big.len() < (FIRST_READ as usize) * 2 {
            let mut e = ev(t, "Stop", None);
            e.session_id = format!("old{t}");
            big += &line(&e);
            t += 1;
        }
        big += &line(&ev(t, "PermissionRequest", None));
        std::fs::write(&p, &big).unwrap();
        let mut fresh = EventLog::default();
        assert!(fresh.refresh(Some(&d), std::slice::from_ref(&id)));
        assert_eq!(fresh.get(&id, "s1").unwrap().wait, Some(Wait::Approval));
        assert!(fresh.get(&id, "old1000").is_none(), "the start of a big file is not read");
        // an account that is gone is forgotten
        fresh.refresh(Some(&d), &[]);
        assert!(fresh.get(&id, "s1").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
