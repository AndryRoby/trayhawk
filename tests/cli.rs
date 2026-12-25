// End-to-end tests of both exes: --version, --help, the console trayhawk-cli.exe and its exit code through PowerShell.
// Every run gets its own CLAUDE_CONFIG_DIR, USERPROFILE and TRAYHAWK_DATA_DIR under %TEMP%\trayhawk, so the real
// folders of the user are never read or written.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const GUI: &str = env!("CARGO_BIN_EXE_trayhawk");
const CLI: &str = env!("CARGO_BIN_EXE_trayhawk-cli");
/// Only ends a program that hangs. It is wide because cmd and PowerShell can take minutes to start on a busy PC.
const LIMIT: Duration = Duration::from_secs(1200);
const FULL: &str = include_str!("fixtures/statusline-full.json");

fn work_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join("trayhawk").join(format!("test-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Private folders for one run: config folder, home and data folder. PowerShell keeps a list of modules; with a made-up
/// home it would write that list into the working folder (the source), so it gets a file in the test folder.
fn isolate(c: &mut Command, d: &Path) {
    c.env("CLAUDE_CONFIG_DIR", d.join("cfg")).env("USERPROFILE", d.join("home")).env("TRAYHAWK_DATA_DIR", d.join("data")).env_remove("MSYSTEM");
    c.current_dir(d).env("PSModuleAnalysisCachePath", d.join("modules")).env("TRAYHAWK_THEN_SECONDS", "600");
}

/// Runs a command with stdin, fails the test if it takes longer than `limit`.
fn run_within(mut c: Command, stdin: &[u8], limit: Duration) -> Output {
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > limit {
            let _ = child.kill();
            panic!("the process did not end within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn version_of_both_exes() {
    for exe in [GUI, CLI] {
        for flag in ["--version", "-V"] {
            let mut c = Command::new(exe);
            c.arg(flag);
            let o = run_within(c, b"", LIMIT);
            assert_eq!(o.status.code(), Some(0), "{exe} {flag}");
            assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), format!("trayhawk {}", env!("CARGO_PKG_VERSION")), "{exe} {flag}");
        }
    }
}

#[test]
fn cli_help_and_no_args() {
    let mut c = Command::new(CLI);
    c.arg("--help");
    let o = run_within(c, b"", LIMIT);
    assert_eq!(o.status.code(), Some(0));
    let help = String::from_utf8_lossy(&o.stdout);
    assert!(help.contains("statusline") && help.contains("usage:"), "{help}");
    // without arguments and with an unknown one: usage on stderr, code 1 (never 2), never a window
    for args in [&[][..], &["--tray"][..], &["nonsense"][..]] {
        let mut c = Command::new(CLI);
        c.args(args);
        let o = run_within(c, b"", LIMIT);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(o.stdout.is_empty(), "{args:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("usage:"), "{args:?}");
    }
}

/// A mistyped option is named and nothing starts: `--dmeo` must not open the window with the real sessions.
#[test]
fn mistyped_options_are_refused() {
    let d = work_dir("typo");
    let folder = d.join("cfg").display().to_string();
    let cases = [
        (GUI, vec!["--dmeo"], "Unknown option: --dmeo"),
        (GUI, vec!["--config"], "--config needs a value"),
        (CLI, vec!["setup", "--dir", &folder, "--yess"], "Unknown option: --yess"),
        (CLI, vec!["undo", "--dir", &folder, "-y"], "Unknown option: -y"),
        (CLI, vec!["status", "--dir"], "--dir needs a value"),
    ];
    for (exe, args, message) in cases {
        let mut c = Command::new(exe);
        c.args(&args);
        isolate(&mut c, &d);
        let o = run_within(c, b"", LIMIT);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(o.stdout.is_empty(), "{args:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.starts_with(message) && err.contains("usage:"), "{args:?}: {err}");
    }
    assert!(!d.join("cfg").exists() && !d.join("data").exists(), "nothing is written");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn cli_statusline_short_line() {
    let d = work_dir("short");
    let mut c = Command::new(CLI);
    c.arg("statusline");
    isolate(&mut c, &d);
    let o = run_within(c, FULL.as_bytes(), LIMIT);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "Opus | 5h 23.5% | 7d 41.2%");
    assert!(d.join("data").join("limits").is_dir(), "the limits file is written under TRAYHAWK_DATA_DIR");
    let _ = std::fs::remove_dir_all(&d);
}

fn powershell() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let p = root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe");
    p.is_file().then_some(p)
}

/// PowerShell waits for the console exe and passes on its exit code and output; this is why trayhawk-cli.exe exists.
#[test]
fn powershell_waits_for_cli() {
    let Some(ps) = powershell() else {
        println!("powershell.exe is missing, skipping");
        return;
    };
    let d = work_dir("ps");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("statusline-full.json");
    let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "''"));
    let script = |then: &str| {
        format!("Get-Content -Raw {} | & {} statusline --then '{then}' --then-shell cmd; exit $LASTEXITCODE", quote(&fixture), quote(Path::new(CLI)))
    };
    // output and exit code of --then together, as Claude Code gets them
    for (then, code, out) in [("exit 3", 3, ""), ("echo ok", 0, "ok"), ("exit 5", 5, ""), ("echo then-ok& exit 5", 5, "then-ok")] {
        let mut c = Command::new(&ps);
        c.args(["-NoProfile", "-NonInteractive", "-Command", &script(then)]);
        isolate(&mut c, &d);
        let o = run_within(c, b"", LIMIT);
        assert_eq!(o.status.code(), Some(code), "{then}: {}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), out, "{then}");
    }
    assert!(d.join("data").join("limits").is_dir(), "the status line ran before --then");
    let _ = std::fs::remove_dir_all(&d);
}
