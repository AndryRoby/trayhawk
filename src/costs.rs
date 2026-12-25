// Tokens and API-equivalent cost from the Claude Code transcripts (read only), the way ccusage counts them.
// One reply is written as several lines (thinking, text, tool use) with the same message.id and requestId while
// output_tokens grows during the stream: per key only the line with the largest output_tokens counts.
// Sessions (main transcript plus its agents) and the current month of each account are counted in a worker thread
// that reads only the bytes appended since the last round.
use crate::data::{local_time, month_key, unix_from_iso, SESSION_DAYS};
use crate::ffi::{PostMessageW, HWND};
use crate::i18n::{self, Key, Lang};
use crate::json::{parse, J};
use crate::pricing;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Tokens of one request or a sum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_read: u64,
}

impl Usage {
    pub fn cache_write(&self) -> u64 {
        self.cache_write_5m + self.cache_write_1h
    }
    /// All tokens: input, output, cache writes and cache reads.
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_write() + self.cache_read
    }
    fn add(&mut self, o: &Usage) {
        self.input += o.input;
        self.output += o.output;
        self.cache_write_5m += o.cache_write_5m;
        self.cache_write_1h += o.cache_write_1h;
        self.cache_read += o.cache_read;
    }
    fn sub(&mut self, o: &Usage) {
        self.input = self.input.saturating_sub(o.input);
        self.output = self.output.saturating_sub(o.output);
        self.cache_write_5m = self.cache_write_5m.saturating_sub(o.cache_write_5m);
        self.cache_write_1h = self.cache_write_1h.saturating_sub(o.cache_write_1h);
        self.cache_read = self.cache_read.saturating_sub(o.cache_read);
    }
}

/// One assistant line with usage.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// FNV-1a of "message.id:requestId" (without requestId "message.id:<file>"); None without message.id (no deduplication).
    pub key: Option<u64>,
    pub model: String,
    pub time: i64,
    pub usage: Usage,
    pub fast: bool,
    pub geo_us: bool,
}

// --- Reading a line without parsing the whole message ---

/// Byte search (the quick filter runs before UTF-8 checks and parsing).
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else { return true };
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        match hay[i..hay.len() - rest.len()].iter().position(|&b| b == first) {
            Some(p) => {
                let at = i + p;
                if &hay[at + 1..at + needle.len()] == rest {
                    return true;
                }
                i = at + 1;
            }
            None => return false,
        }
    }
    false
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

/// `i` on the opening quote; returns the index after the closing quote.
fn skip_string(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// Index after the JSON value that starts at `i` (nested values are skipped, not parsed).
fn skip_value(b: &[u8], i: usize) -> Option<usize> {
    let i = skip_ws(b, i);
    match *b.get(i)? {
        b'"' => skip_string(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            while j < b.len() {
                match b[j] {
                    b'"' => {
                        j = skip_string(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            None
        }
        _ => {
            let mut j = i;
            while j < b.len() && !matches!(b[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            (j > i).then_some(j)
        }
    }
}

/// Top-level fields of a JSON object: raw key (without quotes) and raw value. Stops at the first syntax error.
fn fields(b: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut i = skip_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return out;
    }
    i += 1;
    loop {
        i = skip_ws(b, i);
        if b.get(i) != Some(&b'"') {
            return out;
        }
        let Some(key_end) = skip_string(b, i) else { return out };
        let key = &b[i + 1..key_end - 1];
        i = skip_ws(b, key_end);
        if b.get(i) != Some(&b':') {
            return out;
        }
        let start = skip_ws(b, i + 1);
        let Some(end) = skip_value(b, start) else { return out };
        out.push((key, &b[start..end]));
        i = skip_ws(b, end);
        if b.get(i) != Some(&b',') {
            return out;
        }
        i += 1;
    }
}

fn field<'a>(f: &[(&[u8], &'a [u8])], name: &str) -> Option<&'a [u8]> {
    f.iter().find(|(k, _)| *k == name.as_bytes()).map(|(_, v)| *v)
}

/// A JSON string value as text (escapes decoded only when there are any).
fn string_value(v: &[u8]) -> Option<String> {
    if v.len() < 2 || v[0] != b'"' || v[v.len() - 1] != b'"' {
        return None;
    }
    let inner = &v[1..v.len() - 1];
    if !inner.contains(&b'\\') {
        return std::str::from_utf8(inner).ok().map(str::to_string);
    }
    parse(std::str::from_utf8(v).ok()?)?.s().map(str::to_string)
}

/// FNV-1a 64 of the parts joined by ':'.
fn key_hash(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h ^= b':' as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        for &b in p.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn count(u: &J, name: &str) -> u64 {
    u.get(name).n().filter(|n| n.is_finite() && *n > 0.0).map(|n| n as u64).unwrap_or(0)
}

/// Usage from `message.usage`: with `cache_creation` its 5 minute and 1 hour writes, otherwise all of
/// `cache_creation_input_tokens` as 5 minute writes.
pub fn usage_from_json(u: &J) -> (Usage, bool, bool) {
    let cc = u.get("cache_creation");
    let (w5, w1h) = if matches!(cc, J::Obj(_)) {
        (count(cc, "ephemeral_5m_input_tokens"), count(cc, "ephemeral_1h_input_tokens"))
    } else {
        (count(u, "cache_creation_input_tokens"), 0)
    };
    let usage = Usage {
        input: count(u, "input_tokens"),
        output: count(u, "output_tokens"),
        cache_write_5m: w5,
        cache_write_1h: w1h,
        cache_read: count(u, "cache_read_input_tokens"),
    };
    (usage, u.get("speed").s() == Some("fast"), u.get("inference_geo").s() == Some("us"))
}

/// The usage record of one transcript line, None for anything else (user lines, lines without usage, "<synthetic>").
/// `file` is the transcript path: the deduplication key when the line has no requestId.
pub fn parse_record(line: &[u8], file: &str) -> Option<Record> {
    // quick filter on bytes: lines with base64 images are user lines and never get parsed
    if !contains(line, b"\"usage\"") || !contains(line, b"\"assistant\"") {
        return None;
    }
    let top = fields(line);
    if field(&top, "type").and_then(string_value).as_deref() != Some("assistant") {
        return None;
    }
    let msg = fields(field(&top, "message")?);
    let model = field(&msg, "model").and_then(string_value).unwrap_or_default();
    if model == "<synthetic>" {
        return None;
    }
    let usage = parse(std::str::from_utf8(field(&msg, "usage")?).ok()?)?;
    if !matches!(usage, J::Obj(_)) {
        return None;
    }
    let (usage, fast, geo_us) = usage_from_json(&usage);
    let id = field(&msg, "id").and_then(string_value).filter(|s| !s.is_empty());
    let request = field(&top, "requestId").and_then(string_value).filter(|s| !s.is_empty());
    let key = id.map(|id| match &request {
        Some(r) => key_hash(&[&id, r]),
        None => key_hash(&[&id, file]),
    });
    let time = field(&top, "timestamp").and_then(string_value).and_then(|s| unix_from_iso(&s)).unwrap_or(0);
    Some(Record { key, model, time, usage, fast, geo_us })
}

// --- Sums with deduplication ---

/// Sum of a session or a month.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub usage: Usage,
    /// API-equivalent price of the priced requests.
    pub usd: f64,
    /// Requests counted (after deduplication).
    pub requests: u64,
    /// Models without a price (their tokens are in `usage`, not in `usd`), at most MAX_UNPRICED.
    pub unpriced: Vec<String>,
}

pub const MAX_UNPRICED: usize = 8;

/// What is kept per key: the counted tokens (u32 keeps the map small) and their price (NaN = no price).
#[derive(Clone, Copy)]
struct Kept {
    tokens: [u32; 5],
    usd: f64,
}

impl Kept {
    fn new(u: &Usage, usd: Option<f64>) -> Kept {
        let c = |v: u64| v.min(u32::MAX as u64) as u32;
        Kept { tokens: [c(u.input), c(u.output), c(u.cache_write_5m), c(u.cache_write_1h), c(u.cache_read)], usd: usd.unwrap_or(f64::NAN) }
    }
    fn usage(&self) -> Usage {
        let t = self.tokens.map(u64::from);
        Usage { input: t[0], output: t[1], cache_write_5m: t[2], cache_write_1h: t[3], cache_read: t[4] }
    }
}

/// Sum with deduplication: per key the record with the largest output_tokens (on a tie the first one).
#[derive(Default)]
pub struct Tally {
    kept: HashMap<u64, Kept>,
    sum: Summary,
}

impl Tally {
    pub fn add(&mut self, r: &Record) {
        let usd = pricing::cost_usd(&r.model, &r.usage, r.fast, r.geo_us);
        if usd.is_none() && self.sum.unpriced.len() < MAX_UNPRICED && !self.sum.unpriced.contains(&r.model) {
            self.sum.unpriced.push(r.model.clone());
            self.sum.unpriced.sort();
        }
        let new = Kept::new(&r.usage, usd);
        let Some(key) = r.key else {
            self.apply(&new, true);
            self.sum.requests += 1;
            return;
        };
        match self.kept.entry(key) {
            Entry::Vacant(v) => {
                v.insert(new);
                self.apply(&new, true);
                self.sum.requests += 1;
            }
            Entry::Occupied(mut o) => {
                if new.tokens[1] > o.get().tokens[1] {
                    let old = o.insert(new);
                    self.apply(&old, false);
                    self.apply(&new, true);
                }
            }
        }
    }

    fn apply(&mut self, k: &Kept, add: bool) {
        let u = k.usage();
        if add {
            self.sum.usage.add(&u);
            if !k.usd.is_nan() {
                self.sum.usd += k.usd;
            }
        } else {
            self.sum.usage.sub(&u);
            if !k.usd.is_nan() {
                self.sum.usd = (self.sum.usd - k.usd).max(0.0);
            }
        }
    }

    pub fn summary(&self) -> &Summary {
        &self.sum
    }
}

// --- Incremental scan of the account folders ---

/// The window shows these: the month of each account and every session seen (main transcript path as the key).
#[derive(Clone, Debug, Default)]
pub struct AccountCosts {
    pub month: Summary,
    pub sessions: HashMap<PathBuf, Summary>,
}

/// Account folder to its costs.
pub type CostReport = HashMap<PathBuf, AccountCosts>;

/// Appended bytes are read in pieces of this size (a month can be hundreds of MB).
pub const READ_CHUNK: usize = 8 * 1024 * 1024;
/// Session folders changed within this time are walked for new agent transcripts every round.
const FRESH_S: i64 = 3600;
/// Project folders without a fresh change are listed this often.
const COLD_LIST_S: i64 = 60;

struct FileScan {
    pos: u64,
    rest: Vec<u8>,
    /// An unfinished line grew over the limit and was dropped: skip up to its newline.
    skip: bool,
    /// Main transcript of the session this file belongs to.
    session: PathBuf,
    name: String,
}

impl FileScan {
    fn new(session: PathBuf, name: String) -> FileScan {
        FileScan { pos: 0, rest: Vec::new(), skip: false, session, name }
    }

    /// Hands the whole lines of a freshly read piece (the rest of the previous piece plus this one up to the last
    /// newline) to `f` and keeps the unfinished last line. A last line over `cap` bytes is dropped and the next piece
    /// is skipped up to its newline.
    fn feed(&mut self, mut chunk: &[u8], cap: usize, mut f: impl FnMut(&[u8], &str)) {
        if self.skip {
            let Some(i) = chunk.iter().position(|&b| b == b'\n') else { return };
            chunk = &chunk[i + 1..];
            self.skip = false;
        }
        if let Some(last) = chunk.iter().rposition(|&b| b == b'\n') {
            if self.rest.is_empty() {
                f(&chunk[..last], &self.name);
            } else {
                let mut joined = std::mem::take(&mut self.rest);
                joined.extend_from_slice(&chunk[..last]);
                f(&joined, &self.name);
            }
            chunk = &chunk[last + 1..];
        }
        self.rest.extend_from_slice(chunk);
        if self.rest.len() > cap {
            self.rest = Vec::new();
            self.skip = true;
        }
    }
}

#[derive(Default)]
struct SessionDir {
    dir_mtime: i64,
    walked: bool,
}

#[derive(Default)]
struct AccountScan {
    /// Project folder to (newest change seen in it, time of the last listing).
    projects: HashMap<PathBuf, (i64, Option<i64>)>,
    files: HashMap<PathBuf, FileScan>,
    session_dirs: HashMap<PathBuf, SessionDir>,
    month: Tally,
    sessions: HashMap<PathBuf, Tally>,
}

/// Counters for --benchmark.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScanStats {
    pub files: usize,
    pub bytes_read: u64,
    pub records: u64,
}

/// Counts the current month of each account and every session changed since a few days before the month (the window
/// lists sessions of the last 3 days). Pure and synchronous; `CostWorker` runs it in a thread.
#[derive(Default)]
pub struct CostScanner {
    month: String,
    accounts: HashMap<PathBuf, AccountScan>,
    pub stats: ScanStats,
}

fn unix_mtime(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Agent transcripts below a session folder (subagents\**\agent-*.jsonl and workflows\**\agent-*.jsonl) with their
/// change time and length, taken from the directory listing (no extra call per file).
fn agent_files(session_dir: &Path) -> Vec<(PathBuf, i64, u64)> {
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

/// Whether a record time falls into the month (cached per hour: local_time asks Windows).
struct MonthCheck<'a> {
    month: &'a str,
    hour: i64,
    inside: bool,
}

impl MonthCheck<'_> {
    fn inside(&mut self, time: i64) -> bool {
        let hour = time.div_euclid(3600);
        if hour != self.hour {
            self.hour = hour;
            self.inside = time > 0 && month_key(local_time(time)) == self.month;
        }
        self.inside
    }
}

enum ReadOutcome {
    Unchanged,
    Read,
    Truncated,
}

impl CostScanner {
    /// One round over the account folders at time `t`. Returns true when a sum changed (or an account came or went).
    pub fn scan(&mut self, dirs: &[PathBuf], t: i64) -> bool {
        let now = local_time(t);
        let month = month_key(now);
        let mut changed = false;
        if month != self.month {
            self.accounts.clear();
            self.month = month;
            changed = true;
        }
        let before = self.accounts.len();
        self.accounts.retain(|d, _| dirs.contains(d));
        changed |= self.accounts.len() != before;
        // files changed since a day before the local month start (DST margin) or within the listed session days
        let into_month = (now.day as i64 - 1) * 86400 + now.h as i64 * 3600 + now.m as i64 * 60 + now.s as i64;
        let since = (t - into_month - 86400).min(t - (SESSION_DAYS + 1) * 86400);
        for d in dirs {
            if !self.accounts.contains_key(d) {
                self.accounts.insert(d.clone(), AccountScan::default());
                changed = true;
            }
            let mut stats = self.stats;
            let mut outcome = Self::scan_account(self.accounts.get_mut(d).unwrap(), d, t, since, &self.month, &mut stats);
            if matches!(outcome, ReadOutcome::Truncated) {
                // a transcript got shorter: count the account again from zero
                self.accounts.insert(d.clone(), AccountScan::default());
                outcome = Self::scan_account(self.accounts.get_mut(d).unwrap(), d, t, since, &self.month, &mut stats);
                changed = true;
            }
            self.stats = stats;
            changed |= !matches!(outcome, ReadOutcome::Unchanged);
        }
        self.stats.files = self.accounts.values().map(|a| a.files.len()).sum();
        changed
    }

    fn scan_account(acc: &mut AccountScan, dir: &Path, t: i64, since: i64, month: &str, stats: &mut ScanStats) -> ReadOutcome {
        let Ok(projects) = std::fs::read_dir(dir.join("projects")) else { return ReadOutcome::Unchanged };
        // (file, its session, length)
        let mut work: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
        for p in projects.flatten() {
            if !p.file_type().map(|f| f.is_dir()).unwrap_or(false) {
                continue;
            }
            let project = p.path();
            // a project without a change within FRESH_S is listed only every COLD_LIST_S (a new session there shows its
            // cost at most that much later; from then on the project is fresh)
            let state = acc.projects.entry(project.clone()).or_insert((0, None));
            if t - state.0 > FRESH_S && state.1.is_some_and(|l| (0..COLD_LIST_S).contains(&(t - l))) {
                continue;
            }
            state.1 = Some(t);
            let Ok(entries) = std::fs::read_dir(&project) else { continue };
            // name without extension to (mtime, length) of the main transcripts; session folders with their mtime
            let mut mains: HashMap<String, i64> = HashMap::new();
            let mut folders: Vec<(String, i64)> = Vec::new();
            for e in entries.flatten() {
                // Windows gives the metadata from the directory listing without another call
                let Ok(meta) = e.metadata() else { continue };
                let name = e.file_name().to_string_lossy().into_owned();
                let m = unix_mtime(&meta);
                state.0 = state.0.max(m);
                if meta.is_dir() {
                    folders.push((name, m));
                } else if let Some(stem) = name.strip_suffix(".jsonl") {
                    mains.insert(stem.to_string(), m);
                    let path = e.path();
                    if m >= since || acc.files.contains_key(&path) {
                        work.push((path.clone(), path, meta.len()));
                    }
                }
            }
            for (name, dir_m) in folders {
                let main_m = mains.get(&name).copied().unwrap_or(0);
                let activity = dir_m.max(main_m);
                let sdir = project.join(&name);
                if activity < since && !acc.session_dirs.contains_key(&sdir) {
                    continue;
                }
                let fresh = t - activity <= FRESH_S;
                let sd = acc.session_dirs.entry(sdir.clone()).or_default();
                let walk = !sd.walked || sd.dir_mtime != dir_m || fresh;
                if walk {
                    sd.walked = true;
                    sd.dir_mtime = dir_m;
                    let session = project.join(format!("{name}.jsonl"));
                    for (a, m, len) in agent_files(&sdir) {
                        if m >= since || acc.files.contains_key(&a) {
                            work.push((a, session.clone(), len));
                        }
                    }
                }
            }
        }
        let mut outcome = ReadOutcome::Unchanged;
        let AccountScan { files, month: month_tally, sessions, .. } = acc;
        let mut check = MonthCheck { month, hour: i64::MIN, inside: false };
        for (path, session, len) in work {
            let fs = files.entry(path.clone()).or_insert_with(|| FileScan::new(session, path.to_string_lossy().into_owned()));
            if len == fs.pos {
                continue;
            }
            if len < fs.pos {
                return ReadOutcome::Truncated;
            }
            let Ok(mut f) = std::fs::File::open(&path) else { continue };
            if f.seek(SeekFrom::Start(fs.pos)).is_err() {
                continue;
            }
            let tally = sessions.entry(fs.session.clone()).or_default();
            let mut remaining = len - fs.pos;
            let mut buf = vec![0u8; (remaining as usize).min(READ_CHUNK)];
            while remaining > 0 {
                let want = (remaining as usize).min(buf.len());
                let n = match f.read(&mut buf[..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                remaining -= n as u64;
                fs.pos += n as u64;
                stats.bytes_read += n as u64;
                outcome = ReadOutcome::Read;
                fs.feed(&buf[..n], crate::data::MAX_PARTIAL_LINE, |bytes, name| {
                    for line in bytes.split(|&b| b == b'\n') {
                        if let Some(r) = parse_record(line, name) {
                            stats.records += 1;
                            tally.add(&r);
                            if check.inside(r.time) {
                                month_tally.add(&r);
                            }
                        }
                    }
                });
            }
        }
        outcome
    }

    pub fn report(&self) -> CostReport {
        self.accounts
            .iter()
            .map(|(d, a)| {
                (
                    d.clone(),
                    AccountCosts { month: a.month.summary().clone(), sessions: a.sessions.iter().map(|(p, t)| (p.clone(), t.summary().clone())).collect() },
                )
            })
            .collect()
    }
}

// --- Worker thread ---

/// Time between two rounds of the worker.
pub const SCAN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WorkerState {
    dirs: Vec<PathBuf>,
    /// Incremented when the account folders change; `done` is the generation of the last published report.
    generation: u64,
    done: u64,
    report: Option<CostReport>,
    quit: bool,
}

/// Runs `CostScanner` off the window thread every SCAN_INTERVAL; after a changed report it posts `message` to the window.
pub struct CostWorker {
    shared: Arc<(Mutex<WorkerState>, Condvar)>,
}

impl CostWorker {
    pub fn start(window: HWND, message: u32) -> CostWorker {
        let shared: Arc<(Mutex<WorkerState>, Condvar)> = Arc::default();
        let s = shared.clone();
        std::thread::spawn(move || Self::run(s, window, message));
        CostWorker { shared }
    }

    fn run(s: Arc<(Mutex<WorkerState>, Condvar)>, window: HWND, message: u32) {
        let mut scanner = CostScanner::default();
        let mut first = true;
        loop {
            let (dirs, generation) = {
                let g = s.0.lock().unwrap_or_else(|e| e.into_inner());
                if g.quit {
                    return;
                }
                (g.dirs.clone(), g.generation)
            };
            let changed = scanner.scan(&dirs, crate::data::now());
            let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
            if g.quit {
                return;
            }
            if changed || first || g.done != generation {
                g.report = Some(scanner.report());
                if window != 0 {
                    unsafe { PostMessageW(window, message, 0, 0) };
                }
            }
            first = false;
            g.done = generation;
            let start = Instant::now();
            while !g.quit && g.generation == generation {
                let Some(left) = SCAN_INTERVAL.checked_sub(start.elapsed()).filter(|d| !d.is_zero()) else { break };
                g = s.1.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }

    /// Account folders to count; a change starts a round at once.
    pub fn set_accounts(&self, dirs: &[PathBuf]) {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.dirs != dirs {
            g.dirs = dirs.to_vec();
            g.generation += 1;
            self.shared.1.notify_all();
        }
    }

    /// The newest report, if one came since the last call.
    pub fn take(&self) -> Option<CostReport> {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).report.take()
    }

    /// The report for the current account folders is counted and taken (a test snapshot waits for it).
    pub fn ready(&self) -> bool {
        let g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.done == g.generation && g.report.is_none()
    }
}

impl Drop for CostWorker {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
        self.shared.1.notify_all();
    }
}

// --- Texts ---

/// Token count: under 1000 whole, then "12.3k", "210k", "1.2M", "340M" (the decimal mark of the language).
pub fn format_tokens_in(lang: Lang, n: u64) -> String {
    let one = |v: f64, unit: &str| format!("{}{unit}", i18n::decimal(lang, v, 1));
    if n < 1000 {
        n.to_string()
    } else if n < 99_950 {
        one(n as f64 / 1e3, "k")
    } else if n < 999_500 {
        format!("{:.0}k", n as f64 / 1e3)
    } else if n < 99_950_000 {
        one(n as f64 / 1e6, "M")
    } else {
        format!("{:.0}M", n as f64 / 1e6)
    }
}

/// `format_tokens_in` in the current language.
pub fn format_tokens(n: u64) -> String {
    format_tokens_in(i18n::lang(), n)
}

/// Price with two decimals ("3.45", Slovak "3,45").
pub fn format_cost_in(lang: Lang, usd: f64) -> String {
    i18n::decimal(lang, usd.max(0.0), 2)
}

/// `format_cost_in` in the current language.
pub fn format_cost(usd: f64) -> String {
    format_cost_in(i18n::lang(), usd)
}

/// Tokens and price of a session for its list row: "1.2M tokens · 3.45 USD"; without any price only the tokens,
/// with some requests unpriced the price gets "≥".
pub fn session_caption_in(lang: Lang, s: &Summary) -> String {
    let tokens = i18n::tf(lang, Key::Tokens, &[&format_tokens_in(lang, s.usage.total())]);
    let usd = |approx: bool| i18n::tf(lang, Key::Usd, &[&format!("{}{}", if approx { "≥ " } else { "" }, format_cost_in(lang, s.usd))]);
    if s.unpriced.is_empty() {
        format!("{tokens} · {}", usd(false))
    } else if s.usd > 0.0 {
        format!("{tokens} · {}", usd(true))
    } else {
        tokens
    }
}

/// The amount of a monthly sum without the currency: "12.24", or "≥ 12.24" when some requests have no price
/// (a model newer than the built-in price list), so a budget bar never silently understates the spending.
pub fn month_amount_in(lang: Lang, s: &Summary) -> String {
    format!("{}{}", if s.unpriced.is_empty() { "" } else { "≥ " }, format_cost_in(lang, s.usd))
}

/// `text` followed by " · no price: <models>" when some requests of the sum have no price.
pub fn with_unpriced_in(lang: Lang, text: String, s: &Summary) -> String {
    if s.unpriced.is_empty() {
        text
    } else {
        format!("{text} · {}", i18n::tf(lang, Key::NoPrice, &[&s.unpriced.join(", ")]))
    }
}

/// `session_caption_in` in the current language.
pub fn session_caption(s: &Summary) -> String {
    session_caption_in(i18n::lang(), s)
}

/// Token detail of the selected session: "in 12k · out 3.4k · cache write 210k · cache read 1.1M · 3.45 USD · no price: <model>".
pub fn tokens_detail_in(lang: Lang, s: &Summary) -> String {
    let u = &s.usage;
    let f = |n: u64| format_tokens_in(lang, n);
    let mut t = i18n::tf(lang, Key::TokensDetail, &[&f(u.input), &f(u.output), &f(u.cache_write()), &f(u.cache_read)]);
    if s.unpriced.is_empty() || s.usd > 0.0 {
        let value = format!("{}{}", if s.unpriced.is_empty() { "" } else { "≥ " }, format_cost_in(lang, s.usd));
        t += &format!(" · {}", i18n::tf(lang, Key::Usd, &[&value]));
    }
    if !s.unpriced.is_empty() {
        t += &format!(" · {}", i18n::tf(lang, Key::NoPrice, &[&s.unpriced.join(", ")]));
    }
    t
}

/// `tokens_detail_in` in the current language.
pub fn tokens_detail(s: &Summary) -> String {
    tokens_detail_in(i18n::lang(), s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/costs.jsonl");

    fn records(file: &str) -> Vec<Record> {
        FIXTURE.lines().filter_map(|l| parse_record(l.as_bytes(), file)).collect()
    }

    #[test]
    fn oversized_partial_line_is_dropped() {
        let mut fs = FileScan::new(PathBuf::from("s.jsonl"), "s.jsonl".into());
        let feed = |fs: &mut FileScan, b: &[u8]| {
            let mut lines = Vec::new();
            fs.feed(b, 8, |bytes, name| {
                assert_eq!(name, "s.jsonl");
                lines.extend(bytes.split(|&b| b == b'\n').map(|l| String::from_utf8_lossy(l).into_owned()));
            });
            lines
        };
        assert_eq!(feed(&mut fs, b"a\nbbbbbb"), ["a"]);
        // the unfinished line grows over 8 bytes: dropped, then everything up to its newline is skipped
        assert!(feed(&mut fs, b"bbbb").is_empty());
        assert!(fs.rest.is_empty() && fs.skip);
        assert!(feed(&mut fs, b"bbbbbbbbbbbbbbbbbbbb").is_empty());
        assert!(fs.rest.is_empty());
        assert_eq!(feed(&mut fs, b"bb\nc\nd"), ["c"]);
        assert!(!fs.skip);
        assert_eq!(feed(&mut fs, b"d\ne\n"), ["dd", "e"]);
        assert!(fs.rest.is_empty() && !fs.skip);
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn by_model<'a>(r: &'a [Record], model: &str) -> Vec<&'a Record> {
        r.iter().filter(|x| x.model == model).collect()
    }

    #[test]
    fn lines_to_records() {
        let r = records("a.jsonl");
        // user lines, a line without usage and "<synthetic>" give nothing
        assert!(r.iter().all(|x| x.model != "<synthetic>"));
        assert_eq!(r.len(), 11);
        // with cache_creation: 5 minute and 1 hour writes apart; without it: everything as 5 minutes
        let b: Vec<&Record> = r.iter().filter(|x| x.usage.input == 20).collect();
        assert_eq!(b[0].usage.cache_write_5m, 2000);
        assert_eq!(b[0].usage.cache_write_1h, 0);
        assert_eq!(b[1].usage.cache_write_5m, 0);
        assert_eq!(b[1].usage.cache_write_1h, 1000);
        // speed and inference_geo
        let f = r.iter().find(|x| x.fast).unwrap();
        assert!(f.geo_us);
        assert_eq!(f.usage.input, 1000);
        // escapes in strings and nested "model" keys in tool input do not confuse the reader
        assert_eq!(by_model(&r, "claude-opus-5-5").len(), 7);
        assert_eq!(unix_from_iso("2026-12-05T10:00:00Z"), Some(r[0].time));
        assert_eq!(fields(br#"{"a":"x\"}","b":[1,{"c":"]"}],"d":null}"#).iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![&b"a"[..], b"b", b"d"]);
        assert!(contains(b"abcabd", b"abd") && !contains(b"abcab", b"abd") && contains(b"x", b""));
    }

    #[test]
    fn deduplication_keeps_the_largest_output() {
        let mut t = Tally::default();
        for r in records("a.jsonl") {
            t.add(&r);
        }
        let s = t.summary();
        // msg_A three times (output 1, 5, 40) counts once with 40; msg_B with two requestIds twice; msg_C without
        // requestId once in the file (output 9); the unknown model, the November line and the fast line once each
        assert_eq!(s.requests, 8);
        assert_eq!(s.usage.output, 40 + 10 + 10 + 9 + 50 + 1000 + 100 + 30);
        assert_eq!(s.unpriced, vec!["claude-3-7-sonnet-20250219".to_string()]);
        // msg_A alone: Opus 5.5, 10 in, 40 out, 1000 written for 5 minutes, 100 read
        let a = pricing::cost_usd("claude-opus-5-5", &Usage { input: 10, output: 40, cache_write_5m: 1000, cache_write_1h: 0, cache_read: 100 }, false, false)
            .unwrap();
        assert!(close(a, 0.005_86));
        // the same lines from another file: msg_C (no requestId) is new there, the others are known
        let before = s.clone();
        for r in records("b.jsonl") {
            t.add(&r);
        }
        assert_eq!(t.summary().requests, before.requests + 1);
        assert_eq!(t.summary().usage.output, before.usage.output + 9);
        // the price is the sum of the kept records only
        let kept: f64 = [
            a,
            pricing::cost_usd("claude-opus-5-5", &Usage { input: 20, output: 10, cache_write_5m: 2000, ..Default::default() }, false, false).unwrap(),
            pricing::cost_usd("claude-opus-5-5", &Usage { input: 20, output: 10, cache_write_1h: 1000, ..Default::default() }, false, false).unwrap(),
            pricing::cost_usd("claude-sonnet-5-5", &Usage { input: 5, output: 9, ..Default::default() }, false, false).unwrap(),
            pricing::cost_usd("claude-opus-5-5", &Usage { input: 1000, output: 1000, ..Default::default() }, false, false).unwrap(),
            pricing::cost_usd("claude-opus-5-5", &Usage { input: 1000, output: 100, ..Default::default() }, true, true).unwrap(),
            pricing::cost_usd("us.anthropic.claude-sonnet-4-6", &Usage { input: 50, output: 30, ..Default::default() }, false, false).unwrap(),
        ]
        .iter()
        .sum();
        assert!(close(before.usd, kept), "{} {}", before.usd, kept);
    }

    #[test]
    fn month_by_timestamp() {
        let december = unix_from_iso("2026-12-20T12:00:00Z").unwrap();
        let month = month_key(local_time(december));
        let mut check = MonthCheck { month: &month, hour: i64::MIN, inside: false };
        let r = records("a.jsonl");
        let november: Vec<&Record> = r.iter().filter(|x| !check.inside(x.time)).collect();
        // only the line from 30 November (noon UTC is 30 November in every time zone within 11 hours)
        assert_eq!(november.len(), 1);
        assert_eq!(november[0].usage.output, 1000);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-costs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn set_mtime(p: &Path, unix: i64) {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES and FILE_FLAG_BACKUP_SEMANTICS: works for a folder too
        let f = std::fs::File::options().access_mode(0x100).custom_flags(0x0200_0000).open(p).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(unix as u64)).unwrap();
    }

    fn line(id: &str, req: &str, time: &str, output: u64) -> String {
        format!(
            r#"{{"type":"assistant","requestId":"{req}","timestamp":"{time}","message":{{"id":"{id}","model":"claude-opus-5-5","role":"assistant","content":[],"usage":{{"input_tokens":1000,"output_tokens":{output},"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#
        )
    }

    #[test]
    fn scanner_appends_truncates_and_skips_old_files() {
        let home = temp_dir("scan");
        let account = home.join(".claude");
        let project = account.join("projects").join("C--work-demo");
        std::fs::create_dir_all(project.join("s1").join("subagents")).unwrap();
        let t = unix_from_iso("2026-12-20T12:00:00Z").unwrap();
        let recent = unix_from_iso("2026-12-10T12:00:00Z").unwrap();
        let main = project.join("s1.jsonl");
        let agent = project.join("s1").join("subagents").join("agent-abc.jsonl");
        let old = project.join("s0.jsonl");
        std::fs::write(&main, format!("{}\n{}\n", line("m1", "r1", "2026-12-10T10:00:00Z", 5), line("m1", "r1", "2026-12-10T10:00:01Z", 50))).unwrap();
        // the agent repeats m1 (counted once per session and account) and adds m2
        std::fs::write(&agent, format!("{}\n{}\n", line("m1", "r1", "2026-12-10T10:00:01Z", 50), line("m2", "r2", "2026-12-10T10:05:00Z", 100))).unwrap();
        // last changed in October: never read, even though its line is from December
        std::fs::write(&old, format!("{}\n", line("m9", "r9", "2026-12-01T10:00:00Z", 999))).unwrap();
        set_mtime(&main, recent);
        set_mtime(&agent, recent);
        set_mtime(&old, unix_from_iso("2026-10-01T12:00:00Z").unwrap());
        // the folders too: the test must not depend on the day it runs
        set_mtime(&project.join("s1").join("subagents"), recent);
        set_mtime(&project.join("s1"), recent);
        set_mtime(&project, recent);
        let dirs = vec![account.clone()];
        let mut sc = CostScanner::default();
        assert!(sc.scan(&dirs, t));
        let rep = sc.report();
        let acc = &rep[&account];
        assert_eq!(acc.month.requests, 2);
        assert_eq!(acc.month.usage.output, 150);
        assert_eq!(acc.sessions[&main].usage.output, 150);
        assert!(!acc.sessions.contains_key(&old));
        // nothing changed: nothing read
        let read = sc.stats.bytes_read;
        assert!(!sc.scan(&dirs, t));
        assert_eq!(sc.stats.bytes_read, read);
        // an appended line (and a half-written one) is added; the half line counts once it is complete
        let half = line("m3", "r3", "2026-12-11T09:00:00Z", 7);
        {
            use std::io::Write;
            let mut f = std::fs::File::options().append(true).open(&main).unwrap();
            write!(f, "{}\n{}", line("m2", "r2", "2026-12-10T10:05:00Z", 120), &half[..40]).unwrap();
        }
        set_mtime(&main, recent + 60);
        // a project without a fresh change is listed again only after COLD_LIST_S
        assert!(!sc.scan(&dirs, t + 10));
        assert!(sc.scan(&dirs, t + 100));
        let acc = &sc.report()[&account];
        assert_eq!(acc.month.usage.output, 50 + 120);
        assert_eq!(acc.month.requests, 2);
        {
            use std::io::Write;
            let mut f = std::fs::File::options().append(true).open(&main).unwrap();
            writeln!(f, "{}", &half[40..]).unwrap();
        }
        set_mtime(&main, recent + 120);
        sc.scan(&dirs, t + 200);
        assert_eq!(sc.report()[&account].month.usage.output, 50 + 120 + 7);
        // a shorter file: the account is counted again from zero
        std::fs::write(&main, format!("{}\n", line("m1", "r1", "2026-12-10T10:00:00Z", 5))).unwrap();
        set_mtime(&main, recent + 180);
        assert!(sc.scan(&dirs, t + 300));
        let acc = &sc.report()[&account];
        assert_eq!(acc.month.usage.output, 50 + 100, "m1 from the agent wins with 50, m2 from the agent");
        assert_eq!(acc.month.requests, 2);
        // another month: everything forgotten and counted again, the December lines do not belong to January
        let january = unix_from_iso("2027-01-20T12:00:00Z").unwrap();
        assert!(sc.scan(&dirs, january));
        let acc = &sc.report()[&account];
        assert_eq!(acc.month.requests, 0);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn texts() {
        let (en, sk) = (Lang::En, Lang::Sk);
        assert_eq!(format_tokens_in(en, 999), "999");
        assert_eq!(format_tokens_in(en, 12_345), "12.3k");
        assert_eq!(format_tokens_in(sk, 12_345), "12,3k");
        assert_eq!(format_tokens_in(en, 210_000), "210k");
        assert_eq!(format_tokens_in(sk, 1_234_567), "1,2M");
        assert_eq!(format_tokens_in(en, 340_000_000), "340M");
        assert_eq!(format_cost_in(sk, 3.454), "3,45");
        assert_eq!(format_cost_in(en, 3.454), "3.45");
        let mut s = Summary {
            usage: Usage { input: 12_000, output: 3_400, cache_write_5m: 200_000, cache_write_1h: 10_000, cache_read: 1_100_000 },
            usd: 3.45,
            requests: 3,
            unpriced: vec![],
        };
        assert_eq!(session_caption_in(sk, &s), "1,3M tok · 3,45 USD");
        assert_eq!(session_caption_in(en, &s), "1.3M tokens · 3.45 USD");
        assert_eq!(month_amount_in(en, &s), "3.45");
        assert_eq!(with_unpriced_in(en, "x".into(), &s), "x");
        assert_eq!(tokens_detail_in(en, &s), "in 12.0k · out 3.4k · cache write 210k · cache read 1.1M · 3.45 USD");
        assert!(tokens_detail_in(sk, &s).ends_with("1,1M · 3,45 USD"));
        s.unpriced = vec!["claude-x".into()];
        assert_eq!(session_caption_in(en, &s), "1.3M tokens · ≥ 3.45 USD");
        assert_eq!(month_amount_in(en, &s), "≥ 3.45");
        assert_eq!(month_amount_in(sk, &s), "≥ 3,45");
        assert_eq!(with_unpriced_in(en, "this month".into(), &s), "this month · no price: claude-x");
        assert!(tokens_detail_in(en, &s).ends_with("≥ 3.45 USD · no price: claude-x"));
        assert!(tokens_detail_in(sk, &s).contains("≥ 3,45 USD · ") && tokens_detail_in(sk, &s).ends_with("claude-x"));
        s.usd = 0.0;
        assert_eq!(session_caption_in(en, &s), "1.3M tokens");
        assert!(tokens_detail_in(en, &s).ends_with("cache read 1.1M · no price: claude-x"));
    }

    #[test]
    fn duplicate_with_smaller_output_keeps_the_larger() {
        let r = |output: u64| Record {
            key: Some(42),
            model: "claude-x-unpriced".into(),
            time: 0,
            usage: Usage { input: 1, output, ..Default::default() },
            fast: false,
            geo_us: false,
        };
        let mut t = Tally::default();
        t.add(&r(30));
        t.add(&r(12)); // a later, smaller copy of the same request: the earlier larger one stays
        t.add(&r(30)); // a tie keeps the first one
        let s = t.summary();
        assert_eq!((s.usage.output, s.usage.input, s.requests), (30, 1, 1));
    }
}
