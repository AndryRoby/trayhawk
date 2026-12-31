// Command line of both exes. trayhawk.exe (windowed) opens the window when no subcommand matches;
// trayhawk-cli.exe (console) never opens a window, so PowerShell and Claude Code wait for it and get its exit code.
use crate::{ffi, hooks, setup, statusline};
use std::io::Write;

/// Which exe is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exe {
    /// trayhawk.exe, the windowed subsystem
    Gui,
    /// trayhawk-cli.exe, the console subsystem
    Console,
}

/// "trayhawk 0.3.2"
pub fn version_line() -> String {
    format!("trayhawk {}", env!("CARGO_PKG_VERSION"))
}

pub const HELP: &str = concat!(
    "TrayHawk ",
    env!("CARGO_PKG_VERSION"),
    ": a live view of your Claude Code sessions and accounts.\n",
    "\n",
    "usage: trayhawk-cli statusline [--config-dir <folder>] [--then \"<command>\" | --then-base64 <base64>]\n",
    "                               [--then-shell auto|cmd|bash|powershell]\n",
    "       trayhawk-cli hook [--config-dir <folder>]          (run by Claude Code hooks, always exits 0)\n",
    "       trayhawk-cli message                               (hook that hands over a message written in the window)\n",
    "       trayhawk-cli setup --dir <folder> [--shell bash|powershell] [--yes]\n",
    "       trayhawk-cli undo --dir <folder> [--yes]\n",
    "       trayhawk-cli status --dir <folder>\n",
    "       trayhawk-cli --version | --help\n",
    "setup and undo only print the plan; --yes applies it. setup keeps a backup of settings.json.\n",
    "The window: trayhawk.exe [--tray] [--config <config.json>]\n",
    "A demo with made-up accounts and sessions (reads nothing of yours): trayhawk.exe --demo\n",
    "Docs: https://github.com/AndryRoby/trayhawk\n"
);

/// Every option of the window (trayhawk.exe) and whether a value follows it; the ones not in HELP are test switches, see
/// src/main.rs.
pub const WINDOW_OPTIONS: &[(&str, bool)] = &[
    ("--tray", false),
    ("--config", true),
    ("--demo", false),
    ("--benchmark", false),
    ("--dark", false),
    ("--light", false),
    ("--look", true),
    ("--lang", true),
    ("--width", true),
    ("--height", true),
    ("--session", true),
    ("--row", true),
    ("--write-icon", true),
    ("--test-instance", false),
    ("--win10-fonts", false),
    ("--demo-frame", true),
    ("--snapshot", true),
    ("--snapshot-scale", true),
    ("--snapshot-scrollbar", true),
    ("--snapshot-scroll", true),
    ("--snapshot-search", true),
    ("--snapshot-settings", false),
    ("--snapshot-settings-hover", false),
    ("--snapshot-settings-drag", true),
    ("--snapshot-add-account", true),
    ("--snapshot-header-menu", false),
    ("--snapshot-tray-menu", false),
    ("--snapshot-refreshing", false),
    ("--snapshot-tray-icons", true),
];

/// What is wrong with `args`: an option that is not in `known`, or one whose value is missing. None = all known.
pub fn bad_option(args: &[String], known: &[(&str, bool)]) -> Option<String> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match known.iter().find(|(name, _)| name == a) {
            None => return Some(format!("Unknown option: {a}")),
            Some((_, true)) if args.get(i + 1).is_none() => return Some(format!("{a} needs a value")),
            Some((_, takes_value)) => i += 1 + *takes_value as usize,
        }
    }
    None
}

/// trayhawk.exe with a wrong option: the reason and the help on the command line it was started from, or in a message
/// box when there is none (a shortcut).
pub fn refuse(problem: &str) {
    if !ffi::stdout_missing() || ffi::attach_parent_console() {
        print(&format!("{problem}\n\n{HELP}"), true);
    } else if ffi::may_show(problem) {
        let (text, caption) = (ffi::ws(&format!("{problem}\n\n{WINDOW_USAGE}")), ffi::ws("TrayHawk"));
        unsafe { ffi::MessageBoxW(0, text.as_ptr(), caption.as_ptr(), ffi::MB_ICONERROR | ffi::MB_SETFOREGROUND) };
    }
}

/// The options of the window, for the message box.
const WINDOW_USAGE: &str = "trayhawk.exe [--tray] [--config <config.json>]\ntrayhawk.exe --demo";

/// A windowed exe started from a command line has no stdout: attach to the parent console first.
fn console_for(exe: Exe) {
    if exe == Exe::Gui && ffi::stdout_missing() {
        ffi::attach_parent_console();
    }
}

fn print(text: &str, to_stderr: bool) {
    // a closed pipe must not panic: the result is ignored
    if to_stderr {
        let mut e = std::io::stderr();
        let _ = e.write_all(text.as_bytes());
        let _ = e.flush();
    } else {
        let mut o = std::io::stdout();
        let _ = o.write_all(text.as_bytes());
        let _ = o.flush();
    }
}

/// `args` are the arguments without the exe name. Some(code) = done, exit with it; None = go on with the window.
/// The exit code is never 2: for some hook events Claude Code treats 2 as "block".
pub fn dispatch(args: &[String], exe: Exe) -> Option<i32> {
    match args.first().map(String::as_str) {
        // first of all: Claude Code runs this after every message, so no settings, scan or window before it
        Some("statusline") => Some(statusline::run(&args[1..])),
        // Claude Code hooks: always 0, nothing on stdout
        Some("hook") => Some(hooks::run(&args[1..])),
        // the messages written in the window: prints one only when it waits
        Some("message") => Some(crate::notes::run(&args[1..])),
        Some(cmd @ ("setup" | "undo" | "status")) => {
            console_for(exe);
            Some(match cmd {
                "setup" => setup::run_setup(&args[1..]),
                "undo" => setup::run_undo(&args[1..]),
                _ => setup::run_status(&args[1..]),
            })
        }
        Some("--version" | "-V") => {
            console_for(exe);
            print(&format!("{}\n", version_line()), false);
            Some(0)
        }
        Some("--help" | "-h" | "help") => {
            console_for(exe);
            print(HELP, false);
            Some(0)
        }
        _ if exe == Exe::Console => {
            print(HELP, true);
            Some(1)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn version_and_help_texts() {
        assert_eq!(version_line(), format!("trayhawk {}", env!("CARGO_PKG_VERSION")));
        assert!(HELP.starts_with(&format!("TrayHawk {}: ", env!("CARGO_PKG_VERSION"))));
        assert!(HELP.contains("statusline") && HELP.contains("--version"));
    }

    #[test]
    fn unknown_options_are_named() {
        let bad = |a: &[&str]| bad_option(&args(a), WINDOW_OPTIONS);
        assert_eq!(bad(&[]), None);
        assert_eq!(bad(&["--tray"]), None);
        assert_eq!(bad(&["--demo", "--lang", "en", "--config", "--odd name.json"]), None, "a value may look like anything");
        assert_eq!(bad(&["--dmeo"]).as_deref(), Some("Unknown option: --dmeo"));
        assert_eq!(bad(&["--demo", "en"]).as_deref(), Some("Unknown option: en"));
        assert_eq!(bad(&["--tray", "--config"]).as_deref(), Some("--config needs a value"));
        // the list is complete: every switch main.rs reads is in it, and nothing else
        let main = include_str!("main.rs");
        let code: String = main.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        let mut read: Vec<&str> = code.split('"').filter(|s| s.starts_with("--") && !s.contains(' ')).collect();
        read.sort();
        read.dedup();
        let mut listed: Vec<&str> = WINDOW_OPTIONS.iter().map(|(n, _)| *n).collect();
        listed.sort();
        assert_eq!(read, listed);
    }

    #[test]
    fn window_only_from_the_gui_exe() {
        assert_eq!(dispatch(&[], Exe::Gui), None);
        assert_eq!(dispatch(&args(&["--tray"]), Exe::Gui), None);
        assert_eq!(dispatch(&args(&["--snapshot", "x.bmp"]), Exe::Gui), None);
        assert_eq!(dispatch(&[], Exe::Console), Some(1));
        assert_eq!(dispatch(&args(&["--tray"]), Exe::Console), Some(1));
        assert_eq!(dispatch(&args(&["--version"]), Exe::Console), Some(0));
        assert_eq!(dispatch(&args(&["-h"]), Exe::Console), Some(0));
    }
}
