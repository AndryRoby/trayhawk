// "Send now": a session that runs as `claude -p` is interrupted and goes on at once with the waiting messages. Claude Code
// has no way to interrupt such a run from outside on Windows, so exactly its one process is ended and the same session is
// resumed (`claude -p --resume`) in the same folder, with the options and the environment it was started with. The step it was
// at is stopped with everything it had started (crate::steps); what runs in the background goes on. The order keeps it safe:
// first everything is read that is needed to go on, then the messages are taken, then the process ends, and only when no
// process holds the session any more is the new one started. There are never two of them.
use crate::i18n::{self, Key};
use crate::launch::env_block;
use crate::notes::{self, Found, Host, Note, Way};
use crate::process::{self, Process};
use crate::steps::{Left, Seen};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The exit code of a process that was ended for "Send now", so that the script which started it knows: the session goes
/// on in TrayHawk (docs/messages.md).
pub const TAKEN_OVER: u32 = 98;

/// Options without a value that are given again.
const KEEP: &[&str] = &[
    "--allow-account-switch",
    "--allow-dangerously-skip-permissions",
    "--bare",
    "--chrome",
    "--dangerously-skip-permissions",
    "--disable-slash-commands",
    "--exclude-dynamic-system-prompt-sections",
    "--ide",
    "--no-chrome",
    "--restricted",
    "--safe-mode",
    "--strict-mcp-config",
    "--verbose",
];
/// Options with one value.
const KEEP_ONE: &[&str] = &[
    "--advisor",
    "--agent",
    "--agents",
    "--append-subagent-system-prompt",
    "--append-subagent-system-prompt-file",
    "--append-system-prompt",
    "--append-system-prompt-file",
    "--autocompact",
    "--debug-file",
    "--effort",
    "--fallback-model",
    "--max-budget-usd",
    "--max-turns",
    "--model",
    "--name",
    "--permission-mode",
    "--permission-prompt-tool",
    "--permission-prompts",
    "--plugin-dir",
    "--plugin-url",
    "--setting-sources",
    "--settings",
    "--system-prompt",
    "--system-prompt-file",
    "--system-prompt-snapshot",
    "-n",
];
/// Options with all the values up to the next option.
const KEEP_MANY: &[&str] =
    &["--add-dir", "--allowed-tools", "--allowedTools", "--betas", "--channels", "--disallowed-tools", "--disallowedTools", "--mcp-config", "--tools"];
/// Options that belong to the start or to the reader of the output, not to the session.
const DROP: &[&str] = &[
    "--continue",
    "--debug",
    "--fork-session",
    "--forward-subagent-text",
    "--include-hook-events",
    "--include-partial-messages",
    "--init",
    "--maintenance",
    "--print",
    "--prompt-suggestions",
    "-c",
    "-d",
    "-p",
];
const DROP_ONE: &[&str] = &["--input-format", "--json-schema", "--output-format", "--resume", "--session-id", "-r"];

/// How a session was started, from the arguments of its process (without the program).
#[derive(Debug, Default, PartialEq)]
pub struct Started {
    /// `-p`
    pub print: bool,
    /// Another program talks to it (`--input-format stream-json`).
    pub talks: bool,
    /// The options to give again.
    pub options: Vec<String>,
    /// An option that is not known here, or with which it cannot be resumed.
    pub unfit: Option<String>,
    /// The hooks of the account count for it.
    pub account_hooks: bool,
}

pub fn started(args: &[String]) -> Started {
    let mut s = Started { account_hooks: true, ..Default::default() };
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a == "-" {
            // the prompt: it stands in the session
            continue;
        }
        let (name, joined) = match a.split_once('=') {
            Some((n, v)) if a.starts_with("--") => (n, Some(v)),
            _ => (a.as_str(), None),
        };
        let one = KEEP_ONE.contains(&name) || DROP_ONE.contains(&name);
        let values: Vec<String> = match joined {
            Some(v) => vec![v.to_string()],
            // --resume alone opens a picker
            None if one => args.get(i).filter(|v| !matches!(name, "--resume" | "-r") || !v.starts_with('-')).cloned().into_iter().collect(),
            None if KEEP_MANY.contains(&name) => args[i..].iter().take_while(|v| !v.starts_with('-')).cloned().collect(),
            None => Vec::new(),
        };
        if joined.is_none() {
            i += values.len();
        }
        let value = values.first().map_or("", String::as_str);
        match name {
            "-p" | "--print" => s.print = true,
            "--input-format" => s.talks |= value == "stream-json",
            "--bare" | "--safe-mode" | "--restricted" => s.account_hooks = false,
            "--setting-sources" => s.account_hooks &= value.split(',').any(|x| x.trim() == "user"),
            _ => {}
        }
        if KEEP.contains(&name) || KEEP_ONE.contains(&name) || KEEP_MANY.contains(&name) {
            s.options.push(a.clone());
            if joined.is_none() {
                s.options.extend(values);
            }
        } else if !DROP.contains(&name) && !DROP_ONE.contains(&name) {
            s.unfit.get_or_insert_with(|| name.to_string());
        }
    }
    s
}

/// Variables Claude Code sets for itself and its children: they tell a process that it belongs to a running session.
fn of_the_run(name: &str) -> bool {
    let n = name.to_uppercase();
    n == "CLAUDECODE"
        || n == "AI_AGENT"
        || ["ENTRYPOINT", "CHILD_SESSION", "SESSION_ID", "MESSAGING_", "SSE_PORT", "PARENT_"]
            .iter()
            .any(|x| n.strip_prefix("CLAUDE_CODE_").is_some_and(|r| r.starts_with(x)))
}

/// Everything that is needed to go on with a session, read while its process still runs.
struct Plan {
    process: Process,
    exe: PathBuf,
    options: Vec<String>,
    env: Vec<u16>,
    cwd: PathBuf,
}

fn plan(held: &notes::Holder) -> Result<Plan, String> {
    let unreadable = || i18n::tr(Key::NoteUnreadable).to_string();
    let process = Process::hold(held.pid, held.start).ok_or_else(unreadable)?;
    let args = process.arguments().ok_or_else(unreadable)?;
    let s = started(args.get(1..).unwrap_or_default());
    if !s.print || s.talks {
        return Err(unreadable());
    }
    if let Some(o) = s.unfit {
        return Err(i18n::trf(Key::NoteUnfit, &[&o]));
    }
    let env = process.environment().ok_or_else(unreadable)?;
    let var = |n: &str| process::variable(&env, n).map(OsString::from);
    // an update of Claude Code can have moved the program of a running session aside
    let exe = process.image().filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")));
    let exe = exe.or_else(|| notes::find_claude(&var("PATH")?, var("USERPROFILE").map(PathBuf::from).as_deref(), &|p: &Path| p.is_file()));
    let exe = exe.ok_or_else(|| i18n::tr(Key::NoteNoClaude).to_string())?;
    let account = var("CLAUDE_CONFIG_DIR");
    let kept = env.into_iter().filter(|(k, _)| !of_the_run(&k.to_string_lossy())).collect();
    let env = env_block(kept, "CLAUDE_CONFIG_DIR", account.as_deref()).map_err(|e| e.message())?;
    let cwd = held.cwd.clone().filter(|d| d.is_dir()).ok_or_else(|| i18n::tr(Key::NoteNoFolder).to_string())?;
    Ok(Plan { process, exe, options: s.options, env, cwd })
}

/// What the session gets: the messages first, then in brackets what happened to it.
fn text_of(messages: &str, left: &Left) -> String {
    format!(
        "{messages}{}the user of this session sent this with \"Send now\". The step you were doing was interrupted for it, and agents you had started ended with it.{} Answer the user in short and go on with your work in the same turn until it is done, unless the message says otherwise: this run is over as soon as you stop.]",
        notes::OWN_WORDS,
        left.words()
    )
}

/// Interrupts the session of this waiting message and goes on with it, with all its waiting messages. Called on a thread
/// of its own; returns when the session has ended again. Whatever goes wrong, a message is either handed over or waits.
pub fn send_now(root: &Path, first: &Note, changed: &dyn Fn()) {
    let Some(id) = notes::session_id(&first.transcript) else { return };
    // one after the other: a second press waits until the session runs again, and then looks at it anew
    let Some(turn) = process::turn(&id, 120_000) else { return };
    let Found::Held(held) = notes::holder(&first.config_dir, &first.transcript) else { return };
    if held.host != Host::Print {
        return;
    }
    let plan = match plan(&held) {
        Ok(p) => p,
        Err(why) => {
            notes::trouble(root, &id, &why);
            return changed();
        }
    };
    let mut taken = notes::take(root, &id, Way::Now);
    if taken.is_empty() {
        // its hook was faster
        return changed();
    }
    changed();
    // a message its hook took a moment ago is on its way into the session: let it arrive
    let begin = Instant::now();
    while notes::on_its_way(root, &id) && begin.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(50));
    }
    // both are kept before anything ends: whatever happens to TrayHawk now, the session is told and runs as it ran
    let file = notes::left_file(root, &id);
    let mut seen = Seen::default();
    let look = |seen: &mut Seen| seen.look(held.pid, held.start);
    let kept = notes::keep_options(root, &id, &plan.options).and_then(|_| {
        look(&mut seen);
        notes::keep_left(&file, &seen.left(&first.transcript))
    });
    // only what can be started again is ended: a file of the sessions that is being written is whole a moment later
    let begin = Instant::now();
    let free = || notes::nobody_but(&first.config_dir, &first.transcript, held.pid);
    while !free() && begin.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let ready = kept.map_err(|e| e.to_string()).and_then(|_| if free() { Ok(()) } else { Err(i18n::tr(Key::NoteHeldElse).to_string()) });
    let ended = ready.and_then(|_| {
        // what it has started since
        look(&mut seen);
        plan.process.end(TAKEN_OVER)
    });
    if let Err(why) = ended {
        notes::forget(&[file]);
        notes::give_back(&taken, Some(&why));
        return changed();
    }
    // the session worked on until now: what is stopped is the step it was at in the end
    look(&mut seen);
    let _ = notes::keep_left(&file, &seen.stop(&first.transcript));
    // a script that starts its session again by itself needs a moment: then the messages wait for that process
    std::thread::sleep(Duration::from_millis(500));
    let begin = Instant::now();
    while !notes::nobody(&first.config_dir, &first.transcript) {
        if begin.elapsed() > Duration::from_secs(5) {
            notes::give_back(&taken, None);
            return changed();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let log = taken[0].0.with_extension("log");
    notes::take_overtaken(root, &id, &mut taken);
    // also what an earlier interruption left, whose message was overtaken by this one
    let (left, told) = notes::kept_left(root, &id);
    let text = text_of(&notes::joined(&taken), &left);
    let args: Vec<String> = ["-p", "--resume", &id].into_iter().map(String::from).chain(plan.options).collect();
    let before = notes::size(&first.transcript);
    let start = || notes::start(&plan.exe, &args, &plan.cwd, &plan.env, &text, &log);
    let started = start().or_else(|_| {
        std::thread::sleep(Duration::from_secs(1));
        start()
    });
    // the output stays next to the message: the script that waited for it can find it there
    let end = started.and_then(|process| {
        notes::wait_until_held(process, first);
        drop(turn);
        notes::follow(process, &taken, first, before, &log, &told, changed)
    });
    if let Err(why) = end {
        // nobody works on it any more, that has to be said
        notes::settle(&taken, notes::State::Failed(i18n::trf(Key::NoteStands, &[&notes::reason(&why)])));
    }
    changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn a_run_is_continued_with_its_own_options() {
        // as scripts start their helpers
        let s = started(&args(&[
            "-p",
            "Do it. --model x",
            "--model",
            "claude-opus-5-6",
            "--effort",
            "high",
            "--permission-mode",
            "acceptEdits",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--tools",
            "Read,Bash",
            "--allowedTools",
            "Agent",
            "Bash(python:*)",
        ]));
        assert!(s.print && !s.talks && s.unfit.is_none() && s.account_hooks);
        assert_eq!(
            s.options.join("|"),
            "--model|claude-opus-5-6|--effort|high|--permission-mode|acceptEdits|--strict-mcp-config|--mcp-config|{\"mcpServers\":{}}|--tools|Read,Bash|--allowedTools|Agent|Bash(python:*)"
        );
        // resumed before (also by TrayHawk): the old session, prompt, output and fork do not come along
        let s = started(&args(&[
            "--resume",
            "abc",
            "-p",
            "go on",
            "--output-format=json",
            "--fork-session",
            "--session-id",
            "x",
            "--tools",
            "",
            "--model=opus",
            "--",
            "--odd",
        ]));
        assert_eq!((s.print, s.options.join("|")), (true, "--tools||--model=opus".into()));
        assert_eq!(s.unfit, None);
        // `--add-dir` takes all up to the next option, so the prompt cannot stand there
        assert_eq!(started(&args(&["-p", "--add-dir", "a", "b", "--verbose", "prompt"])).options, args(&["--add-dir", "a", "b", "--verbose"]));
    }

    #[test]
    fn what_cannot_be_continued_is_said() {
        for o in ["--no-session-persistence", "--worktree", "--from-the-future", "-w", "--bg", "-pc"] {
            assert_eq!(started(&args(&["-p", o, "x"])).unfit.as_deref(), Some(o));
        }
        assert!(started(&args(&["-p", "--input-format", "stream-json"])).talks);
        assert!(!started(&args(&["--model", "opus"])).print, "a session in a terminal");
        for (a, hooks) in [
            ("--bare", false),
            ("--restricted", false),
            ("--safe-mode", false),
            ("--setting-sources=project,local", false),
            ("--setting-sources=user,project", true),
        ] {
            assert_eq!(started(&args(&["-p", a])).account_hooks, hooks, "{a}");
        }
        assert!(!started(&args(&["-p", "--setting-sources", ""])).account_hooks);
        // every option stands in one list only
        let mut all: Vec<&str> = [KEEP, KEEP_ONE, KEEP_MANY, DROP, DROP_ONE].concat();
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n);
    }

    #[test]
    fn the_run_leaves_only_its_own_variables_behind() {
        for n in ["CLAUDECODE", "AI_AGENT", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_MESSAGING_TOKEN", "claude_code_session_id", "CLAUDE_CODE_CHILD_SESSION"] {
            assert!(of_the_run(n), "{n}");
        }
        for n in ["CLAUDE_CONFIG_DIR", "CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS", "ANTHROPIC_API_KEY", "BASH_MAX_TIMEOUT_MS", "Path", "CLAUDE_CODE_USE_BEDROCK"] {
            assert!(!of_the_run(n), "{n}");
        }
    }

    #[test]
    fn the_messages_come_first_and_what_was_stopped_is_named() {
        let t = text_of("How?\n\n[a]", &Left { stopped: vec![("cargo build".into(), Vec::new())], running: Vec::new() });
        assert!(t.starts_with("How?\n\n[a]\n\n[TrayHawk: ") && t.contains("`cargo build`") && t.ends_with(".]"), "{t}");
        assert!(!text_of("x", &Left::default()).contains("Stopped"));
    }

    /// Send now on a real session, by hand only: TRAYHAWK_LIVE is "<account folder>|<transcript>|<message>" of a session made
    /// for this test. Prints every change; two processes with the session at once fail it.
    #[test]
    #[ignore]
    fn live_send_now() {
        let Ok(v) = std::env::var("TRAYHAWK_LIVE") else { return };
        let v: Vec<&str> = v.split('|').collect();
        let (dir, transcript) = (PathBuf::from(v[0]), PathBuf::from(v[1]));
        let root = std::env::temp_dir().join("trayhawk").join("live").join("messages");
        let note = notes::send(&root, &dir, &transcript, v[2]).unwrap();
        let id = notes::session_id(&transcript).unwrap();
        println!("before: {:?}", notes::holder(&dir, &transcript));
        let holders = || {
            let files = std::fs::read_dir(dir.join("sessions")).unwrap().flatten().map(|e| e.path());
            let runs = |p: &PathBuf| p.file_stem().and_then(|s| s.to_str()?.parse().ok()).and_then(Process::look).is_some_and(|x| x.start().is_some());
            files.filter(|p| runs(p) && std::fs::read_to_string(p).is_ok_and(|t| t.contains(&id))).count()
        };
        let begin = Instant::now();
        std::thread::scope(|s| {
            let run = s.spawn(|| send_now(&root, &note, &|| {}));
            let mut last = String::new();
            while !run.is_finished() {
                let n = holders();
                assert!(n < 2, "two processes write the session");
                let state: Vec<_> = notes::list(&root, &transcript).into_iter().map(|n| (n.state, n.way, n.trouble)).collect();
                let now = format!("{n} process, {:?}, {state:?}", notes::life(&dir, &transcript));
                if now != last {
                    println!("{:6.1} s: {now}", begin.elapsed().as_secs_f32());
                    last = now;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        println!("{:6.1} s: over, {:?}, {:?}", begin.elapsed().as_secs_f32(), notes::holder(&dir, &transcript), notes::list(&root, &transcript).last());
    }
}
