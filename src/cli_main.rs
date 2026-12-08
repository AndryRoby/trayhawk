// trayhawk-cli.exe: the console twin of trayhawk.exe for Claude Code and scripts (statusline, --version, --help).
// It never opens a window. PowerShell waits for a console exe and keeps its exit code; for a windowed exe it does not.
//
// usage: trayhawk-cli statusline [--then "<command>"] [--then-shell auto|cmd|bash|powershell]
//        trayhawk-cli --version | --help

fn main() {
    // lossy: an argument that is not valid Unicode must not abort the status line
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    std::process::exit(trayhawk::cli::dispatch(&args, trayhawk::cli::Exe::Console).unwrap_or(1));
}
