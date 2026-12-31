// Tokens and API-equivalent cost from the Claude Code transcripts (read only), the way ccusage counts them.
// One reply is written as several lines (thinking, text, tool use) with the same message.id and requestId while
// output_tokens grows during the stream: per key only the line with the largest output_tokens counts.
// Sessions (main transcript plus its agents) and the current month of each account are counted in a worker thread
// that reads only the bytes appended since the last round.
use crate::data::{agent_files, local_time, month_key, unix_from_iso, unix_mtime, SESSION_DAYS};
use crate::ffi::{PostMessageW, HWND};
use crate::i18n::{self, Key, Lang};
use crate::json::{parse, J};
use crate::pricing;
use crate::watch::{classify, Changes, Item, Watch};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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

impl Summary {
    /// The sum of two folders of one account.
    pub fn plus(&mut self, o: &Summary) {
        self.usage.add(&o.usage);
        self.usd += o.usd;
        self.requests += o.requests;
        self.unpriced.extend(o.unpriced.iter().filter(|m| !self.unpriced.contains(m)).cloned().collect::<Vec<_>>());
        self.unpriced.sort();
        self.unpriced.truncate(MAX_UNPRICED);
    }
}

/// What is kept per counted request: its tokens (u32 keeps it small) and the number of its price in `Tally::prices`.
#[derive(Clone, Copy)]
struct Kept {
    tokens: [u32; 5],
    price: u16,
}

impl Kept {
    fn new(u: &Usage, price: u16) -> Kept {
        let c = |v: u64| v.min(u32::MAX as u64) as u32;
        Kept { tokens: [c(u.input), c(u.output), c(u.cache_write_5m), c(u.cache_write_1h), c(u.cache_read)], price }
    }
    fn usage(&self) -> Usage {
        let t = self.tokens.map(u64::from);
        Usage { input: t[0], output: t[1], cache_write_5m: t[2], cache_write_1h: t[3], cache_read: t[4] }
    }
}

/// `Kept` with its key in 30 bytes: a month can have hundreds of thousands of requests.
#[derive(Clone, Copy)]
#[repr(C, packed)]
struct Packed {
    key: u64,
    tokens: [u32; 5],
    price: u16,
}

/// Sum with deduplication: per key the record with the largest output_tokens (on a tie the first one).
#[derive(Default)]
pub struct Tally {
    /// The newest requests; merged into `kept` when there are more than a small part of it.
    recent: HashMap<u64, Kept>,
    /// All others, sorted by key.
    kept: Vec<Packed>,
    /// Model, fast, geo_us: what the price of a request depends on besides its tokens.
    prices: Vec<(String, bool, bool)>,
    sum: Summary,
}

impl Tally {
    pub fn add(&mut self, r: &Record) {
        let usd = pricing::cost_usd(&r.model, &r.usage, r.fast, r.geo_us);
        if usd.is_none() && self.sum.unpriced.len() < MAX_UNPRICED && !self.sum.unpriced.contains(&r.model) {
            self.sum.unpriced.push(r.model.clone());
            self.sum.unpriced.sort();
        }
        let new = Kept::new(&r.usage, self.price_number(r));
        if let Some(key) = r.key {
            if let Some(old) = self.recent.get_mut(&key) {
                if new.tokens[1] > old.tokens[1] {
                    let old = std::mem::replace(old, new);
                    self.replace(&old, &new, usd);
                }
                return;
            }
            if let Ok(i) = self.kept.binary_search_by_key(&key, |p| p.key) {
                let Packed { tokens, price, .. } = self.kept[i];
                if new.tokens[1] > tokens[1] {
                    self.kept[i] = Packed { key, tokens: new.tokens, price: new.price };
                    self.replace(&Kept { tokens, price }, &new, usd);
                }
                return;
            }
            self.recent.insert(key, new);
            if self.recent.len() > (self.kept.len() / 32).max(64) {
                self.merge();
            }
        }
        self.sum.usage.add(&new.usage());
        self.sum.usd += usd.unwrap_or(0.0);
        self.sum.requests += 1;
    }

    fn replace(&mut self, old: &Kept, new: &Kept, usd: Option<f64>) {
        self.sum.usage.sub(&old.usage());
        let paid = self.prices.get(old.price as usize).and_then(|(m, fast, geo)| pricing::cost_usd(m, &old.usage(), *fast, *geo));
        if let Some(paid) = paid {
            self.sum.usd = (self.sum.usd - paid).max(0.0);
        }
        self.sum.usage.add(&new.usage());
        self.sum.usd += usd.unwrap_or(0.0);
    }

    fn price_number(&mut self, r: &Record) -> u16 {
        if let Some(i) = self.prices.iter().position(|(m, fast, geo)| *m == r.model && *fast == r.fast && *geo == r.geo_us) {
            return i as u16;
        }
        // more than 65,000 different models: a damaged file, not a price list
        if self.prices.len() < u16::MAX as usize {
            self.prices.push((r.model.clone(), r.fast, r.geo_us));
            return (self.prices.len() - 1) as u16;
        }
        u16::MAX
    }

    /// Moves `recent` into the sorted `kept`, from the back so that nothing is copied aside.
    fn merge(&mut self) {
        let mut new: Vec<Packed> = self.recent.drain().map(|(key, k)| Packed { key, tokens: k.tokens, price: k.price }).collect();
        new.sort_unstable_by_key(|p| p.key);
        let mut i = self.kept.len();
        self.kept.reserve_exact(new.len());
        self.kept.extend_from_slice(&new);
        let mut to = self.kept.len();
        while let Some(&n) = new.last() {
            to -= 1;
            if i > 0 && { self.kept[i - 1].key } > { n.key } {
                i -= 1;
                self.kept[to] = self.kept[i];
            } else {
                self.kept[to] = n;
                new.pop();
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
    /// False: only the sessions were counted, because the window shows no monthly sum of this account.
    pub month_counted: bool,
    pub sessions: HashMap<PathBuf, Summary>,
}

/// Account folder to its costs.
pub type CostReport = HashMap<PathBuf, AccountCosts>;

/// Appended bytes are read in pieces of this size (a month can be hundreds of MB).
pub const READ_CHUNK: usize = 1024 * 1024;
/// Session folders changed within this time are walked for new agent transcripts every round.
const FRESH_S: i64 = 3600;
/// The folders are listed this often; in between a watch tells which transcripts changed. When it lost changes, all of
/// them are listed at once, but never more often than this; without a watch the project folders with a fresh change every round.
const COLD_LIST_S: i64 = 60;
/// A session without a change for this long keeps only its sum. When it goes on, its transcripts are read once more.
const SEAL_S: i64 = 86400;

struct FileScan {
    pos: u64,
    rest: Vec<u8>,
    /// An unfinished line grew over the limit and was dropped: skip up to its newline.
    skip: bool,
    /// Main transcript of the session this file belongs to.
    session: Arc<Path>,
}

impl FileScan {
    fn new(session: Arc<Path>) -> FileScan {
        FileScan { pos: 0, rest: Vec::new(), skip: false, session }
    }

    /// Hands the whole lines of a freshly read piece (the rest of the previous piece plus this one up to the last
    /// newline) to `f` and keeps the unfinished last line. A last line over `cap` bytes is dropped and the next piece
    /// is skipped up to its newline.
    fn feed(&mut self, mut chunk: &[u8], cap: usize, mut f: impl FnMut(&[u8])) {
        if self.skip {
            let Some(i) = chunk.iter().position(|&b| b == b'\n') else { return };
            chunk = &chunk[i + 1..];
            self.skip = false;
        }
        if let Some(last) = chunk.iter().rposition(|&b| b == b'\n') {
            if self.rest.is_empty() {
                f(&chunk[..last]);
            } else {
                let mut joined = std::mem::take(&mut self.rest);
                joined.extend_from_slice(&chunk[..last]);
                f(&joined);
            }
            chunk = &chunk[last + 1..];
        }
        self.rest.extend_from_slice(chunk);
        if self.rest.len() > cap {
            self.rest = Vec::new();
            self.skip = true;
        }
    }

    /// Reads up to `remaining` bytes from the current place of `f` and hands every usage record of the whole lines to
    /// `on`. Gives the number of bytes read.
    fn read(&mut self, f: &mut std::fs::File, mut remaining: u64, path: &Path, mut on: impl FnMut(&Record)) -> u64 {
        let name = path.to_string_lossy();
        let mut buf = vec![0u8; remaining.min(READ_CHUNK as u64) as usize];
        let mut total = 0;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = match f.read(&mut buf[..want]) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            remaining -= n as u64;
            self.pos += n as u64;
            total += n as u64;
            self.feed(&buf[..n], crate::data::MAX_PARTIAL_LINE, |bytes| {
                bytes.split(|&b| b == b'\n').filter_map(|line| parse_record(line, &name)).for_each(|r| on(&r));
            });
        }
        total
    }
}

/// The sum of a session; with `tally` None ("sealed") without the memory of its single requests.
#[derive(Default)]
struct SessionSum {
    tally: Option<Tally>,
    sealed: Summary,
    changed_at: i64,
}

impl SessionSum {
    fn summary(&self) -> &Summary {
        self.tally.as_ref().map_or(&self.sealed, Tally::summary)
    }

    fn seal_if_idle(&mut self, t: i64) {
        if t - self.changed_at > SEAL_S {
            if let Some(tally) = self.tally.take() {
                self.sealed = tally.sum;
            }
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
    watch: Watch,
    /// Time of the last round that listed the folders, and whether changes were lost since then.
    listed_at: Option<i64>,
    lost: bool,
    /// The watch could not say what changed, so a transcript of a session that rests may have changed too: its folder is
    /// walked again, for all of them together at most every COLD_LIST_S.
    missed: bool,
    walked_all_at: i64,
    /// Without the monthly sum only sessions of the last days are read.
    with_month: bool,
    /// Project folder to (newest change seen in it, time of the last listing).
    projects: HashMap<PathBuf, (i64, Option<i64>)>,
    files: HashMap<PathBuf, FileScan>,
    session_dirs: HashMap<PathBuf, SessionDir>,
    month: Tally,
    sessions: HashMap<Arc<Path>, SessionSum>,
}

impl AccountScan {
    /// The transcripts the watch reported since the last round. Sets `lost` when only a listing can tell.
    fn changed_files(&mut self, account: &Path, root: &Path, t: i64, since: i64) -> Vec<Work> {
        let Changes::Known(changes) = self.watch.poll(account, t) else {
            self.lost = true;
            self.missed = true;
            return Vec::new();
        };
        let mut files: HashMap<PathBuf, PathBuf> = HashMap::new();
        for c in &changes {
            let (file, session) = match classify(root, c) {
                Item::Main(p) => (p.clone(), p),
                Item::Agent { file, session } => (file, session),
                Item::Unclear => {
                    self.lost = true;
                    continue;
                }
                // a transcript in a new folder is reported by itself; a folder moved here waits for the next listing
                Item::SessionFolder(_) | Item::Other => continue,
            };
            // the project folder under a short name: the same file must not count twice
            let short = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().contains('~')) && !self.projects.contains_key(p);
            if session.parent().is_some_and(short) {
                self.lost = true;
                continue;
            }
            if !self.with_month && !self.sessions.contains_key(session.as_path()) {
                // an old session goes on, whose other transcripts were not needed so far
                let agents = agent_files(&session.with_extension("")).into_iter().filter(|(_, mtime, _)| *mtime >= since);
                files.extend(agents.map(|(p, _, _)| (p, session.clone())));
                files.insert(session.clone(), session.clone());
            }
            files.insert(file, session);
        }
        let mut work = Vec::new();
        for (file, session) in files {
            match std::fs::metadata(&file) {
                Ok(m) if m.is_file() => work.push(Work { len: m.len(), mtime: unix_mtime(&m), file, session }),
                Ok(_) => {}
                // held by another program for a moment: asked again after the next listing
                Err(e) => self.lost |= e.kind() != std::io::ErrorKind::NotFound,
            }
        }
        work
    }

    /// The transcripts found in the folders; None when the folder cannot be read.
    fn list(&mut self, root: &Path, t: i64, since: i64) -> Option<Vec<Work>> {
        let projects = std::fs::read_dir(root).ok()?;
        self.listed_at = Some(t);
        self.lost = false;
        let all = self.missed && self.watch.is_on() && !(0..COLD_LIST_S).contains(&(t - self.walked_all_at));
        if all {
            self.missed = false;
            self.walked_all_at = t;
        }
        let mut work = Vec::new();
        for p in projects.flatten() {
            if !p.file_type().map(|f| f.is_dir()).unwrap_or(false) {
                continue;
            }
            let project = p.path();
            // a project without a change within FRESH_S is listed only every COLD_LIST_S
            let state = self.projects.entry(project.clone()).or_insert((0, None));
            if !all && t - state.0 > FRESH_S && state.1.is_some_and(|l| (0..COLD_LIST_S).contains(&(t - l))) {
                continue;
            }
            state.1 = Some(t);
            let Ok(entries) = std::fs::read_dir(&project) else { continue };
            // name without extension to mtime of the main transcripts; session folders with their mtime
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
                    if m >= since || self.files.contains_key(&path) {
                        work.push(Work { file: path.clone(), session: path, len: meta.len(), mtime: m });
                    }
                }
            }
            for (name, dir_m) in folders {
                let main_m = mains.get(&name).copied().unwrap_or(0);
                let sdir = project.join(&name);
                let session = project.join(format!("{name}.jsonl"));
                // agents can work on for hours while the main transcript rests
                let agents_m = self.sessions.get(session.as_path()).map_or(0, |s| s.changed_at);
                let activity = dir_m.max(main_m).max(agents_m);
                if activity < since && !self.session_dirs.contains_key(&sdir) {
                    continue;
                }
                let fresh = t - activity <= FRESH_S;
                let sd = self.session_dirs.entry(sdir.clone()).or_default();
                let walk = !sd.walked || sd.dir_mtime != dir_m || fresh || all;
                if walk {
                    sd.walked = true;
                    sd.dir_mtime = dir_m;
                    for (file, mtime, len) in agent_files(&sdir) {
                        if mtime >= since || self.files.contains_key(&file) {
                            work.push(Work { file, session: session.clone(), len, mtime });
                        }
                    }
                }
            }
        }
        Some(work)
    }

    /// Reads what was added to the files of one session.
    fn read_session(&mut self, group: &mut [Work], month: &str, stats: &mut ScanStats) -> ReadOutcome {
        let known = |s: &Self, w: &Work| s.files.get(&w.file).map_or(0, |f| f.pos);
        for w in group.iter_mut().filter(|w| w.len < known(self, w)) {
            // a directory listing can lag behind a file that is being written: only the file itself knows
            w.len = std::fs::metadata(&w.file).map_or(known(self, w), |m| m.len());
        }
        if group.iter().any(|w| w.len < known(self, w)) {
            return ReadOutcome::Truncated;
        }
        if group.iter().all(|w| w.len == known(self, w)) {
            return ReadOutcome::Unchanged;
        }
        // a sealed session is read again only when something new can really be read
        let sealed = self.sessions.get(group[0].session.as_path()).is_some_and(|s| s.tally.is_none());
        if sealed && !group.iter().any(|w| w.len != known(self, w) && std::fs::File::open(&w.file).is_ok()) {
            self.lost = true;
            return ReadOutcome::Unchanged;
        }
        let session: Arc<Path> = Arc::from(group[0].session.as_path());
        let mut sum = match self.sessions.remove(&session) {
            Some(s) if s.tally.is_none() => SessionSum { tally: Some(self.reopen(&session, &s, stats)), ..s },
            Some(s) => s,
            None => SessionSum::default(),
        };
        let tally = sum.tally.get_or_insert_default();
        let mut check = MonthCheck { month, hour: i64::MIN, inside: false };
        let mut outcome = ReadOutcome::Unchanged;
        let with_month = self.with_month;
        for w in group {
            if w.len == known(self, w) {
                continue;
            }
            let Ok(mut f) = std::fs::File::open(&w.file) else {
                self.lost = true;
                continue;
            };
            let fs = self.files.entry(w.file.clone()).or_insert_with(|| FileScan::new(session.clone()));
            if f.seek(SeekFrom::Start(fs.pos)).is_err() {
                continue;
            }
            // up to the end as it is now: the length from a listing can lag behind for hours when a program keeps the file open
            let len = f.metadata().map_or(w.len, |m| m.len()).max(w.len);
            let month_tally = &mut self.month;
            let read = fs.read(&mut f, len - fs.pos, &w.file, |r| {
                stats.records += 1;
                tally.add(r);
                if with_month && check.inside(r.time) {
                    month_tally.add(r);
                }
            });
            stats.bytes_read += read;
            if read > 0 {
                outcome = ReadOutcome::Read;
            }
            sum.changed_at = sum.changed_at.max(w.mtime);
        }
        self.sessions.insert(session, sum);
        outcome
    }

    /// The tally of a sealed session that goes on: the part of its files counted so far is read again. When a file is
    /// gone, the sealed sum stays as the base.
    fn reopen(&self, session: &Arc<Path>, sum: &SessionSum, stats: &mut ScanStats) -> Tally {
        let mut tally = Tally::default();
        for (path, fs) in self.files.iter().filter(|(_, fs)| fs.session == *session && fs.pos > 0) {
            let read = std::fs::File::open(path).map_or(0, |mut f| FileScan::new(session.clone()).read(&mut f, fs.pos, path, |r| tally.add(r)));
            stats.bytes_read += read;
            if read != fs.pos {
                return Tally { sum: sum.sealed.clone(), ..Tally::default() };
            }
        }
        tally
    }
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

/// A transcript to look at: the file, its session, its length and change time.
struct Work {
    file: PathBuf,
    session: PathBuf,
    len: u64,
    mtime: i64,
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
    /// `scan_accounts` with the monthly sum of every account.
    pub fn scan(&mut self, dirs: &[PathBuf], t: i64) -> bool {
        self.scan_accounts(&dirs.iter().map(|d| (d.clone(), true)).collect::<Vec<_>>(), t)
    }

    /// One round over the account folders (and whether the monthly sum is wanted) at time `t`. Returns true when a sum
    /// changed (or an account came or went).
    pub fn scan_accounts(&mut self, dirs: &[(PathBuf, bool)], t: i64) -> bool {
        let now = local_time(t);
        let month = month_key(now);
        let mut changed = false;
        if month != self.month {
            self.accounts.clear();
            self.month = month;
            changed = true;
        }
        let before = self.accounts.len();
        self.accounts.retain(|d, a| dirs.iter().any(|(x, month)| x == d && *month == a.with_month));
        changed |= self.accounts.len() != before;
        // files changed since a day before the local month start (DST margin) or within the listed session days
        let into_month = (now.day as i64 - 1) * 86400 + now.h as i64 * 3600 + now.m as i64 * 60 + now.s as i64;
        let since = (t - into_month - 86400).min(t - (SESSION_DAYS + 1) * 86400);
        for (d, with_month) in dirs {
            let empty = || AccountScan { with_month: *with_month, ..Default::default() };
            if !self.accounts.contains_key(d) {
                self.accounts.insert(d.clone(), empty());
                changed = true;
            }
            let mut stats = self.stats;
            let mut outcome = Self::scan_account(self.accounts.get_mut(d).unwrap(), d, t, since, &self.month, &mut stats);
            if matches!(outcome, ReadOutcome::Truncated) {
                // a transcript got shorter: count the account again from zero
                self.accounts.insert(d.clone(), empty());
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
        let root = dir.join("projects");
        let due = acc.listed_at.is_none_or(|l| !(0..COLD_LIST_S).contains(&(t - l)));
        if due {
            acc.watch.check_place();
        }
        let mut work = acc.changed_files(dir, &root, t, since);
        if due || acc.lost {
            let Some(all) = acc.list(&root, t, since) else {
                acc.lost = true;
                return ReadOutcome::Unchanged;
            };
            // what was reported stays: the listing leaves out the folders of sessions that rest
            let reported: HashSet<PathBuf> = work.iter().map(|w| w.file.clone()).collect();
            work.extend(all.into_iter().filter(|w| !reported.contains(&w.file)));
            if !acc.with_month {
                // whole sessions: one that still goes on also needs its older agent transcripts
                let recent = t - (SESSION_DAYS + 1) * 86400;
                let shown: HashSet<PathBuf> = work.iter().filter(|w| w.mtime >= recent).map(|w| w.session.clone()).collect();
                work.retain(|w| shown.contains(&w.session));
            }
            acc.sessions.values_mut().for_each(|s| s.seal_if_idle(t));
        }
        // the files of one session after another: only one of the old sessions is in memory at a time
        work.sort_unstable_by(|a, b| a.session.cmp(&b.session).then_with(|| a.file.cmp(&b.file)));
        let mut outcome = ReadOutcome::Unchanged;
        for group in work.chunk_by_mut(|a, b| a.session == b.session) {
            match acc.read_session(group, month, stats) {
                ReadOutcome::Unchanged => {}
                ReadOutcome::Read => outcome = ReadOutcome::Read,
                ReadOutcome::Truncated => return ReadOutcome::Truncated,
            }
            if let Some(s) = acc.sessions.get_mut(group[0].session.as_path()) {
                s.seal_if_idle(t);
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
                    AccountCosts {
                        month: a.month.summary().clone(),
                        month_counted: a.with_month,
                        sessions: a.sessions.iter().map(|(p, t)| (p.to_path_buf(), t.summary().clone())).collect(),
                    },
                )
            })
            .collect()
    }
}

// --- The counted sums on disk ---

/// Names the format; the version of TrayHawk is in the file too, because its prices are part of the sums.
const SAVED: &str = "TrayHawk sums 1";
/// Between two times the sums are written.
const SAVE_EVERY: Duration = Duration::from_secs(15 * 60);

/// Writes numbers and texts one after another.
#[derive(Default)]
struct Bytes(Vec<u8>);

impl Bytes {
    fn num(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn text(&mut self, s: &str) {
        self.num(s.len() as u64);
        self.0.extend_from_slice(s.as_bytes());
    }
    fn path(&mut self, p: &Path) {
        self.text(&p.to_string_lossy());
    }
    fn summary(&mut self, s: &Summary) {
        for v in [s.usage.input, s.usage.output, s.usage.cache_write_5m, s.usage.cache_write_1h, s.usage.cache_read, s.usd.to_bits(), s.requests] {
            self.num(v);
        }
        self.num(s.unpriced.len() as u64);
        s.unpriced.iter().for_each(|m| self.text(m));
    }
    fn tally(&mut self, t: &Tally) {
        self.summary(&t.sum);
        self.num(t.prices.len() as u64);
        for (model, fast, geo) in &t.prices {
            self.text(model);
            self.num(*fast as u64 | (*geo as u64) << 1);
        }
        let mut kept: Vec<Packed> = t.recent.iter().map(|(&key, k)| Packed { key, tokens: k.tokens, price: k.price }).chain(t.kept.iter().copied()).collect();
        kept.sort_unstable_by_key(|p| p.key);
        self.num(kept.len() as u64);
        for p in &kept {
            let Packed { key, tokens, price } = *p;
            self.num(key);
            tokens.iter().for_each(|v| self.0.extend_from_slice(&v.to_le_bytes()));
            self.0.extend_from_slice(&price.to_le_bytes());
        }
    }
}

/// Reads what `Bytes` wrote; None as soon as anything does not fit.
struct Taken<'a>(&'a [u8]);

impl<'a> Taken<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn num(&mut self) -> Option<u64> {
        self.bytes(8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }
    /// A number of items of at least `size` bytes each.
    fn count(&mut self, size: usize) -> Option<usize> {
        self.num().map(|n| n as usize).filter(|n| n.checked_mul(size).is_some_and(|b| b <= self.0.len()))
    }
    fn text(&mut self) -> Option<String> {
        let n = self.count(1)?;
        String::from_utf8(self.bytes(n)?.to_vec()).ok()
    }
    fn path(&mut self) -> Option<PathBuf> {
        self.text().map(PathBuf::from)
    }
    fn summary(&mut self) -> Option<Summary> {
        let mut v = [0; 7];
        for x in &mut v {
            *x = self.num()?;
        }
        let usage = Usage { input: v[0], output: v[1], cache_write_5m: v[2], cache_write_1h: v[3], cache_read: v[4] };
        let unpriced = (0..self.count(8)?).map(|_| self.text()).collect::<Option<_>>()?;
        Some(Summary { usage, usd: f64::from_bits(v[5]), requests: v[6], unpriced })
    }
    fn tally(&mut self) -> Option<Tally> {
        let sum = self.summary()?;
        let prices = (0..self.count(16)?).map(|_| Some((self.text()?, self.num()?))).collect::<Option<Vec<_>>>()?;
        let prices = prices.into_iter().map(|(model, f)| (model, f & 1 != 0, f & 2 != 0)).collect();
        let kept = (0..self.count(30)?)
            .map(|_| {
                let key = self.num()?;
                let mut tokens = [0; 5];
                for t in &mut tokens {
                    *t = u32::from_le_bytes(self.bytes(4)?.try_into().unwrap());
                }
                Some(Packed { key, tokens, price: u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()) })
            })
            .collect::<Option<_>>()?;
        Some(Tally { recent: HashMap::new(), kept, prices, sum })
    }
}

fn checksum(b: &[u8]) -> u64 {
    b.chunks(8).fold(0xcbf2_9ce4_8422_2325, |h, c| {
        let mut v = [0; 8];
        v[..c.len()].copy_from_slice(c);
        (h ^ u64::from_le_bytes(v)).wrapping_mul(0x0100_0000_01b3).rotate_left(23)
    })
}

impl CostScanner {
    /// The sums and how far every transcript was counted: paths and numbers, nothing of what was said.
    fn to_bytes(&self) -> Vec<u8> {
        let mut b = Bytes::default();
        b.text(SAVED);
        b.text(env!("CARGO_PKG_VERSION"));
        b.text(&self.month);
        b.num(self.accounts.len() as u64);
        for (dir, a) in &self.accounts {
            b.path(dir);
            b.num(a.with_month as u64);
            b.tally(&a.month);
            b.num(a.sessions.len() as u64);
            let mut place: HashMap<&Path, u64> = HashMap::new();
            for (i, (path, s)) in a.sessions.iter().enumerate() {
                place.insert(path, i as u64);
                b.path(path);
                b.num(s.changed_at as u64);
                b.num(s.tally.is_some() as u64);
                match &s.tally {
                    Some(t) => b.tally(t),
                    None => b.summary(&s.sealed),
                }
            }
            let files: Vec<_> = a.files.iter().filter_map(|(p, f)| Some((p, f, *place.get(&*f.session)?))).collect();
            b.num(files.len() as u64);
            for (path, f, session) in files {
                b.path(path);
                // an unfinished last line is read again
                b.num(f.pos - f.rest.len() as u64);
                b.num(f.skip as u64);
                b.num(session);
            }
        }
        let sum = checksum(&b.0);
        b.num(sum);
        b.0
    }

    /// None: not written by this version, or damaged. Then everything is counted anew.
    fn from_bytes(b: &[u8]) -> Option<CostScanner> {
        let (b, sum) = b.split_at_checked(b.len().checked_sub(8)?)?;
        if checksum(b) != u64::from_le_bytes(sum.try_into().ok()?) {
            return None;
        }
        let mut t = Taken(b);
        if t.text()? != SAVED || t.text()? != env!("CARGO_PKG_VERSION") {
            return None;
        }
        let mut sc = CostScanner { month: t.text()?, ..Default::default() };
        for _ in 0..t.count(8)? {
            let dir = t.path()?;
            let mut a = AccountScan { with_month: t.num()? != 0, month: t.tally()?, ..Default::default() };
            let mut paths: Vec<Arc<Path>> = Vec::new();
            for _ in 0..t.count(8)? {
                let path: Arc<Path> = Arc::from(t.path()?);
                let changed_at = t.num()? as i64;
                let s = if t.num()? != 0 {
                    SessionSum { tally: Some(t.tally()?), sealed: Summary::default(), changed_at }
                } else {
                    SessionSum { tally: None, sealed: t.summary()?, changed_at }
                };
                paths.push(path.clone());
                a.sessions.insert(path, s);
            }
            for _ in 0..t.count(8)? {
                let path = t.path()?;
                let (pos, skip) = (t.num()?, t.num()? != 0);
                let session = paths.get(t.num()? as usize)?.clone();
                a.files.insert(path, FileScan { pos, skip, ..FileScan::new(session) });
            }
            sc.accounts.insert(dir, a);
        }
        Some(sc)
    }

    /// Written aside first, so a file is never half written.
    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let aside = file.with_extension("new");
        std::fs::write(&aside, self.to_bytes())?;
        std::fs::rename(&aside, file)
    }

    pub fn load(file: &Path) -> Option<CostScanner> {
        Self::from_bytes(&std::fs::read(file).ok()?)
    }
}

// --- Worker thread ---

/// Time between two rounds of the worker.
pub const SCAN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WorkerState {
    dirs: Vec<(PathBuf, bool)>,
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
    /// `saved`: the file that keeps the sums over a restart (None: they are not kept).
    pub fn start(window: HWND, message: u32, saved: Option<PathBuf>) -> CostWorker {
        let shared: Arc<(Mutex<WorkerState>, Condvar)> = Arc::default();
        let s = shared.clone();
        std::thread::spawn(move || Self::run(s, window, message, saved));
        CostWorker { shared }
    }

    fn run(s: Arc<(Mutex<WorkerState>, Condvar)>, window: HWND, message: u32, saved: Option<PathBuf>) {
        let mut scanner = saved.as_deref().and_then(CostScanner::load).unwrap_or_default();
        let mut saved_at: Option<Instant> = None;
        let mut unsaved = false;
        let mut first = true;
        loop {
            let (dirs, generation) = {
                let g = s.0.lock().unwrap_or_else(|e| e.into_inner());
                if g.quit {
                    return;
                }
                (g.dirs.clone(), g.generation)
            };
            let changed = scanner.scan_accounts(&dirs, crate::data::now());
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
            drop(g);
            unsaved |= changed;
            if let Some(file) = saved.as_deref().filter(|_| unsaved && saved_at.is_none_or(|t| t.elapsed() >= SAVE_EVERY)) {
                // when it cannot be written, the next start counts everything again
                let _ = scanner.save(file);
                (saved_at, unsaved) = (Some(Instant::now()), false);
            }
            let start = Instant::now();
            let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
            while !g.quit && g.generation == generation {
                let Some(left) = SCAN_INTERVAL.checked_sub(start.elapsed()).filter(|d| !d.is_zero()) else { break };
                g = s.1.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }

    /// Account folders to count, each with whether its monthly sum is shown; a change starts a round at once.
    pub fn set_accounts(&self, dirs: &[(PathBuf, bool)]) {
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
    use std::time::UNIX_EPOCH;

    const FIXTURE: &str = include_str!("../tests/fixtures/costs.jsonl");

    fn records(file: &str) -> Vec<Record> {
        FIXTURE.lines().filter_map(|l| parse_record(l.as_bytes(), file)).collect()
    }

    #[test]
    fn oversized_partial_line_is_dropped() {
        let mut fs = FileScan::new(Arc::from(Path::new("s.jsonl")));
        let feed = |fs: &mut FileScan, b: &[u8]| {
            let mut lines = Vec::new();
            fs.feed(b, 8, |bytes| {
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
        // the watch reports it: no waiting for the next listing after COLD_LIST_S
        let start = Instant::now();
        while !sc.scan(&dirs, t + 10) {
            assert!(start.elapsed() < Duration::from_secs(10), "the appended line was not noticed");
            std::thread::sleep(Duration::from_millis(5));
        }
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
    fn a_big_tally_counts_like_a_plain_map() {
        // pseudo-random requests of a few models, many of them again with another output, input and cache
        let mut seed = 7u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let models = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-x-unpriced"];
        let mut tally = Tally::default();
        let mut plain: HashMap<u64, Record> = HashMap::new();
        for _ in 0..40_000 {
            let r = Record {
                key: Some(next(9_000).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
                model: models[next(3) as usize].into(),
                time: 0,
                usage: Usage { input: next(50), output: next(900), cache_write_5m: next(5000), cache_write_1h: next(5000), cache_read: next(90_000) },
                fast: next(9) == 0,
                geo_us: next(9) == 0,
            };
            tally.add(&r);
            let old = plain.entry(r.key.unwrap()).or_insert_with(|| r.clone());
            if r.usage.output > old.usage.output {
                *old = r;
            }
        }
        assert!(tally.kept.len() > 8_000 && tally.kept.is_sorted_by_key(|p| p.key));
        assert_eq!(std::mem::size_of::<Packed>(), 30);
        let (mut usage, mut usd) = (Usage::default(), 0.0);
        for r in plain.values() {
            usage.add(&r.usage);
            usd += pricing::cost_usd(&r.model, &r.usage, r.fast, r.geo_us).unwrap_or(0.0);
        }
        let s = tally.summary();
        assert_eq!((s.usage, s.requests), (usage, plain.len() as u64));
        assert!((s.usd - usd).abs() < 1e-6, "{} {usd}", s.usd);
    }

    #[test]
    fn a_sealed_session_goes_on_with_the_right_sum() {
        let home = temp_dir("seal");
        let account = home.join(".claude");
        let project = account.join("projects").join("C--work-demo");
        let agents = project.join("s1").join("subagents");
        std::fs::create_dir_all(&agents).unwrap();
        let (main, agent, gone) = (project.join("s1.jsonl"), agents.join("agent-a.jsonl"), agents.join("agent-b.jsonl"));
        let l = |id: &str, output: u64| line(id, "r", "2026-12-10T10:00:00Z", output);
        std::fs::write(&main, format!("{}\n{}\n", l("m1", 10), &l("m2", 20)[..50])).unwrap();
        std::fs::write(&agent, format!("{}\n{}\n", l("m1", 10), l("m3", 300))).unwrap();
        std::fs::write(&gone, format!("{}\n", l("m4", 4000))).unwrap();
        let day = unix_from_iso("2026-12-10T12:00:00Z").unwrap();
        for p in [&main, &agent, &gone] {
            set_mtime(p, day);
        }
        let dirs = vec![account.clone()];
        let sum = |sc: &CostScanner| {
            let r = &sc.report()[&account];
            assert_eq!(r.sessions[&main].usage, r.month.usage, "one session: its sum is the month");
            (r.month.usage.output, r.month.requests)
        };
        let append = |p: &Path, text: &str, time: i64| {
            use std::io::Write;
            writeln!(std::fs::File::options().append(true).open(p).unwrap(), "{text}").unwrap();
            set_mtime(p, time);
        };
        let is_sealed = |sc: &CostScanner| sc.accounts[&account].sessions[main.as_path()].tally.is_none();
        let mut sc = CostScanner::default();
        sc.scan(&dirs, day + 60);
        assert_eq!(sum(&sc), (4310, 3));
        assert!(!is_sealed(&sc));
        // two days later: only the sum is kept
        sc.scan(&dirs, day + 2 * 86400);
        assert!(is_sealed(&sc));
        assert_eq!(sum(&sc), (4310, 3));
        // it goes on: a request known from the agent file (once more, with a larger output) and a new one
        let t = day + 2 * 86400 + 100;
        append(&main, &l("m3", 500), t);
        append(&main, &l("m5", 7), t);
        sc.scan(&dirs, t);
        assert!(!is_sealed(&sc));
        assert_eq!(sum(&sc), (4310 + 200 + 7, 4));
        // sealed again, and one of its files is gone: the sum so far stays
        sc.scan(&dirs, t + 2 * 86400);
        assert!(is_sealed(&sc));
        std::fs::remove_file(&gone).unwrap();
        append(&main, &l("m6", 1), t + 2 * 86400);
        sc.scan(&dirs, t + 2 * 86400 + 100);
        assert_eq!(sum(&sc), (4518, 5));
        drop(sc);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn without_the_month_only_recent_sessions_are_read() {
        let home = temp_dir("no-month");
        let account = home.join(".claude");
        let project = account.join("projects").join("C--work-demo");
        let agents = project.join("s1").join("subagents");
        std::fs::create_dir_all(&agents).unwrap();
        let t = unix_from_iso("2026-12-20T12:00:00Z").unwrap();
        // s1 goes on today, one of its agents ended nine days ago; s2 ended nine days ago
        let (s1, agent, s2) = (project.join("s1.jsonl"), agents.join("agent-a.jsonl"), project.join("s2.jsonl"));
        let agent2 = project.join("s2").join("subagents").join("agent-b.jsonl");
        std::fs::create_dir_all(agent2.parent().unwrap()).unwrap();
        let old = t - 9 * 86400;
        for (p, id, output, time) in [(&s1, "m1", 1, t - 60), (&agent, "m2", 20, old), (&s2, "m3", 100, old), (&agent2, "m5", 200, old)] {
            std::fs::write(p, format!("{}\n", line(id, "r", "2026-12-11T10:00:00Z", output))).unwrap();
            set_mtime(p, time);
        }
        let mut sc = CostScanner::default();
        let off = [(account.clone(), false)];
        assert!(sc.scan_accounts(&off, t));
        let r = &sc.report()[&account];
        assert!(!r.month_counted && r.month.requests == 0);
        assert_eq!(r.sessions[&s1].usage.output, 21, "the whole session, also its older agent");
        assert!(!r.sessions.contains_key(&s2));
        // the month is shown again: everything is counted; and off again
        assert!(sc.scan_accounts(&[(account.clone(), true)], t));
        let r = &sc.report()[&account];
        assert!(r.month_counted);
        assert_eq!((r.month.usage.output, r.sessions[&s1].usage.output, r.sessions[&s2].usage.output), (321, 21, 300));
        assert!(sc.scan_accounts(&off, t));
        assert!(!sc.scan_accounts(&off, t));
        // the old session goes on: the first reading has all of it, also its older agent
        {
            use std::io::Write;
            writeln!(std::fs::File::options().append(true).open(&s2).unwrap(), "{}", line("m4", "r", "2026-12-20T10:00:00Z", 4000)).unwrap();
        }
        let start = Instant::now();
        while !sc.scan_accounts(&off, t + 10) {
            assert!(start.elapsed() < Duration::from_secs(10), "the appended line was not noticed");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(sc.report()[&account].sessions[&s2].usage.output, 4300);
        drop(sc);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn agents_go_on_while_the_main_transcript_rests() {
        let home = temp_dir("rest");
        let account = home.join(".claude");
        let project = account.join("projects").join("C--work-demo");
        let agents = project.join("s1").join("subagents").join("workflows").join("wf_1");
        std::fs::create_dir_all(&agents).unwrap();
        let t = unix_from_iso("2026-12-20T12:00:00Z").unwrap();
        let (main, agent) = (project.join("s1.jsonl"), agents.join("agent-a.jsonl"));
        let l = |id: &str, output: u64| line(id, "r", "2026-12-20T10:00:00Z", output);
        std::fs::write(&main, format!("{}\n", l("m1", 1))).unwrap();
        std::fs::write(&agent, format!("{}\n", l("m2", 20))).unwrap();
        set_mtime(&agent, t - 10);
        // the main transcript and the session folder changed for the last time five hours ago
        for p in [&main, &project.join("s1")] {
            set_mtime(p, t - 5 * 3600);
        }
        let dirs = vec![account.clone()];
        let mut sc = CostScanner::default();
        sc.scan(&dirs, t);
        assert_eq!(sc.report()[&account].month.usage.output, 21);
        // the watch missed this line: the next listing finds it
        {
            use std::io::Write;
            writeln!(std::fs::File::options().append(true).open(&agent).unwrap(), "{}", l("m3", 300)).unwrap();
        }
        set_mtime(&agent, t + 30);
        std::thread::sleep(Duration::from_millis(100));
        while !matches!(sc.accounts.get_mut(&account).unwrap().watch.poll(&account, t), Changes::Known(v) if v.is_empty()) {}
        sc.scan(&dirs, t + 61);
        assert_eq!(sc.report()[&account].month.usage.output, 321);
        drop(sc);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_flood_of_changes_hides_no_agent_of_a_resting_session() {
        let home = temp_dir("flood");
        let account = home.join(".claude");
        let project = account.join("projects").join("C--work-demo");
        let (main, agent) = (project.join("s1.jsonl"), project.join("s1").join("subagents").join("agent-a.jsonl"));
        std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
        let t = unix_from_iso("2026-12-20T12:00:00Z").unwrap();
        for (p, id, output) in [(&main, "m1", 1), (&agent, "m2", 20)] {
            std::fs::write(p, format!("{}\n", line(id, "r", "2026-12-20T05:00:00Z", output))).unwrap();
            set_mtime(p, t - 5 * 3600);
        }
        for p in [agent.parent().unwrap(), &project.join("s1"), &project] {
            set_mtime(p, t - 5 * 3600);
        }
        let dirs = vec![account.clone()];
        let mut sc = CostScanner::default();
        sc.scan(&dirs, t);
        // more changes than the watch has room for, and among them one line of an agent that rested for hours
        let junk = account.join("debug");
        std::fs::create_dir_all(&junk).unwrap();
        for i in 0..1500 {
            std::fs::write(junk.join(format!("a rather long file name so that the buffer fills up quickly {i}.txt")), "").unwrap();
        }
        {
            use std::io::Write;
            writeln!(std::fs::File::options().append(true).open(&agent).unwrap(), "{}", line("m3", "r", "2026-12-20T12:00:00Z", 300)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(100));
        for k in 1..=13 {
            sc.scan(&dirs, t + 5 * k);
        }
        assert_eq!(sc.report()[&account].month.usage.output, 321);
        drop(sc);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_listing_that_lags_behind_does_not_start_the_count_again() {
        let home = temp_dir("lag");
        let main = home.join("s1.jsonl");
        std::fs::write(&main, format!("{}\n{}\n", line("m1", "r", "2026-12-10T10:00:00Z", 1), line("m2", "r", "2026-12-10T10:00:00Z", 2))).unwrap();
        let len = std::fs::metadata(&main).unwrap().len();
        let mut acc = AccountScan::default();
        let mut stats = ScanStats::default();
        let mut read = |len: u64| acc.read_session(&mut [Work { file: main.clone(), session: main.clone(), len, mtime: 1 }], "2026-12", &mut stats);
        // the first reading goes to the real end, whatever the listing said
        assert!(matches!(read(len - 10), ReadOutcome::Read));
        assert!(matches!(read(len), ReadOutcome::Unchanged));
        // the directory still says the length before the last line, the file itself is as long as before
        assert!(matches!(read(len - 10), ReadOutcome::Unchanged));
        // it really got shorter
        std::fs::write(&main, "").unwrap();
        assert!(matches!(read(0), ReadOutcome::Truncated));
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

    #[test]
    fn saved_sums_go_on_where_they_ended() {
        let d = temp_dir("saved");
        let p = d.join("projects").join("p");
        std::fs::create_dir_all(p.join("a").join("subagents")).unwrap();
        let t = crate::data::now();
        let iso = {
            let c = local_time(t);
            format!("{:04}-{:02}-{:02}T{:02}:{:02}:00.000Z", c.year, c.month, c.day, c.h, c.m)
        };
        let (main, agent, old) = (p.join("a.jsonl"), p.join("a").join("subagents").join("agent-1.jsonl"), p.join("old.jsonl"));
        std::fs::write(&main, (0..200).map(|i| line(&format!("m{i}"), "r", &iso, 10 + i) + "\n").collect::<String>()).unwrap();
        std::fs::write(&agent, line("x", "r", &iso, 7) + "\n").unwrap();
        std::fs::write(&old, line("o", "r", &iso, 5) + "\n").unwrap();
        set_mtime(&old, t - SEAL_S - 100);
        let dirs = [d.clone()];
        let mut sc = CostScanner::default();
        sc.scan(&dirs, t);
        let file = d.join("sums.bin");
        sc.save(&file).unwrap();
        let mut again = CostScanner::load(&file).unwrap();
        let same = |a: &CostScanner, b: &CostScanner| {
            let (a, b) = (a.report(), b.report());
            a[&d].month == b[&d].month && a[&d].sessions == b[&d].sessions && a[&d].sessions.len() == 2
        };
        assert!(same(&sc, &again));
        // nothing new: nothing is read
        again.scan(&dirs, t + 1);
        assert_eq!(again.stats.bytes_read, 0);
        assert!(same(&sc, &again));
        // a repeated request with more output replaces the old one, also over the restart; half a line waits
        let more = line("m5", "r", &iso, 9000) + "\n" + &line("new", "r", &iso, 1) + "\n";
        let (a, b) = more.split_at(more.len() - 20);
        let add = |s: &str| std::fs::write(&main, std::fs::read_to_string(&main).unwrap() + s).unwrap();
        add(a);
        let mut third = CostScanner::load(&file).unwrap();
        third.scan(&dirs, t + 2);
        third.save(&file).unwrap();
        add(b);
        let mut fourth = CostScanner::load(&file).unwrap();
        fourth.scan(&dirs, t + 3);
        let mut plain = CostScanner::default();
        plain.scan(&dirs, t + 3);
        assert!(same(&fourth, &plain) && !same(&fourth, &sc));
        // anything damaged is not used
        let good = std::fs::read(&file).unwrap();
        for i in [0, 9, good.len() / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[i] ^= 1;
            assert!(CostScanner::from_bytes(&bad).is_none(), "{i}");
        }
        for n in [0, 7, 8, good.len() / 3] {
            assert!(CostScanner::from_bytes(&good[..n]).is_none());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The real accounts of this computer: TRAYHAWK_BENCH set. Prints numbers only.
    #[test]
    #[ignore]
    fn bench_saved() {
        let Some(home) = std::env::var_os("USERPROFILE").filter(|_| std::env::var_os("TRAYHAWK_BENCH").is_some()) else { return };
        let dirs: Vec<PathBuf> = std::fs::read_dir(home).unwrap().flatten().map(|e| e.path()).filter(|p| p.join("projects").is_dir()).collect();
        let file = temp_dir("bench-saved").join("sums.bin");
        let run = |sc: &mut CostScanner, what: &str| {
            let start = Instant::now();
            sc.scan(&dirs, crate::data::now());
            println!("BENCH {what}: {:.0} ms, {} files, {:.1} MB read", start.elapsed().as_secs_f64() * 1e3, sc.stats.files, sc.stats.bytes_read as f64 / 1e6);
        };
        let mut sc = CostScanner::default();
        run(&mut sc, "everything");
        let start = Instant::now();
        sc.save(&file).unwrap();
        println!("BENCH save: {:.0} ms, {:.1} MB", start.elapsed().as_secs_f64() * 1e3, std::fs::metadata(&file).unwrap().len() as f64 / 1e6);
        let start = Instant::now();
        let mut again = CostScanner::load(&file).unwrap();
        println!("BENCH load: {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
        run(&mut again, "after a restart");
        let _ = std::fs::remove_file(&file);
    }
}
