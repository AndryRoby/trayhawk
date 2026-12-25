// End-to-end tests of `trayhawk-cli setup`, `undo` and `status` on copies under %TEMP%\trayhawk, and of the status line
// command that setup writes, run through a real bash.exe and powershell.exe.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const CLI: &str = env!("CARGO_BIN_EXE_trayhawk-cli");
const STATUS: &str = include_str!("fixtures/settings-statusline.json");
const FULL: &str = include_str!("fixtures/statusline-full.json");

struct Work {
    base: PathBuf,
    dir: PathBuf,
    data: PathBuf,
}

impl Work {
    fn new(name: &str) -> Work {
        let base = std::env::temp_dir().join("trayhawk").join(format!("test-setup-cli-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join(".claude-skuska");
        std::fs::create_dir_all(&dir).unwrap();
        Work { data: base.join("data"), dir, base }
    }
    fn cli(&self, args: &[&str]) -> Output {
        let mut c = Command::new(CLI);
        c.args(args).env("TRAYHAWK_DATA_DIR", &self.data).env("USERPROFILE", self.base.join("home")).env_remove("CLAUDE_CONFIG_DIR");
        c.stdin(Stdio::null()).output().unwrap()
    }
    /// A shell that runs the status line command: it writes only under the test folder (PowerShell keeps a list of
    /// modules), and the user's command inside gets ten minutes, so a busy PC does not fail the test.
    fn isolate(&self, c: &mut Command) {
        c.current_dir(&self.base).env("TRAYHAWK_DATA_DIR", &self.data).env_remove("CLAUDE_CONFIG_DIR");
        c.env("PSModuleAnalysisCachePath", self.base.join("modules")).env("TRAYHAWK_THEN_SECONDS", "600");
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
}

#[test]
fn cli_setup_dry_then_yes_status_undo() {
    let w = Work::new("flow");
    let settings = w.dir.join("settings.json");
    std::fs::write(&settings, STATUS).unwrap();
    let dir = w.dir.to_string_lossy().into_owned();
    let o = w.cli(&["setup", "--dir", &dir, "--shell", "bash"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("Nothing was changed. Run again with --yes to apply."));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), STATUS, "the dry run writes nothing");
    assert!(!w.data.exists());
    let o = w.cli(&["status", "--dir", &dir]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "off");
    let o = w.cli(&["setup", "--dir", &dir, "--shell", "bash", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(text(&o).contains("Enabled for") && text(&o).contains("Backup: settings.json.trayhawk-backup-"), "{}", text(&o));
    assert_ne!(std::fs::read_to_string(&settings).unwrap(), STATUS);
    let o = w.cli(&["status", "--dir", &dir]);
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "on");
    let o = w.cli(&["setup", "--dir", &dir, "--yes"]);
    assert!(text(&o).contains("Already enabled."));
    let o = w.cli(&["undo", "--dir", &dir]);
    assert!(text(&o).contains("Would restore"), "{}", text(&o));
    let o = w.cli(&["undo", "--dir", &dir, "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), STATUS, "undo restores the exact bytes");
    let o = w.cli(&["undo", "--dir", &dir, "--yes"]);
    assert!(text(&o).contains("Nothing to undo."));
}

#[test]
fn cli_requires_dir() {
    let w = Work::new("nodir");
    for sub in ["setup", "undo", "status"] {
        let o = w.cli(&[sub, "--yes"]);
        assert_eq!(o.status.code(), Some(1), "{sub}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("usage:"), "{sub}");
    }
    assert!(!w.data.exists());
}

fn run_shell(mut c: Command, stdin: &str) -> Output {
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn limits_written(data: &Path, dir: &Path) -> bool {
    data.join("limits").join(format!("{}.json", trayhawk::accounts::fingerprint(dir))).exists()
}

#[test]
fn real_shell_round_trip() {
    let w = Work::new("shells");
    let cli = Path::new(CLI);
    let var = |n: &str| std::env::var(n).ok();
    let exists = |p: &Path| p.is_file();
    let original = "echo original-ok";
    match trayhawk::statusline::find_bash(&var, &exists) {
        Some(bash) => {
            let cmd = trayhawk::setup::status_line_command(cli, &w.dir, trayhawk::setup::ShellKind::Bash, Some(original));
            let mut c = Command::new(bash);
            c.arg("-c").arg(&cmd);
            w.isolate(&mut c);
            let o = run_shell(c, FULL);
            assert!(String::from_utf8_lossy(&o.stdout).contains("original-ok"), "{cmd}\n{}", text(&o));
            assert_eq!(o.status.code(), Some(0));
            assert!(limits_written(&w.data, &w.dir), "bash: the limits file is written");
        }
        None => println!("real_shell_round_trip: no bash.exe found, bash skipped"),
    }
    let ps = Path::new(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    if !ps.is_file() {
        println!("real_shell_round_trip: no powershell.exe, skipped");
        return;
    }
    let tricky = "Write-Output 'original-ok' \"quoted\"";
    let cmd = trayhawk::setup::status_line_command(cli, &w.dir, trayhawk::setup::ShellKind::PowerShell, Some(tricky));
    let mut c = Command::new(ps);
    c.args(["-NoProfile", "-NonInteractive", "-Command", &cmd]);
    w.isolate(&mut c);
    let o = run_shell(c, FULL);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("original-ok") && out.contains("quoted"), "{cmd}\n{}", text(&o));
    assert_eq!(o.status.code(), Some(0));
}

/// The command setup writes must work unchanged in Git Bash and in PowerShell (Git for Windows may be installed or
/// removed after setup), also with a space in both paths.
#[test]
fn one_command_for_both_shells() {
    let w = Work::new("both");
    // without a space the long names are used; with one the 8.3 names (when the volume has them)
    for (bin, user) in [("TrayHawk-1", "ann"), ("Tray Hawk 1", "Ann Lee")] {
        let bin = w.base.join(bin);
        let dir = w.base.join(user).join(".claude-work");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let cli = bin.join("trayhawk-cli.exe");
        std::fs::copy(CLI, &cli).unwrap();
        both_shells(&w, &cli, &dir);
    }
}

fn both_shells(w: &Work, cli: &Path, dir: &Path) {
    let ps = Path::new(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let var = |n: &str| std::env::var(n).ok();
    let exists = |p: &Path| p.is_file();
    let bash = trayhawk::statusline::find_bash(&var, &exists);
    let cases = [(trayhawk::setup::ShellKind::Bash, "echo original-ok"), (trayhawk::setup::ShellKind::PowerShell, "Write-Output 'original-ok' \"quoted\"")];
    for (written_for, then) in cases {
        let cmd = trayhawk::setup::status_line_command(cli, dir, written_for, Some(then));
        if trayhawk::setup::command_shell(&cmd).is_some() {
            println!("one_command_for_both_shells: no 8.3 names on this volume, the quoted form is used: {cmd}");
            return;
        }
        assert!(!cmd.contains(' ') || cmd.find(" statusline").is_some_and(|i| !cmd[..i].contains(' ')), "the exe word has no space: {cmd}");
        let mut runs: Vec<(&str, Command)> = Vec::new();
        if let Some(b) = &bash {
            let mut c = Command::new(b);
            c.arg("-c").arg(&cmd);
            runs.push(("bash", c));
        }
        if ps.is_file() {
            let mut c = Command::new(&ps);
            c.args(["-NoProfile", "-NonInteractive", "-Command", &cmd]);
            runs.push(("powershell", c));
        }
        for (name, mut c) in runs {
            let _ = std::fs::remove_dir_all(w.data.join("limits"));
            w.isolate(&mut c);
            let o = run_shell(c, FULL);
            assert!(String::from_utf8_lossy(&o.stdout).contains("original-ok"), "{name}, written for {written_for:?}: {cmd}\n{}", text(&o));
            assert_eq!(o.status.code(), Some(0), "{name}: {cmd}");
            assert!(limits_written(&w.data, dir), "{name}: the limits file is named after the long folder: {cmd}");
        }
    }
}
