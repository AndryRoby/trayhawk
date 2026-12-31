// Which programs belong to the step a session is at. "Send now" stops the interrupted step with everything it started, as
// Claude Code does it itself, and leaves alone what was started in the background before. The transcript tells them apart:
// a tool call without a result is a step that was cut off, one with a result went on in the background.
use crate::data::{agent_files, agent_label, shorten, unix_from_iso};
use crate::json::{self, J};
use crate::process::{self, Process, Tree};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// An open call stands at the end of its transcript, with nothing behind it but results of calls made together with it.
const TAIL_MAIN: u64 = 16 << 20;
const TAIL_AGENT: u64 = 4 << 20;
/// All agents together: a session can have hundreds. The ones that wrote last come first.
const TAIL_ALL: u64 = 64 << 20;
/// A call can wait so long (s) for a hook before its shell starts.
const HELD_S: i64 = 600;
/// A program starts at most so much earlier (s) than its call is written down.
const EARLY_S: i64 = 2;
/// Commands named to the session, and characters of each.
const MAX_NAMED: usize = 8;
const MAX_COMMAND: usize = 160;

/// A call of a shell tool.
#[derive(Clone, Debug, PartialEq)]
struct Call {
    /// Unix time.
    time: i64,
    command: String,
    /// It was cut off: no result, and not started in the background.
    open: bool,
    /// The agent that made it.
    agent: Option<String>,
}

/// What an interruption did, for the session to read. Kept on the disk until the session has read it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Left {
    /// The commands that were stopped, each with its programs: should TrayHawk itself end in between, they tell whether it was.
    pub stopped: Vec<(String, Vec<(u32, u64)>)>,
    /// Programs that still run: number, start, and the program or its command.
    pub running: Vec<(u32, u64, String)>,
}

impl Left {
    pub fn is_empty(&self) -> bool {
        self.stopped.is_empty() && self.running.is_empty()
    }

    /// Takes in what an earlier interruption left; what ended meanwhile is left out, and what was to be stopped but runs is
    /// said to run.
    pub fn add(&mut self, other: Left) {
        let mut running = other.running;
        for (command, programs) in other.stopped {
            match programs.iter().find(|p| process::still(p.0, p.1)) {
                Some(p) => running.push((p.0, p.1, format!("`{command}`"))),
                None => self.stopped.push((command, Vec::new())),
            }
        }
        for r in running {
            if process::still(r.0, r.1) && !self.running.contains(&r) {
                self.running.push(r);
            }
        }
    }

    pub fn to_json(&self) -> J {
        let s = |t: &str| J::Str(t.to_string());
        let one = |pid: u32, start: u64| vec![J::Num(pid as f64), J::Str(start.to_string())];
        let running = self.running.iter().map(|(pid, start, exe)| J::Arr(one(*pid, *start).into_iter().chain([s(exe)]).collect()));
        let stopped = self.stopped.iter().map(|(c, programs)| J::Arr([s(c)].into_iter().chain(programs.iter().map(|p| J::Arr(one(p.0, p.1)))).collect()));
        J::Obj(vec![("stopped".into(), J::Arr(stopped.collect())), ("running".into(), J::Arr(running.collect()))])
    }

    pub fn from_json(v: &J) -> Left {
        let one = |r: &J| Some((r.arr().first()?.as_u64()? as u32, r.arr().get(1)?.s()?.parse().ok()?));
        let stopped = |c: &J| Some((c.arr().first()?.s()?.to_string(), c.arr()[1..].iter().filter_map(one).collect()));
        let running = |r: &J| one(r).and_then(|(pid, start)| Some((pid, start, r.arr().get(2)?.s()?.to_string())));
        Left { stopped: v.get("stopped").arr().iter().filter_map(stopped).collect(), running: v.get("running").arr().iter().filter_map(running).collect() }
    }

    /// The same in words, for the session; empty when there is nothing to say.
    pub fn words(&self) -> String {
        let mut out = String::new();
        if !self.stopped.is_empty() {
            let named: Vec<String> = self.stopped.iter().take(MAX_NAMED).map(|(c, _)| format!("`{c}`")).collect();
            let more = self.stopped.len().saturating_sub(MAX_NAMED);
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            out += &format!(
                " Stopped with that step, together with everything it had started: {}{more}. It may have done a part of its work already. Run it again if you still need it.",
                named.join(", ")
            );
        }
        if !self.running.is_empty() {
            let named: Vec<String> = self.running.iter().take(MAX_NAMED).map(|(pid, _, name)| format!("{name} (Windows process {pid})")).collect();
            out += &format!(" Not stopped and still running: {}. You will not be told when it ends, look into its output file instead.", named.join(", "));
        }
        out
    }
}

/// The shell calls in a piece of a transcript.
fn calls_in(text: &str, agent: Option<&str>) -> Vec<Call> {
    let mut out: Vec<(String, Call)> = Vec::new();
    for line in text.lines().filter(|l| l.contains("\"tool_use\"") || l.contains("\"tool_result\"")) {
        let Some(v) = json::parse(line) else { continue };
        // Claude Code also keeps copies of what it sent to the model: the same calls once more, without a time and a result
        if !matches!(v.get("type").s(), Some("assistant" | "user")) {
            continue;
        }
        for b in v.get("message").get("content").arr() {
            match b.get("type").s() {
                Some("tool_use") => {
                    let input = b.get("input");
                    let (Some(id), Some(command)) = (b.get("id").s(), input.get("command").s()) else { continue };
                    let time = v.get("timestamp").s().and_then(unix_from_iso).unwrap_or(0);
                    // Monitor watches in the background
                    let open = !input.get("run_in_background").is_true() && b.get("name").s() != Some("Monitor");
                    out.push((id.to_string(), Call { time, command: command.to_string(), open, agent: agent.map(str::to_string) }));
                }
                Some("tool_result") => {
                    let id = b.get("tool_use_id").s();
                    out.iter_mut().filter(|c| Some(c.0.as_str()) == id).for_each(|c| c.1.open = false);
                }
                _ => {}
            }
        }
    }
    out.into_iter().map(|c| c.1).collect()
}

/// The end of a file: at most so many bytes.
fn tail(file: &Path, most: u64) -> String {
    let read = || {
        let mut f = std::fs::File::open(file).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(most))).ok()?;
        let mut b = Vec::new();
        f.take(most).read_to_end(&mut b).ok()?;
        Some(String::from_utf8_lossy(&b).into_owned())
    };
    read().unwrap_or_default()
}

/// The shell calls of a session and of its agents that wrote something since then (the first of the shells began), and
/// whether really all of them are known. A call of a program that has been running for long can stand before the part that is
/// read.
fn calls(transcript: &Path, since: i64) -> (Vec<Call>, bool) {
    let size = std::fs::metadata(transcript).map_or(0, |m| m.len());
    let main = tail(transcript, TAIL_MAIN);
    let mut known = reaches_back(&main, size > TAIL_MAIN, since);
    let mut out = calls_in(&main, None);
    let mut agents = agent_files(&transcript.with_extension(""));
    // a hook can hold a call for a while after it was written down
    agents.retain(|a| a.1 >= since - HELD_S);
    agents.sort_by_key(|a| std::cmp::Reverse(a.1));
    let mut room = TAIL_ALL;
    for (file, _, size) in &agents {
        let piece = (*size).min(TAIL_AGENT);
        if piece > room {
            return (out, false);
        }
        room -= piece;
        let text = tail(file, TAIL_AGENT);
        known &= reaches_back(&text, *size > TAIL_AGENT, since);
        out.extend(calls_in(&text, Some(&agent_label(file))));
    }
    (out, known)
}

/// Whether the end of a transcript (`cut`: only its end) holds every call that can have started something since then.
fn reaches_back(text: &str, cut: bool, since: i64) -> bool {
    let time = |l: &str| json::top_level_strings(l, &["timestamp"]).pop().flatten().and_then(|t| unix_from_iso(&t));
    // the first line is a piece of one
    !cut || text.lines().skip(1).find_map(time).is_some_and(|t| t < since - HELD_S)
}

/// The text without quotes, backslashes and white space: a command is quoted differently on every way to its shell.
fn bare(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '\\')).collect()
}

/// The command in the command line Claude Code gives to bash (`… && eval '<command>' < /dev/null && pwd -P >| …`).
fn evaluated(line: &str) -> Option<&str> {
    let rest = &line[line.find(" eval ")? + 6..];
    let rest = &rest[..rest.rfind(" && pwd -P")?];
    Some(rest.trim_end().strip_suffix("< /dev/null").unwrap_or(rest))
}

/// A shell the session started.
#[derive(Clone, Debug, Default)]
struct Shell {
    /// Unix time.
    start: i64,
    /// Its command line, and the script it was given besides.
    text: String,
    /// When the first program in it began that is no shell.
    works_since: Option<i64>,
}

/// Which call started which shell (places in `calls`). First by the command: of the calls with it the last one before the
/// shell. A shell without a known command is one Claude Code had ready before it had a call, or its command was rewritten on
/// the way: it belongs to the last call nobody else has, if really all calls are known.
fn owners(shells: &[Shell], calls: &[Call], all_known: bool) -> Vec<Option<usize>> {
    let mut out: Vec<Option<usize>> = vec![None; shells.len()];
    let last_before = |t: i64, out: &[Option<usize>], fits: &dyn Fn(&Call) -> bool| {
        let free = |i: &usize| fits(&calls[*i]) && !out.contains(&Some(*i));
        let all: Vec<usize> = (0..calls.len()).filter(free).collect();
        let before = all.iter().copied().filter(|&i| calls[i].time <= t).max_by_key(|&i| calls[i].time);
        before.or_else(|| all.iter().copied().filter(|&i| calls[i].time <= t + EARLY_S).min_by_key(|&i| calls[i].time))
    };
    let commands: Vec<String> = calls.iter().map(|c| bare(&c.command)).collect();
    let mut order: Vec<usize> = (0..shells.len()).collect();
    order.sort_by_key(|&s| shells[s].start);
    for exact in [true, false] {
        for &s in &order {
            if out[s].is_some() {
                continue;
            }
            let own = evaluated(&shells[s].text).map(bare);
            let whole = bare(&shells[s].text);
            let at = |c: &Call| calls.iter().position(|x| std::ptr::eq(x, c)).unwrap_or(0);
            let fits = |c: &Call| {
                let command = &commands[at(c)];
                !command.is_empty() && if exact { own.as_ref() == Some(command) } else { whole.contains(command.as_str()) }
            };
            out[s] = last_before(shells[s].start, &out, &fits);
        }
    }
    for &s in order.iter().filter(|_| all_known) {
        let text = &shells[s].text;
        // only the shells of the tools of Claude Code, not one of a hook
        let ready = text.contains("__CLAUDE_MARK_PATH");
        let of_a_tool = ready || text.contains("shell-snapshots") || text.contains("CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT");
        // one that was ready before it was needed, and has nothing to do yet, belongs to no call
        let since = if ready { shells[s].works_since } else { Some(shells[s].start) };
        if let (None, true, Some(t)) = (out[s], of_a_tool, since) {
            out[s] = last_before(t, &out, &|_| true);
        }
    }
    out
}

/// The programs a session started, held: their numbers stay theirs, also when the process of the session and the shell
/// between them have ended.
#[derive(Default)]
pub struct Seen {
    shells: Vec<Shell>,
    trees: Vec<Tree>,
    /// Programs it started without a shell.
    others: Vec<(u32, u64, String)>,
}

impl Seen {
    /// Takes in what the process of a session started and what is not known yet (`start`: a Windows file time; the process
    /// may have ended, as long as it is held). Before its end, or the program behind a PowerShell is not found any more: the
    /// `cmd.exe` in between ends together with the session. And once more after it, for what began in the last moment.
    pub fn look(&mut self, pid: u32, start: u64) {
        let works_since = |t: &Tree| t.programs().filter(|p| worth_a_word(p.2)).map(|p| unix(p.1)).min();
        let (found, rest): (Vec<_>, Vec<_>) = process::children(pid, start).into_iter().partition(|c| is_shell(&c.2));
        let numbers: Vec<u32> = found.iter().map(|f| f.0).collect();
        for (child, at, exe) in &found {
            if let Some(i) = self.trees.iter().position(|t| t.has(*child)) {
                // one that was ready without a call can have got one since
                self.trees[i].renew();
                self.shells[i].works_since = works_since(&self.trees[i]);
                continue;
            }
            let others: Vec<u32> = numbers.iter().copied().filter(|n| n != child).chain([pid]).collect();
            let Some(tree) = Tree::hold(*child, *at, exe, &others) else { continue };
            self.shells.push(Shell { start: unix(*at), text: text_of(*child, *at), works_since: works_since(&tree) });
            self.trees.push(tree);
        }
        for r in rest.into_iter().filter(|r| worth_a_word(&r.2)) {
            if !self.others.contains(&r) {
                self.others.push(r);
            }
        }
    }

    /// The call each of the shells belongs to, by what stands in the transcript now.
    fn calls(&self, transcript: &Path) -> Vec<Option<Call>> {
        let Some(first) = self.shells.iter().map(|s| s.start).min() else { return Vec::new() };
        let (calls, all_known) = calls(transcript, first);
        owners(&self.shells, &calls, all_known).into_iter().map(|o| o.map(|i| calls[i].clone())).collect()
    }

    /// What will be left when the step has been stopped.
    pub fn left(&self, transcript: &Path) -> Left {
        self.sort(&self.calls(transcript))
    }

    /// Stops the step, after the process of the session has ended: every call that has no result still. Returns what is left:
    /// programs that ended with the session are not named, one that could not be stopped is.
    pub fn stop(self, transcript: &Path) -> Left {
        let calls = self.calls(transcript);
        let mut left = self.sort(&calls);
        for (tree, _) in self.trees.into_iter().zip(&calls).filter(|(_, c)| c.as_ref().is_some_and(|c| c.open)) {
            left.running.extend(tree.end(1));
        }
        left.running.retain(|r| process::still(r.0, r.1));
        left
    }

    fn sort(&self, calls: &[Option<Call>]) -> Left {
        let mut left = Left { stopped: Vec::new(), running: self.others.clone() };
        for (tree, call) in self.trees.iter().zip(calls) {
            let command = call.as_ref().map(|c| shorten(&c.command, MAX_COMMAND));
            // the shell itself can be gone while its programs run
            let mut runs = tree.programs().filter(|p| process::still(p.0, p.1));
            match (call, command) {
                (Some(c), Some(command)) if c.open => {
                    let command = c.agent.as_ref().map_or(command.clone(), |a| format!("{command}` of the agent `{a}"));
                    left.stopped.push((command, tree.programs().map(|p| (p.0, p.1)).collect()));
                }
                // in the background: under the name of its command, otherwise by its programs
                (_, Some(command)) => {
                    // its first program that is more than the console of the others
                    let first = runs.clone().find(|p| is_shell(p.2) || worth_a_word(p.2)).or_else(|| runs.next());
                    left.running.extend(first.map(|(pid, at, _)| (pid, at, format!("`{command}`"))));
                }
                _ => left.running.extend(runs.filter(|p| worth_a_word(p.2)).map(|(pid, at, exe)| (pid, at, exe.to_string()))),
            }
        }
        left
    }
}

/// How many agents of a session work right now: they end with it. `since`: when its process began (Unix time), the agents of
/// an earlier one do not count. `seen` keeps what is known of a file until it changes.
pub fn working_agents(transcript: &Path, since: i64, now: i64, seen: &mut HashMap<PathBuf, (i64, u64, bool)>) -> usize {
    /// A step takes 10 minutes at most by default: who wrote nothing for so long (s) was stopped.
    const SILENT_S: i64 = 1800;
    /// New files read in one go: this happens while the window waits.
    const MOST: usize = 64;
    let mut agents = agent_files(&transcript.with_extension(""));
    agents.retain(|a| a.1 >= since && now - a.1 < SILENT_S);
    agents.sort_by_key(|a| std::cmp::Reverse(a.1));
    let (mut n, mut read) = (0, 0);
    for (file, time, size) in agents {
        let known = seen.get(&file).filter(|k| (k.0, k.1) == (time, size)).map(|k| k.2);
        if known.is_none() && read == MOST {
            break;
        }
        let works = known.unwrap_or_else(|| {
            read += 1;
            still_works(&tail(&file, 256 << 10))
        });
        seen.insert(file, (time, size, works));
        n += works as usize;
    }
    n
}

/// Whether an agent goes on after the end of its transcript: not after the last words of the model, nor after its answer in a
/// given form. Every part of an answer has a line of its own, only the last one says why it ended.
fn still_works(text: &str) -> bool {
    let last = text.lines().rev().filter_map(json::parse).find(|v| matches!(v.get("type").s(), Some("assistant" | "user")));
    let Some(v) = last else { return true };
    if v.get("type").s() == Some("assistant") {
        return matches!(v.get("message").get("stop_reason").s(), None | Some("tool_use" | "pause_turn"));
    }
    let content = v.get("message").get("content");
    !content.arr().iter().any(|b| b.get("type").s() == Some("tool_result") && json::write(b.get("content")).contains("Structured output provided"))
}

/// The command line of a shell, and the script it was given besides.
fn text_of(pid: u32, start: u64) -> String {
    // PowerShell gets its command in a variable
    const SCRIPT: &str = "CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT";
    let Some(p) = Process::hold(pid, start) else { return String::new() };
    let mut line = None;
    // a busy computer does not always give the memory of another program at once
    for _ in 0..10 {
        line = line.or_else(|| p.command_line());
        if let Some(line) = &line {
            if !line.contains(SCRIPT) {
                return line.clone();
            }
            if let Some(script) = p.environment().and_then(|e| process::variable(&e, SCRIPT).map(|s| s.to_string_lossy().into_owned())) {
                return format!("{line} {script}");
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    line.unwrap_or_default()
}

/// A Windows file time as Unix time.
pub fn unix(t: u64) -> i64 {
    (t / 10_000_000) as i64 - 11_644_473_600
}

fn is_shell(exe: &str) -> bool {
    ["bash.exe", "sh.exe", "zsh.exe", "cmd.exe", "powershell.exe", "pwsh.exe"].iter().any(|s| exe.eq_ignore_ascii_case(s))
}

/// Programs worth a word: not the shells and consoles around them.
fn worth_a_word(exe: &str) -> bool {
    !is_shell(exe) && !["conhost.exe", "openconsole.exe", "trayhawk-cli.exe"].iter().any(|s| exe.eq_ignore_ascii_case(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::iso;

    fn call(time: i64, command: &str, open: bool) -> Call {
        Call { time, command: command.into(), open, agent: None }
    }

    /// The command line of a bash call as Claude Code writes it.
    fn bash(command: &str) -> String {
        let quoted = command.replace('\'', "'\"'\"'").replace('"', "\\\"");
        format!(
            "\"C:\\Program Files\\Git\\bin\\bash.exe\" -c \"source /c/Users/a/.claude/shell-snapshots/snapshot-bash-1.sh 2>/dev/null || true && {{ \\builtin unalias -- 'which'; }} >/dev/null 2>&1 || true && eval '{quoted}' < /dev/null && pwd -P >| /tmp/claude-1-cwd\""
        )
    }

    /// Which call each of these shells belongs to, by the time of the call.
    fn of(shells: &[(i64, String)], calls: &[Call]) -> Vec<Option<i64>> {
        let shells: Vec<Shell> = shells.iter().map(|(start, text)| Shell { start: *start, text: text.clone(), works_since: None }).collect();
        owners(&shells, calls, true).into_iter().map(|o| o.map(|i| calls[i].time)).collect()
    }

    #[test]
    fn a_shell_belongs_to_the_call_that_started_it() {
        let odd = "python -c \"import time; time.sleep(305)\" && echo 'it is' \"a 'test'\"";
        let calls = [call(100, "make all", false), call(200, odd, true), call(201, "ls", true), call(300, "make all", true)];
        assert_eq!(of(&[(202, bash(odd)), (202, bash("ls"))], &calls), [Some(200), Some(201)], "not the other one, though ls stands in many words");
        // the same command twice: the one in the background began first; one that is written down a moment later is found too
        assert_eq!(of(&[(299, bash("make all")), (101, bash("make all"))], &calls), [Some(300), Some(100)]);
        assert_eq!(of(&[(50, bash("make all"))], &calls), [None], "older than every call");
        // two agents with the same command within a second
        let two = [call(100, "npm test", true), call(101, "npm test", false)];
        assert_eq!(of(&[(100, bash("npm test"))], &two), [Some(100)]);
        // the newer form of the command line
        let newer = bash("make all").replace("< /dev/null && pwd -P >| /tmp/claude-1-cwd", "< /dev/null; } && { pwd -PW >| /tmp/claude-1-cwd; }");
        assert_eq!(of(&[(400, newer)], &calls), [Some(300)]);
        // PowerShell: the script stands behind the command line
        let ps = "cmd.exe /d /c powershell.exe -Command \"$x = $env:CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT\" & { make all }";
        assert_eq!(of(&[(400, ps.into())], &calls), [Some(300)]);
    }

    #[test]
    fn a_shell_without_a_known_command() {
        let calls = [call(100, "server", false), call(200, "a rewritten one", true)];
        // rewritten on its way: the last call that has no shell yet; one of a hook belongs to no call
        assert_eq!(of(&[(201, bash("something else"))], &calls), [Some(200)]);
        assert_eq!(of(&[(201, "bash.exe -c \"node guard.js\"".into())], &calls), [None]);
        let both = [(101, bash("server")), (201, bash("something else"))];
        assert_eq!(of(&both, &calls), [Some(100), Some(200)]);
        // when not all calls are known it could be one of those
        let shell = |start: i64, text: String, works_since: Option<i64>| Shell { start, text, works_since };
        assert_eq!(owners(&[shell(201, bash("something else"), None)], &calls, false), [None]);
        // started before it was needed: it belongs to the call it works for, and to none while it waits
        let ready = |works: Option<i64>| shell(50, "bash.exe -c \"printf . >> $__CLAUDE_MARK_PATH && read x\"".into(), works);
        assert_eq!(owners(&[ready(Some(201)), ready(None), ready(Some(100))], &calls, true), [Some(1), None, Some(0)]);
    }

    #[test]
    fn a_call_is_open_until_its_result() {
        let use_ = |id: &str, name: &str, more: &str| {
            format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-31T00:00:10.000Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\",\"input\":{{\"command\":\"{id}\"{more}}}}}]}}}}\n")
        };
        let result = |id: &str| format!("{{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\"}}]}}}}\n");
        let t = [
            "half a line\"tool_use\"}\n".to_string(),
            use_("done", "Bash", ""),
            use_("cut", "Bash", ""),
            use_("back", "Bash", ",\"run_in_background\":true"),
            use_("watch", "Monitor", ""),
            result("done"),
            result("unknown"),
            use_("done", "Bash", "").replace("\"type\":\"assistant\",\"timestamp\":\"2026-12-31T00:00:10.000Z\"", "\"type\":\"api-request-blob\""),
            "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"r\",\"name\":\"Read\",\"input\":{\"file_path\":\"x\"}}]}}\n"
                .into(),
        ];
        let calls = calls_in(&t.concat(), Some("a"));
        assert_eq!(calls.iter().map(|c| (c.command.as_str(), c.open)).collect::<Vec<_>>(), [("done", false), ("cut", true), ("back", false), ("watch", false)]);
        assert!(calls.iter().all(|c| c.time == 1_798_675_210 && c.agent.as_deref() == Some("a")));
    }

    #[test]
    fn what_is_left_is_said_and_kept() {
        let me = std::process::id();
        let start = Process::look(me).unwrap().start().unwrap();
        let mut a = Left { stopped: vec![("cargo build".into(), vec![(me, start + 1), (7, 8)])], running: vec![(me, start, "node.exe".into())] };
        assert_eq!(Left::from_json(&json::parse(&json::write(&a.to_json())).unwrap()), a);
        let w = a.words();
        assert!(w.contains("`cargo build`") && w.contains(&format!("node.exe (Windows process {me})")), "{w}");
        // an earlier interruption: its commands come along, a program only while it runs and only once
        a.add(Left {
            stopped: vec![("make".into(), vec![(me, start + 1)])],
            running: vec![(me, start, "node.exe".into()), (me, start + 1, "gone.exe".into())],
        });
        assert_eq!((a.stopped.len(), a.running.len()), (2, 1));
        // TrayHawk ended before it could stop it: it runs, and that is what the session is told
        let mut b = Left::default();
        b.add(Left { stopped: vec![("make all".into(), vec![(me, start + 1), (me, start)])], running: Vec::new() });
        assert_eq!(b, Left { stopped: Vec::new(), running: vec![(me, start, "`make all`".into())] });
        assert!(Left::default().is_empty() && Left::default().words().is_empty());
        // many of them stay a short text
        let many = Left { stopped: vec![("x".repeat(MAX_COMMAND), Vec::new()); 40], running: Vec::new() };
        assert!(many.words().contains(" and 32 more") && many.words().len() < 1700);
    }

    /// A line of a transcript with a call of a shell tool, and with its result.
    fn line(id: &str, time: i64, command: &str, background: bool) -> String {
        let command = json::write(&J::Str(command.into()));
        format!("{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"PowerShell\",\"input\":{{\"command\":{command},\"run_in_background\":{background}}}}}]}}}}\n", iso(time))
    }

    #[test]
    fn a_call_before_the_part_that_is_read_can_be_missing() {
        let t = 1_798_675_200;
        let text = format!("a piece\n{}", line("a", t + 1000, "make", false));
        // all of the file, or far enough back: a shell that began at 1700 was not called before
        assert!(reaches_back(&text, false, t) && reaches_back(&text, true, t + 1700));
        assert!(!reaches_back(&text, true, t + 1100) && !reaches_back(&text, true, t + 500) && !reaches_back("a piece", true, t));
        // a server started before that, and a call of an agent that was cut off once: they do not belong together
        let d = std::env::temp_dir().join("trayhawk").join(format!("steps-long-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let main = d.join("s.jsonl");
        let mut big = line("server", t + 10, "node server.js", true);
        big += "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"server\"}]}}\n";
        for i in 0..18 {
            big += &format!("{{\"type\":\"user\",\"timestamp\":\"{}\",\"message\":{{\"content\":\"{}\"}}}}\n", iso(t + 100 + i), "x".repeat(1 << 20));
        }
        big += &line("cut", t + 200, "node old.js", false);
        std::fs::write(&main, &big).unwrap();
        let (calls, known) = calls(&main, t + 11);
        assert_eq!((calls.len(), known), (1, false));
        let server = Shell { start: t + 11, text: bash("something its hook wrote"), works_since: None };
        let late = Shell { start: t + 201, text: bash("node old.js"), works_since: None };
        assert_eq!(owners(&[server, late], &calls, known), [None, Some(0)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn agents_at_work_are_counted() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("steps-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let flow = d.join("s").join("subagents").join("workflows").join("wf_1");
        std::fs::create_dir_all(&flow).unwrap();
        let put = |name: &str, text: &str| std::fs::write(flow.join(format!("agent-{name}.jsonl")), text).unwrap();
        let says = "{\"type\":\"assistant\",\"message\":{\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"Done\"}]}}\n";
        let form = "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"a\",\"content\":\"Structured output provided successfully\"}]}}\n";
        let asked = "{\"type\":\"user\",\"message\":{\"content\":\"Do it\"}}\n";
        put("done", &format!("{asked}{says}{{\"type\":\"api-request\"}}\n"));
        put("form", form);
        put("starts", asked);
        put("thinks", &says.replace("\"end_turn\"", "null"));
        put("step", &(says.to_string() + &line("x", 1_798_675_300, "make", false)));
        let now = crate::data::now();
        let main = d.join("s.jsonl");
        let mut seen = HashMap::new();
        assert_eq!(working_agents(&main, now - 100, now, &mut seen), 3);
        assert_eq!((working_agents(&main, now - 100, now, &mut seen), seen.len()), (3, 5), "known by now");
        put("step", says);
        assert_eq!(working_agents(&main, now - 100, now, &mut seen), 2);
        assert_eq!(working_agents(&main, now + 100, now, &mut seen), 0, "of an earlier process");
        assert_eq!(working_agents(&main, now - 9000, now + 3600, &mut seen), 0, "silent for an hour");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A step of PowerShell: between the session and its program stands a `cmd.exe` that ends together with the session.
    #[test]
    fn a_step_whose_shell_ended_with_the_session_is_stopped() {
        use std::os::windows::process::CommandExt;
        let d = std::env::temp_dir().join("trayhawk").join(format!("steps-orphan-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let main = d.join("s.jsonl");
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let (step, server) = ("ping -n 901 127.0.0.1", "ping -n 902 127.0.0.1");
        // the session, its two shells, and their programs
        let mut session = std::process::Command::new(system.join("cmd.exe"))
            .raw_arg(format!("/d /c start /b cmd.exe /d /c {server} & cmd.exe /d /c {step}"))
            .creation_flags(crate::ffi::CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let begin = std::time::Instant::now();
        while process::descendants(session.id()).iter().filter(|p| p.2.eq_ignore_ascii_case("ping.exe")).count() < 2 {
            assert!(begin.elapsed().as_secs() < 60);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let held = Process::look(session.id()).unwrap();
        let start = held.start().unwrap();
        let at = unix(start);
        let result = "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"b\"}]}}\n";
        std::fs::write(&main, line("b", at, server, true) + result + &line("a", at, step, false)).unwrap();
        let mut seen = Seen::default();
        seen.look(session.id(), start);
        let before = seen.left(&main);
        assert_eq!((before.stopped.len(), before.stopped[0].0.as_str(), before.running.len()), (1, step, 1), "{before:?}");
        // the session ends, and the shells right below it with it
        let shells: Vec<_> = process::children(session.id(), start).into_iter().filter(|c| is_shell(&c.2)).collect();
        assert_eq!(shells.len(), 2);
        session.kill().unwrap();
        session.wait().unwrap();
        shells.iter().for_each(|s| Process::hold(s.0, s.1).unwrap().end(1).unwrap());
        let mut after = Seen::default();
        after.look(session.id(), start);
        assert!(after.left(&main).is_empty(), "looked at only now, nothing is found");
        seen.look(session.id(), start);
        let left = seen.stop(&main);
        assert_eq!(left.stopped, before.stopped);
        let programs = &left.stopped[0].1;
        assert!(programs.len() >= 2 && programs.iter().all(|p| !process::still(p.0, p.1)));
        // the one in the background goes on and is named by its command
        assert_eq!(left.running.len(), 1, "{left:?}");
        let r = &left.running[0];
        assert!(process::still(r.0, r.1) && r.2 == format!("`{server}`"));
        let name = Process::look(r.0).unwrap().image().unwrap();
        assert!(name.ends_with("ping.exe") || name.ends_with("PING.EXE"), "not its console: {name:?}");
        Process::hold(r.0, r.1).unwrap().end(1).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A shell that stood ready gets its first command between two looks.
    #[test]
    fn a_ready_shell_that_got_a_call_meanwhile_belongs_to_it() {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        let d = std::env::temp_dir().join("trayhawk").join(format!("steps-ready-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let main = d.join("s.jsonl");
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        let mut session = std::process::Command::new(&cmd)
            .raw_arg("/d /q /c cmd.exe /d /q /k rem __CLAUDE_MARK_PATH")
            .creation_flags(crate::ffi::CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let id = session.id();
        let start = Process::look(id).unwrap().start().unwrap();
        let wait = |exe: &str| {
            let begin = std::time::Instant::now();
            while !process::descendants(id).iter().any(|p| p.2.eq_ignore_ascii_case(exe)) {
                assert!(begin.elapsed().as_secs() < 60, "{exe}");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait("cmd.exe");
        std::fs::write(&main, "").unwrap();
        let mut seen = Seen::default();
        seen.look(session.id(), start);
        assert!(seen.left(&main).is_empty() && seen.shells.len() == 1 && seen.shells[0].works_since.is_none());
        session.stdin.as_mut().unwrap().write_all(b"ping -n 903 127.0.0.1\r\n").unwrap();
        wait("ping.exe");
        std::fs::write(&main, line("a", crate::data::now(), "another command", false)).unwrap();
        seen.look(session.id(), start);
        session.kill().unwrap();
        session.wait().unwrap();
        let left = seen.stop(&main);
        assert_eq!((left.stopped.len(), left.running.len()), (1, 0), "{left:?}");
        assert!(left.stopped[0].1.len() >= 2 && left.stopped[0].1.iter().all(|p| !process::still(p.0, p.1)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shells_are_not_worth_a_word() {
        assert!(worth_a_word("cargo.exe") && !worth_a_word("Bash.exe") && !worth_a_word("conhost.exe"));
    }
}
