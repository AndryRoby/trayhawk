// The steps of the open session, read from the end: the newest about 200 come first, at any size of the transcripts, the
// older ones follow in the background as long as the session is open. Nothing here runs on the window thread.
//
// A session is its main transcript and those of its agents, each in the order of time. All of them are read backwards at
// once: always the one with the newest unread part, and a step is handed over only when no unread part can hold a newer
// one. So every batch belongs right above the steps given before, and nothing already shown changes its place.
use crate::data::{agent_files, agent_label, steps_from_line, LineReader, Row, StepKind, TranscriptState, MAX_PARTIAL_LINE};
use crate::ffi::{GetCurrentThread, PostMessageW, SetThreadPriority, HWND};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Steps of the first batch, and the fewest it is handed over with when reading them all takes longer than FIRST_WAIT.
const FIRST_ROWS: usize = 200;
const FIRST_ENOUGH: usize = 25;
const FIRST_WAIT: Duration = Duration::from_millis(15);
/// So many transcripts are read at the same time for it.
const FIRST_READERS: usize = 4;
/// The older batches: this many steps, or what there is after this time.
const NEXT_ROWS: usize = 1000;
const NEXT_WAIT: Duration = Duration::from_millis(150);
/// The first piece read from the end of a transcript, and the largest one of whole lines (a longer line gets more).
const FIRST_PIECE: u64 = 64 * 1024;
const LAST_PIECE: u64 = 1024 * 1024;
/// A session keeps at most this much: no older steps are read then.
pub const MAX_STEPS: usize = 100_000;
pub const MAX_STEP_BYTES: usize = 60 * 1024 * 1024;
/// A session that grew by more than this since it was last open is read from its end again.
const MAX_CATCH_UP: u64 = 8 * 1024 * 1024;
/// A transcript another program holds is asked again after this time.
const RETRY: Duration = Duration::from_secs(1);

/// Memory of one row.
pub fn row_bytes(r: &Row) -> usize {
    std::mem::size_of::<Row>() + r.step.text.len() + r.step.image.as_ref().map_or(0, |o| o.id.len() + o.file.len() + 64)
}

/// Steps for the timeline, in the order of time.
#[derive(Debug, Default)]
pub struct Batch {
    /// Forget what was given before (a transcript got shorter, or too much was added).
    pub restart: bool,
    pub rows: Vec<Row>,
    /// Results with an image for steps given before: the id of the step, the transcript and the place of the line.
    pub images: Vec<(String, PathBuf, u64)>,
}

struct Source {
    path: PathBuf,
    agent: bool,
    label: Option<Arc<str>>,
    /// Bytes before this are not read yet; None: never opened.
    lo: Option<u64>,
    /// The last line without its newline is left to `forward`; false while its start is looked for.
    ended: bool,
    /// The piece before `lo` ends with a line too long to keep.
    cut: bool,
    piece: u64,
    /// No unread step is newer than this.
    top: i64,
    done: bool,
    /// The file could not be opened though it is there.
    failed: bool,
    /// Steps read but not handed over yet, in the order of the file.
    ready: Vec<Row>,
    /// Results with an image whose step was not read yet.
    images: HashMap<String, u64>,
    /// The oldest message of the user read so far: only the first one of the transcript is a step, and whether there is an
    /// older one shows only at the start.
    prompt: Option<Row>,
    forward: LineReader,
    state: TranscriptState,
}

impl Source {
    fn new(path: PathBuf, agent: bool, top: i64) -> Source {
        Source {
            path,
            agent,
            label: None,
            lo: None,
            ended: false,
            cut: false,
            piece: 0,
            top,
            done: false,
            failed: false,
            ready: Vec::new(),
            images: HashMap::new(),
            prompt: None,
            forward: LineReader::default(),
            state: TranscriptState::default(),
        }
    }

    /// Whether what is appended to it is read by `forward`.
    fn follows(&self) -> bool {
        self.ended || (self.done && self.lo.is_some())
    }

    /// Reads one piece before `lo`; gives its size.
    fn read_older(&mut self, first_piece: u64) -> u64 {
        let mut f = match std::fs::File::open(&self.path) {
            Ok(f) => f,
            Err(e) => {
                self.failed = e.kind() != std::io::ErrorKind::NotFound;
                self.done = !self.failed;
                return 0;
            }
        };
        self.failed = false;
        if self.agent && self.label.is_none() {
            self.label = Some(agent_label(&self.path).into());
        }
        let lo = *self.lo.get_or_insert_with(|| f.metadata().map_or(0, |m| m.len()));
        self.piece = self.piece.max(first_piece);
        let from = lo.saturating_sub(self.piece);
        let size = lo - from;
        let mut buf = Vec::with_capacity(size as usize);
        if f.seek(SeekFrom::Start(from)).is_err() || f.take(lo - from).read_to_end(&mut buf).is_err() || buf.len() as u64 != lo - from {
            // it got shorter while it was read: `newer` finds that out and starts again
            (self.done, self.ended) = (true, true);
            self.forward = LineReader::at(lo, false);
            return size;
        }
        let whole = buf.iter().rposition(|&b| b == b'\n').map(|i| i + 1);
        let mut lo = lo;
        if !self.ended || self.cut {
            // the end of the piece is a line that is not finished yet, or the start of one that was given up
            match whole {
                Some(n) => {
                    buf.truncate(n);
                    lo = from + n as u64;
                }
                None if from == 0 => {
                    buf.clear();
                    lo = 0;
                }
                None if !self.cut && self.piece < MAX_PARTIAL_LINE as u64 => {
                    self.piece *= 2;
                    return size;
                }
                None => {
                    if !self.ended {
                        self.forward = LineReader::at(self.lo.unwrap_or(0), true);
                        self.state.set(false, true);
                    }
                    (self.ended, self.cut, self.lo) = (true, true, Some(from));
                    return size;
                }
            }
        }
        // the first line of the piece may have begun before it
        let start = if from == 0 { 0 } else { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1) };
        if start == buf.len() && from > 0 {
            if self.piece < MAX_PARTIAL_LINE as u64 {
                self.piece *= 2;
            } else {
                (self.cut, self.lo) = (true, Some(from));
                if !self.ended {
                    self.ended = true;
                    self.forward = LineReader::at(lo, false);
                    self.state.set(false, true);
                }
            }
            return size;
        }
        let mut st = TranscriptState::default();
        let mut prompt = None;
        let mut rows: Vec<Row> = Vec::new();
        // the new `lo`
        let mut low = from + start as u64;
        let mut at = start;
        let mut lead = from > 0;
        for line in buf[start..].split_inclusive(|&b| b == b'\n') {
            let pos = from + at as u64;
            at += line.len();
            let line = String::from_utf8_lossy(line);
            let mut steps = steps_from_line(&line, self.agent, &mut st);
            if from > 0 && steps.first().is_some_and(|s| s.kind == StepKind::Prompt) {
                prompt = steps.pop().map(|s| Row::new(s, None));
                steps = steps_from_line(&line, self.agent, &mut st);
            }
            for id in st.image_results.drain(..) {
                match rows.iter_mut().rev().filter_map(|r| r.step.image.as_mut()).find(|o| o.id == id) {
                    Some(o) => o.transcript = Some((self.path.clone(), pos)),
                    None => {
                        self.images.insert(id, pos);
                    }
                }
            }
            if lead {
                // whether the agent was thinking already is known only after a text or a tool call: a thought before that
                // may go on from an older line, so everything up to it is read again together with that one
                let known = steps.iter().find(|s| matches!(s.kind, StepKind::Thinking | StepKind::Text | StepKind::Tool)).map(|s| s.kind);
                lead = known.is_none();
                if known == Some(StepKind::Thinking) {
                    low = from + at as u64;
                    rows.clear();
                    prompt = None;
                    continue;
                }
            }
            for mut step in steps {
                step.text.shrink_to_fit();
                if let Some(o) = step.image.as_mut().filter(|o| o.transcript.is_none()) {
                    o.transcript = self.images.get(&o.id).map(|&pos| (self.path.clone(), pos));
                }
                rows.push(Row::new(step, self.label.clone()));
            }
        }
        if !self.ended {
            if lead && self.piece < MAX_PARTIAL_LINE as u64 {
                // nothing in it tells the state at the end
                self.piece *= 2;
                return size;
            }
            self.ended = true;
            self.forward = LineReader::at(lo, false);
            self.state.set(st.thinking(), from > 0 || st.prompt_seen());
        }
        self.prompt = prompt.or(self.prompt.take());
        if from == 0 {
            match self.prompt.take() {
                Some(first) if !st.prompt_seen() => rows.push(first),
                None if !st.prompt_seen() => self.state.set(self.state.thinking(), false),
                _ => {}
            }
        }
        self.cut = false;
        self.piece = if Some(low) == self.lo { self.piece * 2 } else { (self.piece * 2).min(LAST_PIECE) };
        self.lo = Some(low);
        self.done = from == 0;
        let oldest = rows.iter().map(|r| r.step.time).filter(|&t| t > 0).min();
        self.top = self.top.min(oldest.unwrap_or(i64::MAX));
        rows.append(&mut self.ready);
        self.ready = rows;
        size
    }
}

/// What the window knows about the session: its agent transcripts with their change times (None: look for them), and
/// what may have changed (None: anything).
pub struct Ask {
    pub agents: Option<Vec<(PathBuf, i64)>>,
    pub changed: Option<Vec<PathBuf>>,
}

/// Reads one session. It stays with its timeline when another session is opened, so that only what was added is read later.
pub struct Reader {
    sources: Vec<Source>,
    first_piece: u64,
    given: bool,
    steps: usize,
    bytes: usize,
    max_steps: usize,
    /// Bytes read backwards, for the measurement.
    pub read: u64,
}

impl Reader {
    pub fn new(main: &Path) -> Reader {
        Reader {
            sources: vec![Source::new(main.to_path_buf(), false, i64::MAX)],
            first_piece: FIRST_PIECE,
            given: false,
            steps: 0,
            bytes: 0,
            max_steps: MAX_STEPS,
            read: 0,
        }
    }

    /// Small pieces and few steps for tests.
    #[cfg(test)]
    pub fn with_limits(main: &Path, first_piece: u64, max_steps: usize) -> Reader {
        Reader { first_piece, max_steps, ..Reader::new(main) }
    }

    fn full(&self) -> bool {
        self.steps >= self.max_steps || self.bytes >= MAX_STEP_BYTES
    }

    /// Older steps are left to read.
    pub fn has_older(&self) -> bool {
        self.sources.iter().any(|s| !s.failed && (!s.done || !s.ready.is_empty())) && !self.full()
    }

    fn any_failed(&self) -> bool {
        self.sources.iter().any(|s| s.failed || s.forward.failed)
    }

    /// Takes over new agents and new change times; gives the transcripts that have to be asked for more.
    fn note(&mut self, ask: Ask) -> Vec<PathBuf> {
        let main = self.sources[0].path.clone();
        let agents = ask.agents.unwrap_or_else(|| agent_files(&main.with_extension("")).into_iter().map(|(p, m, _)| (p, m)).collect());
        let known: HashMap<PathBuf, usize> = self.sources.iter().enumerate().map(|(i, s)| (s.path.clone(), i)).collect();
        for (path, mtime) in agents {
            match known.get(&path) {
                // the steps of the last second can be written within the same second
                Some(&i) if self.sources[i].lo.is_none() && !self.sources[i].done => self.sources[i].top = self.sources[i].top.max(mtime),
                Some(_) => {}
                None => self.sources.push(Source::new(path, true, mtime)),
            }
        }
        ask.changed.unwrap_or_else(|| self.sources.iter().map(|s| s.path.clone()).collect())
    }

    #[cfg(test)]
    pub fn prepare(&mut self, agents: Vec<(PathBuf, i64)>) {
        self.note(Ask { agents: Some(agents), changed: None });
    }

    /// Hands over: counts and sorts them.
    fn give(&mut self, mut rows: Vec<Row>) -> Batch {
        rows.sort_by_key(|r| r.step.time);
        self.steps += rows.len();
        self.bytes += rows.iter().map(row_bytes).sum::<usize>();
        let restart = !std::mem::replace(&mut self.given, true);
        Batch { restart, rows, images: Vec::new() }
    }

    /// The `n`th newest unread part.
    fn nth_top(&self, n: usize) -> i64 {
        let mut tops: Vec<i64> = self.sources.iter().filter(|s| !s.done && !s.failed).map(|s| s.top).collect();
        tops.sort_unstable_by(|a, b| b.cmp(a));
        tops.get(n - 1).copied().unwrap_or(i64::MIN)
    }

    /// The next batch of older steps; None when `stop` was set (everything read so far is kept).
    pub fn older(&mut self, stop: &AtomicBool) -> Option<Batch> {
        let start = Instant::now();
        let (want, enough, wait) = match self.steps {
            0 => (FIRST_ROWS, FIRST_ENOUGH, FIRST_WAIT),
            n if n < FIRST_ROWS => (FIRST_ROWS, 1, 2 * FIRST_WAIT),
            _ => (NEXT_ROWS, 1, NEXT_WAIT),
        };
        loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let next =
                (0..self.sources.len()).filter(|&i| !self.sources[i].done && !self.sources[i].failed).max_by_key(|&i| (self.sources[i].top, usize::MAX - i));
            let edge = next.map_or(i64::MIN, |i| self.sources[i].top);
            // of a single transcript also the steps of the same second: the unread ones stand above them
            let alone = self.sources.iter().filter(|s| !s.done && !s.failed).count() == 1;
            let out = |r: &Row| next.is_none() || r.step.time > edge || (alone && r.step.time == edge);
            let ready = self.sources.iter().flat_map(|s| &s.ready).filter(|r| out(r)).count();
            let spent = start.elapsed();
            if next.is_none() || ready >= want || (ready >= enough && spent >= wait) || (ready > 0 && spent >= 2 * wait) {
                let mut rows = Vec::with_capacity(ready);
                for s in &mut self.sources {
                    if s.ready.iter().all(out) {
                        rows.append(&mut s.ready);
                    } else {
                        let (new, old) = std::mem::take(&mut s.ready).into_iter().partition(out);
                        s.ready = old;
                        rows.extend::<Vec<Row>>(new);
                    }
                }
                let batch = self.give(rows);
                if self.full() {
                    self.sources.iter_mut().for_each(|s| s.ready = Vec::new());
                }
                return Some(batch);
            }
            // the first steps are waited for: the transcripts written last are read at the same time
            let first_piece = self.first_piece;
            let main = next?;
            let edge = if self.given { i64::MAX } else { self.nth_top(FIRST_READERS) };
            let mut chosen: Vec<&mut Source> = (self.sources.iter_mut().enumerate())
                .filter(|(i, s)| *i == main || (s.lo.is_none() && !s.done && !s.failed && s.top >= edge))
                .map(|(_, s)| s)
                .take(2 * FIRST_READERS)
                .collect();
            self.read += match chosen.as_mut_slice() {
                [one] => one.read_older(first_piece),
                several => std::thread::scope(|scope| {
                    let threads: Vec<_> = several
                        .iter_mut()
                        .map(|s| {
                            scope.spawn(move || {
                                hurry(true);
                                s.read_older(first_piece)
                            })
                        })
                        .collect();
                    threads.into_iter().map(|t| t.join().unwrap_or(0)).sum()
                }),
            };
        }
    }

    /// What was added to the changed transcripts since they were read; None: nothing.
    pub fn newer(&mut self, changed: &[PathBuf]) -> Option<Batch> {
        let changed: HashSet<&Path> = changed.iter().map(PathBuf::as_path).collect();
        let full = self.full();
        let mut fresh: Vec<Row> = Vec::new();
        let mut images = Vec::new();
        for i in 0..self.sources.len() {
            let s = &mut self.sources[i];
            if !changed.contains(s.path.as_path()) && !s.forward.failed {
                continue;
            }
            if !s.follows() {
                if full && !s.done {
                    // no older steps are wanted any more, only the end of this one
                    let first = self.first_piece;
                    while !s.ended && !s.done && !s.failed {
                        s.read_older(first);
                    }
                    if s.ended {
                        s.done = true;
                        fresh.append(&mut s.ready);
                    }
                }
                continue;
            }
            let len = std::fs::metadata(&s.path).map_or(s.forward.pos, |m| m.len());
            if len < s.forward.pos || len - s.forward.pos > MAX_CATCH_UP {
                return Some(self.again());
            }
            let (truncated, lines) = s.forward.read_with_pos(&s.path);
            if truncated {
                return Some(self.again());
            }
            for (pos, line) in lines {
                for mut step in steps_from_line(&line, s.agent, &mut s.state) {
                    step.text.shrink_to_fit();
                    fresh.push(Row::new(step, s.label.clone()));
                }
                for id in std::mem::take(&mut s.state.image_results) {
                    let step = fresh.iter_mut().rev().chain(s.ready.iter_mut().rev()).filter_map(|r| r.step.image.as_mut()).find(|o| o.id == id);
                    match step {
                        Some(o) => o.transcript = Some((s.path.clone(), pos)),
                        None => {
                            // given before, or still to be read
                            s.images.insert(id.clone(), pos);
                            images.push((id, s.path.clone(), pos));
                        }
                    }
                }
            }
        }
        if !self.given {
            // the first batch is not out yet: these belong below it
            self.sources[0].ready.append(&mut fresh);
            return None;
        }
        if fresh.is_empty() && images.is_empty() {
            return None;
        }
        Some(Batch { images, ..self.give(fresh) })
    }

    /// Starts from the end again.
    fn again(&mut self) -> Batch {
        let sources = self.sources.iter().map(|s| Source::new(s.path.clone(), s.agent, if s.agent { mtime(&s.path) } else { i64::MAX })).collect();
        *self = Reader { sources, given: false, steps: 0, bytes: 0, ..*self };
        self.older(&AtomicBool::new(false)).unwrap_or_default()
    }
}

fn mtime(p: &Path) -> i64 {
    std::fs::metadata(p).map_or(0, |m| crate::data::unix_mtime(&m))
}

/// From a reading thread to the window: the number of the timeline and what is new.
pub enum News {
    Steps(Batch),
    /// Everything that is wanted was read; true when there would be more.
    Idle(bool),
}

/// A thread somebody waits for goes before the busy ones of other programs.
pub fn hurry(on: bool) {
    const THREAD_PRIORITY_HIGHEST: i32 = 2;
    unsafe { SetThreadPriority(GetCurrentThread(), if on { THREAD_PRIORITY_HIGHEST } else { 0 }) };
}

pub type Out = SyncSender<(u64, News)>;

/// Reads a session as long as it is open: a thread that ends when this is dropped, at the latest after the piece it reads.
pub struct Visit {
    ask: Sender<Ask>,
    stop: Arc<AtomicBool>,
}

impl Visit {
    pub fn start(id: u64, reader: Arc<Mutex<Reader>>, first: Ask, out: Out, window: HWND, message: u32) -> Visit {
        let (ask, asked) = std::sync::mpsc::channel();
        let stop: Arc<AtomicBool> = Arc::default();
        let s = stop.clone();
        let _ = ask.send(first);
        std::thread::spawn(move || {
            // somebody waits for the first steps, also when other programs keep every core busy
            hurry(true);
            // the thread of the last visit may still finish its piece
            let mut reader = reader.lock().unwrap_or_else(|e| e.into_inner());
            run(&mut reader, asked, &s, |news| {
                if out.send((id, news)).is_ok() && window != 0 {
                    unsafe { PostMessageW(window, message, 0, 0) };
                }
            });
        });
        Visit { ask, stop }
    }

    pub fn ask(&self, ask: Ask) {
        let _ = self.ask.send(ask);
    }
}

impl Drop for Visit {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run(r: &mut Reader, asked: Receiver<Ask>, stop: &AtomicBool, out: impl Fn(News)) {
    let mut idle = false;
    let mut next: Option<Ask> = None;
    loop {
        let ask = match next.take() {
            Some(a) => Some(a),
            None => match asked.try_recv() {
                Ok(a) => Some(a),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            },
        };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if let Some(changed) = ask.map(|a| r.note(a)) {
            if let Some(b) = r.newer(&changed) {
                out(News::Steps(b));
            }
            idle = false;
        }
        if r.has_older() {
            let Some(b) = r.older(stop) else { return };
            out(News::Steps(b));
            hurry(false);
            continue;
        }
        if !idle {
            idle = true;
            out(News::Idle(r.full()));
        }
        // nothing left: until the window tells about a change (or a held transcript is free again)
        match if r.any_failed() { asked.recv_timeout(RETRY) } else { asked.recv().map_err(|_| RecvTimeoutError::Disconnected) } {
            Ok(a) => next = Some(a),
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                r.sources.iter_mut().for_each(|s| s.failed = false);
                if let Some(b) = r.newer(&[]) {
                    out(News::Steps(b));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Timeline;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("reader-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("s").join("subagents")).unwrap();
        d
    }

    struct Rnd(u64);
    impl Rnd {
        fn next(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// One line of a made-up transcript; time goes on, or a little back now and then. `open`: images asked for, without a result.
    fn line(r: &mut Rnd, time: &mut i64, n: usize, open: &mut Vec<usize>) -> String {
        *time += r.next(4) as i64;
        let t = if r.next(40) == 0 { *time - 30 } else { *time };
        let c = |s: String| format!("{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"content\":[{s}]}}}}\n", iso(t));
        let thinking = "{\"type\":\"thinking\",\"thinking\":\"x\"}";
        match r.next(12) {
            0..=3 => c(thinking.into()),
            4 => c(format!("{thinking},{{\"type\":\"text\",\"text\":\"both {n}\"}}")),
            5 => c(format!("{{\"type\":\"text\",\"text\":\"long {n} {}\"}}", "word ".repeat(r.next(300) as usize))),
            6 => {
                open.push(n);
                c(format!("{{\"type\":\"tool_use\",\"id\":\"i{n}\",\"name\":\"Read\",\"input\":{{\"file_path\":\"C:\\\\a{n}.png\"}}}}"))
            }
            7 if !open.is_empty() => format!(
                "{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"i{}\",\"content\":[{{\"type\":\"image\",\"source\":{{\"data\":\"{}\"}}}}]}}]}}}}\n",
                iso(t),
                open.remove(r.next(open.len() as u64) as usize),
                "A".repeat(r.next(3000) as usize)
            ),
            8 => format!("{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"content\":\"please do {n}\"}}}}\n", iso(t)),
            9 => "{\"type\":\"summary\"}\n".into(),
            _ => c(format!("{{\"type\":\"text\",\"text\":\"step {n}\"}}")),
        }
    }

    fn iso(t: i64) -> String {
        format!("2026-12-29T{:02}:{:02}:{:02}.000Z", t / 3600 % 24, t / 60 % 60, t % 60)
    }

    type Plain = (i64, String, Option<String>, Option<Option<u64>>);
    fn plain(rows: &[Row]) -> Vec<Plain> {
        rows.iter()
            .map(|r| {
                (r.step.time, r.step.text.clone(), r.agent.as_deref().map(String::from), r.step.image.as_ref().map(|o| o.transcript.as_ref().map(|t| t.1)))
            })
            .collect()
    }

    fn append(p: &Path, s: &str) {
        use std::io::Write;
        std::fs::File::options().create(true).append(true).open(p).unwrap().write_all(s.as_bytes()).unwrap();
    }

    fn everything(main: &Path, agents: &[PathBuf]) -> Vec<Plain> {
        let mut tl = Timeline::new(main);
        tl.refresh(agents);
        plain(&tl.rows)
    }

    /// Read from the end in pieces, with lines added in between, it is the same as read from the start at once.
    #[test]
    fn backwards_in_pieces_is_the_same_as_at_once() {
        for seed in 1..=60u64 {
            let mut rnd = Rnd(seed * 7919);
            let d = dir(&format!("same{seed}"));
            let main = d.join("s.jsonl");
            let agents: Vec<PathBuf> = (0..rnd.next(5)).map(|k| d.join("s").join("subagents").join(format!("agent-{k}abcdefgh.jsonl"))).collect();
            let mut files: Vec<(&PathBuf, i64, Vec<usize>)> = std::iter::once(&main).chain(&agents).map(|p| (p, 1000, Vec::new())).collect();
            let mut n = 0;
            for (p, time, open) in files.iter_mut() {
                *time += rnd.next(300) as i64;
                let k = rnd.next(400);
                let text: String = (0..k)
                    .map(|_| {
                        n += 1;
                        line(&mut rnd, time, n, open)
                    })
                    .collect();
                std::fs::write(p, text).unwrap();
            }
            let stop = AtomicBool::new(false);
            let mut reader = Reader::with_limits(&main, 200 + rnd.next(3000), MAX_STEPS);
            let mut tl = Timeline::new(&main);
            let all: Vec<PathBuf> = std::iter::once(main.clone()).chain(agents.iter().cloned()).collect();
            let ask = || Ask { agents: Some(agents.iter().map(|a| (a.clone(), mtime(a))).collect()), changed: None };
            let changed = reader.note(ask());
            assert!(reader.newer(&changed).is_none());
            let mut half = String::new();
            for _ in 0..rnd.next(6) {
                if let Some(b) = reader.has_older().then(|| reader.older(&stop)).flatten() {
                    tl.merge(b);
                }
                // lines are added meanwhile, the last one of the main transcript half written
                let (p, time, open) = &mut files[rnd.next(all.len() as u64) as usize];
                n += 1;
                let l = line(&mut rnd, time, n, open);
                if **p == main {
                    append(p, &std::mem::take(&mut half));
                    let (a, b) = l.split_at(l.len() / 2);
                    append(p, a);
                    half = b.to_string();
                } else {
                    append(p, &l);
                }
                let changed = reader.note(ask());
                if let Some(b) = reader.newer(&changed) {
                    tl.merge(b);
                }
            }
            while reader.has_older() {
                tl.merge(reader.older(&stop).unwrap());
            }
            append(&main, &half);
            if let Some(b) = reader.newer(&all) {
                tl.merge(b);
            }
            let (got, want) = (plain(&tl.rows), everything(&main, &agents));
            // steps of the same second written while the session was read can stand in another order
            let sorted = |mut v: Vec<Plain>| {
                v.sort();
                v
            };
            assert!(got.windows(2).all(|w| w[0].0 <= w[1].0), "seed {seed}: in the order of time");
            let (got, want) = (sorted(got), sorted(want));
            let differs = |a: &[Plain], b: &[Plain]| a.iter().filter(|x| !b.contains(x)).take(4).cloned().collect::<Vec<_>>();
            assert!(
                got == want,
                "seed {seed}: {} and {} steps; only here {:?}, only at once {:?}",
                got.len(),
                want.len(),
                differs(&got, &want),
                differs(&want, &got)
            );
            assert_eq!(tl.bytes, tl.rows.iter().map(row_bytes).sum::<usize>());
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn first_batch_is_the_end_and_the_next_ones_go_above() {
        let d = dir("first");
        let main = d.join("s.jsonl");
        let text = |i: i64| {
            format!("{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"step {i}\"}}]}}}}\n", iso(i))
        };
        std::fs::write(&main, (0..20_000).map(text).collect::<String>()).unwrap();
        let stop = AtomicBool::new(false);
        let mut reader = Reader::with_limits(&main, FIRST_PIECE, 5000);
        let first = reader.older(&stop).unwrap();
        assert!(first.restart && first.rows.len() >= FIRST_ENOUGH && first.rows.len() < 1000, "{}", first.rows.len());
        assert_eq!(first.rows.last().unwrap().step.text, "step 19999");
        let mut oldest = first.rows[0].step.time;
        let mut tl = Timeline::new(&main);
        tl.merge(first);
        let anchor = tl.rows[0].seq();
        let mut n = tl.rows.len();
        while reader.has_older() {
            let b = reader.older(&stop).unwrap();
            assert!(!b.restart && b.rows.last().unwrap().step.time < oldest);
            oldest = b.rows[0].step.time;
            let k = b.rows.len();
            tl.merge(b);
            assert_eq!(std::mem::take(&mut tl.prepended), k);
            n += k;
        }
        assert!(tl.rows.iter().any(|r| r.seq() == anchor), "a step keeps its number");
        assert!((5000..12_000).contains(&n) && tl.rows.len() == n, "it stops at the limit: {n}");
        // a new step still comes, and a stop leaves everything as it was
        append(&main, &text(20_000));
        let b = reader.newer(std::slice::from_ref(&main)).unwrap();
        assert_eq!(b.rows.len(), 1);
        tl.merge(b);
        assert_eq!((tl.rows.last().unwrap().step.text.as_str(), tl.prepended), ("step 20000", 0));
        stop.store(true, Ordering::Relaxed);
        assert!(Reader::new(&main).older(&stop).is_none());
        // it got shorter: everything again
        std::fs::write(&main, text(5)).unwrap();
        let b = reader.newer(std::slice::from_ref(&main)).unwrap();
        assert!(b.restart);
        tl.merge(b);
        assert_eq!(tl.rows.iter().map(|r| r.step.text.as_str()).collect::<Vec<_>>(), ["step 5"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_visit_gives_the_steps_and_ends() {
        let d = dir("visit");
        let main = d.join("s.jsonl");
        let mut rnd = Rnd(5);
        let (mut time, mut open) = (0, Vec::new());
        std::fs::write(&main, (0..3000).map(|n| line(&mut rnd, &mut time, n, &mut open)).collect::<String>()).unwrap();
        let (out, got) = std::sync::mpsc::sync_channel(8);
        let reader = Arc::new(Mutex::new(Reader::new(&main)));
        let visit = Visit::start(7, reader.clone(), Ask { agents: None, changed: None }, out.clone(), 0, 0);
        let mut tl = Timeline::new(&main);
        let until_idle = |tl: &mut Timeline| loop {
            match got.recv_timeout(Duration::from_secs(20)).unwrap() {
                (7, News::Steps(b)) => {
                    tl.merge(b);
                }
                (id, News::Idle(more)) => {
                    assert_eq!((id, more), (7, false));
                    break;
                }
                _ => unreachable!(),
            }
        };
        until_idle(&mut tl);
        assert!(plain(&tl.rows) == everything(&main, &[]));
        append(&main, "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"new\"}]}}\n");
        visit.ask(Ask { agents: Some(Vec::new()), changed: Some(vec![main.clone()]) });
        until_idle(&mut tl);
        assert!(tl.rows.iter().any(|r| r.step.text == "new"));
        drop(visit);
        // the reader is free for the next visit
        let start = Instant::now();
        while reader.try_lock().is_err() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
