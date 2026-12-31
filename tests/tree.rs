// A step of a session is stopped with everything it started, with a real Git Bash: there a program is replaced by another one,
// so that "who started whom" does not lead to its children. In a process of its own, because the console is looked at.
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use trayhawk::process::{children, Process, Tree};

#[link(name = "kernel32")]
extern "system" {
    fn FreeConsole() -> i32;
}

const NO_WINDOW: u32 = 0x0800_0000;
/// As Claude Code starts its shells: without a console, the bash behind it makes a hidden one.
const DETACHED: u32 = 0x0000_0008;

#[test]
fn a_script_of_git_bash_ends_with_its_children() {
    let bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
    if !bash.is_file() {
        eprintln!("Git Bash is not installed here, skipped");
        return;
    }
    // as in the window, which has no console
    unsafe { FreeConsole() };
    let d = std::env::temp_dir().join("trayhawk").join(format!("tree-bash-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let inner = "#!/bin/sh\n( while :; do echo x >> beat.txt; sleep 0.2; done )\n";
    std::fs::write(d.join("inner.sh"), inner).unwrap();
    std::fs::write(d.join("outer.sh"), "#!/bin/bash\nexec timeout 600 sh ./inner.sh\n").unwrap();
    let start = |command: &str, flags: u32| {
        let mut c = Command::new(bash);
        c.args(["-c", command]).current_dir(&d).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(flags).spawn().unwrap()
    };
    let mut other = start("while :; do echo x >> other.txt; sleep 0.2; done", NO_WINDOW);
    let mut step = start("bash ./outer.sh && echo x > next.txt; echo x > next.txt", DETACHED);
    let size = |f: &str| std::fs::metadata(d.join(f)).map_or(0, |m| m.len());
    let wait = |ok: &dyn Fn() -> bool, what: &str| {
        let begin = Instant::now();
        while !ok() {
            assert!(begin.elapsed() < Duration::from_secs(90), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait(&|| size("beat.txt") > 4 && size("other.txt") > 4, "both run");
    let me = Process::look(std::process::id()).unwrap().start().unwrap();
    let at = |pid: u32| children(std::process::id(), me).into_iter().find(|c| c.0 == pid).unwrap().1;
    let tree = Tree::hold(step.id(), at(step.id()), "bash.exe", &[other.id()]).unwrap();
    assert!(!tree.has(other.id()) && !tree.has(std::process::id()));
    let failed = tree.end(1);
    assert!(failed.is_empty(), "{failed:?}");
    step.wait().unwrap();
    // nothing of it writes any more, the next command was not reached, and the other one goes on
    let (beat, before) = (size("beat.txt"), size("other.txt"));
    wait(&|| size("other.txt") > before + 10, "the other one goes on");
    assert_eq!(size("beat.txt"), beat, "a child of the script still runs");
    assert!(!d.join("next.txt").exists());
    let tree = Tree::hold(other.id(), at(other.id()), "bash.exe", &[]).unwrap();
    assert!(tree.end(1).is_empty());
    other.wait().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
