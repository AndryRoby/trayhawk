// End-to-end test of `trayhawk.exe statusline`: stdin, the limits file, the short line and --then.
// Every run gets its own CLAUDE_CONFIG_DIR, USERPROFILE and TRAYHAWK_DATA_DIR under %TEMP%\trayhawk, so the real
// folders of the user are never read or written.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use trayhawk::accounts::fingerprint;
use trayhawk::json;

const FULL: &str = include_str!("fixtures/statusline-full.json");
const FIVE_HOUR_ONLY: &str = include_str!("fixtures/statusline-five-hour-only.json");

fn work_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("trayhawk").join(format!("test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs the exe with the given arguments and stdin; config folder None = taken from USERPROFILE.
fn run(dir: &Path, config: Option<&Path>, data: &Path, args: &[&str], stdin: &[u8]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_trayhawk"));
    c.arg("statusline").args(args).env("TRAYHAWK_DATA_DIR", data).env("USERPROFILE", dir.join("home")).env_remove("MSYSTEM");
    c.current_dir(dir).env("TRAYHAWK_THEN_SECONDS", "600");
    match config {
        Some(cfg) => c.env("CLAUDE_CONFIG_DIR", cfg),
        None => c.env_remove("CLAUDE_CONFIG_DIR"),
    };
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

fn limits_file(data: &Path, cfg: &Path) -> PathBuf {
    data.join("limits").join(format!("{}.json", fingerprint(cfg)))
}

#[test]
fn statusline_writes_limits_and_prints_a_short_line() {
    let d = work_dir("short");
    let (cfg, data) = (d.join("cfg"), d.join("data"));
    let o = run(&d, Some(&cfg), &data, &[], FULL.as_bytes());
    assert_eq!(o.status.code(), Some(0));
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(out.trim_end(), "Opus | 5h 23.5% | 7d 41.2%");
    let v = json::parse(&std::fs::read_to_string(limits_file(&data, &cfg)).unwrap()).unwrap();
    assert_eq!(v.get("version").as_i64(), Some(1));
    assert_eq!(v.get("config_dir").s(), Some(cfg.to_string_lossy().as_ref()));
    assert_eq!(v.get("session_id").s(), Some("abc123"));
    assert_eq!(v.get("model_id").s(), Some("claude-opus-5-5"));
    assert_eq!(v.get("session_cost_usd").n(), Some(0.01234));
    assert_eq!(v.get("five_hour").get("resets_at").as_i64(), Some(1_738_425_600));
    assert_eq!(v.get("seven_day").get("used_percentage").n(), Some(41.2));
    assert!(v.get("written_at").as_i64().unwrap() > 1_700_000_000);
    assert!(!cfg.exists(), "nothing is written into the config folder");
    // a later input with only the five-hour window keeps the seven-day one
    let o = run(&d, Some(&cfg), &data, &[], FIVE_HOUR_ONLY.as_bytes());
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim_end(), "Haiku | 5h 61%");
    let v = json::parse(&std::fs::read_to_string(limits_file(&data, &cfg)).unwrap()).unwrap();
    assert_eq!(v.get("five_hour").get("used_percentage").n(), Some(61.0));
    assert_eq!(v.get("seven_day").get("used_percentage").n(), Some(41.2));
    let names: Vec<String> = std::fs::read_dir(data.join("limits")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 1, "no temporary file stays: {names:?}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn statusline_without_config_dir_uses_the_home_folder() {
    let d = work_dir("home");
    let data = d.join("data");
    let o = run(&d, None, &data, &[], FULL.as_bytes());
    assert_eq!(o.status.code(), Some(0));
    assert!(limits_file(&data, &d.join("home").join(".claude")).is_file());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn statusline_then_passes_stdin_output_and_exit_code() {
    let d = work_dir("then");
    let (cfg, data) = (d.join("cfg"), d.join("data"));
    let input = FULL.replace("\r\n", "\n").replace('\n', "\r\n");
    let o = run(&d, Some(&cfg), &data, &["--then", "findstr ^^", "--then-shell", "cmd"], input.as_bytes());
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&o.stdout), input, "the command gets the same stdin");
    assert!(limits_file(&data, &cfg).is_file(), "the limits are kept before the command runs");
    let o = run(&d, Some(&cfg), &data, &["--then", "findstr session_id", "--then-shell", "cmd"], input.as_bytes());
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), r#""session_id": "abc123","#);
    let o = run(&d, Some(&cfg), &data, &["--then", "echo oops 1>&2 & exit 3", "--then-shell", "cmd"], input.as_bytes());
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&o.stderr).trim(), "oops");
    // a command that does not exist: the exit code of cmd, no crash
    let o = run(&d, Some(&cfg), &data, &["--then", "no-such-command-7f3a", "--then-shell", "cmd"], input.as_bytes());
    assert_ne!(o.status.code(), Some(0));
    assert!(o.status.code().is_some());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn statusline_bad_input_and_claude_folder_are_harmless() {
    let d = work_dir("bad");
    let (cfg, data) = (d.join("cfg"), d.join("data"));
    let o = run(&d, Some(&cfg), &data, &[], b"this is not json");
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim_end(), "TrayHawk");
    assert!(std::fs::read_to_string(data.join("statusline-error.txt")).unwrap().contains("not a status line JSON"));
    // a data folder inside a .claude folder is refused, nothing is created there
    let inside = d.join(".claude-x").join("data");
    let o = run(&d, Some(&cfg), &inside, &[], FULL.as_bytes());
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim_end(), "Opus | 5h 23.5% | 7d 41.2%");
    assert!(!d.join(".claude-x").exists());
    let _ = std::fs::remove_dir_all(&d);
}
