// End-to-end tests of `trayhawk-cli hook`: exit code 0 always, nothing on stdout, one line per event.
// Every run uses its own folders under %TEMP%\trayhawk; the "config folder" there is only a name for the fingerprint.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const CLI: &str = env!("CARGO_BIN_EXE_trayhawk-cli");
/// Only ends a hook that hangs; how fast it is, hook_big_input checks.
const LIMIT: Duration = Duration::from_secs(120);
const PERMISSION: &str = include_str!("fixtures/hook-notification-permission.json");

fn work_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("trayhawk").join(format!("test-hook-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn hook(d: &Path, data: Option<&Path>, stdin: &[u8], limit: Duration) -> Output {
    let mut c = Command::new(CLI);
    c.args(["hook", "--config-dir"]).arg(d.join(".claude-x"));
    c.env("USERPROFILE", d.join("home")).env_remove("CLAUDE_CONFIG_DIR");
    match data {
        Some(p) => c.env("TRAYHAWK_DATA_DIR", p),
        None => c.env("TRAYHAWK_DATA_DIR", "").env_remove("LOCALAPPDATA"),
    };
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let bytes = stdin.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(&bytes);
    });
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("the hook did not end within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = writer.join();
    child.wait_with_output().unwrap()
}

fn events_files(data: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(data.join("events")).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

#[test]
fn hook_writes_one_line_and_exits_zero() {
    let d = work_dir("one");
    let data = d.join("data");
    let o = hook(&d, Some(&data), PERMISSION.as_bytes(), LIMIT);
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty(), "nothing on stdout");
    let files = events_files(&data);
    assert_eq!(files.len(), 1);
    let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name, format!("{}.jsonl", trayhawk::accounts::fingerprint(&d.join(".claude-x"))));
    let text = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(text.lines().count(), 1);
    let e = trayhawk::hooks::parse_event_line(text.lines().next().unwrap()).unwrap();
    assert_eq!((e.event.as_str(), e.notification_type.as_deref()), ("Notification", Some("permission_prompt")));
    assert!(!text.contains("needs your permission"));
    assert!(!d.join(".claude-x").exists(), "nothing is written into the config folder");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn hook_garbage_exits_zero_and_logs() {
    let d = work_dir("garbage");
    let data = d.join("data");
    let o = hook(&d, Some(&data), b"this is not json", LIMIT);
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty());
    assert!(events_files(&data).is_empty());
    let log = std::fs::read_to_string(data.join("hook-error.txt")).unwrap();
    assert!(log.contains("not a hook JSON"), "{log}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn hook_without_data_dir_exits_zero() {
    let d = work_dir("nodata");
    let o = hook(&d, None, PERMISSION.as_bytes(), LIMIT);
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn hook_big_input() {
    let d = work_dir("big");
    let data = d.join("data");
    let big = "x".repeat(9 << 20);
    let input = format!(r#"{{"session_id":"abc","hook_event_name":"PermissionRequest","tool_input":{{"command":"{big}"}}}}"#);
    // the best of up to ten runs: other programs on a busy PC may hold up a single one
    let mut best = Duration::MAX;
    for _ in 0..10 {
        let start = Instant::now();
        let o = hook(&d, Some(&data), input.as_bytes(), LIMIT);
        best = best.min(start.elapsed());
        assert_eq!(o.status.code(), Some(0));
        if best < Duration::from_secs(2) {
            break;
        }
    }
    assert!(best < Duration::from_secs(2), "took {best:?}");
    // the input is cut at 8 MiB: it is no complete object, so nothing is kept, only the error
    assert!(events_files(&data).is_empty());
    assert!(data.join("hook-error.txt").exists());
    let _ = std::fs::remove_dir_all(&d);
}
