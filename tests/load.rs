// Many sessions with large transcripts that somebody keeps writing to: a round must stay cheap and must still see every
// new line at once. Before 0.3.2 every agent transcript was opened again and again only to ask for its change time; this
// test then needs several times more than the limit.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use trayhawk::accounts::find_accounts;
use trayhawk::config::Config;
use trayhawk::costs::CostScanner;
use trayhawk::data::{Scanner, Timeline};

const SESSIONS: usize = 12;
const AGENTS: usize = 150;
/// Rounds of one second each (only the clock given to the scanners runs that fast).
const ROUNDS: i64 = 40;
/// The most CPU time of the measured thread, as a share of one core.
const LIMIT: f64 = 0.01;

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> isize;
    fn GetThreadTimes(h: isize, created: *mut u64, ended: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
}

/// CPU time of this thread; other programs and tests on a busy PC do not count.
fn cpu() -> Duration {
    let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: FILETIME is two u32, the same size as u64 (Windows on x64 does not ask for more than 4-byte alignment).
    assert!(unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) } != 0);
    Duration::from_nanos((k + u) * 100)
}

fn reply(id: &str, time: i64, output: u64) -> String {
    let (h, m, s) = (time / 3600 % 24, time / 60 % 60, time % 60);
    format!(
        r#"{{"type":"assistant","requestId":"r-{id}","timestamp":"2026-12-20T{h:02}:{m:02}:{s:02}Z","message":{{"id":"m-{id}","model":"claude-opus-5-5","role":"assistant","content":[{{"type":"text","text":"step {id}"}}],"usage":{{"input_tokens":10,"output_tokens":{output}}}}}}}"#
    )
}

fn append(p: &Path, line: &str) {
    writeln!(std::fs::File::options().append(true).open(p).unwrap(), "{line}").unwrap();
}

#[test]
fn a_round_over_busy_sessions_is_cheap_and_misses_nothing() {
    let home = std::env::temp_dir().join("trayhawk").join(format!("test-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let account = home.join(".claude");
    let mut mains: Vec<PathBuf> = Vec::new();
    let mut agents: Vec<PathBuf> = Vec::new();
    let mut expected = 0u64;
    for s in 0..SESSIONS {
        let project = account.join("projects").join(format!("C--work-{}", s % 3));
        let main = project.join(format!("session-{s}.jsonl"));
        let folder = project.join(format!("session-{s}")).join("subagents").join("workflows").join("wf_1");
        std::fs::create_dir_all(&folder).unwrap();
        // 2 MB: a prompt, large tool results and one reply
        let user = r#"{"type":"user","timestamp":"2026-12-20T00:00:00Z","message":{"role":"user","content":"Build the report"}}"#;
        let result = format!(r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","content":"{}"}}]}}}}"#, "x".repeat(200_000));
        let mut text = format!("{user}\n");
        (0..10).for_each(|_| text += &format!("{result}\n"));
        text += &format!("{}\n", reply(&format!("main-{s}"), 1, 1));
        std::fs::write(&main, text).unwrap();
        expected += 1;
        for a in 0..AGENTS {
            let p = folder.join(format!("agent-{a}.jsonl"));
            std::fs::write(&p, format!("{}\n", reply(&format!("agent-{s}-{a}"), 1, 1))).unwrap();
            expected += 1;
            agents.push(p);
        }
        mains.push(main);
    }

    let accounts = find_accounts(Some(&home), None, &Config::default(), &mut Default::default());
    assert_eq!(accounts.len(), 1);
    let dirs = vec![accounts[0].dir.clone()];
    let start = trayhawk::data::now();
    let (mut scanner, mut costs) = (Scanner::default(), CostScanner::default());
    let (sessions, _) = scanner.sessions(&accounts, start);
    assert_eq!(sessions.len(), SESSIONS);
    let shown = mains[0].clone();
    let mut timeline = Timeline::new(&shown);
    timeline.refresh(&sessions.iter().find(|s| s.path == shown).unwrap().agents);
    costs.scan(&dirs, start);
    let output = |c: &CostScanner| c.report()[&dirs[0]].sessions.values().map(|s| s.usage.output).sum::<u64>();
    assert_eq!(output(&costs), expected);

    // somebody else writes: its CPU time is not ours
    let (order, orders) = mpsc::channel::<(PathBuf, String)>();
    let (done, written) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        for (p, line) in orders {
            append(&p, &line);
            done.send(()).unwrap();
        }
    });

    let before = cpu();
    for k in 1..=ROUNDS {
        let t = start + k;
        // every session goes on in turn, the shown one and one of its agents in every round; a new agent now and then
        let new = shown.with_extension("").join("subagents").join(format!("agent-new-{k}.jsonl"));
        let mut lines = vec![
            shown.clone(),
            agents[k as usize % AGENTS].clone(),
            mains[k as usize % (SESSIONS - 1) + 1].clone(),
            agents[k as usize * 37 % agents.len()].clone(),
        ];
        if k % 10 == 0 {
            std::fs::write(&new, "").unwrap();
            lines.push(new.clone());
        }
        let steps = lines.iter().filter(|p| **p == shown || p.starts_with(shown.with_extension(""))).count();
        let count = timeline.rows.len() + steps;
        for (i, p) in lines.iter().enumerate() {
            order.send((p.clone(), reply(&format!("new-{k}-{i}"), 60 + k, 1))).unwrap();
            written.recv().unwrap();
            expected += 1;
        }
        // the same round sees it all (Windows may hand the news over a moment later)
        let wait = Instant::now();
        loop {
            let (sessions, last) = scanner.sessions(&accounts, t);
            let s = sessions.iter().find(|s| s.path == shown).unwrap();
            timeline.refresh_changed(&s.agents, &|p| scanner.may_have_changed(p));
            if timeline.rows.len() == count && (k % 10 != 0 || s.agents.contains(&new)) {
                assert_eq!(sessions.len(), SESSIONS);
                assert!(last[0].is_some());
                break;
            }
            assert!(wait.elapsed() < Duration::from_secs(10), "round {k}: {} rows, expected {count}", timeline.rows.len());
            std::thread::sleep(Duration::from_millis(5));
        }
        if k % 5 == 0 {
            while output(&costs) != expected {
                costs.scan(&dirs, t);
                assert!(wait.elapsed() < Duration::from_secs(20), "round {k}: {} tokens, expected {expected}", output(&costs));
            }
        }
    }
    let share = (cpu() - before).as_secs_f64() / ROUNDS as f64;
    drop(order);
    writer.join().unwrap();
    println!("{SESSIONS} sessions with {} agents: {:.2} % of one core", agents.len(), share * 100.0);
    // the change times are right too: the last line made the shown session and its account active
    let (sessions, last) = scanner.sessions(&accounts, start + ROUNDS + 1);
    let mtime = |p: &Path| trayhawk::data::unix_mtime(&std::fs::metadata(p).unwrap());
    let end = sessions.iter().map(|s| s.agents.iter().map(|a| mtime(a)).fold(mtime(&s.path), i64::max)).max();
    assert_eq!(sessions.iter().map(|s| s.end).max(), end);
    assert_eq!(last[0], end);
    drop((scanner, costs));
    std::fs::remove_dir_all(&home).unwrap();
    assert!(share < LIMIT, "{:.2} % of one core, at most {:.0} % allowed", share * 100.0, LIMIT * 100.0);
}
