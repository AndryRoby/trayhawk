// Made-up demo data for `trayhawk --demo` (README, GIF, screenshots, social preview).
// Everything is invented and written into a fresh folder <temp>\TrayHawk\demo-<pid>: three account folders
// ("work", "personal", "API key") with transcripts, agents, a workflow and an image, usage limits of the status line
// and hook events with one session waiting for approval. The real home, CLAUDE_CONFIG_DIR, %APPDATA%\TrayHawk and
// %LOCALAPPDATA%\TrayHawk are never read: the window gets the settings, the home and the data folder from here.
use crate::accounts::fingerprint;
use crate::config::{AccountConfig, AccountKind, Config, Look};
use crate::hooks::{event_line, events_path, HookEvent};
use crate::json::{self, J};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 7 December 2026 19:00:00 UTC, the fixed time of the snapshots.
pub const DEMO_NOW: i64 = 1796670000;
/// Frames of `--demo-frame K` (0 to MAX_FRAME).
pub const MAX_FRAME: u32 = 15;
/// From this frame on the "personal" session waits for approval.
pub const WAIT_FRAME: u32 = 6;
/// Seconds between two frames.
pub const FRAME_S: i64 = 4;
/// Steps of the running "work" session in frame 0 (frame K has K more).
pub const BASE_STEPS: usize = 24;
/// The interactive demo adds a step this often.
pub const TICK: Duration = Duration::from_secs(3);
const IMAGE: &[u8] = include_bytes!("../assets/demo-diagram.png");

/// Titles of the demo sessions (the snapshot tools select sessions by them).
pub const TITLE_RUNNING: &str = "Add a dark mode toggle to the settings page";
pub const TITLE_WAITING: &str = "Migrate the photo library to the new folder layout";

/// A prepared demo: the folders and the settings the window uses instead of the real ones.
#[derive(Clone, Debug)]
pub struct DemoEnv {
    pub root: PathBuf,
    /// An empty home without any .claude folder.
    pub home: PathBuf,
    /// The data folder (limits, events) instead of %LOCALAPPDATA%\TrayHawk.
    pub data: PathBuf,
    pub config: Config,
    pub now: i64,
    /// The transcript of the running session (the interactive demo keeps adding steps to it).
    pub running: PathBuf,
    /// Steps already in the running session.
    pub steps: usize,
}

fn session_id(n: u32) -> String {
    format!("5f0c1e2a-0000-4000-8000-{n:012}")
}

/// "2026-12-07T19:00:00.000Z"
pub fn iso(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", secs / 3600, secs / 60 % 60, secs % 60)
}

fn s(v: &str) -> J {
    J::Str(v.to_string())
}

fn n(v: i64) -> J {
    J::Num(v as f64)
}

fn obj(m: &[(&str, J)]) -> J {
    J::Obj(m.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
}

/// How large the usage of one request is.
#[derive(Clone, Copy)]
enum Usage {
    /// A subscription session: small prompts, much cache reading.
    Normal,
    /// The API account: about 0.31 USD per request with claude-sonnet-5.
    Big,
}

/// One transcript being written.
struct Tr {
    lines: Vec<String>,
    sid: String,
    cwd: String,
    model: String,
    tag: String,
    n: u32,
    usage: Usage,
}

impl Tr {
    fn new(sid: &str, cwd: &str, model: &str, tag: &str, usage: Usage) -> Tr {
        Tr { lines: Vec::new(), sid: sid.into(), cwd: cwd.into(), model: model.into(), tag: tag.into(), n: 0, usage }
    }

    fn base(&mut self, kind: &str, t: i64) -> Vec<(String, J)> {
        self.n += 1;
        [
            ("parentUuid", J::Null),
            ("isSidechain", J::Bool(false)),
            ("type", s(kind)),
            ("timestamp", s(&iso(t))),
            ("cwd", s(&self.cwd)),
            ("sessionId", s(&self.sid)),
            ("uuid", s(&format!("{}-{:04}", self.tag, self.n))),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    fn user(&mut self, t: i64, content: J) {
        let mut o = self.base("user", t);
        o.push(("message".into(), obj(&[("role", s("user")), ("content", content)])));
        self.lines.push(json::write(&J::Obj(o)));
    }

    fn assistant(&mut self, t: i64, block: J) {
        let mut o = self.base("assistant", t);
        let i = self.n as i64;
        let tool = matches!(&block, J::Obj(m) if m.iter().any(|(k, v)| k == "type" && *v == s("tool_use")));
        let usage = match self.usage {
            Usage::Normal => obj(&[
                ("input_tokens", n(6 + i % 40)),
                ("output_tokens", n(120 + (i * 37) % 900)),
                ("cache_creation_input_tokens", n(800 + (i * 53) % 4000)),
                ("cache_read_input_tokens", n(20000 + (i * 911) % 60000)),
            ]),
            Usage::Big => obj(&[
                ("input_tokens", n(30000)),
                ("output_tokens", n(4000)),
                ("cache_creation_input_tokens", n(60000)),
                ("cache_read_input_tokens", n(300000)),
            ]),
        };
        o.push(("requestId".into(), s(&format!("req_{}_{i:04}", self.tag))));
        o.push((
            "message".into(),
            obj(&[
                ("model", s(&self.model)),
                ("id", s(&format!("msg_{}_{i:04}", self.tag))),
                ("type", s("message")),
                ("role", s("assistant")),
                ("content", J::Arr(vec![block])),
                ("stop_reason", s(if tool { "tool_use" } else { "end_turn" })),
                ("usage", usage),
            ]),
        ));
        self.lines.push(json::write(&J::Obj(o)));
    }

    fn prompt(&mut self, t: i64, text: &str) {
        self.user(t, s(text));
    }

    /// A tool call without its result (the call waits).
    fn call(&mut self, t: i64, name: &str, input: J) -> String {
        let id = format!("toolu_{}_{:04}", self.tag, self.n + 1);
        self.assistant(t, obj(&[("type", s("tool_use")), ("id", s(&id)), ("name", s(name)), ("input", input)]));
        id
    }

    fn tool(&mut self, t: i64, name: &str, input: J, result: &str) {
        let id = self.call(t, name, input);
        self.user(t, J::Arr(vec![obj(&[("tool_use_id", s(&id)), ("type", s("tool_result")), ("content", s(result)), ("is_error", J::Bool(false))])]));
    }

    fn thinking(&mut self, t: i64) {
        self.assistant(t, obj(&[("type", s("thinking")), ("thinking", s("Weighing the next step.")), ("signature", s("sig"))]));
    }

    fn text(&mut self, t: i64, v: &str) {
        self.assistant(t, obj(&[("type", s("text")), ("text", s(v))]));
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        for l in &self.lines {
            out += l;
            out.push('\n');
        }
        out.into_bytes()
    }
}

/// What a session works on: the generic steps take their file names and commands from here.
struct Topic {
    cwd: &'static str,
    files: [&'static str; 4],
    search: &'static str,
    test: &'static str,
    test_out: &'static str,
    /// Short answers between steps; step k uses note k / 9, so one session does not repeat itself.
    notes: &'static [&'static str],
    /// The closing answer of a finished session.
    done: &'static str,
}

const WEB_APP: Topic = Topic {
    cwd: "C:\\work\\web-app",
    files: ["src\\settings\\SettingsPage.tsx", "src\\styles\\tokens.css", "src\\settings\\ThemeToggle.tsx", "src\\settings\\ThemeToggle.test.tsx"],
    search: "prefers-color-scheme",
    test: "npm test -- settings",
    test_out: "Tests: 31 passed, 31 total",
    notes: &[
        "The toggle follows the system theme until the user picks one.",
        "The theme colors now come from the tokens file instead of inline styles.",
        "The settings page remembers the choice in local storage.",
        "Dark mode needed two new tokens for borders and muted text.",
        "The test now covers switching the theme twice in a row.",
        "The toggle has a label and works with the keyboard.",
        "No flash of the light theme on reload any more.",
        "The old theme class is gone from the stylesheet.",
    ],
    done: "The settings page has a dark mode toggle and the tests pass.",
};

const API_SERVER: Topic = Topic {
    cwd: "C:\\work\\api-server",
    files: ["src\\auth\\login.ts", "src\\upload\\stream.ts", "test\\login.spec.ts", "CHANGELOG.md"],
    search: "retryOnTimeout",
    test: "npm test -- --runInBand",
    test_out: "Tests: 48 passed, 48 total",
    notes: &[
        "The login test waited for a timer that CI never advanced.",
        "Uploads now stream in chunks instead of loading the whole file.",
        "The retry covers timeouts only, not wrong passwords.",
        "The changelog lists the two fixes under version 2.4.",
        "Memory stays flat with a 2 GB test upload.",
        "The flaky test passed 50 runs in a row.",
    ],
    done: "Both fixes are in and the suite is green.",
};

const PHOTOS: Topic = Topic {
    cwd: "C:\\work\\photo-library",
    files: ["scripts\\plan_moves.py", "layout.md", "scripts\\check_dupes.py", "notes\\meals.md"],
    search: "EXIF",
    test: "python scripts/plan_moves.py --dry-run",
    test_out: "2413 moves planned, 0 conflicts",
    notes: &[
        "The plan keeps the year and month folders.",
        "Photos without a date go to an unsorted folder.",
        "Duplicates are listed, not deleted.",
        "Each day of the meal plan uses what is already in the pantry.",
    ],
    done: "The plan is written and nothing was changed yet.",
};

const SUPPORT: Topic = Topic {
    cwd: "C:\\work\\support-tools",
    files: ["tickets\\week-49.csv", "report\\template.md", "emails\\onboarding-1.md", "emails\\onboarding-2.md"],
    search: "refund",
    test: "python report.py --week 49",
    test_out: "report.md written (212 tickets)",
    notes: &[
        "Most tickets this week were about refunds and login links.",
        "Refund questions doubled after the price change.",
        "Login link tickets mostly came from expired links.",
        "The report groups tickets by topic and by day.",
        "The German emails keep the same headings as the English ones.",
        "Three tickets were duplicates of earlier ones.",
    ],
    done: "The weekly report is in report.md.",
};

/// One ordinary step of kind k: reads, searches, edits, tests, thinks, writes, answers.
fn generic(tr: &mut Tr, t: i64, k: usize, p: &Topic) {
    let file = |i: usize| format!("{}\\{}", p.cwd, p.files[(k / 9 + i) % 4]);
    match k % 9 {
        0 => tr.tool(t, "Read", obj(&[("file_path", s(&file(0)))]), "1\texport function SettingsPage() {"),
        1 => tr.tool(t, "Grep", obj(&[("pattern", s(p.search)), ("path", s(p.cwd))]), "3 matches"),
        2 => tr.tool(t, "Edit", obj(&[("file_path", s(&file(1))), ("old_string", s("a")), ("new_string", s("b"))]), "ok"),
        3 => tr.tool(t, "Bash", obj(&[("command", s(p.test)), ("description", s("Run the tests"))]), p.test_out),
        4 => tr.thinking(t),
        5 => tr.tool(t, "Glob", obj(&[("pattern", s("src/**/*.test.*"))]), "4 files"),
        6 => tr.tool(t, "Write", obj(&[("file_path", s(&file(2))), ("content", s("x"))]), "ok"),
        7 => tr.tool(t, "Bash", obj(&[("command", s("npm run lint")), ("description", s("Lint the changes"))]), "0 problems"),
        _ => tr.text(t, p.notes[(k / 9) % p.notes.len()]),
    }
}

/// Time of step i of the running session: 24 steps 10 s apart up to frame 0, then one step per frame. The session
/// starts after the other running ones, so the window selects it by itself (the newest running session).
fn running_step_time(base: i64, i: usize) -> i64 {
    if i < BASE_STEPS {
        base - 10 - (BASE_STEPS as i64 - 1 - i as i64) * 10
    } else {
        base - 10 + (i as i64 - (BASE_STEPS as i64 - 1)) * FRAME_S
    }
}

/// Step i of the running "work" session (agent, workflow, image and answer at fixed places).
fn running_step(tr: &mut Tr, t: i64, i: usize, image: &Path) {
    match i {
        5 => tr.tool(
            t,
            "Agent",
            obj(&[("description", s("Find where the theme is stored")), ("prompt", s("x")), ("subagent_type", s("Explore"))]),
            "The theme lives in src/styles/tokens.css and a React context.",
        ),
        12 => tr.tool(t, "Workflow", obj(&[("script", s("x"))]), "done"),
        17 => tr.tool(t, "Read", obj(&[("file_path", s(&image.to_string_lossy()))]), "image"),
        21 => tr.text(t, "The toggle is in place. Next: check the contrast of the dark colors."),
        _ => generic(tr, t, i, &WEB_APP),
    }
}

fn write_file(path: &Path, bytes: &[u8], mtime: i64) -> io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, bytes)?;
    set_mtime(path, mtime)
}

fn set_mtime(path: &Path, t: i64) -> io::Result<()> {
    let f = std::fs::OpenOptions::new().write(true).open(path)?;
    f.set_modified(UNIX_EPOCH + Duration::from_secs(t.max(0) as u64))
}

/// A finished session: a prompt, `steps` generic steps 25 s apart and a closing answer, ending at `end`.
#[allow(clippy::too_many_arguments)]
fn finished(dir: &Path, sid: u32, model: &str, usage: Usage, topic: &Topic, prompt: &str, end: i64, steps: usize) -> io::Result<PathBuf> {
    let id = session_id(sid);
    let mut tr = Tr::new(&id, topic.cwd, model, &format!("s{sid}"), usage);
    let start = end - steps as i64 * 25 - 10;
    tr.prompt(start, prompt);
    for k in 0..steps {
        generic(&mut tr, start + 4 + k as i64 * 25, k * 7 + sid as usize, topic);
    }
    tr.text(end, topic.done);
    let path = dir.join(format!("{id}.jsonl"));
    write_file(&path, &tr.bytes(), end)?;
    Ok(path)
}

fn project_dir(account: &Path, topic: &Topic) -> PathBuf {
    let name = topic.cwd.replace([':', '\\'], "-");
    account.join("projects").join(name)
}

fn limits_doc(dir: &Path, now: i64, five: (f64, i64), seven: (f64, i64), sid: &str) -> J {
    let window = |(p, reset): (f64, i64)| obj(&[("used_percentage", J::Num(p)), ("resets_at", n(now + reset)), ("updated_at", n(now - 60))]);
    obj(&[
        ("version", n(1)),
        ("config_dir", s(&dir.to_string_lossy())),
        ("written_at", n(now - 60)),
        ("session_id", s(sid)),
        ("model_id", s("claude-opus-5-6")),
        ("model_name", s("Opus")),
        ("five_hour", window(five)),
        ("seven_day", window(seven)),
    ])
}

/// The own history of a demo account's week (the file format of crate::history): a reading every 2 hours from an hour
/// into the week up to 2 hours before `base`, rising evenly to the share 24 hours before `base` and from there at
/// `day_pace` points per hour towards `now_percent` (the status line reading at `base` adds the last sample).
fn history_doc(base: i64, resets_at: i64, now_percent: f64, day_pace: f64) -> String {
    let start = resets_at - 7 * 86400;
    let day_start = base - 86400;
    let day_ago = now_percent - day_pace * 24.0;
    let mut out = format!("{}\n", crate::history::HEADER);
    let mut t = start + 3600;
    while t <= base - 2 * 3600 {
        let p = if t <= day_start { day_ago * (t - start) as f64 / (day_start - start) as f64 } else { now_percent - day_pace * (base - t) as f64 / 3600.0 };
        out += &format!("{t},{},{:.1},{resets_at}\n", crate::limits::WindowKey::SevenDay.name(), p);
        t += 2 * 3600;
    }
    out
}

/// Deletes old demo folders: only <temp>\TrayHawk\demo-<digits> older than a day.
pub fn prune_old(temp: &Path, now: SystemTime) {
    let Ok(rd) = std::fs::read_dir(temp.join("TrayHawk")) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = name.strip_prefix("demo-").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
        if !ours || !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > Duration::from_secs(86400));
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Writes the demo into <temp>\TrayHawk\demo-<pid> (an older folder of the same name is replaced). `now` is the demo
/// time; `frame` K (only snapshots) adds K steps to the running session and makes the waiting one wait from K = 6.
pub fn prepare(temp: &Path, pid: u32, now: i64, frame: Option<u32>) -> io::Result<DemoEnv> {
    let root = temp.join("TrayHawk").join(format!("demo-{pid}"));
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    let k = frame.unwrap_or(0).min(MAX_FRAME) as usize;
    let base = now - k as i64 * FRAME_S;
    let home = root.join("home");
    let data = root.join("data");
    let accounts = root.join("accounts");
    let (work, personal, api) = (accounts.join("work"), accounts.join("personal"), accounts.join("api-key"));
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(data.join("limits"))?;
    std::fs::create_dir_all(data.join("events"))?;
    let image = root.join("images").join("diagram.png");
    write_file(&image, IMAGE, base - 3600)?;

    // work: S1 runs (agents, workflow, image), S2 to S4 are done
    let wdir = project_dir(&work, &WEB_APP);
    let id1 = session_id(1);
    let mut tr = Tr::new(&id1, WEB_APP.cwd, "claude-opus-5-6", "s1", Usage::Normal);
    let steps = BASE_STEPS + k;
    tr.prompt(running_step_time(base, 0) - 10, TITLE_RUNNING);
    for i in 0..steps {
        running_step(&mut tr, running_step_time(base, i), i, &image);
    }
    let running = wdir.join(format!("{id1}.jsonl"));
    write_file(&running, &tr.bytes(), running_step_time(base, steps - 1))?;
    let session_folder = wdir.join(&id1);
    // the Explore agent (8 steps) and the workflow agent (5 steps)
    let mut agent = Tr::new(&id1, WEB_APP.cwd, "claude-haiku-5-5", "a1", Usage::Normal);
    // each agent ends with an answer (k % 9 == 8); 17 and 53 pick notes the running session and S2 do not use
    let t5 = running_step_time(base, 5);
    agent.prompt(t5 + 1, "Find where the theme is stored");
    for j in 0..8 {
        generic(&mut agent, t5 + 2 + j as i64 * 2, [0, 1, 5, 0, 1, 0, 4, 17][j], &WEB_APP);
    }
    let a1 = session_folder.join("subagents").join("agent-a1.jsonl");
    write_file(&a1, &agent.bytes(), t5 + 18)?;
    write_file(&a1.with_extension("meta.json"), br#"{"agentType":"Explore","description":"Find where the theme is stored"}"#, t5 + 18)?;
    let mut wf = Tr::new(&id1, WEB_APP.cwd, "claude-sonnet-5-6", "w1", Usage::Normal);
    let t12 = running_step_time(base, 12);
    wf.prompt(t12 + 1, "Check the contrast of the dark colors");
    for j in 0..5 {
        generic(&mut wf, t12 + 2 + j as i64 * 3, [0, 1, 4, 3, 53][j], &WEB_APP);
    }
    let w1 = session_folder.join("workflows").join("wf-1").join("agent-w1.jsonl");
    write_file(&w1, &wf.bytes(), t12 + 16)?;
    write_file(&w1.with_extension("meta.json"), br#"{"agentType":"general-purpose","description":"Check the dark mode contrast"}"#, t12 + 16)?;
    let adir = project_dir(&work, &API_SERVER);
    finished(&wdir, 2, "claude-opus-5-6", Usage::Normal, &WEB_APP, "Fix the flaky login test on CI", base - 40 * 60, 9)?;
    finished(&adir, 3, "claude-opus-5-6", Usage::Normal, &API_SERVER, "Speed up the image upload with streaming", base - 26 * 3600, 12)?;
    finished(&adir, 4, "claude-sonnet-5-6", Usage::Normal, &API_SERVER, "Write the release notes for version 2.4", base - 50 * 3600, 6)?;

    // personal: S5 waits for approval of a move (from frame 6), S6 is done
    let pdir = project_dir(&personal, &PHOTOS);
    let id5 = session_id(5);
    let mut tr = Tr::new(&id5, PHOTOS.cwd, "claude-sonnet-5-6", "s5", Usage::Normal);
    let t = base - 30;
    tr.prompt(t - 300, TITLE_WAITING);
    tr.tool(t - 280, "Read", obj(&[("file_path", s("C:\\work\\photo-library\\layout.md"))]), "# Layout");
    tr.tool(t - 240, "Glob", obj(&[("pattern", s("originals/**/*.jpg"))]), "2413 files");
    tr.thinking(t - 200);
    tr.tool(t - 150, "Bash", obj(&[("command", s(PHOTOS.test)), ("description", s("Plan the moves"))]), PHOTOS.test_out);
    tr.text(t - 60, "The plan is ready. Moving the 2019 photos first.");
    tr.call(t, "Bash", obj(&[("command", s("mv originals/2019/* library/2019/")), ("description", s("Move the 2019 photos"))]));
    write_file(&pdir.join(format!("{id5}.jsonl")), &tr.bytes(), t)?;
    finished(&pdir, 6, "claude-sonnet-5-6", Usage::Normal, &PHOTOS, "Plan a week of meals from the pantry list", base - 11 * 3600, 7)?;
    let mut events = vec![(base - 600, "SessionStart"), (base - 300, "UserPromptSubmit")];
    // the interactive demo and plain snapshots wait at once; the GIF frames start waiting at frame 6
    if frame.is_none() || k >= WAIT_FRAME as usize {
        events.push((now - 25, "PermissionRequest"));
    }
    let mut lines = String::new();
    for (t, e) in events {
        lines += &event_line(&HookEvent { time_ms: t * 1000, session_id: id5.clone(), event: e.into(), notification_type: None, agent_id: None });
        lines.push('\n');
    }
    write_file(&events_path(&data, &personal), lines.as_bytes(), now - 25)?;

    // API key: S7 done, S8 runs briefly; about 18 USD this month
    let sdir = project_dir(&api, &SUPPORT);
    finished(&sdir, 7, "claude-sonnet-5", Usage::Big, &SUPPORT, "Summarize the support tickets into a weekly report", base - 5 * 3600, 45)?;
    finished(&sdir, 8, "claude-sonnet-5", Usage::Big, &SUPPORT, "Translate the onboarding emails to German", base - 45, 11)?;

    // usage limits from the status line, and a week of earlier readings in the own history (crate::history), so the
    // header shows a pace and a forecast: work lasts until the reset, personal reaches 100 % before it (orange)
    for (dir, five, seven, day_pace, sid) in
        [(&work, (23.5, 2 * 3600 + 600), (41.2, 3 * 86400 + 4 * 3600), 0.45, &id1), (&personal, (71.0, 3900), (88.0, 86400 + 6 * 3600), 0.75, &id5)]
    {
        let doc = json::write_pretty(&limits_doc(dir, base, five, seven, sid), "  ", 0, "\n");
        write_file(&data.join("limits").join(format!("{}.json", fingerprint(dir))), doc.as_bytes(), base - 60)?;
        let history = history_doc(base, base + seven.1, seven.0, day_pace);
        write_file(&crate::history::history_path(&data, &fingerprint(dir)), history.as_bytes(), base - 2 * 3600)?;
    }

    // messages that wait, one for each way a session is held (window::App::demo_reach); the frames of the GIF have none
    if frame.is_none() {
        for (dir, id, text) in [
            (&wdir, 1, "Follow the Windows setting by default, please"),
            (&pdir, 5, "Leave the RAW files where they are"),
            (&sdir, 8, "Use the informal \u{201c}du\u{201d}, not \u{201c}Sie\u{201d}"),
        ] {
            let id = session_id(id);
            let account = if id == id1 {
                &work
            } else if id == id5 {
                &personal
            } else {
                &api
            };
            let ms = (base - 5) * 1000;
            crate::notes::write_waiting(&data.join("messages"), account, &dir.join(format!("{id}.jsonl")), text, ms)?;
            set_mtime(&data.join("messages").join(&id).join(format!("{ms}.msg")), base - 5)?;
        }
    }

    let account =
        |path: &Path, name: &str, order: i64| AccountConfig { name: Some(name.into()), order, order_set: true, ..AccountConfig::new(path.to_path_buf()) };
    let config = Config {
        accounts: vec![
            account(&work, "work", 1),
            account(&personal, "personal", 2),
            AccountConfig { kind: AccountKind::Api, monthly_budget_usd: Some(50.0), ..account(&api, "API key", 3) },
        ],
        // the look of a new installation
        look: Look::Classic,
        show_costs: true,
        show_account_cost: true,
        ..Config::default()
    };
    Ok(DemoEnv { root, home, data, config, now, running, steps })
}

/// The folder shown for a demo account (an invented home folder, so screenshots do not show the temporary folder).
/// None for anything that is not <...>\demo-<digits>\accounts\<account>.
pub fn display_path(dir: &Path) -> Option<String> {
    let parent = dir.parent()?;
    let root = parent.parent()?.file_name()?.to_str()?;
    let ours = parent.file_name()? == "accounts" && root.strip_prefix("demo-").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    if !ours {
        return None;
    }
    let name = match dir.file_name()?.to_str()? {
        "work" => ".claude-work",
        "personal" => ".claude",
        "api-key" => ".claude-billing",
        _ => return None,
    };
    Some(format!("%USERPROFILE%\\{name}"))
}

/// Deletes the demo folder.
pub fn cleanup(env: &DemoEnv) {
    let _ = std::fs::remove_dir_all(&env.root);
}

static STOP: AtomicBool = AtomicBool::new(false);

/// Stops the thread of start_ticker (before cleanup).
pub fn stop_ticker() {
    STOP.store(true, Ordering::Relaxed);
}

/// The interactive demo: a thread adds the next step to the running session every 3 s, so the window stays alive.
pub fn start_ticker(env: &DemoEnv) -> std::thread::JoinHandle<()> {
    let path = env.running.clone();
    let mut i = env.steps;
    std::thread::spawn(move || {
        let mut round = 0u32;
        while !STOP.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            if STOP.load(Ordering::Relaxed) {
                break;
            }
            let t = crate::data::now();
            // new tags each round keep the tool ids and request ids unique
            let mut tr = Tr::new(&session_id(1), WEB_APP.cwd, "claude-opus-5-6", &format!("t{round}"), Usage::Normal);
            generic(&mut tr, t, i, &WEB_APP);
            let ok = std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut f| f.write_all(&tr.bytes()));
            if ok.is_err() {
                break;
            }
            i += 1;
            round += 1;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{find_accounts, EmailCache};
    use crate::data::{icons, unix_from_iso, Scanner, Timeline};
    use crate::hooks::{effective_wait, EventLog, Wait};

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-demo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn files(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                files(&e.path(), out);
            } else {
                out.push(e.path());
            }
        }
    }

    /// (relative path, bytes, mtime) of every file, with the root and the account fingerprints replaced by fixed names.
    fn snapshot(env: &DemoEnv) -> Vec<(String, String, SystemTime)> {
        let mut v = Vec::new();
        files(&env.root, &mut v);
        let mut esc = String::new();
        json::write_string(&env.root.to_string_lossy(), &mut esc);
        let esc = esc.trim_matches('"').to_string();
        let fps: Vec<(String, String)> = env.config.accounts.iter().map(|a| (fingerprint(&a.path), a.name.clone().unwrap())).collect();
        let fix = |t: &str| {
            let mut t = t.replace(&esc, "<root>");
            for (fp, name) in &fps {
                t = t.replace(fp, name);
            }
            t
        };
        let mut out: Vec<_> = v
            .iter()
            .map(|p| {
                let rel = p.strip_prefix(&env.root).unwrap().to_string_lossy().into_owned();
                let bytes = std::fs::read(p).unwrap();
                let text = if p.extension().is_some_and(|e| e == "png") { format!("{} bytes", bytes.len()) } else { String::from_utf8(bytes).unwrap() };
                (fix(&rel), fix(&text), std::fs::metadata(p).unwrap().modified().unwrap())
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    #[test]
    fn iso_round_trip() {
        for t in [0, DEMO_NOW, DEMO_NOW + 86399, 951782400, 4102444800] {
            assert_eq!(unix_from_iso(&iso(t)), Some(t), "{}", iso(t));
        }
        assert_eq!(iso(DEMO_NOW), "2026-12-07T19:00:00.000Z");
    }

    #[test]
    fn deterministic_bytes_and_mtimes() {
        let (a, b) = (temp("det-a"), temp("det-b"));
        for k in [None, Some(7)] {
            let ea = prepare(&a, 1, DEMO_NOW, k).unwrap();
            let eb = prepare(&b, 2, DEMO_NOW, k).unwrap();
            let (sa, sb) = (snapshot(&ea), snapshot(&eb));
            assert!(sa.len() >= 15, "{} files", sa.len());
            assert_eq!(sa, sb);
            cleanup(&ea);
            cleanup(&eb);
            assert!(!ea.root.exists());
        }
    }

    #[test]
    fn accounts_names_and_kinds() {
        let d = temp("accounts");
        let env = prepare(&d, 1, DEMO_NOW, None).unwrap();
        let acc = find_accounts(Some(&env.home), None, &env.config, &mut EmailCache::default());
        let names: Vec<&str> = acc.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["work", "personal", "API key"]);
        assert_eq!(acc.iter().map(|a| a.kind).collect::<Vec<_>>(), [AccountKind::Subscription, AccountKind::Subscription, AccountKind::Api]);
        assert_eq!(acc[2].monthly_budget_usd, Some(50.0));
        assert!(env.config.show_costs);
        assert!(acc.iter().all(|a| a.dir.starts_with(&env.root)));
    }

    #[test]
    fn has_running_waiting_agents_workflow_image() {
        let d = temp("content");
        let env = prepare(&d, 1, DEMO_NOW + 8 * FRAME_S, Some(8)).unwrap();
        let acc = find_accounts(Some(&env.home), None, &env.config, &mut EmailCache::default());
        let (sessions, _) = Scanner::default().sessions(&acc, env.now);
        assert_eq!(sessions.len(), 8);
        let running: Vec<&str> = sessions.iter().filter(|s| s.account == 0 && s.is_running(env.now)).map(|s| s.title.as_str()).collect();
        assert_eq!(running, [TITLE_RUNNING]);
        // the waiting session: PermissionRequest after its last transcript write
        let mut log = EventLog::default();
        log.refresh(Some(&env.data), &acc.iter().map(|a| a.id.clone()).collect::<Vec<_>>());
        let s5 = sessions.iter().find(|s| s.title == TITLE_WAITING).unwrap();
        assert_eq!(s5.account, 1);
        let w = log.get(&acc[1].id, &session_id(5)).unwrap();
        assert_eq!(effective_wait(w, s5.end, env.now), Some(Wait::Approval));
        // the running session: two agents, a workflow step, an image, 24 + 8 steps
        let s1 = sessions.iter().find(|s| s.title == TITLE_RUNNING).unwrap();
        assert_eq!(s1.agents.len(), 2);
        // the window selects it by itself
        assert_eq!(crate::data::default_session(&sessions, &acc, env.now), Some(s1.path.clone()));
        let mut t = Timeline::new(&s1.path);
        t.refresh(&s1.agents);
        assert!(t.rows.iter().any(|r| r.step.icon == icons::WORKFLOW));
        assert!(t.rows.iter().any(|r| r.step.image.is_some()));
        assert!(t.rows.iter().any(|r| r.agent.is_some()));
        // limits for the two subscription accounts, and a week of history for each: work lasts, personal runs out early
        let names: Vec<String> = std::fs::read_dir(env.data.join("limits")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.iter().filter(|n| n.ends_with(".json")).count(), 2, "{names:?}");
        assert_eq!(names.iter().filter(|n| n.starts_with("history-") && n.ends_with(".csv")).count(), 2, "{names:?}");
        use crate::limits::WindowKey;
        use crate::pace::Outlook;
        for (a, lasts) in [(&acc[0], true), (&acc[1], false)] {
            let text = std::fs::read_to_string(crate::history::history_path(&env.data, &fingerprint(&a.dir))).unwrap();
            let h = crate::history::parse_history(&text);
            let w = crate::pace::window_pace(&WindowKey::SevenDay, h.samples(&WindowKey::SevenDay), env.now).unwrap();
            assert!(w.per_24h.is_some() && w.per_3h.is_some() && w.window_average.is_some(), "{w:?}");
            match w.outlook {
                Outlook::Lasts { at_reset } if lasts => assert!(at_reset < 85.0, "{at_reset}"),
                Outlook::Reaches { before_reset, .. } if !lasts => assert!(before_reset > 3600, "{before_reset}"),
                o => panic!("{}: {o:?}", a.name),
            }
        }
    }

    #[test]
    fn frames_grow() {
        let d = temp("frames");
        let count = |k: u32| {
            let env = prepare(&d, 1, DEMO_NOW + k as i64 * FRAME_S, Some(k)).unwrap();
            let mut t = Timeline::new(&env.running);
            t.refresh(&[]);
            let waits = std::fs::read_to_string(events_path(&env.data, &env.config.accounts[1].path)).unwrap().contains("PermissionRequest");
            (t.rows.len(), waits, std::fs::metadata(&env.running).unwrap().modified().unwrap())
        };
        let (r0, w0, m0) = count(0);
        let (r3, w3, m3) = count(3);
        let (r6, w6, _) = count(WAIT_FRAME);
        assert_eq!(r3, r0 + 3);
        assert_eq!(r6, r0 + 6);
        assert!(!w0 && !w3 && w6);
        // the newest step is always 10 s before the frame's time
        assert_eq!(m3.duration_since(m0).unwrap(), Duration::from_secs(3 * FRAME_S as u64));
        assert_eq!(m0, UNIX_EPOCH + Duration::from_secs((DEMO_NOW - 10) as u64));
    }

    #[test]
    fn prune_only_own_dirs() {
        let d = temp("prune");
        let th = d.join("TrayHawk");
        for name in ["demo-123", "demo-456", "demo-abc", "images", "demo-"] {
            std::fs::create_dir_all(th.join(name)).unwrap();
        }
        std::fs::write(th.join("demo-789"), "a file").unwrap();
        // two days later demo-123 and demo-456 are old; the rest is not ours
        prune_old(&d, SystemTime::now() + Duration::from_secs(2 * 86400));
        let mut left: Vec<String> = std::fs::read_dir(&th).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["demo-", "demo-789", "demo-abc", "images"]);
        // a fresh one stays
        std::fs::create_dir_all(th.join("demo-1")).unwrap();
        prune_old(&d, SystemTime::now());
        assert!(th.join("demo-1").is_dir());
    }

    #[test]
    fn no_slovak_or_private_text() {
        let d = temp("text");
        let env = prepare(&d, 1, DEMO_NOW + 10 * FRAME_S, Some(10)).unwrap();
        for (rel, text, _) in snapshot(&env) {
            assert!(text.is_ascii(), "{rel} has a non-ASCII character");
            assert!(rel.is_ascii(), "{rel}");
            assert!(!text.contains('@'), "{rel} has an @");
        }
    }

    #[test]
    fn settings_show_invented_paths() {
        let d = temp("paths");
        let env = prepare(&d, 1, DEMO_NOW, None).unwrap();
        let temp_dir = std::env::temp_dir().to_string_lossy().to_lowercase();
        let shown: Vec<String> = env.config.accounts.iter().map(|a| crate::settings_window::path_text(true, &a.path)).collect();
        assert_eq!(shown, ["%USERPROFILE%\\.claude-work", "%USERPROFILE%\\.claude", "%USERPROFILE%\\.claude-billing"]);
        for (a, s) in env.config.accounts.iter().zip(&shown) {
            assert!(!s.to_lowercase().starts_with(&temp_dir) && !s.contains("demo-"), "{s}");
            // the data is still read from the temporary folder
            assert!(a.path.starts_with(&env.root));
        }
        // outside the demo the real folder is shown, and a look-alike folder is not renamed
        let real = d.join("accounts").join("work");
        assert_eq!(crate::settings_window::path_text(false, &env.config.accounts[0].path), env.config.accounts[0].path.to_string_lossy());
        assert_eq!(crate::settings_window::path_text(true, &real), real.to_string_lossy());
    }

    #[test]
    fn answers_do_not_repeat() {
        let d = temp("answers");
        for frame in (0..=MAX_FRAME).map(Some).chain([None]) {
            let env = prepare(&d, 1, DEMO_NOW + frame.unwrap_or(0) as i64 * FRAME_S, frame).unwrap();
            let mut seen: std::collections::HashMap<String, usize> = Default::default();
            for (rel, text, _) in snapshot(&env) {
                if !rel.ends_with(".jsonl") {
                    continue;
                }
                for line in text.lines() {
                    let o = json::parse(line).unwrap();
                    for b in o.get("message").get("content").arr() {
                        if b.get("type").s() == Some("text") {
                            *seen.entry(b.get("text").s().unwrap().to_string()).or_default() += 1;
                        }
                    }
                }
            }
            assert!(seen.len() >= 10, "frame {frame:?}: {} different answers", seen.len());
            for (t, n) in &seen {
                assert!(*n <= 2, "frame {frame:?}: \"{t}\" appears {n} times");
            }
        }
    }

    #[test]
    fn never_reads_real_home() {
        // a home with a real-looking .claude account next to the demo: the demo accounts never include it
        let d = temp("home");
        let fake_home = d.join("user");
        std::fs::create_dir_all(fake_home.join(".claude").join("projects").join("C--x")).unwrap();
        std::fs::write(fake_home.join(".claude").join("projects").join("C--x").join("a.jsonl"), "{}\n").unwrap();
        let env = prepare(&d, 1, DEMO_NOW, None).unwrap();
        assert!(std::fs::read_dir(&env.home).unwrap().next().is_none(), "the demo home is empty");
        let acc = find_accounts(Some(&env.home), None, &env.config, &mut EmailCache::default());
        assert_eq!(acc.len(), 3);
        assert!(acc.iter().all(|a| a.dir.starts_with(&env.root) && !a.dir.starts_with(&fake_home)));
        // the main program gives the window only these: no --config, no USERPROFILE, no CLAUDE_CONFIG_DIR
        assert!(env.data.starts_with(&env.root));
    }
}
