// Messages the user writes to a session in the window. A message is one small file in <home>\.trayhawk\messages\<session id>:
// a running session takes it with the hook `trayhawk-cli message` after its next step or when it is about to stop; a
// finished one is woken with it (`claude -p --resume`), one that is to have it at once is interrupted (crate::interrupt).
// The files stay on this computer. Nothing is ever written here except on Enter in the field. Whoever makes the file
// `.taken` has the message, so it is never given twice.
//
//   <ms>.msg    waits            <ms>.taken  is being handed over
//   <ms>.read   was handed over  <ms>.failed was not, with the reason
use crate::data::{mask, shorten};
use crate::ffi::{CloseHandle, HANDLE};
use crate::i18n::{self, Key};
use crate::json::{self, J};
use crate::launch::{env_block, quote_arg, CreateProcessW, ProcessInformation, StartupInfoW};
use crate::process::Process;
use crate::steps::Left;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Characters of one message (Claude Code takes at most 10,000 from a hook).
pub const MAX_NOTE: usize = 4000;
const MAX_TOGETHER: usize = 6500;
/// A message that could not be handed over for so long is given up: its session is about something else by now.
pub const TOO_OLD_MS: i64 = 12 * 3600 * 1000;
/// Being handed over for longer than this: nobody knows whether it arrived.
const STUCK_MS: i64 = 3 * 60 * 1000;
/// Files of messages are deleted after this.
const KEEP_MS: i64 = 30 * 86400 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Waiting,
    Taken,
    Read(i64),
    /// Written to the file of the settings from which the session in the Claude app reads.
    Filed(i64),
    Failed(String),
}

/// How a message is being handed over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Way {
    /// By the hook of the running session.
    #[default]
    Hook,
    /// A finished session is woken with it.
    Wake,
    /// The running session is interrupted for it.
    Now,
}

const WAYS: [(Way, &str); 3] = [(Way::Hook, "hook"), (Way::Wake, "wake"), (Way::Now, "now")];

/// One message as it is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// When it was written (ms); also its number within the session.
    pub ms: i64,
    pub text: String,
    /// The account folder and the main transcript of the session.
    pub config_dir: PathBuf,
    pub transcript: PathBuf,
    pub state: State,
    /// While it is taken: how.
    pub way: Way,
    /// While it waits: why "Send now" did not work.
    pub trouble: Option<String>,
    /// While it is taken: since when (ms), and how long the transcript was then.
    pub taken_ms: i64,
    pub from: u64,
}

/// Outside of AppData: programs started from the Claude app see a private copy of AppData, their hooks would neither
/// find a message nor could they tell that it was taken.
pub fn root() -> Option<PathBuf> {
    let env = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    env("TRAYHAWK_DATA_DIR").map(|d| d.join("messages")).or_else(|| env("USERPROFILE").map(|h| h.join(".trayhawk").join("messages")))
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The id of a session from its transcript; None when it is no plain file name.
pub fn session_id(transcript: &Path) -> Option<String> {
    let s = transcript.file_stem()?.to_string_lossy().into_owned();
    (!s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then_some(s)
}

fn to_json(n: &Note) -> String {
    let mut o = vec![
        ("v".to_string(), J::Num(1.0)),
        ("text".into(), J::Str(n.text.clone())),
        ("config_dir".into(), J::Str(n.config_dir.to_string_lossy().into_owned())),
        ("transcript".into(), J::Str(n.transcript.to_string_lossy().into_owned())),
    ];
    match &n.state {
        State::Read(at) => o.push(("read_ms".into(), J::Num(*at as f64))),
        State::Filed(at) => o.push(("filed_ms".into(), J::Num(*at as f64))),
        State::Failed(why) => o.push(("why".into(), J::Str(why.clone()))),
        State::Taken => o.extend([
            ("way".to_string(), J::Str(WAYS.iter().find(|w| w.0 == n.way).map_or("", |w| w.1).into())),
            ("taken_ms".into(), J::Num(n.taken_ms as f64)),
            ("from".into(), J::Num(n.from as f64)),
        ]),
        State::Waiting => o.extend(n.trouble.iter().map(|w| ("trouble".to_string(), J::Str(w.clone())))),
    }
    json::write(&J::Obj(o))
}

fn load(p: &Path) -> Option<Note> {
    let ms: i64 = p.file_stem()?.to_str()?.parse().ok()?;
    let v = json::parse(&std::fs::read_to_string(p).ok()?)?;
    let state = match p.extension()?.to_str()? {
        "msg" => State::Waiting,
        "taken" => State::Taken,
        "read" => match v.get("filed_ms").as_i64() {
            Some(at) => State::Filed(at),
            None => State::Read(v.get("read_ms").as_i64()?),
        },
        "failed" => State::Failed(v.get("why").s().unwrap_or("").into()),
        _ => return None,
    };
    let text = |k: &str| v.get(k).s().map(str::to_string);
    let way = WAYS.iter().find(|w| v.get("way").s() == Some(w.1)).map_or(Way::Hook, |w| w.0);
    Some(Note {
        ms,
        text: text("text")?,
        config_dir: text("config_dir")?.into(),
        transcript: text("transcript")?.into(),
        state,
        way,
        trouble: text("trouble"),
        taken_ms: v.get("taken_ms").as_i64().unwrap_or(ms),
        from: v.get("from").as_u64().unwrap_or(0),
    })
}

fn write(p: &Path, text: &str) -> io::Result<()> {
    crate::statusline::write_atomic(p, text)
}

/// Keeps a new message. Two within one millisecond get different numbers.
pub fn send(root: &Path, config_dir: &Path, transcript: &Path, text: &str) -> io::Result<Note> {
    let last = list(root, transcript).last().map_or(0, |n| n.ms);
    write_waiting(root, config_dir, transcript, text, now_ms().max(last + 1))
}

/// Keeps a message under this time (the demo has its own).
pub(crate) fn write_waiting(root: &Path, config_dir: &Path, transcript: &Path, text: &str, ms: i64) -> io::Result<Note> {
    let dir = root.join(session_id(transcript).ok_or(io::ErrorKind::InvalidInput)?);
    std::fs::create_dir_all(&dir)?;
    let n = Note {
        ms,
        text: text.to_string(),
        config_dir: config_dir.into(),
        transcript: transcript.into(),
        state: State::Waiting,
        way: Way::Hook,
        trouble: None,
        taken_ms: ms,
        from: 0,
    };
    write(&dir.join(format!("{}.msg", n.ms)), &to_json(&n))?;
    Ok(n)
}

/// The messages of a session, oldest first. Between two states a file can be there twice: the later state counts.
pub fn list(root: &Path, transcript: &Path) -> Vec<Note> {
    let Some(id) = session_id(transcript) else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(root.join(id)) else { return Vec::new() };
    let mut v: Vec<Note> = rd.flatten().filter_map(|e| load(&e.path())).collect();
    let rank = |s: &State| match s {
        State::Waiting => 0,
        State::Taken => 1,
        _ => 2,
    };
    v.sort_by_key(|n| (n.ms, rank(&n.state)));
    v.reverse();
    v.dedup_by_key(|n| n.ms);
    v.reverse();
    v
}

/// Every message file of a session as it is.
fn list_all(root: &Path, id: &str) -> Vec<Note> {
    std::fs::read_dir(root.join(id)).into_iter().flatten().flatten().filter_map(|e| load(&e.path())).collect()
}

/// Sessions with a message that waits; also deletes what is older than KEEP_MS.
pub fn waiting(root: &Path) -> Vec<Note> {
    let mut out = Vec::new();
    for d in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let mut first: Option<Note> = None;
        for e in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            let p = e.path();
            let Some(ms) = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<i64>().ok()) else { continue };
            if now_ms() - ms > KEEP_MS {
                let _ = std::fs::remove_file(&p);
            } else if p.extension().is_some_and(|x| x == "msg") && first.as_ref().is_none_or(|f| ms < f.ms) {
                first = load(&p).or(first);
            }
        }
        out.extend(first);
        // only an empty folder goes
        let _ = std::fs::remove_dir(d.path());
    }
    out
}

/// Taken messages, each with its file.
pub(crate) type Taken = Vec<(PathBuf, Note)>;

/// Takes one waiting message; None when somebody else was faster.
fn take_one(p: &Path, way: Way) -> Option<(PathBuf, Note)> {
    let n = load(p)?;
    let n = Note { state: State::Taken, way, trouble: None, taken_ms: now_ms(), from: size(&n.transcript), ..n };
    let taken = p.with_extension("taken");
    // a rename would not do: on Windows two programs can both succeed with it. Only one can make a new file; who comes
    // late, after it was already handed over, finds the message gone
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&taken).ok()?;
    let written = f.write_all(to_json(&n).as_bytes());
    drop(f);
    if written.is_ok() && p.exists() && std::fs::remove_file(p).is_ok() {
        return Some((taken, n));
    }
    let _ = std::fs::remove_file(&taken);
    None
}

/// Takes the waiting messages of a session, oldest first, as many as fit into one hand-over.
pub(crate) fn take(root: &Path, id: &str, way: Way) -> Vec<(PathBuf, Note)> {
    let dir = root.join(id);
    let mut files: Vec<PathBuf> =
        std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "msg")).collect();
    files.sort();
    let mut out: Vec<(PathBuf, Note)> = Vec::new();
    let mut size = 0;
    for p in files {
        let Some(n) = load(&p) else { continue };
        size += n.text.chars().count();
        if size > MAX_TOGETHER && !out.is_empty() {
            break;
        }
        out.extend(take_one(&p, way));
    }
    out
}

/// The session was ended for `taken`: a message sent with it a moment earlier, which it had not read yet, goes along now.
/// Alone it would wait for the next step, and without the hook until the session has ended.
pub(crate) fn take_overtaken(root: &Path, id: &str, taken: &mut Taken) {
    // who handed it over sees the end of the process and puts it back
    let begin = Instant::now();
    let held = |n: &Note| n.state == State::Taken && n.way != Way::Hook && !taken.iter().any(|t| t.1.ms == n.ms);
    while list_all(root, id).iter().any(held) && begin.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    taken.extend(take(root, id, Way::Now));
    taken.sort_by_key(|t| t.1.ms);
}

/// Taken messages wait again; `trouble`: why "Send now" did not work.
pub(crate) fn give_back(taken: &[(PathBuf, Note)], trouble: Option<&str>) {
    for (p, n) in taken {
        // the waiting file first: in between the message is there twice, never not at all
        let n = Note { state: State::Waiting, trouble: trouble.map(reason), ..n.clone() };
        if write(&p.with_extension("msg"), &to_json(&n)).is_ok() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Says at the waiting messages of a session why "Send now" did not work.
pub(crate) fn trouble(root: &Path, id: &str, why: &str) {
    give_back(&take(root, id, Way::Now), Some(why));
}

/// Takes a waiting message back for good. False: it is on its way or was handed over already.
pub fn cancel(root: &Path, transcript: &Path, ms: i64) -> bool {
    let Some(id) = session_id(transcript) else { return false };
    let taken = take_one(&root.join(id).join(format!("{ms}.msg")), Way::Hook);
    taken.is_some_and(|(p, _)| std::fs::remove_file(p).is_ok())
}

/// Whether a hook has a message of this session in its hands, or gave one to it a moment ago.
pub(crate) fn on_its_way(root: &Path, id: &str) -> bool {
    let now = now_ms();
    std::fs::read_dir(root.join(id)).into_iter().flatten().flatten().filter_map(|e| load(&e.path())).any(|n| match n.state {
        State::Taken => n.way == Way::Hook && now - n.taken_ms < STUCK_MS,
        State::Read(at) => (0..1500).contains(&(now - at)),
        _ => false,
    })
}

/// A reason as it is shown: short and without secrets.
pub(crate) fn reason(why: &str) -> String {
    shorten(&mask(why.trim()), 160)
}

pub(crate) fn settle(taken: &[(PathBuf, Note)], state: State) {
    let ext = if matches!(state, State::Failed(_)) { "failed" } else { "read" };
    for (p, n) in taken {
        if write(&p.with_extension(ext), &to_json(&Note { state: state.clone(), ..n.clone() })).is_ok() {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub(crate) fn joined(taken: &[(PathBuf, Note)]) -> String {
    let text = taken.iter().map(|(_, n)| n.text.as_str()).collect::<Vec<_>>().join("\n\n");
    // Claude Code would take it for a command, and the session would not go on
    if text.starts_with('/') {
        format!("{NO_COMMAND}{text}")
    } else {
        text
    }
}

const NO_COMMAND: &str = "The user wrote:\n\n";
/// Before the messages a hook hands over.
const BY_HOOK: &str = "The user of this session typed the following message in TrayHawk, the window where they watch this session. It comes from the user, like a message typed here:\n\n";
/// Begins what TrayHawk says itself, behind the messages.
pub(crate) const OWN_WORDS: &str = "\n\n[TrayHawk: ";

/// Whether this prompt or answer of a hook hands over a message: it stands there as a whole, not just somewhere in a text.
fn hands_over(given: &str, text: &str) -> bool {
    let given = given.split_once(BY_HOOK).map_or(given, |g| g.1);
    let given = given.rsplit_once(OWN_WORDS).map_or(given, |g| g.0);
    let given = given.strip_prefix(NO_COMMAND).unwrap_or(given).trim();
    let text = text.trim();
    // several go together, each a paragraph; the report of an agent can have such a one too
    given == text || !given.starts_with("<task-notification>") && format!("\n\n{given}\n\n").contains(&format!("\n\n{text}\n\n"))
}

/// The state as the window shows it: one that is stuck says so.
pub fn shown_state(n: &Note, now: i64) -> State {
    match &n.state {
        // a hook needs a moment; a session that is started for a message can take long until it answers
        State::Taken if n.way == Way::Hook && now - n.taken_ms > STUCK_MS => State::Failed(String::new()),
        s => s.clone(),
    }
}

// --- The hook ---

/// What Claude Code gets from the hook, None: nothing waits or this event is not ours. The last ones are the files to
/// delete once it has it.
fn answer(input: &str, root: &Path) -> Option<(String, Taken, Vec<PathBuf>)> {
    let mut v = json::top_level_strings(input, &["session_id", "hook_event_name", "agent_id"]).into_iter();
    let (id, event, agent) = (v.next()??, v.next()??, v.next()?);
    // an agent of the session is not the one the user writes to
    if agent.is_some()
        || !matches!(event.as_str(), "PostToolUse" | "PostToolUseFailure" | "Stop")
        || session_id(Path::new(&format!("{id}.jsonl"))).as_deref() != Some(id.as_str())
    {
        return None;
    }
    if !root.join(&id).is_dir() {
        return None;
    }
    let taken = take(root, &id, Way::Hook);
    if taken.is_empty() {
        return None;
    }
    // a session that is just started for other messages is told by them
    let told = list_all(root, &id).iter().any(|n| n.state == State::Taken && n.way != Way::Hook);
    let (left, files) = if told { Default::default() } else { kept_left(root, &id) };
    let text = format!("{BY_HOOK}{}{}", joined(&taken), earlier(&left));
    let out = J::Obj(vec![("hookSpecificOutput".into(), J::Obj(vec![("hookEventName".into(), J::Str(event)), ("additionalContext".into(), J::Str(text))]))]);
    Some((json::write(&out), taken, files))
}

/// `trayhawk-cli message`: run by Claude Code after a step and before it stops. Always 0; prints only a message.
pub fn run(_args: &[String]) -> i32 {
    std::panic::set_hook(Box::new(|_| std::process::exit(0)));
    let mut input = Vec::new();
    let mut stdin = io::stdin();
    let _ = (&mut stdin).take(crate::hooks::MAX_HOOK_INPUT).read_to_end(&mut input);
    let _ = io::copy(&mut stdin, &mut io::sink());
    let Some(root) = root().filter(|r| r.is_dir()) else { return 0 };
    let input = String::from_utf8_lossy(input.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&input)).into_owned();
    if let Some((out, taken, files)) = answer(&input, &root) {
        let mut o = io::stdout();
        match o.write_all(out.as_bytes()).and_then(|_| o.flush()) {
            Ok(()) => {
                settle(&taken, State::Read(now_ms()));
                forget(&files);
            }
            // Claude Code is gone: the message waits again
            Err(_) => give_back(&taken, None),
        }
    }
    0
}

// --- Is the session still there? ---

/// Who holds a running session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Host {
    /// The Claude app.
    App,
    /// `claude -p`: nobody types into it, it can be interrupted and continued as it was started.
    Print,
    /// `claude -p` with an option that cannot be given again.
    Fixed,
    /// A terminal, where the user types.
    Terminal,
    /// Another program that talks to it, or Claude Code's own background.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Life {
    Gone,
    /// A process holds it. `busy`: it works right now; `account_hooks`: the hooks of its account count for it.
    Runs {
        host: Host,
        busy: bool,
        account_hooks: bool,
    },
    /// It cannot be told: nothing may be started for it.
    Unknown,
}

/// The process that holds a session.
#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    pub pid: u32,
    /// When it began: the number alone can belong to another program later.
    pub start: u64,
    pub host: Host,
    pub busy: bool,
    pub account_hooks: bool,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    Gone,
    Held(Holder),
    Unknown,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetExitCodeProcess(h: HANDLE, code: *mut u32) -> i32;
    fn WaitForSingleObject(h: HANDLE, ms: u32) -> u32;
    fn SetHandleInformation(h: isize, mask: u32, flags: u32) -> i32;
    fn CreatePipe(read: *mut isize, write: *mut isize, attributes: *const std::ffi::c_void, size: u32) -> i32;
}

/// Claude Code keeps <config folder>\sessions\<pid>.json for every running process.
pub fn holder(config_dir: &Path, transcript: &Path) -> Found {
    holder_but(config_dir, transcript, 0)
}

/// The same without one process.
fn holder_but(config_dir: &Path, transcript: &Path, but: u32) -> Found {
    let Some(id) = session_id(transcript) else { return Found::Unknown };
    let Ok(rd) = std::fs::read_dir(config_dir.join("sessions")) else {
        // an older Claude Code does not say: only a transcript that rested for a while belongs to nobody
        let age = std::fs::metadata(transcript).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        return if age.is_some_and(|a| a > Duration::from_secs(1800)) { Found::Gone } else { Found::Unknown };
    };
    let mut unknown = false;
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let pid = p.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok());
        let Some(pid) = pid.filter(|p| *p != but) else { continue };
        let Some((process, start)) = Process::look(pid).and_then(|p| p.start().map(|s| (p, s))) else { continue };
        let Some(v) = std::fs::read_to_string(&p).ok().and_then(|t| json::parse(&t)) else {
            // a file broken by a crash, whose number another program has by now, says nothing
            unknown |= process.image().and_then(|p| Some(p.file_name()?.to_string_lossy().to_lowercase())).is_none_or(|n| n.starts_with("claude"));
            continue;
        };
        if v.get("sessionId").s() != Some(id.as_str()) {
            continue;
        }
        // the number can belong to another program by now
        if v.get("procStart").s().and_then(|s| s.parse::<u64>().ok()).is_some_and(|s| s != start) {
            continue;
        }
        // run through Node the arguments are those of Node
        let own = process.image().and_then(|p| Some(p.file_name()?.to_string_lossy().to_lowercase())).is_some_and(|n| n.starts_with("claude"));
        let args = process.arguments().map(|a| crate::interrupt::started(a.get(1..).unwrap_or_default()));
        let host = match &args {
            _ if v.get("hostSessionId").s().is_some() => Host::App,
            _ if v.get("kind").s().is_some_and(|k| k != "interactive") => Host::Other,
            None => Host::Other,
            Some(a) if a.talks => Host::Other,
            Some(a) if a.print && (a.unfit.is_some() || !own) => Host::Fixed,
            Some(a) if a.print => Host::Print,
            Some(_) => Host::Terminal,
        };
        return Found::Held(Holder {
            pid,
            start,
            host,
            busy: v.get("status").s() == Some("busy"),
            account_hooks: args.is_none_or(|a| a.account_hooks),
            cwd: v.get("cwd").s().map(PathBuf::from),
        });
    }
    if unknown {
        Found::Unknown
    } else {
        Found::Gone
    }
}

impl Found {
    pub fn life(&self) -> Life {
        match self {
            Found::Gone => Life::Gone,
            Found::Held(h) => Life::Runs { host: h.host, busy: h.busy, account_hooks: h.account_hooks },
            Found::Unknown => Life::Unknown,
        }
    }
}

pub fn life(config_dir: &Path, transcript: &Path) -> Life {
    holder(config_dir, transcript).life()
}

/// Whether surely nobody runs a session, not even a process that has only just started.
pub(crate) fn nobody(config_dir: &Path, transcript: &Path) -> bool {
    nobody_but(config_dir, transcript, 0)
}

/// Whether surely nobody but this process runs a session: once it has ended, the session can be started again.
pub(crate) fn nobody_but(config_dir: &Path, transcript: &Path, but: u32) -> bool {
    holder_but(config_dir, transcript, but) == Found::Gone && session_id(transcript).is_some_and(|id| !crate::process::started_for(&id, but))
}

/// Waits until the process that was just started holds its session (or has ended): from then on everybody can see it.
pub(crate) fn wait_until_held(process: HANDLE, n: &Note) {
    let begin = Instant::now();
    while holder(&n.config_dir, &n.transcript) == Found::Gone && begin.elapsed() < Duration::from_secs(30) {
        if unsafe { WaitForSingleObject(process, 100) } == 0 {
            return;
        }
    }
}

// --- Waking a finished session ---

/// How the session ran last: from the end of its transcript.
#[derive(Debug, Default, PartialEq)]
pub struct Manner {
    pub cwd: Option<PathBuf>,
    pub mode: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

pub fn manner(transcript: &Path) -> Manner {
    let mut m = Manner::default();
    let Ok(mut f) = std::fs::File::open(transcript) else { return m };
    let len = f.metadata().map_or(0, |x| x.len());
    // the mode stands only at messages of the user, those can be far apart: look further back until all is known
    let mut piece = 1u64 << 20;
    loop {
        let from = len.saturating_sub(piece);
        let mut b = Vec::new();
        if f.seek(SeekFrom::Start(from)).is_err() || (&mut f).take(piece).read_to_end(&mut b).is_err() {
            return m;
        }
        for line in b.split(|&b| b == b'\n').rev() {
            let line = String::from_utf8_lossy(line);
            let mut v =
                json::top_level_strings(&line, &["cwd", "permissionMode", "effort"]).into_iter().map(|x| x.filter(|s| !s.is_empty() && !s.contains('\0')));
            m.cwd = m.cwd.or(v.next().flatten().map(PathBuf::from));
            m.mode = m.mode.or(v.next().flatten());
            m.effort = m.effort.or(v.next().flatten());
            if m.model.is_none() && line.contains("\"type\":\"assistant\"") {
                m.model = json::parse(&line).and_then(|o| o.get("message").get("model").s().map(str::to_string)).filter(|s| s.starts_with("claude"));
            }
            if m.cwd.is_some() && m.mode.is_some() && m.model.is_some() && m.effort.is_some() {
                return m;
            }
        }
        if from == 0 || piece >= 64 << 20 {
            return m;
        }
        piece *= 8;
    }
}

/// Claude Code itself: claude.exe in PATH or in <home>/.local/bin, or the one an npm claude.cmd in PATH starts.
pub fn find_claude(path: &std::ffi::OsStr, home: Option<&Path>, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let find = |ext: &str| crate::launch::find_in_path("claude", path, Some(ext), exists);
    let own = || home.map(|h| h.join(".local").join("bin").join("claude.exe")).filter(|p| exists(p));
    let npm = || {
        let parts = ["node_modules", "@anthropic-ai", "claude-code", "bin", "claude.exe"];
        find(".CMD")?.parent().map(|d| parts.iter().fold(d.to_path_buf(), |p, x| p.join(x))).filter(|p| exists(p))
    };
    find(".EXE").or_else(own).or_else(npm)
}

/// The arguments of the waking: the same session with the permissions it had, never freer ones.
fn arguments(id: &str, m: &Manner) -> Vec<String> {
    let mut a: Vec<String> = ["-p", "--resume", id].map(String::from).to_vec();
    let mode = match m.mode.as_deref() {
        // no questions at all is nothing to start from here
        Some("bypassPermissions") => Some("acceptEdits"),
        Some(s @ ("acceptEdits" | "auto" | "plan" | "dontAsk" | "default" | "manual")) => Some(s),
        // not known: the strictest that works
        _ => Some("default"),
    };
    for (name, v) in [("--permission-mode", mode), ("--model", m.model.as_deref()), ("--effort", m.effort.as_deref())] {
        if let Some(v) = v {
            a.extend([name.to_string(), v.to_string()]);
        }
    }
    a
}

/// Starts the program without a window; its input is `text`, its output goes to `log`. It goes on when TrayHawk ends.
pub(crate) fn start(exe: &Path, args: &[String], cwd: &Path, env: &[u16], text: &str, log: &Path) -> Result<HANDLE, String> {
    const INHERIT: u32 = 1;
    const USE_STD: u32 = 0x100;
    const UNICODE_ENV: u32 = 0x400;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let line = std::iter::once(quote_arg(&exe.to_string_lossy())).chain(args.iter().map(|a| quote_arg(a))).collect::<Vec<_>>().join(" ");
    let out = std::fs::File::create(log).map_err(|e| e.to_string())?;
    // one start after the other: a process must not inherit the pipe of another one
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let (mut r, mut w) = (0, 0);
        if CreatePipe(&mut r, &mut w, std::ptr::null(), 0) == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let o = out.as_raw_handle() as isize;
        SetHandleInformation(r, INHERIT, INHERIT);
        SetHandleInformation(o, INHERIT, INHERIT);
        let mut si: StartupInfoW = std::mem::zeroed();
        si.cb = std::mem::size_of::<StartupInfoW>() as u32;
        (si.flags, si.std_in, si.std_out, si.std_err) = (USE_STD, r, o, o);
        let mut pi: ProcessInformation = std::mem::zeroed();
        let (app, mut cmd, dir) = (wide(exe.as_os_str()), wide(line.as_ref()), wide(cwd.as_os_str()));
        let flags = crate::ffi::CREATE_NO_WINDOW | UNICODE_ENV;
        let ok = CreateProcessW(app.as_ptr(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 1, flags, env.as_ptr().cast(), dir.as_ptr(), &si, &mut pi);
        let error = io::Error::last_os_error();
        CloseHandle(r);
        SetHandleInformation(o, INHERIT, 0);
        drop(one);
        let mut pipe: std::fs::File = std::os::windows::io::FromRawHandle::from_raw_handle(w as *mut _);
        if ok == 0 {
            return Err(error.to_string());
        }
        CloseHandle(pi.thread);
        let _ = pipe.write_all(text.as_bytes());
        Ok(pi.process)
    }
}

/// Wakes a finished session with its waiting messages and waits until it is done. Called on a thread of its own;
/// `changed` when a state changed.
pub fn wake(root: &Path, first: &Note, home: Option<&Path>, exe: Option<PathBuf>, changed: &dyn Fn()) {
    let Some(id) = session_id(&first.transcript) else { return };
    // somebody else ends or starts it right now, or runs it already: the messages wait
    let Some(turn) = crate::process::turn(&id, 0).filter(|_| nobody(&first.config_dir, &first.transcript)) else { return };
    let taken = take(root, &id, Way::Wake);
    if taken.is_empty() {
        return;
    }
    changed();
    let result = wake_with(root, &id, &taken, first, home, exe, turn, changed);
    if let Err(why) = result {
        settle(&taken, State::Failed(reason(&why)));
    }
    changed();
}

/// The options a session was continued with by "Send now" are kept with its messages: when it is woken later, it is not
/// freer than it was.
pub(crate) fn keep_options(root: &Path, id: &str, options: &[String]) -> io::Result<()> {
    let dir = root.join(id);
    let new = dir.join(format!("{}.options", now_ms()));
    write(&new, &json::write(&J::Arr(options.iter().cloned().map(J::Str).collect())))?;
    let old = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| *p != new && p.extension().is_some_and(|x| x == "options"));
    old.for_each(|p| {
        let _ = std::fs::remove_file(p);
    });
    Ok(())
}

/// The file for what an interruption stopped and left running, named by the time, so that none writes over what another one
/// left. It is kept with the messages until the session has read it: the message that tells it can itself be overtaken by a
/// newer one.
pub(crate) fn left_file(root: &Path, id: &str) -> PathBuf {
    root.join(id).join(format!("{}.stopped", now_ms()))
}

pub(crate) fn keep_left(file: &Path, left: &Left) -> io::Result<()> {
    write(file, &json::write(&left.to_json()))
}

/// Everything that is still to be told, the oldest first, and its files.
pub(crate) fn kept_left(root: &Path, id: &str) -> (Left, Vec<PathBuf>) {
    let all = std::fs::read_dir(root.join(id)).into_iter().flatten().flatten().map(|e| e.path());
    let mut files: Vec<PathBuf> = all.filter(|p| p.extension().is_some_and(|x| x == "stopped")).collect();
    files.sort();
    let mut left = Left::default();
    for v in files.iter().filter_map(|p| std::fs::read_to_string(p).ok()).filter_map(|t| json::parse(&t)) {
        left.add(Left::from_json(&v));
    }
    (left, files)
}

pub(crate) fn forget(files: &[PathBuf]) {
    files.iter().for_each(|p| {
        let _ = std::fs::remove_file(p);
    });
}

/// What a message handed over in another way than "Send now" has to add about an interruption before it.
fn earlier(left: &Left) -> String {
    if left.is_empty() {
        return String::new();
    }
    format!("{OWN_WORDS}this session was interrupted a moment ago.{}]", left.words())
}

/// None: there are none. An error: they cannot be read, so nobody knows how the session may run.
fn kept_options(root: &Path, id: &str) -> Result<Option<Vec<String>>, String> {
    let files = std::fs::read_dir(root.join(id)).into_iter().flatten().flatten().map(|e| e.path());
    let Some(p) = files.filter(|p| p.extension().is_some_and(|x| x == "options")).max() else { return Ok(None) };
    let v = std::fs::read_to_string(&p).ok().and_then(|t| json::parse(&t));
    let all = v.as_ref().map(|v| v.arr().iter().map(|a| a.s().map(str::to_string)).collect::<Option<Vec<_>>>());
    all.flatten().map(Some).ok_or_else(|| i18n::tr(Key::NoteUnreadable).to_string())
}

#[allow(clippy::too_many_arguments)]
fn wake_with(
    root: &Path,
    id: &str,
    taken: &[(PathBuf, Note)],
    n: &Note,
    home: Option<&Path>,
    exe: Option<PathBuf>,
    turn: crate::process::Turn,
    changed: &dyn Fn(),
) -> Result<(), String> {
    let exe = exe.ok_or_else(|| i18n::tr(Key::NoteNoClaude))?;
    let before = size(&n.transcript);
    if before == 0 {
        return Err(i18n::tr(Key::NoteNoSession).into());
    }
    let m = manner(&n.transcript);
    let cwd = m.cwd.clone().filter(|d| d.is_dir()).ok_or_else(|| i18n::tr(Key::NoteNoFolder))?;
    let log = taken[0].0.with_extension("log");
    let account = crate::launch::account_arg(&n.config_dir, home);
    // what a surrounding Claude Code session put there is not for this one
    let base = std::env::vars_os().filter(|(k, _)| !k.to_string_lossy().to_uppercase().starts_with("CLAUDE")).collect();
    let env = env_block(base, "CLAUDE_CONFIG_DIR", account.map(|p| p.as_os_str())).map_err(|e| e.message())?;
    let args = match kept_options(root, id)? {
        Some(o) => ["-p", "--resume", id].into_iter().map(String::from).chain(o).collect(),
        None => arguments(id, &m),
    };
    let (left, files) = kept_left(root, id);
    let process = start(&exe, &args, &cwd, &env, &(joined(taken) + &earlier(&left)), &log)?;
    wait_until_held(process, n);
    drop(turn);
    let end = follow(process, taken, n, before, &log, &files, changed);
    let _ = std::fs::remove_file(&log);
    end
}

pub(crate) fn size(transcript: &Path) -> u64 {
    std::fs::metadata(transcript).map_or(0, |m| m.len())
}

/// Waits until the process that was started with these messages has ended; they are read once the model answers behind
/// `before`. `told`: files that are deleted once the session has the messages. Closes the handle.
pub(crate) fn follow(
    process: HANDLE,
    taken: &[(PathBuf, Note)],
    n: &Note,
    before: u64,
    log: &Path,
    told: &[PathBuf],
    changed: &dyn Fn(),
) -> Result<(), String> {
    let text = &taken[0].1.text;
    let (mut read, mut there) = (false, false);
    let code = loop {
        // it has the message once it answers in the transcript, however long that takes
        let ended = unsafe { WaitForSingleObject(process, 500) } == 0;
        let r = if read { Reaction::Nothing } else { reaction(&n.transcript, before, text) };
        if r != Reaction::Nothing && !there {
            // from here on the session knows it, whatever becomes of its answer
            there = true;
            forget(told);
        }
        if let Reaction::Answered(..) = r {
            read = true;
            settle(taken, State::Read(now_ms()));
            changed();
        }
        if ended {
            let mut code = 1;
            unsafe { GetExitCodeProcess(process, &mut code) };
            break code;
        }
    };
    unsafe { CloseHandle(process) };
    if read {
        return Ok(());
    }
    if code == crate::interrupt::TAKEN_OVER {
        // interrupted for a newer message before it answered: this one stands in the session already, or it waits again
        if there {
            settle(taken, State::Read(now_ms()));
        } else {
            give_back(taken, None);
        }
        return Ok(());
    }
    let said = std::fs::read(log).map(|b| String::from_utf8_lossy(&b).trim().to_string()).unwrap_or_default();
    Err(said.lines().last().filter(|l| !l.is_empty()).map_or_else(|| i18n::trf(Key::NoteEnded, &[&code.to_string()]), String::from))
}

/// What a session did with a message.
#[derive(Debug, PartialEq)]
enum Reaction {
    Nothing,
    /// It stands in the transcript since then (ms; 0: not told).
    Written(i64),
    /// The model wrote something after it: when it was written, when it was answered.
    Answered(i64, i64),
}

/// Looks for the message behind this place of the transcript, as a prompt or as what a hook handed over.
fn reaction(transcript: &Path, from: u64, text: &str) -> Reaction {
    let mut b = Vec::new();
    let read = std::fs::File::open(transcript).and_then(|mut f| f.seek(SeekFrom::Start(from)).and_then(|_| f.take(32 << 20).read_to_end(&mut b)));
    if read.is_err() {
        return Reaction::Nothing;
    }
    let b = String::from_utf8_lossy(&b);
    let has = |v: &J| v.s().is_some_and(|s| hands_over(s, text));
    let is_it = |l: &&str| {
        // the kinds first: parsing every line of a busy session would cost too much
        if !l.contains("\"type\":\"user\"") && !l.contains("\"hook_additional_context\"") {
            return false;
        }
        let Some(v) = json::parse(l) else { return false };
        let c = if v.get("type").s() == Some("user") { v.get("message").get("content") } else { v.get("attachment").get("content") };
        has(c) || c.arr().iter().any(|p| has(p) || has(p.get("text")))
    };
    let mut lines = b.lines();
    let time = |l: &str| json::top_level_strings(l, &["timestamp"]).pop().flatten().and_then(|t| crate::data::unix_from_iso(&t)).map_or(0, |t| t * 1000);
    let Some(written) = lines.find(is_it).map(time) else { return Reaction::Nothing };
    lines.find(|l| is_answer(l)).map_or(Reaction::Written(written), |l| Reaction::Answered(written, time(l)))
}

/// Whether the session still runs in the process it had when this message was taken for "Send now": TrayHawk was closed before
/// it ended that one, the message is on nobody's way. Asked with the turn of the session.
fn never_interrupted(n: &Note) -> bool {
    let ms = |file_time: u64| (file_time / 10_000) as i64 - 11_644_473_600_000;
    n.way == Way::Now && matches!(holder(&n.config_dir, &n.transcript), Found::Held(h) if ms(h.start) < n.taken_ms)
}

/// Messages whose handing over was cut off, because TrayHawk was closed meanwhile: one that was answered is read, one that was
/// not waits again as soon as no process holds the session, or at once when it was not interrupted yet. True while some are
/// still open.
pub fn recover(root: &Path, held: &dyn Fn(&Path) -> bool) -> bool {
    let mut open = false;
    for d in std::fs::read_dir(root).into_iter().flatten().flatten() {
        for e in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "taken") {
                continue;
            }
            let Some(n) = load(&p) else {
                // broken off while it was written (a power cut): the message itself is still there and waits
                let old = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 10);
                if old && p.with_extension("msg").exists() {
                    let _ = std::fs::remove_file(&p);
                }
                open = true;
                continue;
            };
            // who ends or starts the session for it has its turn until the new process runs
            let turn = session_id(&n.transcript).filter(|_| n.way != Way::Hook).and_then(|id| crate::process::turn(&id, 0));
            if held(&n.transcript) || n.way != Way::Hook && turn.is_none() {
                open = true;
                continue;
            }
            if never_interrupted(&n) {
                // nor was anything stopped, whatever was written down for it
                let id = session_id(&n.transcript).unwrap_or_default();
                let for_it = |p: &PathBuf| p.file_stem().and_then(|s| s.to_str()?.parse::<i64>().ok()).is_some_and(|ms| ms >= n.taken_ms);
                forget(&kept_left(root, &id).1.into_iter().filter(for_it).collect::<Vec<_>>());
                give_back(&[(p.clone(), n)], None);
                open = true;
                continue;
            }
            // a hook that has it needs only a moment
            if n.way == Way::Hook && now_ms() - n.taken_ms < 10_000 {
                open = true;
                continue;
            }
            let r = reaction(&n.transcript, n.from, &n.text);
            if let Reaction::Written(t) | Reaction::Answered(t, _) = r {
                // it told the session what was stopped before
                let told = |p: &PathBuf| p.file_stem().and_then(|s| s.to_str()?.parse::<i64>().ok()).is_some_and(|ms| ms < t + 1000);
                forget(&kept_left(root, &session_id(&n.transcript).unwrap_or_default()).1.into_iter().filter(told).collect::<Vec<_>>());
            }
            match r {
                Reaction::Answered(_, at) => settle(&[(p.clone(), n)], State::Read(at)),
                _ if !nobody(&n.config_dir, &n.transcript) => {
                    open = true;
                    continue;
                }
                // it stands in the session, which ended before it answered
                Reaction::Written(_) => settle(&[(p.clone(), n)], State::Failed(i18n::tr(Key::NoteNoAnswer).into())),
                Reaction::Nothing => {
                    give_back(&[(p.clone(), n)], None);
                    open = true;
                }
            }
        }
    }
    open
}

/// A line the model wrote; when a session is resumed Claude Code puts one of its own ("No response requested.") before the
/// message.
fn is_answer(line: &str) -> bool {
    line.contains("\"type\":\"assistant\"") && !line.contains("\"isApiErrorMessage\":true") && !line.contains("\"model\":\"<synthetic>\"")
}

// --- A session in the Claude app ---

/// Appends the waiting messages to the file the session of the app reads: one line each.
pub fn to_file(root: &Path, first: &Note, title: &str, file: &Path) {
    let Some(id) = session_id(&first.transcript) else { return };
    for one in take(root, &id, Way::Hook) {
        let c = crate::data::local_time(one.1.ms / 1000);
        let line = format!("{:04}-{:02}-{:02} {:02}:{:02} | {} | {id} | {}\n", c.year, c.month, c.day, c.h, c.m, title.replace('|', "/"), one.1.text);
        let done = std::fs::OpenOptions::new().append(true).create(true).open(file).and_then(|mut f| f.write_all(line.as_bytes()));
        settle(&[one], done.map_or_else(|e| State::Failed(e.to_string()), |_| State::Filed(now_ms())));
    }
}

/// The demo: nothing real is behind its sessions, a message is simply read.
pub fn read_all(root: &Path, transcript: &Path, at: i64) {
    if let Some(id) = session_id(transcript) {
        settle(&take(root, &id, Way::Now), State::Read(at));
    }
}

/// Gives up the messages of a session that waited too long; newer ones go on waiting.
pub fn give_up(root: &Path, first: &Note, why: &str) {
    let Some(id) = session_id(&first.transcript) else { return };
    for n in list(root, &first.transcript).iter().filter(|n| n.state == State::Waiting && now_ms() - n.ms > TOO_OLD_MS) {
        settle(&take_one(&root.join(&id).join(format!("{}.msg", n.ms)), Way::Hook).into_iter().collect::<Vec<_>>(), State::Failed(why.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join("trayhawk").join(format!("notes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        (d.join("messages"), d.join("abc-1.jsonl"))
    }

    fn input(event: &str, more: &str) -> String {
        format!("{{\"session_id\":\"abc-1\",\"hook_event_name\":\"{event}\"{more}}}")
    }

    #[test]
    fn a_running_session_gets_each_message_once_and_in_order() {
        let (root, tr) = dir("hook");
        assert!(answer(&input("Stop", ""), &root).is_none());
        let text = "Say \u{201e}na\u{ef}ve\u{201c} and \"give\" C:\\a\\\u{e6}\u{142}\u{4e2d}\u{1F600}";
        let a = send(&root, Path::new("C:\\x"), &tr, text).unwrap();
        let b = send(&root, Path::new("C:\\x"), &tr, "second").unwrap();
        assert!(b.ms > a.ms);
        // another event, an agent and another session take nothing
        for i in [
            input("UserPromptSubmit", ""),
            input("PostToolUse", ",\"agent_id\":\"a1\""),
            input("Stop", "").replace("abc-1", "other"),
            input("Stop", "").replace("abc-1", ".."),
        ] {
            assert!(answer(&i, &root).is_none(), "{i}");
        }
        let (out, taken, _) = answer(&input("PostToolUse", ",\"tool_response\":{\"agent_id\":\"inside\"}"), &root).unwrap();
        let v = json::parse(&out).unwrap();
        let c = v.get("hookSpecificOutput");
        assert_eq!(c.get("hookEventName").s(), Some("PostToolUse"));
        assert!(c.get("additionalContext").s().unwrap().ends_with(&format!("{text}\n\nsecond")));
        assert_eq!(list(&root, &tr).iter().map(|n| n.state.clone()).collect::<Vec<_>>(), [State::Taken, State::Taken]);
        assert!(answer(&input("Stop", ""), &root).is_none(), "taken only once");
        settle(&taken, State::Read(5));
        let l = list(&root, &tr);
        assert_eq!((l.len(), &l[0].text[..], &l[1].state), (2, text, &State::Read(5)));
        assert!(waiting(&root).is_empty());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn many_hooks_at_once_give_every_message_exactly_once() {
        let (root, tr) = dir("race");
        for i in 0..40 {
            send(&root, Path::new("C:\\x"), &tr, &format!("<{i}>")).unwrap();
        }
        let got: Vec<String> = std::thread::scope(|s| {
            let hook = || {
                let mut all = String::new();
                for _ in 0..20 {
                    if let Some((out, taken, _)) = answer(&input("PostToolUse", ""), &root) {
                        all += &out;
                        settle(&taken, State::Read(1));
                    }
                }
                all
            };
            let t: Vec<_> = (0..8).map(|_| s.spawn(hook)).collect();
            t.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let all = got.concat();
        for i in 0..40 {
            assert_eq!(all.matches(&format!("<{i}>")).count(), 1, "{i}");
        }
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn waking_keeps_the_manner_and_failure_says_why() {
        let (root, tr) = dir("wake");
        let cwd = root.parent().unwrap().to_path_buf();
        let user = J::Obj(vec![
            ("type".into(), J::Str("user".into())),
            ("cwd".into(), J::Str(cwd.to_string_lossy().into())),
            ("permissionMode".into(), J::Str("acceptEdits".into())),
        ]);
        let reply = r#"{"type":"assistant","effort":"high","message":{"model":"claude-opus-5-6","content":[{"type":"text","text":"\"permissionMode\":\"bypassPermissions\""}]}}"#;
        std::fs::write(&tr, format!("{}\n{reply}\n", json::write(&user))).unwrap();
        let m = manner(&tr);
        assert_eq!(m, Manner { cwd: Some(cwd.clone()), mode: Some("acceptEdits".into()), model: Some("claude-opus-5-6".into()), effort: Some("high".into()) });
        assert_eq!(arguments("abc-1", &m).join(" "), "-p --resume abc-1 --permission-mode acceptEdits --model claude-opus-5-6 --effort high");
        let free = Manner { mode: Some("bypassPermissions".into()), ..Default::default() };
        assert_eq!(arguments("i", &free).join(" "), "-p --resume i --permission-mode acceptEdits");
        assert_eq!(arguments("i", &Manner::default()).join(" "), "-p --resume i --permission-mode default");
        std::fs::create_dir_all(cwd.join("sessions")).unwrap();
        // a program that is no claude: the reason comes from its output
        let n = send(&root, &cwd, &tr, "hello").unwrap();
        wake(&root, &n, None, None, &|| {});
        assert_eq!(list(&root, &tr)[0].state, State::Failed(i18n::tr(Key::NoteNoClaude).into()));
        let n = send(&root, &cwd, &tr, "again").unwrap();
        let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("find.exe");
        wake(&root, &n, None, Some(exe), &|| {});
        assert!(matches!(&list(&root, &tr)[1].state, State::Failed(w) if !w.is_empty()));
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn claude_is_found_also_behind_npm() {
        let npm = Path::new("C:/npm").join("node_modules").join("@anthropic-ai").join("claude-code").join("bin").join("claude.exe");
        let has = |v: Vec<PathBuf>| move |p: &Path| v.iter().any(|x| x.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()));
        let path = std::ffi::OsStr::new("C:/npm;C:/bin");
        assert_eq!(find_claude(path, None, &has(vec![Path::new("C:/npm").join("claude.cmd"), npm.clone()])), Some(npm));
        assert_eq!(find_claude(path, None, &has(vec![Path::new("C:/npm").join("claude.cmd")])), None);
        let own = Path::new("C:/h").join(".local").join("bin").join("claude.exe");
        assert_eq!(find_claude(path, Some(Path::new("C:/h")), &has(vec![own.clone()])), Some(own));
    }

    #[test]
    fn what_was_cut_off_is_read_or_waits_again() {
        let (root, _) = dir("cut");
        let c = root.parent().unwrap().to_path_buf();
        let tr = c.join("cut-1.jsonl");
        std::fs::create_dir_all(c.join("sessions")).unwrap();
        std::fs::create_dir_all(root.join("cut-1")).unwrap();
        let old = now_ms() - 60_000;
        let put = || {
            let n = Note {
                ms: old,
                text: "a".into(),
                config_dir: c.clone(),
                transcript: tr.clone(),
                state: State::Taken,
                way: Way::Wake,
                trouble: None,
                taken_ms: old,
                from: 0,
            };
            write(&root.join("cut-1").join(format!("{old}.taken")), &to_json(&n)).unwrap()
        };
        let line = |year: u32| format!("{{\"type\":\"assistant\",\"timestamp\":\"{year}-01-01T00:00:00.000Z\"}}\n");
        // the session went on writing after the message was written, but it never got it
        std::fs::write(&tr, line(2090)).unwrap();
        put();
        assert!(recover(&root, &|_| true), "held: left alone");
        assert!(recover(&root, &|_| false), "it waits again, somebody has to look after it");
        assert_eq!(list(&root, &tr)[0].state, State::Waiting);
        std::fs::remove_file(root.join("cut-1").join(format!("{old}.msg"))).unwrap();
        put();
        let message = "{\"type\":\"user\",\"message\":{\"content\":\"a\"}}\n";
        std::fs::write(&tr, line(2090) + message).unwrap();
        assert!(!recover(&root, &|_| false));
        assert!(matches!(list(&root, &tr)[0].state, State::Failed(_)), "it ended before it answered");
        std::fs::remove_file(root.join("cut-1").join(format!("{old}.failed"))).unwrap();
        put();
        std::fs::write(&tr, message.to_string() + &line(2090)).unwrap();
        assert!(!recover(&root, &|_| false));
        assert!(matches!(list(&root, &tr)[0].state, State::Read(_)));
        // a file broken off while it was written does not hold its message
        let n = send(&root, &c, &tr, "b").unwrap();
        let broken = root.join("cut-1").join(format!("{}.taken", n.ms));
        std::fs::write(&broken, "").unwrap();
        std::fs::File::options().write(true).open(&broken).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(60)).unwrap();
        assert!(recover(&root, &|_| false) && !broken.exists());
        assert_eq!(take(&root, "cut-1", Way::Hook).len(), 1);
        let _ = std::fs::remove_dir_all(&c);
    }

    #[test]
    fn a_process_that_runs_is_recognised() {
        let (root, tr) = dir("life");
        let c = root.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(c.join("sessions")).unwrap();
        assert_eq!(life(&c, &tr), Life::Gone);
        let me = std::process::id();
        let start = Process::look(me).unwrap().start().unwrap();
        let p = c.join("sessions").join(format!("{me}.json"));
        let put = |id: &str, start: u64, more: &str| std::fs::write(&p, format!("{{\"sessionId\":\"{id}\",\"procStart\":\"{start}\"{more}}}")).unwrap();
        put("abc-1", start, ",\"status\":\"busy\"");
        // this test itself runs without -p: like a session in a terminal
        assert_eq!(life(&c, &tr), Life::Runs { host: Host::Terminal, busy: true, account_hooks: true });
        put("abc-1", start, ",\"kind\":\"background\"");
        assert_eq!(life(&c, &tr), Life::Runs { host: Host::Other, busy: false, account_hooks: true });
        put("abc-1", start, ",\"status\":\"idle\",\"hostSessionId\":\"h\"");
        assert_eq!(life(&c, &tr), Life::Runs { host: Host::App, busy: false, account_hooks: true });
        put("abc-1", start + 1, "");
        assert_eq!(life(&c, &tr), Life::Gone, "the number was given to another program");
        put("other", start, "");
        assert_eq!(life(&c, &tr), Life::Gone);
        std::fs::write(&p, "\0\0").unwrap();
        assert_eq!(life(&c, &tr), Life::Gone, "a broken file whose process is no Claude Code");
        std::fs::rename(&p, c.join("sessions").join("4294967290.json")).unwrap();
        assert_eq!(life(&c, &tr), Life::Gone, "left over from a program that ended");
        let _ = std::fs::remove_dir_all(&c);
    }

    #[test]
    fn a_waiting_message_can_be_cancelled_and_a_taken_one_cannot() {
        let (root, tr) = dir("cancel");
        let a = send(&root, Path::new("C:\\x"), &tr, "one").unwrap();
        let b = send(&root, Path::new("C:\\x"), &tr, "two").unwrap();
        assert!(cancel(&root, &tr, a.ms) && !cancel(&root, &tr, a.ms));
        assert_eq!(list(&root, &tr).iter().map(|n| &n.text[..]).collect::<Vec<_>>(), ["two"]);
        let taken = take(&root, "abc-1", Way::Now);
        assert!(!cancel(&root, &tr, b.ms));
        assert_eq!((list(&root, &tr)[0].way, on_its_way(&root, "abc-1")), (Way::Now, false));
        give_back(&taken, Some("why"));
        let n = &list(&root, &tr)[0];
        assert_eq!((&n.state, n.trouble.as_deref()), (&State::Waiting, Some("why")));
        // the hook takes it; a moment later it is still on its way
        let taken = take(&root, "abc-1", Way::Hook);
        assert!(on_its_way(&root, "abc-1"));
        settle(&taken, State::Read(now_ms()));
        assert!(on_its_way(&root, "abc-1"));
        settle(&[(taken[0].0.clone(), b)], State::Read(now_ms() - 5000));
        assert!(!on_its_way(&root, "abc-1"));
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn a_message_is_found_only_as_a_whole() {
        assert!(hands_over("ok", "ok") && hands_over("ok\n\n[TrayHawk: x ok]", "ok") && hands_over(&format!("{BY_HOOK}ok"), "ok"));
        assert!(hands_over(&format!("reminder\n{BY_HOOK}one\n\nok\n\n[TrayHawk: y]"), "ok") && hands_over("ok\n\ntwo", "ok"));
        for other in ["<task-notification> tokens 512", "<task-notification>\n\nok\n\nx", "that is ok", "ok then", "x\n\n[TrayHawk: \n\nok\n\n]", ""] {
            assert!(!hands_over(other, "ok"), "{other}");
        }
        // one that looks like a command is handed over as a text
        let n = |text: &str| {
            let (root, tr) = dir("slash");
            let n = write_waiting(&root, Path::new("C:\\x"), &tr, text, 1).unwrap();
            let _ = std::fs::remove_dir_all(root.parent().unwrap());
            vec![(PathBuf::new(), n)]
        };
        let text = joined(&n("/compact"));
        assert!(!text.starts_with('/') && hands_over(&text, "/compact") && hands_over(&(text + "\n\n[TrayHawk: x]"), "/compact"));
        assert_eq!(joined(&n("a /b")), "a /b");
    }

    #[test]
    fn a_message_for_a_session_that_was_not_interrupted_waits_again() {
        let (root, _) = dir("not-ended");
        let c = root.parent().unwrap().to_path_buf();
        // the turn of a session counts for the whole computer: not the one the other tests use
        let tr = c.join("own-1.jsonl");
        std::fs::create_dir_all(c.join("sessions")).unwrap();
        // this test itself is the process of the session
        let me = std::process::id();
        let start = Process::look(me).unwrap().start().unwrap();
        std::fs::write(c.join("sessions").join(format!("{me}.json")), format!("{{\"sessionId\":\"own-1\",\"procStart\":\"{start}\"}}")).unwrap();
        // tokens: the word stands in what came meanwhile, and the model wrote after it
        std::fs::write(&tr, "").unwrap();
        send(&root, &c, &tr, "ok").unwrap();
        let old = root.join("own-1").join("5.stopped");
        keep_left(&old, &Left { stopped: vec![("make".into(), Vec::new())], running: Vec::new() }).unwrap();
        let taken = take(&root, "own-1", Way::Now);
        let file = left_file(&root, "own-1");
        keep_left(&file, &Left { stopped: vec![("x".into(), Vec::new())], running: Vec::new() }).unwrap();
        std::fs::write(&tr, "{\"type\":\"user\",\"message\":{\"content\":\"<task-notification> tokens\"}}\n{\"type\":\"assistant\",\"timestamp\":\"2090-01-01T00:00:00.000Z\"}\n")
            .unwrap();
        assert!(recover(&root, &|_| true) && list(&root, &tr)[0].state == State::Taken, "this TrayHawk is at it");
        // another TrayHawk is at it
        std::thread::scope(|s| {
            let turn = crate::process::turn("own-1", 0).unwrap();
            s.spawn(|| assert!(recover(&root, &|_| false) && list(&root, &tr)[0].state == State::Taken)).join().unwrap();
            drop(turn);
        });
        assert!(recover(&root, &|_| false));
        assert_eq!((list(&root, &tr)[0].state.clone(), file.exists(), old.exists()), (State::Waiting, false, true), "at once, and only the older list stays");
        // a process that began after the message was taken got it
        let n = Note { taken_ms: 1000, ..taken[0].1.clone() };
        assert!(never_interrupted(&taken[0].1) && !never_interrupted(&n) && !never_interrupted(&Note { way: Way::Wake, ..taken[0].1.clone() }));
        let _ = std::fs::remove_dir_all(&c);
    }

    #[test]
    fn before_a_session_is_ended_it_is_clear_that_nobody_else_has_it() {
        let (root, tr) = dir("else");
        let c = root.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(c.join("sessions")).unwrap();
        let me = std::process::id();
        std::fs::write(c.join("sessions").join(format!("{me}.json")), "{\"sessionId\":\"abc-1\"}").unwrap();
        assert!(!nobody(&c, &tr) && nobody_but(&c, &tr, me) && !nobody_but(&c, &tr, me + 1));
        let _ = std::fs::remove_dir_all(&c);
    }

    #[test]
    fn an_overtaken_message_goes_along_with_the_newer_one() {
        let (root, tr) = dir("overtaken");
        let sent = |text: &str, ms: i64| write_waiting(&root, Path::new("C:\\x"), &tr, text, ms).unwrap();
        let now = now_ms();
        sent("one", now);
        let first = take(&root, "abc-1", Way::Now);
        sent("two", now + 1);
        let mut second = take(&root, "abc-1", Way::Now);
        assert_eq!(joined(&second), "two");
        // the first one is put back only a moment after the process has ended
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                give_back(&first, None);
            });
            take_overtaken(&root, "abc-1", &mut second);
        });
        assert_eq!(joined(&second), "one\n\ntwo");
        assert!(list(&root, &tr).iter().all(|n| n.state == State::Taken && n.way == Way::Now));
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn what_was_stopped_is_told_until_the_session_knows() {
        let (root, tr) = dir("stopped");
        send(&root, Path::new("C:\\x"), &tr, "a").unwrap();
        let left = |c: &str| Left { stopped: vec![(c.to_string(), Vec::new())], running: Vec::new() };
        // two interruptions in a row, the message of the first one never arrived
        let file = |n: i64| root.join("abc-1").join(format!("{n}.stopped"));
        keep_left(&file(5), &left("cargo build")).unwrap();
        keep_left(&file(7), &left("make")).unwrap();
        assert_eq!(left_file(&root, "abc-1").parent(), file(5).parent());
        let (l, files) = kept_left(&root, "abc-1");
        assert_eq!((l.stopped.into_iter().map(|s| s.0).collect::<Vec<_>>(), files.len()), (vec!["cargo build".to_string(), "make".into()], 2));
        assert_eq!(list(&root, &tr).len(), 1, "it is no message");
        // while a session is started for another message, that one tells it
        let other = write_waiting(&root, Path::new("C:\\x"), &tr, "o", 1).unwrap();
        let o = take_one(&root.join("abc-1").join("1.msg"), Way::Now).unwrap();
        assert_eq!(other.ms, 1);
        let (out, taken, files) = answer(&input("PostToolUse", ""), &root).unwrap();
        assert!(!out.contains("cargo build") && files.is_empty());
        give_back(&taken, None);
        settle(&[o], State::Read(1));
        // the hook tells both with the next message, then nobody tells them again
        let (out, taken, files) = answer(&input("PostToolUse", ""), &root).unwrap();
        let v = json::parse(&out).unwrap();
        let text = v.get("hookSpecificOutput").get("additionalContext").s().unwrap();
        assert!(text.contains("\n\na\n\n[TrayHawk: ") && text.contains("`cargo build`, `make`"), "{text}");
        settle(&taken, State::Read(5));
        forget(&files);
        assert!(kept_left(&root, "abc-1").0.is_empty() && earlier(&Left::default()).is_empty());
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn only_what_is_too_old_is_given_up() {
        let (root, tr) = dir("old");
        let old = write_waiting(&root, Path::new("C:\\x"), &tr, "old", now_ms() - TOO_OLD_MS - 1000).unwrap();
        send(&root, Path::new("C:\\x"), &tr, "new").unwrap();
        give_up(&root, &old, "too late");
        assert_eq!(list(&root, &tr).into_iter().map(|n| n.state).collect::<Vec<_>>(), [State::Failed("too late".into()), State::Waiting]);
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn a_message_that_waited_long_is_not_stuck_when_it_is_taken() {
        let (root, tr) = dir("long");
        write_waiting(&root, Path::new("C:\\x"), &tr, "a", now_ms() - 2 * STUCK_MS).unwrap();
        take(&root, "abc-1", Way::Hook);
        let n = &list(&root, &tr)[0];
        assert_eq!(shown_state(n, now_ms()), State::Taken);
        assert!(on_its_way(&root, "abc-1"));
        assert_eq!(shown_state(n, now_ms() + 2 * STUCK_MS), State::Failed(String::new()));
        assert_eq!(shown_state(&Note { way: Way::Wake, ..n.clone() }, now_ms() + 2 * STUCK_MS), State::Taken, "a long start is no failure");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn the_options_of_a_session_stay_with_it() {
        let (root, tr) = dir("options");
        send(&root, Path::new("C:\\x"), &tr, "a").unwrap();
        assert_eq!(kept_options(&root, "abc-1"), Ok(None));
        let o: Vec<String> = ["--disallowedTools", "Bash", "--tools", ""].map(String::from).to_vec();
        keep_options(&root, "abc-1", &["--verbose".into()]).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        keep_options(&root, "abc-1", &o).unwrap();
        assert_eq!(kept_options(&root, "abc-1"), Ok(Some(o)));
        let files = || {
            std::fs::read_dir(root.join("abc-1"))
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "options"))
                .collect::<Vec<_>>()
        };
        assert_eq!(files().len(), 1);
        assert_eq!(list(&root, &tr).len(), 1, "they are no message");
        std::fs::write(&files()[0], "{").unwrap();
        assert!(kept_options(&root, "abc-1").is_err(), "not known is not free");
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn a_message_put_down_is_found_behind_its_place() {
        let (root, tr) = dir("written");
        let line = "{\"type\":\"user\",\"message\":{\"content\":\"say \\\"na\u{ef}ve\\\" [x]\"}}\n";
        std::fs::write(&tr, line).unwrap();
        assert_eq!(reaction(&tr, 0, "say \"na\u{ef}ve\" [x]"), Reaction::Written(0));
        assert_eq!(reaction(&tr, 0, "say \"na\u{ef}ve\""), Reaction::Nothing, "only a part of it");
        assert_eq!(reaction(&tr, 0, "other"), Reaction::Nothing);
        assert_eq!(reaction(&tr, line.len() as u64, "say"), Reaction::Nothing);
        std::fs::write(&tr, "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"say\"}]}}\n").unwrap();
        assert_eq!(reaction(&tr, 0, "say"), Reaction::Written(0));
        // handed over by a hook
        let hook = "{\"type\":\"attachment\",\"attachment\":{\"type\":\"hook_additional_context\",\"content\":[\"The user:\\n\\nsay\"]}}\n";
        std::fs::write(&tr, hook).unwrap();
        assert_eq!(reaction(&tr, 0, "say"), Reaction::Written(0));
        // what Claude Code writes by itself is no answer of the model
        let line = |model: &str| {
            format!(
                "{{\"type\":\"assistant\",\"message\":{{\"model\":\"{model}\"}}}}
"
            )
        };
        std::fs::write(&tr, line("claude-opus-5-6") + hook + &line("<synthetic>")).unwrap();
        assert_eq!(reaction(&tr, 0, "say"), Reaction::Written(0), "an answer before the message is none to it");
        std::fs::write(&tr, hook.to_string() + &line("<synthetic>") + &line("claude-opus-5-6")).unwrap();
        assert_eq!(reaction(&tr, 0, "say"), Reaction::Answered(0, 0));
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn the_app_reads_from_a_file() {
        let (root, tr) = dir("file");
        let n = send(&root, Path::new("C:\\x"), &tr, "Try it | differently").unwrap();
        let f = root.parent().unwrap().join("od.txt");
        std::fs::write(&f, "old\n").unwrap();
        to_file(&root, &n, "Main | chat", &f);
        let t = std::fs::read_to_string(&f).unwrap();
        assert!(t.starts_with("old\n2") && t.ends_with(" | Main / chat | abc-1 | Try it | differently\n"), "{t}");
        assert!(matches!(list(&root, &tr)[0].state, State::Filed(_)));
        let _ = std::fs::remove_dir_all(root.parent().unwrap());
    }
}
