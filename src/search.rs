// Search (Ctrl+F): the one-line text field, folding of case and diacritics, which sessions and timeline rows match,
// and a worker thread that reads the step texts of the listed sessions off the window thread.
// Only the texts the window shows are searched (step descriptions, never the content of thinking blocks).
use crate::data::Timeline;
use crate::ffi::{PostMessageW, HWND};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

/// Longest query in characters.
pub const MAX_QUERY: usize = 200;
/// Memory of folded step texts kept by the worker (bytes); over it the memory starts again.
const CACHE_BYTES: usize = 32 << 20;

/// A one-line text field; the caret counts characters (not bytes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineEdit {
    pub text: String,
    pub caret: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKey {
    Back,
    Delete,
    Left,
    Right,
    Home,
    End,
    CtrlBack,
    CtrlLeft,
    CtrlRight,
}

impl LineEdit {
    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte(&self, c: usize) -> usize {
        self.text.char_indices().nth(c).map(|(i, _)| i).unwrap_or(self.text.len())
    }

    fn remove(&mut self, a: usize, b: usize) {
        let (x, y) = (self.byte(a), self.byte(b));
        self.text.replace_range(x..y, "");
        self.caret = a;
    }

    /// Inserts typed or pasted text at the caret: only its first line, no control characters, at most MAX_QUERY in total.
    /// True on change.
    pub fn insert(&mut self, s: &str) -> bool {
        let line = s.split(['\r', '\n']).next().unwrap_or("");
        let room = MAX_QUERY.saturating_sub(self.len());
        let add: String = line.chars().filter(|c| !c.is_control()).take(room).collect();
        if add.is_empty() {
            return false;
        }
        let at = self.byte(self.caret);
        self.text.insert_str(at, &add);
        self.caret += add.chars().count();
        true
    }

    /// An editing key; true when the text or the caret changed.
    pub fn key(&mut self, k: EditKey) -> bool {
        let before = self.clone();
        let chars: Vec<char> = self.text.chars().collect();
        let n = chars.len();
        let word_left = |mut i: usize| {
            while i > 0 && chars[i - 1].is_whitespace() {
                i -= 1;
            }
            while i > 0 && !chars[i - 1].is_whitespace() {
                i -= 1;
            }
            i
        };
        let word_right = |mut i: usize| {
            while i < n && !chars[i].is_whitespace() {
                i += 1;
            }
            while i < n && chars[i].is_whitespace() {
                i += 1;
            }
            i
        };
        let c = self.caret.min(n);
        match k {
            EditKey::Back if c > 0 => self.remove(c - 1, c),
            EditKey::Delete if c < n => self.remove(c, c + 1),
            EditKey::CtrlBack => {
                let s = word_left(c);
                self.remove(s, c)
            }
            EditKey::Left => self.caret = c.saturating_sub(1),
            EditKey::Right => self.caret = (c + 1).min(n),
            EditKey::Home => self.caret = 0,
            EditKey::End => self.caret = n,
            EditKey::CtrlLeft => self.caret = word_left(c),
            EditKey::CtrlRight => self.caret = word_right(c),
            _ => {}
        }
        *self != before
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
    }
}

/// Letters with diacritics (lower case) and their base letter.
const FOLD: &[(char, &str)] = &[
    ('a', "\u{e0}\u{e1}\u{e2}\u{e3}\u{e4}\u{e5}\u{101}\u{103}\u{105}"),
    ('c', "\u{e7}\u{107}\u{109}\u{10b}\u{10d}"),
    ('d', "\u{10f}\u{111}"),
    ('e', "\u{e8}\u{e9}\u{ea}\u{eb}\u{113}\u{115}\u{117}\u{119}\u{11b}"),
    ('g', "\u{11d}\u{11f}\u{121}\u{123}"),
    ('h', "\u{125}\u{127}"),
    ('i', "\u{ec}\u{ed}\u{ee}\u{ef}\u{129}\u{12b}\u{12d}\u{12f}\u{131}"),
    ('l', "\u{13a}\u{13c}\u{13e}\u{140}\u{142}"),
    ('n', "\u{f1}\u{144}\u{146}\u{148}"),
    ('o', "\u{f2}\u{f3}\u{f4}\u{f5}\u{f6}\u{f8}\u{14d}\u{14f}\u{151}"),
    ('r', "\u{155}\u{157}\u{159}"),
    ('s', "\u{15b}\u{15d}\u{15f}\u{161}"),
    ('t', "\u{163}\u{165}\u{167}"),
    ('u', "\u{f9}\u{fa}\u{fb}\u{fc}\u{169}\u{16b}\u{16d}\u{16f}\u{171}\u{173}"),
    ('y', "\u{fd}\u{ff}\u{177}"),
    ('z', "\u{17a}\u{17c}\u{17e}"),
];

/// Lower case without diacritics, so "Uprav" finds the same as the accented form.
pub fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).map(|c| if c.is_ascii() { c } else { FOLD.iter().find(|(_, v)| v.contains(c)).map(|p| p.0).unwrap_or(c) }).collect()
}

/// State of the search in the window.
#[derive(Debug, Default)]
pub struct Search {
    pub open: bool,
    pub edit: LineEdit,
    /// Incremented on every change of the query; results of an older version are thrown away.
    pub version: u64,
    /// The folded and trimmed query ("" = no filter).
    pub query: String,
    /// Sessions with a step that matches (from the worker).
    pub hits: HashSet<PathBuf>,
    /// The worker searched all listed sessions for this version.
    pub done: bool,
    /// Indexes of the matching rows of the selected timeline, and the current one (an index into `rows`).
    pub rows: Vec<usize>,
    pub current: Option<usize>,
    /// What `rows` were computed for: (timeline path, timeline version, number of rows, query version).
    pub rows_key: Option<(PathBuf, u64, usize, u64)>,
    /// The last query, for F3 with the field closed.
    pub last: String,
}

impl Search {
    /// The field is open and has a query.
    pub fn active(&self) -> bool {
        self.open && !self.query.is_empty()
    }

    /// The text of the field changed: a new version, the old results go.
    pub fn set_query(&mut self) -> u64 {
        self.version += 1;
        self.query = fold(self.edit.text.trim());
        self.hits.clear();
        self.done = self.query.is_empty();
        self.rows.clear();
        self.current = None;
        self.rows_key = None;
        self.version
    }

    /// Opens the field (with the last query when it was closed).
    pub fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.edit.text = self.last.clone();
            self.edit.caret = self.edit.text.chars().count();
            self.set_query();
        }
    }

    /// Esc: closes the field and shows everything again; the query is kept for F3.
    pub fn close(&mut self) {
        if !self.edit.text.is_empty() {
            self.last = self.edit.text.clone();
        }
        self.open = false;
        self.edit.clear();
        self.set_query();
    }

    /// Results from the worker; false (and nothing changes) for an older version.
    pub fn accept(&mut self, version: u64, found: Vec<PathBuf>, done: bool) -> bool {
        if version != self.version {
            return false;
        }
        self.hits.extend(found);
        self.done |= done;
        true
    }

    /// The matching rows among the texts of the timeline rows; keeps the current row when it still matches.
    pub fn rows_in<'a>(&mut self, texts: impl Iterator<Item = &'a str>) {
        let old = self.current.and_then(|c| self.rows.get(c).copied());
        self.rows = if self.query.is_empty() { Vec::new() } else { texts.enumerate().filter(|(_, t)| fold(t).contains(&self.query)).map(|(i, _)| i).collect() };
        self.current = old.and_then(|r| self.rows.iter().position(|&x| x == r));
    }

    /// F3 (forward) and Shift+F3: the next or previous matching row, round; returns the row index.
    pub fn step(&mut self, forward: bool) -> Option<usize> {
        let n = self.rows.len();
        if n == 0 {
            self.current = None;
            return None;
        }
        let c = match self.current {
            None if forward => 0,
            None => n - 1,
            Some(c) if forward => (c + 1) % n,
            Some(c) => (c + n - 1) % n,
        };
        self.current = Some(c);
        Some(self.rows[c])
    }
}

/// Whether a session stays in the list: no query, the selected one, a title match or a step match.
pub fn session_visible(title: &str, path: &Path, folded_query: &str, hits: &HashSet<PathBuf>, selected: bool) -> bool {
    folded_query.is_empty() || selected || hits.contains(path) || fold(title).contains(folded_query)
}

// --- Worker thread ---

/// One search: version, folded query, sessions with their agent transcripts.
struct Job {
    version: u64,
    query: String,
    sessions: Vec<(PathBuf, Vec<PathBuf>)>,
}

#[derive(Default)]
struct WorkerState {
    job: Option<Job>,
    latest: u64,
    found: Vec<PathBuf>,
    found_version: u64,
    done: bool,
    quit: bool,
}

/// Folded step texts by session, valid while the transcript sizes do not change.
#[derive(Default)]
struct TextCache {
    map: HashMap<PathBuf, (Vec<u64>, Vec<String>)>,
    bytes: usize,
}

impl TextCache {
    fn texts(&mut self, path: &Path, agents: &[PathBuf]) -> &[String] {
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let key: Vec<u64> = std::iter::once(size(path)).chain(agents.iter().map(|a| size(a))).collect();
        if self.map.get(path).is_none_or(|e| e.0 != key) {
            let mut tl = Timeline::new(path);
            tl.refresh(agents);
            let texts: Vec<String> = tl.rows.iter().map(|r| fold(&r.step.text)).collect();
            let n: usize = texts.iter().map(|t| t.len()).sum();
            if self.bytes + n > CACHE_BYTES {
                self.map.clear();
                self.bytes = 0;
            }
            self.bytes += n;
            if let Some(old) = self.map.insert(path.to_path_buf(), (key, texts)) {
                self.bytes = self.bytes.saturating_sub(old.1.iter().map(|t| t.len()).sum());
            }
        }
        &self.map[path].1
    }
}

/// Reads the step texts of the listed sessions in a thread; after each found session and at the end it posts `message`.
pub struct SearchWorker {
    shared: Arc<(Mutex<WorkerState>, Condvar)>,
}

impl SearchWorker {
    pub fn start(window: HWND, message: u32) -> SearchWorker {
        let shared: Arc<(Mutex<WorkerState>, Condvar)> = Arc::default();
        let s = shared.clone();
        std::thread::spawn(move || Self::run(s, window, message));
        SearchWorker { shared }
    }

    fn run(s: Arc<(Mutex<WorkerState>, Condvar)>, window: HWND, message: u32) {
        let mut cache = TextCache::default();
        let post = || {
            if window != 0 {
                unsafe { PostMessageW(window, message, 0, 0) };
            }
        };
        loop {
            let job = {
                let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
                while g.job.is_none() && !g.quit {
                    g = s.1.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                if g.quit {
                    return;
                }
                g.job.take()
            };
            let Some(job) = job else { continue };
            let mut stale = false;
            for (path, agents) in &job.sessions {
                if s.0.lock().unwrap_or_else(|e| e.into_inner()).latest != job.version {
                    stale = true;
                    break;
                }
                if cache.texts(path, agents).iter().any(|t| t.contains(&job.query)) {
                    let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
                    if g.latest == job.version {
                        g.found.push(path.clone());
                        drop(g);
                        post();
                    }
                }
            }
            let mut g = s.0.lock().unwrap_or_else(|e| e.into_inner());
            if !stale && g.latest == job.version {
                g.done = true;
                drop(g);
                post();
            }
        }
    }

    /// A new search; an older one still running stops before its next session.
    pub fn request(&self, version: u64, query: &str, sessions: Vec<(PathBuf, Vec<PathBuf>)>) {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        g.latest = version;
        g.found.clear();
        g.found_version = version;
        g.done = false;
        g.job = Some(Job { version, query: query.to_string(), sessions });
        self.shared.1.notify_all();
    }

    /// Sessions found since the last call: (version, sessions, all searched).
    pub fn take(&self) -> (u64, Vec<PathBuf>, bool) {
        let mut g = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        let done = g.done && g.job.is_none();
        (g.found_version, std::mem::take(&mut g.found), done)
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
        self.shared.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_edit_keys() {
        let mut e = LineEdit::default();
        assert!(e.insert("a\u{4e2d}\u{1f600}b"));
        assert_eq!((e.text.as_str(), e.caret), ("a\u{4e2d}\u{1f600}b", 4));
        assert!(e.key(EditKey::Left));
        assert!(e.key(EditKey::Back));
        assert_eq!((e.text.as_str(), e.caret), ("a\u{4e2d}b", 2));
        assert!(e.key(EditKey::Home));
        assert!(!e.key(EditKey::Back));
        assert!(e.key(EditKey::Delete));
        assert_eq!((e.text.as_str(), e.caret), ("\u{4e2d}b", 0));
        assert!(e.key(EditKey::End));
        assert_eq!(e.caret, 2);
        assert!(!e.key(EditKey::Right));
        e.insert(" dark mode  toggle");
        assert!(e.key(EditKey::CtrlBack));
        assert_eq!(e.text, "\u{4e2d}b dark mode  ");
        assert!(e.key(EditKey::CtrlLeft));
        assert_eq!(e.caret, 8, "at the start of 'mode'");
        assert!(e.key(EditKey::CtrlRight));
        assert_eq!(e.caret, 14);
        e.caret = 8;
        assert!(e.key(EditKey::CtrlBack));
        assert_eq!(e.text, "\u{4e2d}b mode  ");
        let mut long = LineEdit::default();
        long.insert(&"x".repeat(500));
        assert_eq!(long.text.chars().count(), MAX_QUERY);
        assert!(!long.insert("y"));
    }

    #[test]
    fn paste_first_line_only() {
        let mut e = LineEdit::default();
        assert!(e.insert("first line\r\nsecond line"));
        assert_eq!(e.text, "first line");
        assert!(e.insert("\ttab"));
        assert_eq!(e.text, "first linetab");
        assert!(!e.insert("\nonly the second"));
        assert!(!e.insert("\u{7f}\u{8}"));
    }

    #[test]
    fn fold_case_and_diacritics() {
        assert_eq!(fold("\u{10c}ERVEN\u{dd} \u{13d}ad \u{17d}\u{13a}tok"), "cerveny lad zltok");
        assert_eq!(fold("\u{dc}BER Stra\u{df}e \u{c9}t\u{e9}"), "uber stra\u{df}e ete");
        assert_eq!(fold("Dark Mode 42"), "dark mode 42");
        assert_eq!(fold("\u{4e2d}\u{1f600}"), "\u{4e2d}\u{1f600}");
        assert!(fold("Uprav \u{161}abl\u{f3}nu").contains(&fold("SABLONU")));
    }

    #[test]
    fn stale_results_ignored_both_orders() {
        let mut s = Search::default();
        s.open();
        s.edit.insert("da");
        let v1 = s.set_query();
        s.edit.insert("rk");
        let v2 = s.set_query();
        assert!(v2 > v1);
        // the old result comes after the new query
        assert!(!s.accept(v1, vec![PathBuf::from("old")], true));
        assert!(s.hits.is_empty() && !s.done);
        assert!(s.accept(v2, vec![PathBuf::from("new")], false));
        assert!(s.hits.contains(Path::new("new")) && !s.done);
        // the new result first, then a late old one
        assert!(!s.accept(v1, vec![PathBuf::from("old")], true));
        assert!(!s.hits.contains(Path::new("old")) && !s.done);
        assert!(s.accept(v2, Vec::new(), true));
        assert!(s.done);
    }

    #[test]
    fn step_wraps_forward_and_back() {
        let mut s = Search::default();
        s.open();
        s.edit.insert("hit");
        s.set_query();
        let texts = ["a", "b", "c", "a hit", "x", "y", "z", "HIT", "q", "h\u{ed}t"];
        s.rows_in(texts.iter().copied());
        assert_eq!(s.rows, vec![3, 7, 9]);
        assert_eq!(s.step(true), Some(3));
        assert_eq!(s.step(true), Some(7));
        assert_eq!(s.step(true), Some(9));
        assert_eq!(s.step(true), Some(3), "wraps to the first");
        assert_eq!(s.step(false), Some(9), "wraps to the last");
        assert_eq!(s.step(false), Some(7));
        // new rows keep the current one
        s.rows_in(texts.iter().copied().chain(["hit again"]));
        assert_eq!(s.rows, vec![3, 7, 9, 10]);
        assert_eq!(s.current, Some(1));
        let mut back = Search::default();
        back.open();
        back.edit.insert("hit");
        back.set_query();
        back.rows_in(texts.iter().copied());
        assert_eq!(back.step(false), Some(9), "Shift+F3 first goes to the last");
        s.close();
        assert_eq!(s.step(true), None);
        assert!(!s.open && s.query.is_empty() && s.rows.is_empty());
        s.open();
        assert_eq!(s.edit.text, "hit", "F3 or Ctrl+F after Esc brings the last query back");
    }

    #[test]
    fn session_visible_title_or_hit_or_selected() {
        let hits: HashSet<PathBuf> = [PathBuf::from("b.jsonl")].into_iter().collect();
        let q = fold("D\u{e1}rk");
        assert!(session_visible("Add a dark mode toggle", Path::new("a.jsonl"), &q, &hits, false));
        assert!(session_visible("Unrelated", Path::new("b.jsonl"), &q, &hits, false));
        assert!(session_visible("Unrelated", Path::new("c.jsonl"), &q, &hits, true));
        assert!(!session_visible("Unrelated", Path::new("c.jsonl"), &q, &hits, false));
        assert!(session_visible("Unrelated", Path::new("c.jsonl"), "", &hits, false));
    }

    #[test]
    fn worker_finds_step_text() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let a = d.join("a.jsonl");
        std::fs::write(&a, include_str!("../tests/fixtures/sample.jsonl")).unwrap();
        let b = d.join("b.jsonl");
        let line = r#"{"type":"user","timestamp":"2026-12-07T18:24:32.909Z","sessionId":"s","uuid":"u","message":{"role":"user","content":"Rename the zebra module"}}"#;
        std::fs::write(&b, format!("{line}\n")).unwrap();
        let w = SearchWorker::start(0, 0);
        let run = |version: u64, q: &str| -> Vec<PathBuf> {
            w.request(version, &fold(q), vec![(a.clone(), Vec::new()), (b.clone(), Vec::new())]);
            let start = std::time::Instant::now();
            let mut found = Vec::new();
            loop {
                let (v, f, done) = w.take();
                assert_eq!(v, version);
                found.extend(f);
                if done {
                    return found;
                }
                assert!(start.elapsed().as_secs() < 20, "the worker did not finish");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        assert_eq!(run(1, "WEEKLY report"), vec![a.clone()]);
        assert_eq!(run(2, "zebra"), vec![b.clone()]);
        assert_eq!(run(3, "build status"), vec![a.clone()]);
        // the content of thinking blocks is never searched
        assert!(run(4, "SECRET-THOUGHT").is_empty());
        // a changed file is read again (the memory is keyed by size)
        std::fs::write(&b, format!("{}\n", line.replace("zebra", "giraffe"))).unwrap();
        assert!(run(5, "zebra").is_empty());
        assert_eq!(run(6, "giraffe"), vec![b.clone()]);
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
    }
}
