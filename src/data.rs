// Data for the TrayHawk window: sessions of the accounts (crate::accounts) and the step-by-step timeline of a session.
// Read only. Nothing is ever written to the .claude* folders and credential files are never read.
// Step descriptions summarise tool inputs safely (file names, search patterns, domains) and mask secrets.
pub use crate::accounts::Account;
use crate::i18n::{self, Key, Lang};
use crate::json::{parse, J};
use crate::watch::{classify, Change, Changes, Item, Watch};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RUNNING_S: i64 = 90;
pub const SESSION_DAYS: i64 = 3;
pub const ACTIVE_DAYS: i64 = 7;

// --- Time ---

/// A clock that can be fixed once, before its first use.
pub struct Clock(std::sync::OnceLock<Option<i64>>);

impl Clock {
    pub const fn new() -> Clock {
        Clock(std::sync::OnceLock::new())
    }
    /// Fixes the time; false when the clock was already used or fixed.
    pub fn set(&self, t: i64) -> bool {
        self.0.set(Some(t)).is_ok()
    }
    /// The fixed time, otherwise `env` (read once), otherwise the system time.
    pub fn get(&self, env: impl FnOnce() -> Option<i64>) -> i64 {
        if let Some(t) = self.0.get_or_init(env) {
            return *t;
        }
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    }
}

impl Default for Clock {
    fn default() -> Self {
        Clock::new()
    }
}

static CLOCK: Clock = Clock::new();

/// Current Unix time in seconds. The environment variable TRAYHAWK_NOW (Unix seconds) overrides it,
/// read once, so snapshots are deterministic; `set_now` (the demo frames) wins over both.
pub fn now() -> i64 {
    CLOCK.get(|| std::env::var("TRAYHAWK_NOW").ok().and_then(|v| v.trim().parse().ok()))
}

/// Fixes the time of this process; works only before the first `now()`.
pub fn set_now(t: i64) -> bool {
    CLOCK.set(t)
}

/// Change time in Unix seconds (0 when there is none).
pub fn unix_mtime(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn days_from_epoch(r: i64, m: i64, d: i64) -> i64 {
    let r = if m <= 2 { r - 1 } else { r };
    let era = r.div_euclid(400);
    let yoe = r - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Unix seconds from ISO 8601 ("2026-12-07T18:24:37.705Z" and "2026-11-18T09:05:51+02:00").
pub fn unix_from_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.parse().ok() };
    let (r, month, d, h, mi, sec) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let mut t = days_from_epoch(r, month, d) * 86400 + h * 3600 + mi * 60 + sec;
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    match b.get(i) {
        Some(b'Z') | None => {}
        Some(&z) if z == b'+' || z == b'-' => {
            let oh: i64 = s.get(i + 1..i + 3)?.parse().ok()?;
            let om: i64 = s.get(i + 4..i + 6)?.parse().ok()?;
            let off = oh * 3600 + om * 60;
            t -= if z == b'+' { off } else { -off };
        }
        _ => return None,
    }
    Some(t)
}

/// Local time (year, month, day, weekday with 0 = Sunday, hour, minute, second).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub weekday: u16,
    pub h: u16,
    pub m: u16,
    pub s: u16,
}

pub fn local_time(unix: i64) -> LocalTime {
    let st = crate::ffi::local_time_parts(unix.max(0) as u64);
    LocalTime { year: st.wYear, month: st.wMonth, day: st.wDay, weekday: st.wDayOfWeek, h: st.wHour, m: st.wMinute, s: st.wSecond }
}

pub fn hhmmss(c: LocalTime) -> String {
    format!("{:02}:{:02}:{:02}", c.h, c.m, c.s)
}

/// Session start: the time only for today, "yesterday <time>" for yesterday, otherwise "<weekday> <date> <time>"
/// (current language).
pub fn when(c: LocalTime, today: LocalTime, yesterday: LocalTime) -> String {
    i18n::when(i18n::lang(), c, today, yesterday)
}

pub fn day_and_time(c: LocalTime) -> String {
    i18n::day_and_time(i18n::lang(), c)
}

pub fn duration(s: i64) -> String {
    i18n::duration(i18n::lang(), s)
}

pub fn agent_count(n: usize) -> String {
    i18n::agent_count(i18n::lang(), n)
}

// --- Text ---

/// Collapses whitespace and shortens to n characters, appending "…".
pub fn shorten(t: &str, n: usize) -> String {
    let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > n {
        t.chars().take(n).collect::<String>() + "…"
    } else {
        t
    }
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn looks_like_secret(t: &str) -> bool {
    let n = t.len();
    const PREFIXES: [&str; 18] = [
        "sk-",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "npm_",
        "xox",
        "AKIA",
        "AIza",
        "eyJ",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "rk_test_",
        "whsec_",
    ];
    for p in PREFIXES {
        if t.starts_with(p) && n >= 12 {
            return true;
        }
    }
    if n >= 32 {
        // Exception: a readable slug (for example a task name like "alpha-report-draft-2026-12-07"):
        // at least three parts separated by - or _, none longer than 12 characters. Random keys have long unbroken parts.
        let parts: Vec<&str> = t.split(['-', '_']).collect();
        let slug = parts.len() >= 3 && parts.iter().all(|c| c.len() <= 12);
        return !slug;
    }
    false
}

/// A base64 run (token characters plus / and +) that looks like a key rather than a path or URL: at least 32 characters,
/// digits and both letter cases, not a URL (no "//", not right after a dot of a host name), no file extension after it,
/// and either a + or = padding, or a part longer than 12 characters (path parts are short words).
fn looks_like_base64_secret(w: &str, after_dot: bool, ext_after: bool, padded: bool) -> bool {
    if !w.contains(['/', '+']) || w.len() < 32 || w.contains("//") || after_dot || ext_after {
        return false;
    }
    let has = |f: fn(&char) -> bool| w.chars().any(|c| f(&c));
    if !(has(char::is_ascii_digit) && has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase)) {
        return false;
    }
    padded || w.contains('+') || w.split(['/', '+']).any(|p| p.len() > 12)
}

/// Masks the value after keys that always hold a secret (aws_secret_access_key=, AccountKey=, SharedAccessKey=).
fn mask_after_triggers(t: &str) -> String {
    const TRIGGERS: [&str; 3] = ["aws_secret_access_key", "accountkey", "sharedaccesskey"];
    // ASCII lowercase keeps byte positions, so indexes found in `lower` are valid in `t`.
    let lower = t.to_ascii_lowercase();
    let b = t.as_bytes();
    let mut out = String::with_capacity(t.len());
    let mut pos = 0;
    while let Some((at, len)) = TRIGGERS.iter().filter_map(|k| lower[pos..].find(k).map(|i| (pos + i, k.len()))).min() {
        let mut j = at + len;
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        if j < b.len() && matches!(b[j], b'=' | b':') {
            j += 1;
            while j < b.len() && matches!(b[j], b' ' | b'\t' | b'"' | b'\'') {
                j += 1;
            }
        } else {
            out.push_str(&t[pos..j]);
            pos = j;
            continue;
        }
        let mut end = j;
        while end < b.len() && !b[end].is_ascii_whitespace() && !matches!(b[end], b';' | b',' | b'"' | b'\'' | b'&') {
            end += 1;
        }
        out.push_str(&t[pos..j]);
        if end > j {
            out.push_str("•••");
        }
        pos = end;
    }
    out.push_str(&t[pos..]);
    out
}

/// Replaces strings that look like secrets (known key prefixes such as sk-, sk_live_, ghp_, github_pat_, AIza, eyJ,
/// unbroken runs of 32 characters and more, base64 keys with / and +, values of aws_secret_access_key=, AccountKey=,
/// SharedAccessKey=) with "•••".
pub fn mask(t: &str) -> String {
    let t = mask_after_triggers(t);
    let chars: Vec<char> = t.chars().collect();
    let wide = |c: char| is_token_char(c) || c == '/' || c == '+';
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    while i < chars.len() {
        if !wide(chars[i]) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && wide(chars[i]) {
            i += 1;
        }
        let w: String = chars[start..i].iter().collect();
        let after_dot = start > 0 && chars[start - 1] == '.';
        let ext_after = chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(|c| c.is_ascii_alphanumeric());
        let padded = chars.get(i) == Some(&'=');
        if looks_like_base64_secret(&w, after_dot, ext_after, padded) {
            out.push_str("•••");
            while i < chars.len() && chars[i] == '=' {
                i += 1;
            }
        } else {
            mask_parts(&w, &mut out);
        }
    }
    out
}

/// Masks the parts of a run split on / and + one by one.
fn mask_parts(t: &str, out: &mut String) {
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if !token.is_empty() {
            if looks_like_secret(token) {
                out.push_str("•••");
            } else {
                out.push_str(token);
            }
            token.clear();
        }
    };
    for c in t.chars() {
        if is_token_char(c) {
            token.push(c);
        } else {
            flush(&mut token, out);
            out.push(c);
        }
    }
    flush(&mut token, out);
}

/// File name of a path (works with both \ and /).
pub fn file_name(c: &str) -> &str {
    c.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or(c)
}

/// Domain of a URL.
pub fn domain(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, z)| z).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    host.split(':').next().unwrap_or("").to_lowercase()
}

/// Session title from the first message. With a title pattern (settings title_pattern, for example "Open the brief {file}"):
/// the text before {file} is searched for literally anywhere in the message and the file name after it, without extension, is the title.
/// Otherwise, or when the pattern does not match, the first 60 characters.
pub fn session_title(first: &str, pattern: Option<&str>) -> String {
    let prefix = pattern_prefix(pattern);
    if let Some(i) = prefix.and_then(|p| first.find(p).map(|i| i + p.len())) {
        let rest = &first[i..];
        let path =
            rest.split_whitespace().next().unwrap_or("").trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '\u{201E}' | '\u{201C}' | ',' | ')' | '('));
        let path = path.trim_end_matches('.');
        let name = file_name(path);
        let stem = name.rsplit_once('.').map(|(a, _)| a).filter(|a| !a.is_empty()).unwrap_or(name);
        if !stem.is_empty() {
            return mask(stem);
        }
    }
    shorten(&mask(first), 60)
}

/// Opening sentence of the summary Claude Code starts a continued session with after the context fills up.
pub const CONTINUATION_SENTENCE: &str = "This session is being continued from a previous conversation";

/// Whether the message is a continuation summary (isCompactSummary or text starting with the opening sentence), i.e. not a human message.
pub fn is_summary(o: &J, text: &str) -> bool {
    o.get("isCompactSummary").is_true() || text.trim_start().starts_with(CONTINUATION_SENTENCE)
}

/// Removes <name>…</name> blocks (system-reminder, analysis) and the bare tags of all others.
fn strip_tags(t: &str) -> String {
    let mut s = t.to_string();
    for tag in ["system-reminder", "analysis"] {
        let (a, z) = (format!("<{tag}>"), format!("</{tag}>"));
        while let Some(i) = s.find(&a) {
            let k = s[i..].find(&z).map(|j| i + j + z.len()).unwrap_or(s.len());
            s.replace_range(i..k, " ");
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for (i, c) in s.char_indices() {
        if c == '<' && s[i + 1..].starts_with(|d: char| d == '/' || d.is_ascii_alphabetic()) {
            in_tag = true;
            continue;
        }
        if in_tag {
            if c == '>' {
                in_tag = false;
                out.push(' ');
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Title of a continuation when the session has no human message yet: the continuation label plus the start of the summary without the opening sentences.
pub fn continuation_title(summary: &str) -> String {
    let mut t = summary.trim_start();
    if t.starts_with(CONTINUATION_SENTENCE) {
        // first paragraph ("… ran out of context. The summary below covers the earlier portion of the conversation.")
        t = t.find("\n\n").map(|i| &t[i..]).unwrap_or_else(|| t.find(". ").map(|i| &t[i + 1..]).unwrap_or(""));
    }
    let t = strip_tags(t);
    let t = t.find("Summary:").map(|i| &t[i + "Summary:".len()..]).unwrap_or(&t);
    // summary section headings ("1. Primary Request and Intent:") are not content
    let body: Vec<&str> =
        t.lines().map(|r| r.trim().trim_start_matches("- ").trim()).filter(|r| !r.is_empty() && (!r.ends_with(':') || r.chars().count() > 60)).collect();
    let lead = shorten(&mask(&body.join(" ")), 46);
    if lead.is_empty() {
        i18n::tr(Key::Continued).to_string()
    } else {
        mask(&i18n::trf(Key::TitleContinued, &[&lead]))
    }
}

// --- Timeline steps ---

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepKind {
    Prompt,
    Text,
    Thinking,
    Tool,
    Error,
    /// Written by the user in this window: the number of the message (crate::notes).
    Note(i64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub time: i64,
    pub kind: StepKind,
    /// Icon font glyph (Segoe Fluent Icons).
    pub icon: char,
    pub text: String,
    /// A "Reads: <image>" step: where to take the thumbnail from (None for other steps).
    pub image: Option<ImageRef>,
}

/// An image the AI read with the Read tool in a step.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageRef {
    /// `id` of the tool call (links the step to its result in the transcript).
    pub id: String,
    /// Full `file_path` (for the disk fallback when the result is not in the transcript); only the file name is shown.
    pub file: String,
    /// Transcript and byte position of the line holding the result with the base64 image (exactly what the AI saw).
    pub transcript: Option<(PathBuf, u64)>,
}

pub mod icons {
    pub const COMMAND: char = '\u{E756}';
    pub const READ: char = '\u{E8A5}';
    pub const WRITE: char = '\u{E78C}';
    pub const EDIT: char = '\u{E70F}';
    pub const SEARCH: char = '\u{E721}';
    pub const AGENT: char = '\u{E77B}';
    pub const WORKFLOW: char = '\u{E716}';
    pub const SKILL: char = '\u{E8F1}';
    pub const WEB: char = '\u{E774}';
    pub const RESULT: char = '\u{E73E}';
    pub const TOOL: char = '\u{E90F}';
    pub const TEXT: char = '\u{E8BD}';
    pub const THINKING: char = '\u{E82F}';
    pub const ERROR: char = '\u{E783}';
    /// An old reading.
    pub const CLOCK: char = '\u{E823}';
    pub const PROMPT: char = '\u{E8C3}';
    /// Gear of the settings button (the same code point in Segoe Fluent Icons and Segoe MDL2 Assets).
    pub const SETTINGS: char = '\u{E713}';
    pub const EXPAND: char = char_from(0xE70D);
    pub const COLLAPSE: char = char_from(0xE70E);
    const fn char_from(k: u32) -> char {
        match char::from_u32(k) {
            Some(c) => c,
            None => '?',
        }
    }
    pub const ACCOUNT: char = '\u{E77B}';

    /// Every glyph the window draws (Segoe Fluent Icons code points, which Segoe MDL2 Assets shares).
    pub const ALL: [char; 19] =
        [COMMAND, READ, WRITE, EDIT, SEARCH, AGENT, WORKFLOW, SKILL, WEB, RESULT, TOOL, TEXT, THINKING, ERROR, PROMPT, CLOCK, SETTINGS, EXPAND, COLLAPSE];

    /// Glyphs that Segoe MDL2 Assets (Windows 10) lacks, with the glyph to draw instead (checked by the test `icon_glyphs_exist`).
    pub const MDL2_REPLACEMENTS: &[(char, char)] = &[];

    /// The glyph to draw with the installed icon font: Segoe Fluent Icons keeps the code points, MDL2 may need a replacement.
    pub fn glyph(c: char, fluent: bool) -> char {
        if fluent {
            return c;
        }
        MDL2_REPLACEMENTS.iter().find(|(from, _)| *from == c).map_or(c, |&(_, to)| to)
    }
}

/// Safe summary of a tool call: description, file name, search pattern, domain; the full command only when there is no description, shortened.
/// In the current language.
pub fn describe_tool(name: &str, i: &J) -> (char, String) {
    describe_tool_in(i18n::lang(), name, i)
}

/// `describe_tool` in a given language.
pub fn describe_tool_in(lang: Lang, name: &str, i: &J) -> (char, String) {
    // Inputs are masked before they are shortened, so a cut cannot leave part of a key unmasked.
    let s = |k: &str| mask(i.get(k).s().unwrap_or(""));
    let file = |k: &str| file_name(&s(k)).to_string();
    let with = |key: Key, detail: &str| i18n::tf(lang, key, &[detail]);
    let command = || {
        let desc = s("description");
        let d = if !desc.trim().is_empty() { shorten(&desc, 200) } else { shorten(&s("command"), 110) };
        with(Key::StepCommand, &d)
    };
    let (ic, t) = match name {
        "Bash" | "PowerShell" => (icons::COMMAND, command()),
        "Read" => (icons::READ, with(Key::StepReads, &file("file_path"))),
        "Write" => (icons::WRITE, with(Key::StepWrites, &file("file_path"))),
        "Edit" | "MultiEdit" => (icons::EDIT, with(Key::StepEdits, &file("file_path"))),
        "NotebookEdit" => (icons::EDIT, with(Key::StepEdits, &file("notebook_path"))),
        "Grep" => (icons::SEARCH, with(Key::StepSearchesFiles, &shorten(&s("pattern"), 60))),
        "Glob" => (icons::SEARCH, with(Key::StepFindsFiles, &shorten(&s("pattern"), 80))),
        "Agent" | "Task" => (icons::AGENT, with(Key::StepStartsAgent, &shorten(&s("description"), 80))),
        "Workflow" => (icons::WORKFLOW, i18n::t(lang, Key::StepStartsWorkflow).into()),
        "Skill" => (icons::SKILL, with(Key::StepLoadsSkill, &shorten(&s("skill"), 60))),
        "WebSearch" => (icons::WEB, with(Key::StepWebSearch, &shorten(&s("query"), 80))),
        "WebFetch" => (icons::WEB, with(Key::StepReadsPage, &domain(&s("url")))),
        "StructuredOutput" => (icons::RESULT, i18n::t(lang, Key::StepReturnsResult).into()),
        "TodoWrite" => (icons::RESULT, i18n::t(lang, Key::StepUpdatesTodos).into()),
        "ToolSearch" => (icons::TOOL, i18n::t(lang, Key::StepLoadsTools).into()),
        _ => (icons::TOOL, with(Key::StepTool, &shorten(&mask(name), 60))),
    };
    (ic, mask(&t))
}

/// Text of the first user message (a string or the first text block that is not a system tag "<…>").
pub fn message_text(o: &J) -> Option<String> {
    // isMeta: Claude Code insertions (skill body "Base directory for this skill…"), not a human message
    if o.get("isMeta").is_true() {
        return None;
    }
    let c = o.get("message").get("content");
    if let Some(t) = c.s() {
        let t = t.trim();
        return (!t.is_empty() && !t.starts_with('<')).then(|| t.to_string());
    }
    for b in c.arr() {
        if b.get("type").s() == Some("text") {
            let t = b.get("text").s().unwrap_or("").trim();
            if !t.is_empty() && !t.starts_with('<') {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// Reading state of one transcript: whether the last step was "thinking" (repeated ones merge).
#[derive(Default)]
pub struct TranscriptState {
    thinking: bool,
    prompt_seen: bool,
    /// `tool_use_id`s of results with an image from the last line (the caller picks them up and assigns the line position).
    pub image_results: Vec<String>,
}

impl TranscriptState {
    /// The state in the middle of a transcript (crate::reader starts there).
    pub(crate) fn set(&mut self, thinking: bool, prompt_seen: bool) {
        (self.thinking, self.prompt_seen) = (thinking, prompt_seen);
    }
    pub(crate) fn thinking(&self) -> bool {
        self.thinking
    }
    pub(crate) fn prompt_seen(&self) -> bool {
        self.prompt_seen
    }
}

/// A long line with nothing but results of tools that show no step: neither an error nor an image. Most of a transcript is
/// such results, and to know that much they need not be parsed (quotes inside a text are escaped, so the names of the
/// fields are found only where they are fields).
fn is_plain_result(line: &str) -> bool {
    const LONG: usize = 2048;
    const HEAD: usize = 1000;
    if line.len() < LONG {
        return false;
    }
    let head = &line[..(HEAD..=HEAD + 3).find(|&i| line.is_char_boundary(i)).unwrap_or(0)];
    head.contains("\"type\":\"user\"")
        && line.contains("\"tool_result\"")
        && !line.contains("\"image\"")
        && (!line.contains("\"is_error\"") || line.split("\"is_error\"").skip(1).all(|after| after.starts_with(":false")))
}

/// Steps from one JSONL line. `agent` = agent transcript (an agent's prompt is not shown).
pub fn steps_from_line(line: &str, agent: bool, st: &mut TranscriptState) -> Vec<Step> {
    let mut out = Vec::new();
    st.image_results.clear();
    let r = line.trim();
    if r.is_empty() || !(r.contains("\"user\"") || r.contains("\"assistant\"")) {
        return out;
    }
    if (agent || st.prompt_seen) && is_plain_result(r) {
        return out;
    }
    let Some(o) = parse(r) else { return out };
    let time = o.get("timestamp").s().and_then(unix_from_iso).unwrap_or(0);
    let step = |kind, icon, text| Step { time, kind, icon, text, image: None };
    match o.get("type").s() {
        Some("assistant") => {
            for b in o.get("message").get("content").arr() {
                match b.get("type").s() {
                    Some("thinking") | Some("redacted_thinking") => {
                        if !st.thinking {
                            out.push(step(StepKind::Thinking, icons::THINKING, i18n::tr(Key::StepThinking).into()));
                            st.thinking = true;
                        }
                    }
                    Some("text") => {
                        st.thinking = false;
                        let t = b.get("text").s().unwrap_or("").trim();
                        // Claude Code writes this by itself when it resumes a session that was interrupted
                        let filler = t == "No response requested." && o.get("message").get("model").s() == Some("<synthetic>");
                        if !t.is_empty() && !filler {
                            out.push(step(StepKind::Text, icons::TEXT, mask(t)));
                        }
                    }
                    Some("tool_use") => {
                        st.thinking = false;
                        let name = b.get("name").s().unwrap_or("?");
                        let (icon, text) = describe_tool(name, b.get("input"));
                        let mut k = step(StepKind::Tool, icon, text);
                        let file = b.get("input").get("file_path").s().unwrap_or("");
                        if name == "Read" && crate::thumbnails::is_image(file) && !crate::thumbnails::is_secret_path(file) {
                            k.image = Some(ImageRef { id: b.get("id").s().unwrap_or("").to_string(), file: file.to_string(), transcript: None });
                        }
                        out.push(k);
                    }
                    _ => {}
                }
            }
        }
        Some("user") => {
            let c = o.get("message").get("content");
            if !agent && !st.prompt_seen {
                if let Some(t) = message_text(&o) {
                    st.prompt_seen = true;
                    out.push(step(StepKind::Prompt, icons::PROMPT, i18n::trf(Key::StepPrompt, &[&shorten(&mask(&t), 300)])));
                    return out;
                }
            }
            for b in c.arr() {
                if b.get("type").s() != Some("tool_result") {
                    continue;
                }
                if b.get("is_error").is_true() {
                    let t = match b.get("content") {
                        J::Str(s) => s.clone(),
                        J::Arr(v) => v.iter().filter_map(|x| x.get("text").s()).collect::<Vec<_>>().join(" "),
                        _ => String::new(),
                    };
                    out.push(step(StepKind::Error, icons::ERROR, i18n::trf(Key::StepError, &[&shorten(&mask(&t), 160)])));
                } else if b.get("content").arr().iter().any(|x| x.get("type").s() == Some("image")) {
                    if let Some(id) = b.get("tool_use_id").s() {
                        st.image_results.push(id.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

// --- Reading appended bytes ---

/// Remembers the position in a file; returns new whole lines and leaves a half-written last line for the next round.
#[derive(Default)]
pub struct LineReader {
    pub pos: u64,
    rest: Vec<u8>,
    /// An unfinished line grew over MAX_PARTIAL_LINE and was dropped: skip up to its newline.
    skip: bool,
    /// The last read failed though the file is there (another program held it): read again even without a new change.
    pub failed: bool,
}

pub const MAX_FIRST_READ: u64 = 24 * 1024 * 1024;
/// Longest unfinished last line kept in memory (a damaged file without newlines must not fill the memory).
pub const MAX_PARTIAL_LINE: usize = 64 * 1024 * 1024;

/// Unused memory a reader may keep between two rounds.
const MAX_KEPT_ROOM: usize = 64 * 1024;

impl LineReader {
    /// Goes on at this place of a file; `skip`: in the middle of a line that is not wanted.
    pub(crate) fn at(pos: u64, skip: bool) -> LineReader {
        LineReader { pos, skip, ..LineReader::default() }
    }

    /// Appends new bytes and returns whole lines.
    pub fn push(&mut self, fresh: &[u8]) -> Vec<String> {
        let end = self.rest.len() as u64 + fresh.len() as u64;
        self.push_with_pos(fresh, end).into_iter().map(|(_, r)| r).collect()
    }

    /// Like `push`, but also gives each line's byte position in the file. `end` = position after the last byte of `fresh`.
    fn push_with_pos(&mut self, fresh: &[u8], end: u64) -> Vec<(u64, String)> {
        self.push_capped(fresh, end, MAX_PARTIAL_LINE)
    }

    /// `push_with_pos` with the limit of the unfinished last line as a parameter (tests use a small one).
    fn push_capped(&mut self, mut fresh: &[u8], end: u64, cap: usize) -> Vec<(u64, String)> {
        if self.skip {
            let Some(i) = fresh.iter().position(|&b| b == b'\n') else { return Vec::new() };
            fresh = &fresh[i + 1..];
            self.skip = false;
        }
        self.rest.extend_from_slice(fresh);
        let start = end.saturating_sub(self.rest.len() as u64);
        let Some(last) = self.rest.iter().rposition(|&b| b == b'\n') else {
            self.drop_if_over(cap);
            return Vec::new();
        };
        let whole: Vec<u8> = self.rest.drain(..=last).collect();
        self.drop_if_over(cap);
        // the first read can be 24 MB, and every open transcript keeps its reader
        if self.rest.capacity() > 2 * self.rest.len() + MAX_KEPT_ROOM {
            self.rest.shrink_to_fit();
        }
        let mut out = Vec::new();
        let mut from = 0usize;
        for (i, &b) in whole.iter().enumerate() {
            if b == b'\n' {
                let r = String::from_utf8_lossy(&whole[from..i]);
                let r = r.trim_end_matches('\r');
                if !r.is_empty() {
                    out.push((start + from as u64, r.to_string()));
                }
                from = i + 1;
            }
        }
        out
    }

    fn drop_if_over(&mut self, cap: usize) {
        if self.rest.len() > cap {
            self.rest = Vec::new();
            self.skip = true;
        }
    }

    /// Reads what was appended. Returns (file was truncated, new lines). After truncation it reads from the start.
    pub fn read(&mut self, path: &Path) -> (bool, Vec<String>) {
        let (s, r) = self.read_with_pos(path);
        (s, r.into_iter().map(|(_, r)| r).collect())
    }

    /// Like `read`, but also gives each line's byte position in the file (a thumbnail remembers it instead of the base64).
    pub fn read_with_pos(&mut self, path: &Path) -> (bool, Vec<(u64, String)>) {
        // length first (cheap); the file is opened only when it changed
        let len = match std::fs::metadata(path) {
            Ok(m) => m.len(),
            Err(e) => {
                self.failed = e.kind() != std::io::ErrorKind::NotFound;
                return (false, Vec::new());
            }
        };
        self.failed = false;
        if len == self.pos {
            return (false, Vec::new());
        }
        let Ok(mut f) = std::fs::File::open(path) else {
            self.failed = true;
            return (false, Vec::new());
        };
        let mut truncated = false;
        if len < self.pos {
            truncated = true;
            self.pos = 0;
            self.rest.clear();
            self.skip = false;
        }
        if len == self.pos {
            return (truncated, Vec::new());
        }
        let mut drop_first = false;
        if self.pos == 0 && len > MAX_FIRST_READ {
            // huge transcript: only the last part, the first (incomplete) line dropped
            self.pos = len - MAX_FIRST_READ;
            drop_first = true;
        }
        if f.seek(SeekFrom::Start(self.pos)).is_err() {
            return (truncated, Vec::new());
        }
        let mut buf = Vec::with_capacity((len - self.pos) as usize);
        let n = f.take(len - self.pos).read_to_end(&mut buf).unwrap_or(0);
        self.pos += n as u64;
        if drop_first {
            if let Some(i) = buf.iter().position(|&b| b == b'\n') {
                buf.drain(..=i);
            } else {
                buf.clear();
            }
        }
        let end = self.pos;
        (truncated, self.push_with_pos(&buf[..buf.len().min(n)], end))
    }
}

// --- Months and amounts ---

/// Month key ("2026-12").
pub fn month_key(c: LocalTime) -> String {
    format!("{:04}-{:02}", c.year, c.month)
}

/// Amount with the decimal mark of the current language, for example "12.34" or "12,34".
pub fn format_usd(usd: f32) -> String {
    i18n::decimal(i18n::lang(), usd as f64, 2)
}

// --- Sessions ---

#[derive(Clone, Debug)]
pub struct Session {
    pub path: PathBuf,
    pub account: usize,
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub agents: Vec<PathBuf>,
}

impl Session {
    pub fn is_running(&self, t: i64) -> bool {
        running_at(self.end, t)
    }
    pub fn duration(&self, t: i64) -> i64 {
        if self.is_running(t) {
            t - self.start
        } else {
            self.end - self.start
        }
    }
}

pub fn running_at(last_change: i64, t: i64) -> bool {
    t - last_change <= RUNNING_S
}

/// Agent transcripts of a session: <id>\subagents\**\agent-*.jsonl and <id>\workflows\**\agent-*.jsonl.
pub fn agent_transcripts(session: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = agent_files(&session.with_extension("")).into_iter().map(|(p, _, _)| p).collect();
    v.sort();
    v
}

/// Agent transcripts below a session folder with their change time and length, taken from the directory listing: asking
/// each file for them would open it, which costs far more.
pub fn agent_files(session_dir: &Path) -> Vec<(PathBuf, i64, u64)> {
    fn walk(d: &Path, v: &mut Vec<(PathBuf, i64, u64)>, depth: u32) {
        if depth > 6 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                walk(&e.path(), v, depth + 1);
            } else {
                let n = e.file_name();
                let n = n.to_string_lossy();
                if n.starts_with("agent-") && n.ends_with(".jsonl") {
                    v.push((e.path(), unix_mtime(&meta), meta.len()));
                }
            }
        }
    }
    let mut v = Vec::new();
    for sub in ["subagents", "workflows"] {
        walk(&session_dir.join(sub), &mut v, 0);
    }
    v
}

/// Agent label: description from <name>.meta.json, otherwise "agent " plus the start of the id.
pub fn agent_label(transcript: &Path) -> String {
    let meta = transcript.with_extension("meta.json");
    if let Some(d) = std::fs::read_to_string(&meta).ok().and_then(|t| parse(&t)).and_then(|o| o.get("description").s().map(|s| s.to_string())) {
        if !d.trim().is_empty() {
            return shorten(&mask(&d), 40);
        }
    }
    let stem = transcript.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let id = stem.trim_start_matches("agent-");
    i18n::trf(Key::AgentFallback, &[&id.chars().take(7).collect::<String>()])
}

/// At most this many bytes from the start of a transcript are read when looking for the title.
pub const HEADER_BYTES: u64 = 4 * 1024 * 1024;

/// Title and start from the transcript header (reads at most the first 4 MB). A continuation summary is not a human message:
/// the title is the first real message after it; until it arrives, the continuation label plus the start of the summary.
pub fn session_header(path: &Path, pattern: Option<&str>) -> (Option<String>, Option<i64>) {
    let (title, start, _, _) = session_opening(path, pattern);
    (title, start)
}

/// The fixed beginning of the title pattern, None without one.
fn pattern_prefix(pattern: Option<&str>) -> Option<&str> {
    pattern.map(|p| p.split_once("{file}").map(|(a, _)| a).unwrap_or(p)).filter(|p| !p.trim().is_empty())
}

/// Whether a program wrote this first message, not a person in the Claude app, in an editor or in a terminal.
fn is_scripted(o: &J) -> bool {
    o.get("entrypoint").s().is_some_and(|e| e.starts_with("sdk")) || (o.get("promptSource").s() == Some("sdk") && matches!(o.get("origin"), J::Null))
}

/// session_header, the start of the first human message as it was written (for the search), and whether the session stands
/// aside: with a title pattern in the settings the list shows the tasks it names and what the user began himself; other
/// sessions of scripts (tests, one question and out) are only found by the search. Stops at that message.
#[allow(clippy::type_complexity)]
fn session_opening(path: &Path, pattern: Option<&str>) -> (Option<String>, Option<i64>, Option<String>, bool) {
    let prefix = pattern_prefix(pattern);
    use std::io::BufRead;
    let Ok(f) = std::fs::File::open(path) else { return (None, None, None, false) };
    let mut start = None;
    let mut continuation = None;
    for r in std::io::BufReader::with_capacity(64 * 1024, f.take(HEADER_BYTES)).split(b'\n') {
        let Ok(r) = r else { break };
        let Ok(r) = std::str::from_utf8(&r) else { continue };
        if r.len() > 512 * 1024 && !r.contains("\"user\"") {
            continue;
        }
        if start.is_none() && r.contains("\"timestamp\"") {
            start = parse(r).and_then(|o| o.get("timestamp").s().and_then(unix_from_iso));
        }
        if r.contains("\"user\"") {
            if let Some(o) = parse(r) {
                if o.get("type").s() == Some("user") {
                    if let Some(t) = message_text(&o) {
                        let time = start.or_else(|| o.get("timestamp").s().and_then(unix_from_iso));
                        if is_summary(&o, &t) {
                            if continuation.is_none() {
                                continuation = Some(continuation_title(&t));
                                start = time;
                            }
                            continue;
                        }
                        let first = shorten(&mask(&t), FIRST_MESSAGE);
                        let aside = continuation.is_none() && prefix.is_some_and(|p| !t.contains(p)) && is_scripted(&o);
                        return (Some(session_title(&t, pattern)), time, Some(first), aside);
                    }
                }
            }
        }
    }
    let aside = continuation.is_none() && prefix.is_some();
    (continuation, start, None, aside)
}

/// How much of the first message a search by name looks through (characters).
const FIRST_MESSAGE: usize = 300;
/// The name given to a session is written again and again; the last one is looked for in this much of the end.
const NAME_TAIL: u64 = 1024 * 1024;

/// What a session can be found by besides its title in the list, and the title and start for one that is not in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opening {
    pub title: Option<String>,
    pub start: Option<i64>,
    /// The name given to the session in Claude Code (/rename), then the start of its first message.
    pub others: Vec<String>,
}

pub fn read_opening(path: &Path, pattern: Option<&str>) -> Opening {
    let (title, start, first, _) = session_opening(path, pattern);
    let others = given_name(path).into_iter().chain(first).collect();
    Opening { title, start, others }
}

/// The last {"type":"custom-title","customTitle":"…"} near the end of a transcript.
fn given_name(path: &Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(NAME_TAIL))).ok()?;
    let mut buf = Vec::new();
    f.take(NAME_TAIL).read_to_end(&mut buf).ok()?;
    let needle = b"\"custom-title\"";
    buf.rsplit(|&b| b == b'\n').filter(|l| l.len() < 16 * 1024 && l.windows(needle.len()).any(|w| w == needle)).find_map(|l| {
        let o = parse(std::str::from_utf8(l).ok()?)?;
        let name = o.get("customTitle").s().filter(|_| o.get("type").s() == Some("custom-title"))?;
        Some(shorten(&mask(name), 120)).filter(|n| !n.is_empty())
    })
}

/// Whether the title must be read again later: it is missing, or it is only the continuation title and the transcript is still under 4 MB
/// (a real human message may come after the summary).
pub fn title_is_provisional(title: &Option<String>, len: u64) -> bool {
    match title {
        None => true,
        Some(n) => i18n::is_continued_title(n) && len < HEADER_BYTES,
    }
}

/// Scanner memory: title and start are read from the file only once, the folders are listed only now and then.
#[derive(Default)]
pub struct Scanner {
    #[allow(clippy::type_complexity)]
    headers: HashMap<PathBuf, (Option<String>, Option<i64>, u64, i64, bool)>,
    /// Sessions of the last round that stand aside (session_opening).
    asides: Vec<Session>,
    agents: HashMap<PathBuf, SessionAgents>,
    folders: HashMap<PathBuf, Folder>,
    changed: Changed,
    title_pattern: Option<String>,
    /// Every transcript of the last ACTIVE_DAYS as the last round saw it.
    recent: Vec<Recent>,
}

/// A transcript of the last ACTIVE_DAYS: the search by name also finds those too old for the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    pub path: PathBuf,
    pub account: usize,
    pub end: i64,
    pub len: u64,
    pub listed: bool,
}

/// Transcripts that changed since the previous round.
#[derive(Default)]
struct Changed {
    files: HashSet<PathBuf>,
    /// Account folders where anything may have changed.
    unknown: Vec<PathBuf>,
}

/// Memory of one session's agent transcripts with their change times.
#[derive(Default)]
struct SessionAgents {
    files: BTreeMap<PathBuf, i64>,
    end: i64,
    /// None: the folders have to be walked (again).
    walked_at: Option<i64>,
}

/// Fresh session: changed within the last hour.
const FRESH_S: i64 = 3600;
/// With a watch the folders are still listed this often, in case it missed something: the projects and the agents of
/// fresh sessions, the agents of the others.
const LIST_S: i64 = 60;
const LIST_IDLE_S: i64 = 600;
/// Without a watch (a network folder) the projects are listed every round, the agents this often.
const WALK_S: i64 = 5;
const WALK_IDLE_S: i64 = 120;
/// Listings after lost changes are at least this far apart. As often the main transcript and the newest agent of a fresh
/// session are asked themselves: Windows may not report writes of a program that keeps its file open.
const LOST_S: i64 = 5;

impl SessionAgents {
    fn refresh(&mut self, session: &Path, session_mtime: i64, t: i64, watched: bool) {
        let fresh = t - session_mtime.max(self.end) <= FRESH_S;
        let every = match (watched, fresh) {
            (true, true) => LIST_S,
            (true, false) => LIST_IDLE_S,
            (false, true) => WALK_S,
            (false, false) => WALK_IDLE_S,
        };
        if self.walked_at.is_none_or(|l| !(0..every).contains(&(t - l))) {
            let before = std::mem::take(&mut self.files);
            self.files = agent_files(&session.with_extension(""))
                .into_iter()
                .map(|(p, m, _)| {
                    let m = if before.get(&p).is_some_and(|b| *b > m) { std::fs::metadata(&p).map_or(m, |x| unix_mtime(&x)) } else { m };
                    (p, m)
                })
                .collect();
            self.walked_at = Some(t);
            self.set_end();
        }
    }

    fn set_end(&mut self) {
        self.end = self.files.values().copied().max().unwrap_or(0);
    }
}

/// What is known of one account folder: its main transcripts of the last days, kept up to date by a watch.
#[derive(Default)]
struct Folder {
    watch: Watch,
    listed_at: Option<i64>,
    /// Changes were lost since the last listing.
    lost: bool,
    /// The watch could not say what changed: the agents of sessions that rest have to be looked up again too, for all of
    /// them together at most every LIST_S.
    missed: bool,
    walked_all_at: i64,
    asked_at: i64,
    /// Listed project folders (one without a new file for 14 days is left out).
    projects: HashSet<PathBuf>,
    /// Main transcript to its change time and length.
    mains: BTreeMap<PathBuf, (i64, u64)>,
}

impl Folder {
    fn update(&mut self, account: &Path, t: i64, agents: &mut HashMap<PathBuf, SessionAgents>, changed: &mut Changed) {
        let root = account.join("projects");
        let mut lost = false;
        let listing_due = |s: &Self| s.listed_at.is_none_or(|l| !(0..LIST_S).contains(&(t - l)));
        if listing_due(self) {
            self.watch.check_place();
        }
        match self.watch.poll(account, t) {
            Changes::Known(v) => {
                for c in v {
                    lost |= !self.apply(&root, &c, t, agents, changed);
                }
            }
            Changes::Unknown => {
                lost = true;
                self.missed = true;
            }
        }
        self.lost |= lost;
        let watched = self.watch.is_on();
        let gap = if watched { LOST_S } else { 1 };
        let due = listing_due(self) || (self.lost && self.listed_at.is_none_or(|l| t - l >= gap));
        if due {
            let all = self.missed && watched && !(0..LIST_S).contains(&(t - self.walked_all_at));
            if all {
                self.missed = false;
                self.walked_all_at = t;
            }
            if (self.lost || all) && watched {
                // the agents may have changed too, first of all those of fresh sessions
                for (p, a) in agents.iter_mut().filter(|(p, _)| p.starts_with(account)) {
                    if all || t - self.mains.get(p).map_or(0, |x| x.0).max(a.end) <= FRESH_S {
                        a.walked_at = None;
                    }
                }
            }
            self.listed_at = Some(t);
            self.lost = !self.list(&root, t);
        }
        if lost || due {
            changed.unknown.push(account.to_path_buf());
        }
        if watched && !(0..LOST_S).contains(&(t - self.asked_at)) {
            self.asked_at = t;
            self.ask_fresh(t, agents, changed);
        }
    }

    /// Asks the main transcript and the newest agent of every fresh session whether they changed without a report.
    fn ask_fresh(&mut self, t: i64, agents: &mut HashMap<PathBuf, SessionAgents>, changed: &mut Changed) {
        for (path, known) in self.mains.iter_mut() {
            let mut agents = agents.get_mut(path);
            if t - agents.as_ref().map_or(0, |a| a.end).max(known.0) > FRESH_S {
                continue;
            }
            if let Some(now) = std::fs::metadata(path).ok().map(|m| (unix_mtime(&m), m.len())).filter(|now| now != known) {
                *known = now;
                changed.files.insert(path.clone());
            }
            let Some(a) = agents.as_mut() else { continue };
            let Some((file, known)) = a.files.iter_mut().max_by_key(|(_, m)| **m) else { continue };
            if let Some(now) = std::fs::metadata(file).ok().map(|m| unix_mtime(&m)).filter(|now| now != known) {
                *known = now;
                changed.files.insert(file.clone());
                a.set_end();
            }
        }
    }

    /// Lists every project; false when a folder could not be read (it is tried again soon).
    fn list(&mut self, root: &Path, t: i64) -> bool {
        self.projects.clear();
        let before = std::mem::take(&mut self.mains);
        let Ok(rd) = std::fs::read_dir(root) else { return !root.exists() };
        let mut ok = true;
        for p in rd.flatten() {
            if p.file_type().is_ok_and(|f| f.is_dir()) {
                ok &= self.list_project(&p.path(), p.metadata().map_or(t, |m| unix_mtime(&m)), t);
            }
        }
        // a listing can lag behind a file that is being written: only the file itself knows
        for (p, known) in self.mains.iter_mut() {
            if before.get(p).is_some_and(|b| b.0 > known.0) {
                if let Ok(m) = std::fs::metadata(p) {
                    *known = (unix_mtime(&m), m.len());
                }
            }
        }
        ok
    }

    fn list_project(&mut self, project: &Path, dir_mtime: i64, t: i64) -> bool {
        // a project folder where no new file appeared for 14 days holds no session from the last 7 days (sessions do not run for weeks)
        if t - dir_mtime > 2 * ACTIVE_DAYS * 86400 {
            return true;
        }
        let Ok(files) = std::fs::read_dir(project) else { return !project.exists() };
        self.projects.insert(project.to_path_buf());
        for s in files.flatten() {
            let path = s.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            // time and length from the directory entry (Windows gives them without another call)
            if let Ok(m) = s.metadata() {
                self.keep(path, &m, t);
            }
        }
        true
    }

    fn keep(&mut self, path: PathBuf, m: &std::fs::Metadata, t: i64) {
        if m.is_file() && t - unix_mtime(m) <= ACTIVE_DAYS * 86400 {
            self.mains.insert(path, (unix_mtime(m), m.len()));
        }
    }

    /// Takes over one change; false when only a new listing can tell what it means.
    fn apply(&mut self, root: &Path, c: &Change, t: i64, agents: &mut HashMap<PathBuf, SessionAgents>, changed: &mut Changed) -> bool {
        match classify(root, c) {
            Item::Main(p) => {
                let project = p.parent().unwrap_or(root).to_path_buf();
                if !self.projects.contains(&project) {
                    // a new session in a project left out so far (or the project under a short name)
                    return !c.entry || (!project.to_string_lossy().contains('~') && self.list_project(&project, t, t));
                }
                match std::fs::metadata(&p) {
                    Ok(m) => self.keep(p.clone(), &m, t),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        self.mains.remove(&p);
                    }
                    // held by another program for a moment: the next listing asks again
                    Err(_) => return false,
                }
                changed.files.insert(p);
            }
            Item::Agent { file, session } => {
                if let Some(a) = agents.get_mut(&session) {
                    match std::fs::metadata(&file) {
                        Ok(m) => a.files.insert(file.clone(), unix_mtime(&m)),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => a.files.remove(&file),
                        Err(_) => return false,
                    };
                    a.set_end();
                }
                changed.files.insert(file);
            }
            Item::SessionFolder(session) => {
                if let Some(a) = agents.get_mut(&session) {
                    a.walked_at = None;
                }
            }
            Item::Other => {}
            Item::Unclear => return false,
        }
        true
    }
}

impl Scanner {
    /// Title pattern from the settings; a change forgets the titles read so far.
    pub fn set_title_pattern(&mut self, pattern: Option<&str>) {
        if self.title_pattern.as_deref() != pattern {
            self.title_pattern = pattern.map(str::to_string);
            self.headers.clear();
        }
    }

    /// Sessions of scripts left out of the list: the search still finds them.
    pub fn asides(&self) -> &[Session] {
        &self.asides
    }

    pub fn recent(&self) -> &[Recent] {
        &self.recent
    }

    pub fn title_pattern(&self) -> Option<&str> {
        self.title_pattern.as_deref()
    }

    /// Whether a transcript may have changed in the last round (false: surely not, there is no need to open it).
    pub fn may_have_changed(&self, transcript: &Path) -> bool {
        self.changed.files.contains(transcript) || self.any_change(transcript)
    }

    /// The transcripts of this session that changed in the last round.
    pub fn changed_in(&self, session: &Path) -> Vec<PathBuf> {
        let folder = session.with_extension("");
        self.changed.files.iter().filter(|f| f.as_path() == session || f.starts_with(&folder)).cloned().collect()
    }

    /// The agent transcripts of a listed session with their change times.
    pub fn agent_times(&self, session: &Path) -> Option<Vec<(PathBuf, i64)>> {
        let known = self.agents.get(session).filter(|a| a.walked_at.is_some())?;
        Some(known.files.iter().map(|(p, m)| (p.clone(), *m)).collect())
    }

    /// Whether anything at all may have changed in the last round in the account folder of this transcript.
    pub fn any_change(&self, transcript: &Path) -> bool {
        self.changed.unknown.iter().any(|d| transcript.starts_with(d)) || !self.folders.keys().any(|d| transcript.starts_with(d))
    }

    /// Sessions from the last 3 days and the time of the last session of each account (to collapse idle ones).
    pub fn sessions(&mut self, accounts: &[Account], t: i64) -> (Vec<Session>, Vec<Option<i64>>) {
        let mut out = Vec::new();
        let mut last_activity = vec![None; accounts.len()];
        self.changed = Changed::default();
        self.asides.clear();
        self.recent.clear();
        self.folders.retain(|d, _| accounts.iter().any(|u| &u.dir == d));
        for (ui, u) in accounts.iter().enumerate() {
            let folder = self.folders.entry(u.dir.clone()).or_default();
            folder.update(&u.dir, t, &mut self.agents, &mut self.changed);
            for (path, &(m, len)) in &folder.mains {
                if t - m > ACTIVE_DAYS * 86400 {
                    continue;
                }
                let ag = self.agents.entry(path.clone()).or_default();
                ag.refresh(path, m, t, folder.watch.is_on());
                let end = ag.end.max(m);
                let listed = t - end <= SESSION_DAYS * 86400;
                self.recent.push(Recent { path: path.clone(), account: ui, end, len, listed });
                if !listed {
                    // older than the list: still keeps the account among the active ones (its header is not read)
                    last_activity[ui] = Some(last_activity[ui].unwrap_or(0).max(end));
                    continue;
                }
                let h = self.headers.entry(path.clone()).or_insert((None, None, u64::MAX, 0, false));
                // title: read again on each length change while missing; the continuation title at most once per 15 s (reads up to 4 MB)
                if h.2 != len && title_is_provisional(&h.0, h.2) && (h.0.is_none() || t - h.3 >= 15) {
                    let (n, z, _, aside) = session_opening(path, self.title_pattern.as_deref());
                    *h = (n, z, len, t, aside);
                }
                // no human message (only a local command, for example a limit check via /usage) and not running: not real work
                // (it never moves the account up, not even while it runs: a periodic /usage check is no activity;
                // a running one stays in the session list)
                if h.0.is_none() {
                    if !running_at(end, t) {
                        continue;
                    }
                } else if !h.4 {
                    last_activity[ui] = Some(last_activity[ui].unwrap_or(0).max(end));
                }
                let start = h.1.unwrap_or(m).min(end);
                let title = h.0.clone().unwrap_or_else(|| no_prompt().into());
                let list = if h.4 { &mut self.asides } else { &mut out };
                list.push(Session { path: path.clone(), account: ui, title, start, end, agents: ag.files.keys().cloned().collect() });
            }
        }
        // running first, then by start, newest first
        out.sort_by(|a, b| b.is_running(t).cmp(&a.is_running(t)).then(b.start.cmp(&a.start)));
        (out, last_activity)
    }
}

// --- Notifications ---

/// Session the window selects when none is selected: a running one, otherwise the newest of an account with auto_select;
/// when no such account has a session, the first session of the list.
pub fn default_session(sessions: &[Session], accounts: &[Account], t: i64) -> Option<PathBuf> {
    let allowed = |r: &&Session| accounts.get(r.account).is_some_and(|u| u.auto_select);
    sessions
        .iter()
        .filter(allowed)
        .find(|r| r.is_running(t))
        .or_else(|| sessions.iter().filter(allowed).max_by_key(|r| r.end))
        .or(sessions.first())
        .map(|r| r.path.clone())
}

/// Watches sessions between rounds: a new running session (selected on an auto_select account, announced on a watched one)
/// and the end of a session on a watched account.
#[derive(Default)]
pub struct Watcher {
    known: std::collections::HashSet<PathBuf>,
    running: std::collections::HashSet<PathBuf>,
    first: bool,
    pending: Vec<(PathBuf, i64)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Events {
    /// Session the window should select by itself.
    pub select: Option<PathBuf>,
    /// Bubble texts (started and finished notices).
    pub messages: Vec<String>,
}

/// Title of a session without any human message (current language).
pub fn no_prompt() -> &'static str {
    i18n::tr(Key::TitleNoPrompt)
}

impl Watcher {
    pub fn step(&mut self, sessions: &[Session], accounts: &[Account], t: i64) -> Events {
        self.step_with(sessions, accounts, t, crate::config::Notifications::default())
    }

    /// Like step; balloons of a kind that is off in the settings ("notifications") are dropped.
    pub fn step_with(&mut self, sessions: &[Session], accounts: &[Account], t: i64, n: crate::config::Notifications) -> Events {
        let mut ev = Events::default();
        let running: std::collections::HashSet<PathBuf> = sessions.iter().filter(|r| r.is_running(t)).map(|r| r.path.clone()).collect();
        if !self.first {
            // at window start announce nothing, only remember what already exists
            self.known = sessions.iter().map(|r| r.path.clone()).collect();
            self.running = running;
            self.first = true;
            return ev;
        }
        for sess in sessions {
            let Some(u) = accounts.get(sess.account) else { continue };
            if !self.known.contains(&sess.path) && sess.is_running(t) {
                if n.started && u.watch {
                    self.pending.push((sess.path.clone(), t));
                }
                if u.auto_select {
                    ev.select = Some(sess.path.clone());
                }
            }
            if n.finished && u.watch && self.running.contains(&sess.path) && !sess.is_running(t) {
                ev.messages.push(i18n::trf(Key::BalloonFinished, &[&accounts[sess.account].name, &sess.title, &duration(sess.duration(t))]));
            }
        }
        self.known.extend(sessions.iter().map(|r| r.path.clone()));
        self.running = running;
        // a session title often appears in the file only after a moment: the bubble waits for it at most 15 s
        let mut keep = Vec::new();
        for (c, from) in std::mem::take(&mut self.pending) {
            match sessions.iter().find(|r| r.path == c) {
                Some(sess) if !i18n::is_no_prompt_title(&sess.title) || t - from >= 15 => {
                    ev.messages.push(i18n::trf(Key::BalloonStarted, &[&accounts[sess.account].name, &sess.title]))
                }
                Some(_) => keep.push((c, from)),
                None => {}
            }
        }
        self.pending = keep;
        ev
    }
}

// --- Timeline of the selected session ---

#[derive(Clone, Debug)]
pub struct Row {
    pub step: Step,
    /// Agent label; None = main session.
    pub agent: Option<Arc<str>>,
    seq: u64,
    /// Line breaks in the text, so that a long timeline is laid out without reading its texts.
    breaks: u32,
}

impl Row {
    pub(crate) fn new(step: Step, agent: Option<Arc<str>>) -> Row {
        let breaks = step.text.bytes().filter(|&b| b == b'\n').count() as u32;
        Row { step, agent, seq: 0, breaks }
    }
    pub fn breaks(&self) -> i32 {
        self.breaks as i32
    }
    /// A row for tests.
    #[cfg(test)]
    pub fn sample(step: Step, agent: Option<&str>) -> Row {
        Row::new(step, agent.map(Into::into))
    }
    /// Stable sequence number of the row (not changed by reordering or trimming the start); the window's scroll anchor.
    pub fn seq(&self) -> u64 {
        self.seq
    }
}

struct Source {
    path: PathBuf,
    agent: Option<Arc<str>>,
    reader: LineReader,
    state: TranscriptState,
}

pub const MAX_ROWS: usize = 6000;

pub struct Timeline {
    pub path: PathBuf,
    pub rows: Vec<Row>,
    sources: Vec<Source>,
    loaded: bool,
    counter: u64,
    /// Incremented on every change (redraw, row height recompute).
    pub version: u64,
    /// Rows changed other than by appending at the end (all heights must be recomputed).
    pub reordered: bool,
    /// Steps that were assigned a transcript line with an image (the thumbnail source changed: recompute the row height).
    pub images_changed: Vec<ImageRef>,
    /// Rows added above the others since the window last took this number (then only their heights are new).
    pub prepended: usize,
    /// Memory of the rows given by `merge` (crate::reader::row_bytes).
    pub bytes: usize,
    /// The number of the topmost row given by `merge`.
    low: u64,
    /// The number of this timeline and its reader (None: read by `refresh`), whether older steps are still being read, and
    /// whether the oldest ones are left out.
    pub id: u64,
    pub reader: Option<Arc<std::sync::Mutex<crate::reader::Reader>>>,
    pub loading: bool,
    pub cut: bool,
    /// Messages written in the window that stand among the rows.
    pub notes: HashSet<i64>,
}

/// Rows get numbers from here up at the end and down at the start.
const MIDDLE: u64 = 1 << 40;

fn by_time(a: &Row, b: &Row) -> std::cmp::Ordering {
    a.step.time.cmp(&b.step.time).then(a.seq.cmp(&b.seq))
}

impl Timeline {
    pub fn new(path: &Path) -> Timeline {
        Timeline {
            path: path.to_path_buf(),
            rows: Vec::new(),
            sources: vec![Source { path: path.to_path_buf(), agent: None, reader: LineReader::default(), state: TranscriptState::default() }],
            loaded: false,
            counter: MIDDLE,
            version: 0,
            reordered: true,
            images_changed: Vec::new(),
            prepended: 0,
            bytes: 0,
            low: MIDDLE,
            id: 0,
            reader: None,
            loading: false,
            cut: false,
            notes: HashSet::new(),
        }
    }

    /// A timeline filled by a reading thread.
    pub fn with_reader(id: u64, reader: crate::reader::Reader, path: &Path) -> Timeline {
        Timeline { id, reader: Some(Arc::new(std::sync::Mutex::new(reader))), ..Timeline::new(path) }
    }

    /// Takes over what the reading thread found (crate::reader): older rows go above the others, new ones below them.
    /// Returns true on change.
    pub fn merge(&mut self, b: crate::reader::Batch) -> bool {
        if b.restart {
            self.rows.clear();
            self.notes.clear();
            (self.bytes, self.prepended, self.reordered) = (0, 0, true);
        }
        for (id, transcript, pos) in b.images {
            if let Some(o) = self.rows.iter_mut().rev().filter_map(|r| r.step.image.as_mut()).find(|o| o.id == id) {
                o.transcript = Some((transcript, pos));
                self.images_changed.push(o.clone());
            }
        }
        self.version += 1;
        let mut new = b.rows;
        let (Some(first), Some(last)) = (new.first().map(|r| r.step.time), new.last().map(|r| r.step.time)) else {
            return b.restart || !self.images_changed.is_empty();
        };
        self.bytes += new.iter().map(crate::reader::row_bytes).sum::<usize>();
        let in_order = self.rows.last().is_none_or(|r| r.step.time <= first);
        if !in_order && self.rows.first().is_some_and(|r| first <= r.step.time) {
            // older steps
            self.low -= new.len() as u64;
            new.iter_mut().zip(self.low..).for_each(|(r, seq)| r.seq = seq);
        } else {
            for r in &mut new {
                self.counter += 1;
                r.seq = self.counter;
            }
        }
        if in_order {
            self.rows.append(&mut new);
        } else if self.rows.first().is_some_and(|r| last <= r.step.time) {
            self.prepended += new.len();
            self.rows.splice(0..0, new);
        } else {
            // times that go back in a transcript, or an agent whose first steps come late
            self.rows.append(&mut new);
            self.rows.sort_by(by_time);
            self.reordered = true;
        }
        // a session that goes on for days while it is open
        if self.rows.len() > crate::reader::MAX_STEPS / 10 * 12 {
            self.rows.drain(..self.rows.len() - crate::reader::MAX_STEPS);
            self.bytes = self.rows.iter().map(crate::reader::row_bytes).sum();
            self.reordered = true;
        }
        true
    }

    /// Takes out the messages that are not there any more (`kept`: the numbers of those that are). True when there were some.
    pub fn drop_notes(&mut self, kept: &HashSet<i64>) -> bool {
        if self.notes.is_subset(kept) {
            return false;
        }
        self.rows.retain(|r| !matches!(r.step.kind, StepKind::Note(ms) if !kept.contains(&ms)));
        self.notes.retain(|ms| kept.contains(ms));
        self.bytes = self.rows.iter().map(crate::reader::row_bytes).sum();
        self.reordered = true;
        self.version += 1;
        true
    }

    /// Loads what was added in the session and in the agent transcripts. Returns true on change.
    pub fn refresh(&mut self, agents: &[PathBuf]) -> bool {
        self.refresh_changed(agents, &|_| true)
    }

    /// Like `refresh`, but a transcript that was read before is opened only when `may_have_changed` says so.
    pub fn refresh_changed(&mut self, agents: &[PathBuf], may_have_changed: &dyn Fn(&Path) -> bool) -> bool {
        let known: HashSet<&Path> = self.sources.iter().map(|s| s.path.as_path()).collect();
        let new: Vec<PathBuf> = agents.iter().filter(|a| !known.contains(a.as_path())).cloned().collect();
        // the first call reads everything
        let read_before = if self.loaded { self.sources.len() } else { 0 };
        self.loaded = true;
        for a in new {
            self.sources.push(Source { agent: Some(agent_label(&a).into()), path: a, reader: LineReader::default(), state: TranscriptState::default() });
        }
        let mut fresh: Vec<Row> = Vec::new();
        let mut any_truncated = false;
        let mut images = false;
        for si in 0..self.sources.len() {
            if si < read_before && !self.sources[si].reader.failed && !may_have_changed(&self.sources[si].path) {
                continue;
            }
            let (truncated, lines) = {
                let src = &mut self.sources[si];
                src.reader.read_with_pos(&src.path)
            };
            if truncated {
                any_truncated = true;
                let label = self.sources[si].agent.clone();
                self.rows.retain(|r| r.agent != label);
                self.sources[si].state = TranscriptState::default();
            }
            let src = &mut self.sources[si];
            for (pos, line) in lines {
                for st in steps_from_line(&line, src.agent.is_some(), &mut src.state) {
                    self.counter += 1;
                    fresh.push(Row { seq: self.counter, ..Row::new(st, src.agent.clone()) });
                }
                // result with an image: assign this transcript line to the "Reads" step with the same id (search from the end, new rows first)
                for id in std::mem::take(&mut src.state.image_results) {
                    let same = |rd: &&mut Row| rd.agent == src.agent && rd.step.image.as_ref().is_some_and(|o| o.id == id);
                    let target = match fresh.iter_mut().rev().find(same) {
                        Some(r) => Some(r),
                        None => self.rows.iter_mut().rev().take(MAX_ROWS).find(same),
                    };
                    if let Some(rd) = target {
                        if let Some(o) = rd.step.image.as_mut() {
                            o.transcript = Some((src.path.clone(), pos));
                            self.images_changed.push(o.clone());
                            images = true;
                        }
                    }
                }
            }
        }
        if fresh.is_empty() && !any_truncated {
            if images {
                self.version += 1;
            }
            return images;
        }
        let last = self.rows.last().map(|r| r.step.time).unwrap_or(i64::MIN);
        let at_end = fresh.iter().all(|r| r.step.time >= last);
        let orig_len = self.rows.len();
        self.rows.extend(fresh);
        if !at_end || any_truncated {
            self.rows.sort_by(by_time);
            self.reordered = true;
        } else {
            // new rows from several transcripts are sorted among themselves only; old heights stay valid
            self.rows[orig_len..].sort_by(by_time);
        }
        if self.rows.len() > MAX_ROWS {
            let excess = self.rows.len() - MAX_ROWS;
            self.rows.drain(..excess);
            self.reordered = true;
        }
        self.version += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_now_before_first_use() {
        // fixed before the first use: the set time wins over the environment and stays
        let c = Clock::new();
        assert!(c.set(1796670016));
        assert_eq!(c.get(|| Some(5)), 1796670016);
        assert!(!c.set(7));
        assert_eq!(c.get(|| None), 1796670016);
        // after the first use it cannot be set any more
        let c = Clock::new();
        assert_eq!(c.get(|| Some(42)), 42);
        assert!(!c.set(7));
        assert_eq!(c.get(|| None), 42);
        // without a fixed time: the system time
        let c = Clock::new();
        assert!(c.get(|| None) > 1_700_000_000);
    }

    #[test]
    fn icon_glyphs_exist() {
        // Windows 10 has only Segoe MDL2 Assets: every glyph (after the replacements) must exist in it
        if !crate::ffi::font_installed(crate::draw::ICON_FONT_FALLBACK) {
            eprintln!("Segoe MDL2 Assets is not installed here, glyph check skipped");
            return;
        }
        let mapped: Vec<char> = icons::ALL.iter().map(|&c| icons::glyph(c, false)).collect();
        let present = crate::draw::glyphs_present(crate::draw::ICON_FONT_FALLBACK, &mapped);
        for ((c, m), ok) in icons::ALL.iter().zip(&mapped).zip(&present) {
            assert!(ok, "glyph U+{:04X} (drawn as U+{:04X}) is missing in Segoe MDL2 Assets", *c as u32, *m as u32);
        }
        // the replacement table only holds glyphs that exist, and Fluent Icons is never remapped
        let targets: Vec<char> = icons::MDL2_REPLACEMENTS.iter().map(|&(_, to)| to).collect();
        assert!(crate::draw::glyphs_present(crate::draw::ICON_FONT_FALLBACK, &targets).iter().all(|&p| p));
        assert!(icons::ALL.iter().all(|&c| icons::glyph(c, true) == c));
        // a character that no icon font has is reported as missing (the check itself works)
        assert_eq!(crate::draw::glyphs_present(crate::draw::ICON_FONT_FALLBACK, &['\u{F8FF}']), vec![false]);
    }

    const SAMPLE: &str = include_str!("../tests/fixtures/sample.jsonl");

    fn steps(t: &str, agent: bool) -> Vec<Step> {
        let mut st = TranscriptState::default();
        t.lines().flat_map(|r| steps_from_line(r, agent, &mut st)).collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join("trayhawk").join(format!("test-{name}-{}", std::process::id()))
    }

    /// An account with sessions s1 and s2 in project p, s1 with one agent.
    fn small_account(name: &str) -> (PathBuf, Vec<Account>, PathBuf, PathBuf) {
        let root = temp_dir(name);
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join(".claude").join("projects").join("p");
        let (main, agent) = (project.join("s1.jsonl"), project.join("s1").join("subagents").join("agent-a.jsonl"));
        std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
        let user = r#"{"type":"user","timestamp":"2026-12-07T18:24:32.909Z","message":{"role":"user","content":"Build the report"}}"#;
        for p in [&main, &agent, &project.join("s2.jsonl")] {
            std::fs::write(p, format!("{user}\n")).unwrap();
        }
        let accounts = crate::accounts::find_accounts(Some(&root), None, &Default::default(), &mut Default::default());
        assert_eq!(accounts.len(), 1);
        (root, accounts, main, agent)
    }

    /// Rounds at time `t` until `ok` (Windows may report a change a moment later).
    fn rounds_until(sc: &mut Scanner, accounts: &[Account], t: i64, ok: impl Fn(&[Session], &Scanner) -> bool) {
        let start = std::time::Instant::now();
        loop {
            let (s, _) = sc.sessions(accounts, t);
            if ok(&s, sc) {
                return;
            }
            assert!(start.elapsed().as_secs() < 10, "not seen: {s:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn folders_that_come_go_and_get_another_name() {
        let (root, accounts, main, agent) = small_account("folders");
        let t = now();
        let mut sc = Scanner::default();
        assert_eq!(sc.sessions(&accounts, t).0.len(), 2);
        assert!(sc.may_have_changed(&main), "the first round knows nothing yet");
        sc.sessions(&accounts, t + 1);
        assert!(!sc.may_have_changed(&main) && !sc.may_have_changed(&agent));
        // an agent goes, a new one comes in a new folder
        std::fs::remove_file(&agent).unwrap();
        let new = main.with_extension("").join("workflows").join("wf_1").join("agent-b.jsonl");
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&new, "{}\n").unwrap();
        rounds_until(&mut sc, &accounts, t + 2, |s, _| s.iter().any(|s| s.path == main && s.agents == [new.clone()]));
        // the project gets another name, a session is deleted
        let (p, q) = (main.parent().unwrap().to_path_buf(), accounts[0].dir.join("projects").join("q"));
        std::fs::rename(&p, &q).unwrap();
        std::fs::remove_file(q.join("s2.jsonl")).unwrap();
        rounds_until(&mut sc, &accounts, t + 10, |s, _| s.len() == 1 && s[0].path == q.join("s1.jsonl"));
        // the whole account folder gets another name and a new one takes its place
        std::fs::rename(&accounts[0].dir, root.join("old")).unwrap();
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("s3.jsonl"), "").unwrap();
        rounds_until(&mut sc, &accounts, t + 80, |s, _| s.len() == 1 && s[0].path == p.join("s3.jsonl"));
        std::fs::write(p.join("s4.jsonl"), "").unwrap();
        rounds_until(&mut sc, &accounts, t + 81, |s, _| s.len() == 2);
        drop(sc);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_program_that_keeps_its_file_open_is_seen() {
        use std::io::Write;
        let (root, accounts, main, agent) = small_account("open");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        for p in [&main, &agent] {
            std::fs::File::options().write(true).open(p).unwrap().set_modified(past).unwrap();
        }
        let t = now();
        let mut sc = Scanner::default();
        let running = |s: &[Session]| s.iter().any(|s| s.path == main && s.is_running(t));
        assert!(!running(&sc.sessions(&accounts, t).0));
        for (i, p) in [&main, &agent].into_iter().enumerate() {
            let mut f = std::fs::File::options().append(true).open(p).unwrap();
            f.write_all(b"{}\n").unwrap();
            // not closed: at the latest the question after LOST_S finds it
            rounds_until(&mut sc, &accounts, t + 10 * (i as i64 + 1), |s, sc| running(s) && sc.may_have_changed(p));
        }
        drop(sc);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_flood_of_changes_hides_no_new_agent_of_a_resting_session() {
        let (root, accounts, main, agent) = small_account("flood");
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(5 * 3600);
        for p in [&main, &agent] {
            std::fs::File::options().write(true).open(p).unwrap().set_modified(past).unwrap();
        }
        let t = now();
        let mut sc = Scanner::default();
        assert!(sc.sessions(&accounts, t).0.iter().any(|s| s.path == main && !s.is_running(t)));
        let junk = accounts[0].dir.join("debug");
        std::fs::create_dir_all(&junk).unwrap();
        for i in 0..1500 {
            std::fs::write(junk.join(format!("a rather long file name so that the buffer fills up quickly {i}.txt")), "").unwrap();
        }
        let new = agent.with_file_name("agent-b.jsonl");
        std::fs::write(&new, "{}\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let last = (1..=65).map(|k| sc.sessions(&accounts, t + k).0).last().unwrap();
        assert!(last.iter().any(|s| s.path == main && s.is_running(t) && s.agents.contains(&new)));
        drop(sc);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_transcript_held_for_a_moment_is_read_in_the_next_round() {
        use std::os::windows::fs::OpenOptionsExt;
        let (root, _, main, _) = small_account("held");
        let mut tl = Timeline::new(&main);
        assert!(tl.refresh(&[]));
        let reply = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}"#;
        std::fs::write(&main, format!("{}{reply}\n", std::fs::read_to_string(&main).unwrap())).unwrap();
        let held = std::fs::File::options().read(true).share_mode(0).open(&main).unwrap();
        assert!(!tl.refresh_changed(&[], &|_| true));
        drop(held);
        // the change was reported in the last round and not again
        assert!(tl.refresh_changed(&[], &|_| false));
        assert_eq!(tl.rows.len(), 2);
        assert!(!tl.refresh_changed(&[], &|_| false));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_reader_keeps_no_memory_of_what_it_has_read() {
        let mut r = LineReader::default();
        let line = "x".repeat(100_000);
        let mut bytes = format!("{line}\n").repeat(50).into_bytes();
        bytes.extend_from_slice(b"half");
        assert_eq!(r.push(&bytes).len(), 50);
        assert!(r.rest.capacity() <= 2 * MAX_KEPT_ROOM, "{} bytes kept", r.rest.capacity());
        assert_eq!(r.push(b" a line\n"), ["half a line"]);
    }

    #[test]
    fn last_activity_counts_real_sessions_only() {
        // account A: a real session an hour ago; account B: an older real session and a newer limit check (/usage, no
        // human message). B's check must not move it above A, the way the list looked before.
        let root = temp_dir("last-activity");
        let _ = std::fs::remove_dir_all(&root);
        let now = std::time::SystemTime::now();
        let secs = |x: std::time::SystemTime| x.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let write = |dir: &Path, name: &str, text: &str, age_s: u64| {
            std::fs::create_dir_all(dir).unwrap();
            let p = dir.join(name);
            std::fs::write(&p, text).unwrap();
            let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            f.set_modified(now - std::time::Duration::from_secs(age_s)).unwrap();
        };
        let user = r#"{"type":"user","timestamp":"2026-12-07T18:24:32.909Z","message":{"role":"user","content":"Build the report"}}"#;
        let check = r#"{"type":"system","subtype":"local_command","timestamp":"2026-12-07T18:24:32.909Z","content":"/usage"}"#;
        // the same check as a user line with only the command, changed 10 s ago (still "running")
        let running_check =
            r#"{"type":"user","timestamp":"2026-12-07T18:24:32.909Z","message":{"role":"user","content":"<command-name>/usage</command-name>"}}"#;
        let (a, b) = (root.join("a"), root.join("b"));
        write(&a.join("projects").join("p"), "s1.jsonl", user, 3600);
        write(&b.join("projects").join("p"), "s2.jsonl", user, 7200);
        write(&b.join("projects").join("p"), "s3.jsonl", check, 600);
        write(&b.join("projects").join("p"), "s4.jsonl", running_check, 10);
        let accounts = vec![Account::sample(a.to_str().unwrap(), "a"), Account::sample(b.to_str().unwrap(), "b")];
        let t = secs(now);
        let (sessions, last) = Scanner::default().sessions(&accounts, t);
        assert_eq!(sessions.len(), 3, "the finished limit check is not listed, the running one is");
        assert!(sessions.iter().any(|s| s.path.ends_with("s4.jsonl")));
        assert_eq!(last, vec![Some(t - 3600), Some(t - 7200)]);
        let mut order = vec![0, 1];
        crate::accounts::display_order(&accounts, &last, &mut order, false);
        assert_eq!(order, vec![0, 1]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn iso_time() {
        assert_eq!(unix_from_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_from_iso("2026-12-07T18:24:37.705Z"), Some(1_796_667_877));
        assert_eq!(unix_from_iso("2026-12-07T19:24:37+01:00"), Some(1_796_667_877));
        assert_eq!(unix_from_iso("2026-11-21T09:59:59+02:00").map(|t| t + 1), unix_from_iso("2026-11-21T08:00:00Z"));
        assert_eq!(unix_from_iso("nope"), None);
    }

    #[test]
    fn steps_from_sample() {
        let k = steps(SAMPLE, false);
        let texts: Vec<&str> = k.iter().map(|k| k.text.as_str()).collect();
        assert_eq!(texts[0], "Prompt: Please build the weekly report exporter described in notes/exporter-demo-2026-12-07.md and finish it.");
        assert!(texts.contains(&"thinking…"));
        assert!(texts.contains(&"Command: Checks the build status"), "{texts:?}");
        assert!(texts.contains(&"Reads: exporter-demo-2026-12-07.md"));
        assert!(texts.contains(&"Writes: exporter.rs"));
        assert!(texts.contains(&"Edits: render.rs"));
        assert!(texts.contains(&"Searches files: pub fn"));
        assert!(texts.contains(&"Starts agent: review the layout"));
        assert!(texts.contains(&"Web search: tray icon notification"));
        assert!(texts.contains(&"Reads page: docs.example.org"), "only the domain, not the whole URL");
        assert!(texts.iter().any(|t| t.starts_with("error: Exit code 1")));
        assert!(texts.contains(&"The account summary is shown in full.\nThis is the second line."));
        // without a description the whole command is shortened and masked
        assert!(texts.iter().any(|t| t.starts_with("Command: echo ••• ") && !t.contains("ghp_")), "{texts:?}");
        // the content of thinking is never shown
        assert!(!texts.iter().any(|t| t.contains("SECRET-THOUGHT")));
        // two thinking blocks in a row = one row
        assert_eq!(k.iter().filter(|k| k.kind == StepKind::Thinking).count(), 2);
        // other line types (attachment, api-request-blob) are ignored
        assert!(!texts.iter().any(|t| t.contains("BLOB")));
    }

    #[test]
    fn the_filler_of_a_resumed_session_is_no_step() {
        let line = |model: &str, text: &str| format!(r#"{{"type":"assistant","message":{{"model":"{model}","content":[{{"type":"text","text":"{text}"}}]}}}}"#);
        assert!(steps(&line("<synthetic>", "No response requested."), false).is_empty());
        assert_eq!(steps(&line("<synthetic>", "You have hit your limit"), false).len(), 1);
        assert_eq!(steps(&line("claude-opus-5-6", "No response requested."), false).len(), 1);
    }

    #[test]
    fn agent_without_prompt() {
        let k = steps(SAMPLE, true);
        assert!(!k.iter().any(|k| k.kind == StepKind::Prompt));
    }

    #[test]
    fn oversized_partial_line_is_dropped() {
        let mut c = LineReader::default();
        let mut end = 0u64;
        let mut push = |c: &mut LineReader, b: &[u8]| {
            end += b.len() as u64;
            c.push_capped(b, end, 8)
        };
        assert_eq!(push(&mut c, b"a\nbbbbbb"), vec![(0, "a".to_string())]);
        // the unfinished line grows over 8 bytes: dropped, the reader skips up to its newline
        assert!(push(&mut c, b"bbbb").is_empty());
        assert!(c.rest.is_empty() && c.skip);
        assert!(push(&mut c, b"bbbbbbbbbbbbbbbbbbbb").is_empty());
        assert!(c.rest.is_empty());
        assert_eq!(push(&mut c, b"bb\nc\nd"), vec![(35, "c".to_string())]);
        assert!(!c.skip);
        assert_eq!(push(&mut c, b"\n"), vec![(37, "d".to_string())]);
        // a short unfinished line stays
        assert!(push(&mut c, b"ok").is_empty());
        assert_eq!(push(&mut c, b"\n"), vec![(39, "ok".to_string())]);
        assert_eq!(MAX_PARTIAL_LINE, 64 * 1024 * 1024);
    }

    #[test]
    fn partial_line_and_truncation() {
        let mut c = LineReader::default();
        assert!(c.push(b"{\"a\":1}\n{\"b\":").len() == 1);
        assert_eq!(c.push(b"2}\n"), vec!["{\"b\":2}".to_string()]);
        assert!(c.push(b"").is_empty());
        // file on disk: appending, a half-written line, truncation
        let d = temp_dir("reader");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("r.jsonl");
        std::fs::write(&p, "r1\nr2\nhal").unwrap();
        let mut c = LineReader::default();
        assert_eq!(c.read(&p), (false, vec!["r1".into(), "r2".into()]));
        std::fs::write(&p, "r1\nr2\nhalf-done\nr4\n").unwrap();
        assert_eq!(c.read(&p), (false, vec!["half-done".into(), "r4".into()]));
        assert_eq!(c.read(&p), (false, vec![]));
        std::fs::write(&p, "n1\n").unwrap();
        assert_eq!(c.read(&p), (true, vec!["n1".into()]));
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_dir(&d).unwrap();
    }

    #[test]
    fn title_pattern() {
        let p = Some("Open the brief {file}");
        // the prefix anywhere in the message, the file name after it without extension
        assert_eq!(session_title("Intro line. Open the brief notes/plan-alpha-2026-12-07.md and do all of it.", p), "plan-alpha-2026-12-07");
        // backslash path, a trailing full stop
        assert_eq!(session_title("Open the brief C:\\x\\plan-beta-gamma-delta-2026-12-07.md.", p), "plan-beta-gamma-delta-2026-12-07");
        // quotes, backticks and brackets around the path
        assert_eq!(session_title("Open the brief `notes/plan-q.md`, then report.", p), "plan-q");
        assert_eq!(session_title("Open the brief \"plan-r.txt\"", p), "plan-r");
        assert_eq!(session_title("Open the brief \u{201E}plan-s.md\u{201C}", p), "plan-s");
        assert_eq!(session_title("(Open the brief plan-t.md)", p), "plan-t");
        // a name without extension and a dotfile stay whole
        assert_eq!(session_title("Open the brief plan-u", p), "plan-u");
        assert_eq!(session_title("Open the brief .plan", p), ".plan");
        // without {file} the whole pattern is the prefix; text after {file} is ignored
        assert_eq!(session_title("Task: specs/plan-v.md now", Some("Task:")), "plan-v");
        assert_eq!(session_title("Do file plan-w.md please", Some("Do file {file} please")), "plan-w");
        // the prefix is case sensitive; no match, an empty token or no pattern: the first 60 characters
        assert_eq!(session_title("open the brief plan-x.md", p), "open the brief plan-x.md");
        assert_eq!(session_title("Open the brief ", p), "Open the brief");
        assert_eq!(session_title("Open the brief plan-y.md", None), "Open the brief plan-y.md");
        assert_eq!(session_title("Open the brief plan-y.md", Some("{file}")), "Open the brief plan-y.md");
        let long = "This is an ordinary first message that is longer than sixty characters and ends with an ellipsis";
        assert_eq!(session_title(long, p).chars().count(), 61);
        assert!(session_title(long, p).ends_with('…'));
        assert_eq!(session_title("short", None), "short");
        // a secret in the file name is masked
        assert!(!session_title("Open the brief ghp_EXAMPLE0123456789abcdefghijklmnopqrstuv.md", p).contains("ghp_"));
        let meta = parse(r#"{"type":"user","isMeta":true,"message":{"content":[{"type":"text","text":"Base directory for this skill: X"}]}}"#).unwrap();
        assert_eq!(message_text(&meta), None, "a skill insertion is not a session title");
        let list = parse(
            r#"{"type":"user","message":{"content":[{"type":"text","text":"<ide_opened_file>x</ide_opened_file>"},{"type":"text","text":"Hello, do it"}]}}"#,
        )
        .unwrap();
        assert_eq!(message_text(&list).as_deref(), Some("Hello, do it"));
    }

    #[test]
    fn state() {
        assert!(running_at(1000, 1090));
        assert!(!running_at(1000, 1091));
        let r = Session { path: PathBuf::new(), account: 0, title: String::new(), start: 100, end: 700, agents: vec![] };
        assert_eq!(r.duration(750), 650, "running: until now");
        assert_eq!(r.duration(5000), 600, "finished: until the end");
        assert_eq!(duration(30), "< 1 min");
        assert_eq!(duration(65 * 60), "1 h 05 min");
        assert_eq!(agent_count(3), "3 agents");
        assert_eq!(agent_count(1), "1 agent");
    }

    #[test]
    fn notifications() {
        let mut main = Account::sample(r"C:\Users\Alice\.claude", "alice");
        main.watch = false;
        main.auto_select = false;
        let accounts = vec![main, Account::sample(r"C:\Users\Alice\.claude-work", "bob.smith")];
        let sess = |c: &str, account, title: &str, start, end| Session { path: PathBuf::from(c), account, title: title.into(), start, end, agents: vec![] };
        let mut s = Watcher::default();
        // window start: an old running session is not announced
        assert_eq!(s.step(&[sess("a", 1, "old", 0, 1000)], &accounts, 1000), Events::default());
        // new session on the main account: nothing; on the other account without a title: select at once, the bubble waits for the title
        let r1 = [sess("a", 1, "old", 0, 1001), sess("h", 0, "main", 1001, 1001), sess("b", 1, no_prompt(), 1001, 1001)];
        let e = s.step(&r1, &accounts, 1001);
        assert_eq!(e.select, Some(PathBuf::from("b")));
        assert!(e.messages.is_empty());
        let r2 = [sess("a", 1, "old", 0, 1002), sess("b", 1, "task-x", 1001, 1002)];
        assert_eq!(s.step(&r2, &accounts, 1003).messages, vec!["bob.smith started: task-x".to_string()]);
        // session "a" went quiet for more than 90 s: finished, only once
        let r3 = [sess("a", 1, "old", 0, 1002), sess("b", 1, "task-x", 1001, 1100)];
        assert_eq!(s.step(&r3, &accounts, 1100).messages, vec!["bob.smith finished: old (16 min)".to_string()]);
        assert!(s.step(&r3, &accounts, 1101).messages.is_empty());
    }

    #[test]
    fn watch_and_auto_select() {
        let acc = |dir: &str, name: &str, watch: bool, auto_select: bool| {
            let mut a = Account::sample(dir, name);
            a.watch = watch;
            a.auto_select = auto_select;
            a
        };
        // 0: watched and selected, 1: only selected (no balloons), 2: only watched (never selected), 3: neither
        let accounts = vec![
            acc(r"C:\a\.claude-full", "full", true, true),
            acc(r"C:\a\.claude-quiet", "quiet", false, true),
            acc(r"C:\a\.claude-bg", "bg", true, false),
            acc(r"C:\a\.claude-off", "off", false, false),
        ];
        let sess = |c: &str, account, title: &str, start, end| Session { path: PathBuf::from(c), account, title: title.into(), start, end, agents: vec![] };
        let mut s = Watcher::default();
        s.step(&[], &accounts, 1000);
        // new running sessions on every account: only "full" and "quiet" may be selected (the last one wins), "full" and "bg" announced
        let r1 = [sess("f", 0, "t-f", 1001, 1001), sess("q", 1, "t-q", 1001, 1001), sess("b", 2, "t-b", 1001, 1001), sess("o", 3, "t-o", 1001, 1001)];
        let e = s.step(&r1, &accounts, 1001);
        assert_eq!(e.select, Some(PathBuf::from("q")));
        assert_eq!(e.messages, vec!["full started: t-f".to_string(), "bg started: t-b".to_string()]);
        // all four finish: only the watched ones report it
        let r2 = [sess("f", 0, "t-f", 1001, 1001), sess("q", 1, "t-q", 1001, 1001), sess("b", 2, "t-b", 1001, 1001), sess("o", 3, "t-o", 1001, 1001)];
        let msgs = s.step(&r2, &accounts, 1200).messages;
        assert_eq!(msgs.len(), 2);
        assert!(msgs[0].starts_with("full finished") && msgs[1].starts_with("bg finished"), "{msgs:?}");
        // a new session only on an account without auto_select: no selection
        let r3 = [sess("o2", 3, "t", 1300, 1300), sess("b2", 2, "t", 1300, 1300)];
        assert_eq!(s.step(&r3, &accounts, 1300).select, None);

        // default session: a running one of an auto_select account, otherwise its newest, otherwise the first of the list
        let list = [sess("b", 2, "t", 0, 5000), sess("q", 1, "t", 0, 3000), sess("f", 0, "t", 0, 4000)];
        assert_eq!(default_session(&list, &accounts, 5010), Some(PathBuf::from("f")), "newest of the allowed ones, not the running bg");
        let list = [sess("b", 2, "t", 0, 5000), sess("q", 1, "t", 0, 5000), sess("f", 0, "t", 0, 4000)];
        assert_eq!(default_session(&list, &accounts, 5010), Some(PathBuf::from("q")), "running wins");
        let list = [sess("o", 3, "t", 0, 100), sess("b", 2, "t", 0, 200)];
        assert_eq!(default_session(&list, &accounts, 5010), Some(PathBuf::from("o")), "no allowed account: the first session");
        assert_eq!(default_session(&[], &accounts, 5010), None);
    }

    #[test]
    fn month_and_amount() {
        assert_eq!(format_usd(111.6689), "111.67");
        assert_eq!(month_key(LocalTime { year: 2026, month: 3, day: 1, weekday: 0, h: 0, m: 0, s: 0 }), "2026-03");
    }

    #[test]
    fn continuation_titles() {
        let summary = "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\n<system-reminder>\n<tools-used-before-summary>Agent, Bash</tools-used-before-summary>\n</system-reminder>\n\nSummary:\n1. Primary Request and Intent:\n   Alice wants a bird feeder plan with three sketches.\n2. Key Technical Concepts:\n   - Rust";
        let n = continuation_title(summary);
        assert!(n.starts_with("Continued: Alice wants a bird feeder plan"), "{n}");
        assert!(!n.contains("This session"), "{n}");
        assert!(!n.contains("Primary Request"), "{n}");
        assert!(n.chars().count() <= "Continued: ".chars().count() + 47, "{n}");
        assert_eq!(continuation_title(CONTINUATION_SENTENCE), "Continued");
        let s = parse(r#"{"type":"user","isCompactSummary":true,"message":{"content":"Other text"}}"#).unwrap();
        assert!(is_summary(&s, "Other text"));
        let b = parse(r#"{"type":"user","message":{"content":"x"}}"#).unwrap();
        assert!(is_summary(&b, "This session is being continued from a previous conversation that ran out"));
        assert!(!is_summary(&b, "please write a short story"));
        assert!(title_is_provisional(&None, 10));
        assert!(title_is_provisional(&Some("Continued: x".into()), 10));
        assert!(!title_is_provisional(&Some("Continued: x".into()), HEADER_BYTES));
        assert!(!title_is_provisional(&Some("task-x".into()), 10));
    }

    /// With a title pattern: tasks and what the user began himself are listed, other sessions of scripts stand aside.
    #[test]
    fn sessions_of_scripts_stand_aside() {
        let root = std::env::temp_dir().join("trayhawk").join(format!("test-aside-{}", std::process::id()));
        let p = root.join("projects").join("p");
        std::fs::create_dir_all(&p).unwrap();
        let put = |name: &str, more: &str, text: &str| {
            let l = format!("{{\"type\":\"user\",\"timestamp\":\"2026-12-30T10:00:00.000Z\"{more},\"message\":{{\"content\":\"{text}\"}}}}\n");
            std::fs::write(p.join(format!("{name}.jsonl")), l).unwrap()
        };
        put("task", ",\"entrypoint\":\"sdk-cli\"", "You are X. Read the task in work/one.md now");
        put("script", ",\"entrypoint\":\"sdk-cli\"", "Reply with ready");
        put("script2", ",\"entrypoint\":\"claude-desktop\",\"promptSource\":\"sdk\"", "One word");
        put("app", ",\"entrypoint\":\"claude-desktop\",\"promptSource\":\"sdk\",\"origin\":{\"kind\":\"human\"}", "Hello");
        put("terminal", ",\"entrypoint\":\"cli\",\"promptSource\":\"typed\"", "Fix it");
        put("old", "", "From an older version");
        std::fs::write(p.join("empty.jsonl"), "{\"type\":\"system\"}\n").unwrap();
        let accounts = [Account::sample(&root.to_string_lossy(), "a")];
        let names = |v: &[Session]| {
            let mut n: Vec<String> = v.iter().map(|s| s.path.file_stem().unwrap().to_string_lossy().into_owned()).collect();
            n.sort();
            n.join(" ")
        };
        let mut sc = Scanner::default();
        let (all, _) = sc.sessions(&accounts, now());
        assert_eq!((names(&all).as_str(), sc.asides().len()), ("app empty old script script2 task terminal", 0), "without a pattern nothing is left out");
        sc.set_title_pattern(Some("Read the task in {file}"));
        let (list, _) = sc.sessions(&accounts, now());
        assert_eq!((names(&list).as_str(), names(sc.asides()).as_str()), ("app old task terminal", "empty script script2"));
        drop(sc);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn continued_session_header() {
        let d = temp_dir("continuation").join("nested");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("session.jsonl");
        let summary = r#"{"type":"user","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"timestamp":"2026-12-07T20:00:00Z","message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\nSummary:\n1. Primary Request and Intent:\n   Shop design for the client."}}"#;
        let head = format!("{{\"type\":\"custom-title\",\"customTitle\":\"x\"}}\n{{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"timestamp\":\"2026-12-07T19:59:00Z\"}}\n{summary}\n{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Done.\"}}]}}}}\n");
        std::fs::write(&p, &head).unwrap();
        let (n, z) = session_header(&p, None);
        assert_eq!(n.as_deref(), Some("Continued: Shop design for the client."));
        assert_eq!(z, unix_from_iso("2026-12-07T19:59:00Z"));
        // the user writes the first real message: that is the title
        let s = format!("{head}{{\"type\":\"user\",\"timestamp\":\"2026-12-07T20:05:00Z\",\"message\":{{\"content\":\"sort the garden photos by month\"}}}}\n");
        std::fs::write(&p, s).unwrap();
        let (n, z) = session_header(&p, None);
        assert_eq!(n.as_deref(), Some("sort the garden photos by month"));
        assert_eq!(z, unix_from_iso("2026-12-07T19:59:00Z"));
        std::fs::remove_dir_all(d.parent().unwrap()).unwrap();
    }

    #[test]
    fn masking() {
        assert_eq!(mask("key sk-ant-EXAMPLE123def456 and ghp_EXAMPLE0123456789abcdef"), "key ••• and •••");
        assert_eq!(mask("token=xoxb-EXAMPLE1234567890-abc"), "token=•••");
        assert_eq!(mask("AKIAIOSFODNN7EXAMPLE."), "•••.");
        assert_eq!(mask("a8Fj3kLm9QzX7pR2vB6nW4tY1cD5eH0gUiOo"), "•••", "an unbroken string over 32 characters");
        assert_eq!(mask("disk-usage sk-SK task-runner"), "disk-usage sk-SK task-runner", "ordinary words stay");
        assert_eq!(mask("alpha-report-draft-moves-2026-12-07"), "alpha-report-draft-moves-2026-12-07", "a slug stays");
        assert_eq!(mask("Bearer abcdefghijklmnopqrstuvwxyz0123456789_-AB"), "Bearer •••");
        // an old Stripe key has exactly 32 characters, a hex key 32 as well
        // built from two pieces so that secret scanners do not take this made-up key for a real one
        let old_stripe_key = format!("key={}{}", "sk_live_", "0aB1cD2eF3gH4iJ5kL6mN7oP");
        assert_eq!(mask(&old_stripe_key), "key=•••");
        assert_eq!(mask("0123456789abcdef0123456789abcdef"), "•••", "exactly 32 characters");
        assert_eq!(mask("github_pat_EXAMPLE01 npm_EXAMPLE0123 AIzaEXAMPLE012345"), "••• ••• •••");
        assert_eq!(mask("jwt eyJhbGciOiJIUzI1NiJ9.x"), "jwt •••.x");
        assert_eq!(mask("pk_column sk_live rk_x"), "pk_column sk_live rk_x", "short words stay");
    }

    /// No piece of `key` longer than 8 characters may appear in `out`.
    fn no_key_piece(out: &str, key: &str) {
        for i in 0..=key.len() - 9 {
            assert!(!out.contains(&key[i..i + 9]), "a piece of the key leaked: {out}");
        }
    }

    #[test]
    fn masking_happens_before_shortening() {
        let key = "Zx81QpL0vR7mT3kW9bN2cY5hJ6dF4gS1aE8uI0oP";
        assert_eq!(key.len(), 40);
        let pre = "curl -s https://api.example.com/v1/items --retry 3 --max-time 30 -H \"Authorization: Bearer ";
        let n = pre.chars().count();
        assert!(n < 110 && n + 40 > 110 && 110 - n > 8, "the 110 character cut falls inside the key");
        let cmd = format!("{pre}{key}\" -X GET");
        let input = parse(&format!(r#"{{"command":"{}"}}"#, cmd.replace('"', "\\\""))).unwrap();
        let out = describe_tool_in(Lang::En, "Bash", &input).1;
        assert!(out.contains("Bearer •••"), "{out}");
        no_key_piece(&out, key);
        // session title cut at 60 characters
        let first = format!("Please call the endpoint with token {key} and report back");
        assert!(first.find(key).unwrap() < 60 && first.find(key).unwrap() + 40 > 60);
        no_key_piece(&session_title(&first, None), key);
        // the same order the error step uses (cut at 160 characters)
        let long = format!("{}{key} tail", "x ".repeat(70));
        no_key_piece(&shorten(&mask(&long), 160), key);
    }

    #[test]
    fn masking_base64_keys() {
        let aws = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        assert_eq!(mask(aws), "•••");
        assert_eq!(mask(&format!("secret {aws}.")), "secret •••.");
        assert_eq!(mask("k: Zm9vYmFyYmF6cXV4+Q2xhdWRlQ29kZQ1234AbC=="), "k: •••", "base64 with + and padding");
        assert_eq!(mask("aws_secret_access_key=abc/DEF+ghi"), "aws_secret_access_key=•••");
        assert_eq!(mask("AWS_SECRET_ACCESS_KEY = \"short/Key1\" done"), "AWS_SECRET_ACCESS_KEY = \"•••\" done");
        assert_eq!(
            mask("DefaultEndpointsProtocol=https;AccountName=demo;AccountKey=abc+DEF/ghi==;EndpointSuffix=core.windows.net"),
            "DefaultEndpointsProtocol=https;AccountName=demo;AccountKey=•••;EndpointSuffix=core.windows.net"
        );
        assert_eq!(
            mask("Endpoint=sb://x.servicebus.windows.net/;SharedAccessKey=q1w2E3r4/T5y6=;x=1"),
            "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKey=•••;x=1"
        );
        for path in [
            "C:/Users/alice/projects/app/src/main.rs",
            "/usr/local/bin/node",
            "https://github.com/AndryRoby/trayhawk/releases/latest",
            "C:/Users/Alice/AppData/Local/Temp/tmp9x8",
            "https://example.com/Docs/Reference2024/Overview.html",
            "src/components/HeaderNavigation2/index.tsx",
            "a+b=c and x/y",
        ] {
            assert_eq!(mask(path), path, "a path stays");
        }
    }

    #[test]
    fn domains_and_names() {
        assert_eq!(domain(&format!("https://user:pw{}Docs.Example.org:443/en/x?q=1", '@')), "docs.example.org");
        assert_eq!(file_name("C:\\a\\b\\c.rs"), "c.rs");
        assert_eq!(file_name("docs/x/y.md"), "y.md");
    }

    #[test]
    fn timeline_from_files() {
        let d = temp_dir("timeline");
        let agents = d.join("rel").join("subagents");
        std::fs::create_dir_all(&agents).unwrap();
        let main = d.join("rel.jsonl");
        std::fs::write(&main, SAMPLE).unwrap();
        let a = agents.join("agent-abc1234567.jsonl");
        std::fs::write(&a, "{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T18:30:00.000Z\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{\"file_path\":\"C:\\\\x\\\\agent.md\"}}]}}\n").unwrap();
        std::fs::write(agents.join("agent-abc1234567.meta.json"), "{\"description\":\"layout review\"}").unwrap();
        let found = agent_transcripts(&main);
        assert_eq!(found, vec![a.clone()]);
        let mut p = Timeline::new(&main);
        assert!(p.refresh(&found));
        let r = p.rows.iter().find(|r| r.agent.is_some()).unwrap();
        assert_eq!(r.agent.as_deref(), Some("layout review"));
        assert_eq!(r.step.text, "Reads: agent.md");
        assert!(p.rows.windows(2).all(|w| w[0].step.time <= w[1].step.time), "sorted by time");
        assert!(!p.refresh(&found), "nothing new without a change");
        let (n, z) = session_header(&main, None);
        assert!(n.as_deref().is_some_and(|n| n.starts_with("Please build the weekly report exporter") && n.ends_with('…')), "{n:?}");
        assert_eq!(z, unix_from_iso("2026-12-07T18:24:32.853Z"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A Read assistant line (the shape of a real transcript) and a result line with an image.
    fn read_line(calls: &[(&str, &str)]) -> String {
        let blocks: Vec<String> = calls
            .iter()
            .map(|(id, path)| {
                format!("{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Read\",\"input\":{{\"file_path\":\"{}\"}}}}", path.replace('\\', "\\\\"))
            })
            .collect();
        format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T21:00:00.000Z\",\"message\":{{\"content\":[{}]}}}}\n", blocks.join(","))
    }

    fn result_line(id: &str) -> String {
        format!("{{\"type\":\"user\",\"timestamp\":\"2026-12-07T21:00:01.000Z\",\"message\":{{\"role\":\"user\",\"content\":[{{\"tool_use_id\":\"{id}\",\"type\":\"tool_result\",\"content\":[{{\"type\":\"image\",\"source\":{{\"type\":\"base64\",\"data\":\"iVBORw0KGgo=\",\"media_type\":\"image/png\"}}}}]}}]}}}}\n")
    }

    #[test]
    fn image_in_step() {
        let secret = format!("C:\\Users\\Alice\\{}\\key.png", crate::thumbnails::SECRET_DIR);
        let r = read_line(&[
            ("toolu_A", "C:\\x\\chart-demo.png"),
            ("toolu_B", "C:\\x\\notes.md"),
            ("toolu_C", secret.as_str()),
            ("toolu_D", "D:\\Temp\\photo.WEBP"),
        ]);
        let mut st = TranscriptState::default();
        let k = steps_from_line(&r, false, &mut st);
        assert_eq!(k[0].text, "Reads: chart-demo.png");
        assert_eq!(k[0].image, Some(ImageRef { id: "toolu_A".into(), file: "C:\\x\\chart-demo.png".into(), transcript: None }));
        assert!(k[1].image.is_none(), "md is not an image");
        assert!(k[2].image.is_none(), "the secret folder is not shown");
        assert_eq!(k[3].image.as_ref().map(|o| o.id.as_str()), Some("toolu_D"));
        // a result with an image: the id is reported, no new step
        let k = steps_from_line(&result_line("toolu_A"), false, &mut st);
        assert!(k.is_empty());
        assert_eq!(st.image_results, vec!["toolu_A".to_string()]);
        // the next line without an image clears the list
        steps_from_line(&read_line(&[("toolu_E", "a.md")]), false, &mut st);
        assert!(st.image_results.is_empty());
    }

    #[test]
    fn image_in_timeline_and_line_position() {
        let d = temp_dir("image-timeline");
        let agents = d.join("rel").join("subagents");
        std::fs::create_dir_all(&agents).unwrap();
        let main = d.join("rel.jsonl");
        let r1 = read_line(&[("toolu_A", "C:\\x\\a.png")]);
        std::fs::write(&main, &r1).unwrap();
        let mut p = Timeline::new(&main);
        assert!(p.refresh(&[]));
        let image = |p: &Timeline, id: &str| p.rows.iter().find_map(|r| r.step.image.clone().filter(|o| o.id == id)).unwrap();
        assert_eq!(image(&p, "toolu_A").transcript, None, "no result yet");
        // the result arrives in the next round: the step gets the transcript line and the window redraws
        let v0 = p.version;
        let r2 = result_line("toolu_A");
        std::fs::write(&main, r1.clone() + &r2).unwrap();
        assert!(p.refresh(&[]), "a change because of the image");
        assert!(p.version > v0);
        assert_eq!(image(&p, "toolu_A").transcript, Some((main.clone(), r1.len() as u64)));
        assert_eq!(
            std::mem::take(&mut p.images_changed).iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["toolu_A"],
            "the window recomputes the row height"
        );
        // call and result in one round, in an agent transcript; the position is in bytes even after multibyte characters
        let a = agents.join("agent-abc1234567.jsonl");
        let intro = "{\"type\":\"user\",\"message\":{\"content\":\"Prompt with accents: ñü中\"}}\n".to_string();
        let r3 = read_line(&[("toolu_X", "C:\\x\\b.jpg")]);
        std::fs::write(&a, intro.clone() + &r3 + &result_line("toolu_X")).unwrap();
        assert!(p.refresh(std::slice::from_ref(&a)));
        assert_eq!(image(&p, "toolu_X").transcript, Some((a.clone(), (intro.len() + r3.len()) as u64)));
        // the position points exactly at the start of the result line
        let t = std::fs::read(&a).unwrap();
        assert!(t[intro.len() + r3.len()..].starts_with(b"{\"type\":\"user\""));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn reader_line_positions() {
        let d = temp_dir("positions");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("r.jsonl");
        std::fs::write(&p, "ab\r\n\nçd\npol").unwrap();
        let mut c = LineReader::default();
        assert_eq!(c.read_with_pos(&p).1, vec![(0, "ab".to_string()), (5, "çd".to_string())]);
        std::fs::write(&p, "ab\r\n\nçd\npolmidpo\nx\n").unwrap();
        assert_eq!(c.read_with_pos(&p).1, vec![(9, "polmidpo".to_string()), (18, "x".to_string())]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn step_descriptions_in_both_languages() {
        let input = parse(r#"{"pattern":"pub fn","file_path":"C:\\work\\main.rs","description":"","command":"cargo test","url":"https://example.com/a/b","skill":"layout","query":"rust","name":"x"}"#).unwrap();
        assert_eq!(describe_tool_in(Lang::En, "Grep", &input).1, "Searches files: pub fn");
        assert_ne!(describe_tool_in(Lang::Sk, "Grep", &input).1, describe_tool_in(Lang::En, "Grep", &input).1);
        assert!(describe_tool_in(Lang::Sk, "Grep", &input).1.ends_with(": pub fn"));
        assert_eq!(describe_tool_in(Lang::En, "Read", &input).1, "Reads: main.rs");
        assert_eq!(describe_tool_in(Lang::En, "Bash", &input).1, "Command: cargo test");
        assert_eq!(describe_tool_in(Lang::En, "Workflow", &input).1, "Starts workflow");
        assert_eq!(describe_tool_in(Lang::En, "Glob", &input).1, "Finds files: pub fn");
        assert_eq!(describe_tool_in(Lang::En, "Skill", &input).1, "Loads skill: layout");
        assert_eq!(describe_tool_in(Lang::En, "WebSearch", &input).1, "Web search: rust");
        assert_eq!(describe_tool_in(Lang::En, "WebFetch", &input).1, "Reads page: example.com");
        assert_eq!(describe_tool_in(Lang::En, "Something", &input).1, "Tool Something");
        assert_eq!(describe_tool_in(Lang::En, "Write", &input).0, icons::WRITE);
    }
}
