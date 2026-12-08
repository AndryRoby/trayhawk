# TrayHawk

A small native Windows tray app that shows all your Claude Code sessions and accounts live, step by step.

![TrayHawk showing three demo accounts, their sessions, the usage limits and the live timeline of one session](docs/demo.gif)

[Download](https://github.com/AndryRoby/trayhawk/releases/latest) · Windows 10 and 11 · MIT

## Why TrayHawk?

| You want ... | TrayHawk ... |
| --- | --- |
| All your accounts at once | lists every `.claude*` folder in your profile, `CLAUDE_CONFIG_DIR` and any folder you add, with every session newest first |
| To know when a session waits for you | shows an orange dot for "waiting for approval" and a blue dot for "waiting for your reply", plus one tray balloon per wait (needs the hooks, see below) |
| The 5-hour and 7-day limits without a token | takes them from the status line that Claude Code already runs; it never reads a token or calls a service |
| Tokens and cost | adds them up from the transcripts on disk, per session and per month, labeled "API-equivalent" on a subscription |
| A small native program | two exes (the 1.5 MB window app and a 0.6 MB console helper) written in Rust against the Win32 API, with no runtime, no browser engine and no third-party crates |
| No network | makes no network call at all, not even an update check |

## Features

- Every account and every session in one window, with a running marker for sessions that work right now.
- Several accounts: add one with a click, sign in once with `/login`, open Claude Code with it from TrayHawk, and drag
  the accounts into your own order.
- A live timeline of the selected session: prompt, commands, files read, written and edited, searches, web searches,
  agents and workflows it started, skills it loaded, thinking (shown as a step, never its content) and errors.
- Agents (sub-agents) of a session with their own steps.
- Waiting alerts: approval and reply states from Claude Code hooks, shown in the window and as a tray balloon.
- Usage limits (5 hours and 7 days, when each resets, how old the value is), logged to a CSV file if you want.
- Tokens and API-equivalent cost per session and per month, and the share of a monthly budget for API key accounts.
- Image thumbnails of images that Claude read, taken from the transcript.
- A real scrollbar for long sessions, mouse wheel, touchpad and keyboard.
- Search (Ctrl+F) across session titles and steps, with matching steps highlighted and F3 to jump between them.
- Tray icon, English and Slovak, light and dark, per-monitor DPI.
- Secret-looking strings in prompts and commands are masked before they are shown.

## Screenshots

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshot-dark.png">
  <img alt="The TrayHawk window with demo data: accounts and sessions on the left, the timeline of a session on the right" src="docs/screenshot-light.png">
</picture>

## Install

Download the zip from [Releases](https://github.com/AndryRoby/trayhawk/releases/latest), unpack it and run `trayhawk.exe`.

The exe is not code signed yet, so Windows SmartScreen may stop it once. Click "More info", then "Run anyway".

The zip also holds `trayhawk-cli.exe`, the console twin used for the status line, the hooks and the commands below. Keep
the two files together. A second start of `trayhawk.exe` only brings the running window to the front. There is no winget
package yet.

### Optional

- To check the download, compare `Get-FileHash` of the zip with the line in `SHA256SUMS` from the same release page.
- To build it yourself: install Rust with rustup and run `cargo build --release` (the toolchain pinned in
  `rust-toolchain.toml` is 1.93.0); both exes land in `target\release`. There are no third-party crates, see
  CONTRIBUTING.md.
- To start it with Windows, tick "Start with Windows" in Settings (it puts a shortcut to `trayhawk.exe --tray` into your
  Startup folder, `shell:startup`; no registry entry).

## Use

- Click the tray icon to show the window, click again to hide it.
- Right-click the tray icon for the menu: Show, Settings, Enable limits and alerts (one entry per account), Open config
  folder, Quit.
- In the window: Up and Down arrows, PgUp, PgDn, Home and End scroll; F5 reloads; Ctrl+, or the gear on the right of
  the TrayHawk title opens Settings.
- Right-click an account header for Open Claude Code, Open folder and Settings (Shift+F10 on the account of the
  selected session).
- Search: Ctrl+F opens the search field. The list keeps only sessions whose title or steps match (case and accents do
  not matter) and the timeline highlights matching steps. F3 or Enter jumps to the next match, Shift+F3 or Shift+Enter
  to the previous one (with no match in the selected session, to the next matching session). Esc closes the search and
  shows everything again. Ctrl+V pastes the first line of the clipboard.
- `trayhawk.exe --demo` shows made-up accounts and sessions and reads nothing of yours.
- `trayhawk.exe --tray` starts with no window, only the tray icon.

## Limits and waiting alerts

Claude Code hands its usage limits only to its own status line, and tells hooks when it waits for you. TrayHawk can set
both up for you. Nothing is changed until you agree.

**What changes.** In the `settings.json` of one account folder (for example `C:\Users\alice\.claude`) TrayHawk

- copies the file first to `settings.json.trayhawk-backup-<YYYYMMDD-HHMMSS>` in the same folder (a missing file is
  created instead, and Undo deletes it again);
- adds one hook entry to each of `Notification`, `PermissionRequest`, `UserPromptSubmit`, `Stop`, `StopFailure`,
  `SessionStart` and `SessionEnd`, after your own hooks:

  ```json
  { "type": "command", "command": "C:\\Users\\alice\\TrayHawk\\trayhawk-cli.exe", "args": ["hook", "--config-dir", "C:\\Users\\alice\\.claude"], "timeout": 5 }
  ```

- sets the status line to run TrayHawk (if you already have a status line, TrayHawk runs first and then yours with the
  same input, and your `padding` and other fields stay):

  ```json
  "statusLine": { "type": "command", "command": "C:/Users/alice/TrayHawk/trayhawk-cli.exe statusline --config-dir C:/Users/alice/.claude" }
  ```

  The same command runs in Git Bash and in PowerShell, so installing Git for Windows later does not break it: forward
  slashes, no quotes (a folder with a space is written with its 8.3 short name), and your own command, if any, goes
  after `--then-base64` in base64url.

Every other key, its order, the indentation and the line ends stay byte for byte the same. A file with comments or
trailing commas is refused. The change applies to new Claude Code sessions. The hook saves only the session id, the event
name, the notification type, the time and a sub-agent's id, takes about 10 ms (median 9.5 ms, p95 11.8 ms over 30 runs) and always exits
with 0, so it never blocks Claude Code.

**Turn it on.** Right-click the tray icon, open "Enable limits and alerts" and pick an account. TrayHawk shows the exact
list of changes and asks first. Or from a console, next to the exe:

```
trayhawk-cli setup --dir "%USERPROFILE%\.claude"          # prints the plan, changes nothing
trayhawk-cli setup --dir "%USERPROFILE%\.claude" --yes    # applies it
trayhawk-cli status --dir "%USERPROFILE%\.claude"         # on, off or partial
```

**Undo.** Pick the same account again in the tray menu (it shows a check mark while it is on), or run:

```
trayhawk-cli undo --dir "%USERPROFILE%\.claude" --yes
```

When `settings.json` has not changed since, the exact old bytes come back. When you edited it in the meantime, only
TrayHawk's entries are removed, your old status line returns and your edits stay. Backups are kept; delete them when you
like. Setting it up by hand and all the details are in [docs/limits.md](docs/limits.md).

## Settings

None are needed. "Settings" in the tray menu (or the gear on the right of the TrayHawk title, or Ctrl+, in the
window) opens the settings window:

- **Account folders**: create a new account with "Add account..." (see [Multiple accounts](#multiple-accounts)), or add
  an existing folder by pasting its path (Enter or Add) or with Browse; rename it, mark it Subscription or
  API (with a monthly budget in USD), turn its started and finished balloons on or off (Watch), open Claude Code with
  it, enable or undo its limits and alerts (the same consent as in the tray menu, see above), or remove it (×).
  Removing hides the folder from TrayHawk (`"hidden": true`); adding the same path again shows it again.
  Drag the grip (three lines) on the left of an account to set your own order, or select an account and press Alt+Up
  or Alt+Down; Esc cancels a drag. The first move switches to your own order, and "Reset to automatic" returns to the
  order by last activity (it also removes the `order` values you wrote by hand).
- **Language**: automatic (your Windows language), English or Slovak.
- **Appearance**: follow Windows, light or dark.
- **Notifications**: waiting, started and finished balloons.
- **Start with Windows**: a shortcut `TrayHawk.lnk` to `trayhawk.exe --tray` in your Startup folder, removed again
  when you untick it. TrayHawk never uses the registry for this.

Every change is saved at once into `%APPDATA%\TrayHawk\config.json` (or the file given with `--config`) and the main
window follows within a second. Only the changed setting changes: other fields, unknown fields and their order stay
(the file is written again in a uniform format), the previous file is kept as `config.json.bak`, the new one is
written to a temporary file and renamed over the old one, and a file that is not valid settings is never overwritten (the window shows the error instead). Every field, including
those the window does not show, is described in [docs/config.md](docs/config.md).

<picture>
  <img alt="The TrayHawk settings window with demo data while an account is being dragged to a new place" src="docs/screenshot-settings.png" width="520">
</picture>

## Multiple accounts

Claude Code keeps its settings, sessions and login in one configuration folder. To run several accounts side by side, the
Claude Code documentation points to the `CLAUDE_CONFIG_DIR` environment variable, which sends Claude Code to another
folder ([the variable in the documentation](https://code.claude.com/docs/en/env-vars)). TrayHawk makes that a click.

- **One folder per account.** Each account lives in its own folder, for example `C:\Users\alice\.claude` for the
  first one and `C:\Users\alice\.claude-work` for the second. TrayHawk lists every such folder.
- **Add account...** in Settings asks for a short name (letters, digits and hyphens, 1 to 30). It creates
  `%USERPROFILE%\.claude-<name>` if it does not exist, adds the account to `config.json` and opens a terminal with Claude
  Code for that folder.
- **Sign in once.** In that Claude Code, type `/login` and sign in with the other account. The login stays in that
  folder, so you do not have to log out and in again to switch. Until the first session, the account shows "No sessions
  yet".
- **Open with one click.** "Open Claude Code" on an account in Settings, or in the right-click menu on an account header
  in the window, starts a terminal with `CLAUDE_CONFIG_DIR` set to that account's folder (the default `.claude` runs
  without it).
- **TrayHawk never sees your password or token.** It only starts Claude Code; you sign in inside Claude Code. It does
  not open `.credentials.json`.

TrayHawk uses Windows Terminal (`wt.exe`) if it is installed, otherwise PowerShell, and looks for `claude` in your PATH.
If it is not found, TrayHawk shows a short hint and starts nothing; install Claude Code
([setup](https://code.claude.com/docs/en/setup)), restart TrayHawk and try again. Names and paths are checked before
anything is created. The folder reaches the terminal only as an environment variable or an escaped literal, never as
command text. If anything fails, nothing is written to `config.json`.

## Performance

TrayHawk is meant to sit in the tray all day. Measured on version 0.2.0, the release build that is in the zip (Intel
Core i7-10700F, Windows 11, `--demo` data, two runs, each 60 seconds after 15 seconds of settling):

| | hidden in the tray | window visible |
| --- | --- | --- |
| Private memory | 7.1 to 7.2 MB | 7.2 to 7.3 MB |
| CPU, share of one core | 0.08 to 0.26 % | 0.70 to 0.81 % |

One round of reading accounts, sessions and the open timeline takes about 0.5 ms, once per second (measured with
`--benchmark` on a made-up home folder with 24 sessions). `trayhawk.exe` is 1.50 MB (1,501,696 bytes) and
`trayhawk-cli.exe` 0.57 MB.
These are numbers for a light setup, not a promise. [docs/performance.md](docs/performance.md) shows how they were
measured and how to check them on your machine, including `trayhawk.exe --benchmark`.

## How it compares

By technology, using only what each project says in its own README (checked 8 December 2026); the Claude Code row comes from its
documentation. TrayHawk's memory is
measured above; the memory of the others was not measured and is not claimed.

| Technology | Examples | What their READMEs say |
| --- | --- | --- |
| Native Win32 (TrayHawk) | this project | Windows 10 and 11, no runtime, tray and window, all accounts and sessions with a step-by-step timeline |
| Native Windows, other | [SessionDeck](https://github.com/DigitalImmersiveBox/SessionDeck), [Claude-Code-Monitor](https://github.com/Helveg/Claude-Code-Monitor), [Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor) (CodeZeno) | tray, dashboard or taskbar widget with session states and 5-hour and 7-day limits; SessionDeck reads `%UserProfile%\.claude`; CodeZeno: a taskbar widget for usage limits and reset times, also for Codex and Cursor, available through winget |
| Tauri | [opcode](https://github.com/winfunc/opcode), [claude-sessions](https://github.com/Nicsilver/claude-sessions) | opcode: session management, agents and a cost dashboard; claude-sessions: Working and Needs you states in a tray badge |
| Terminal | [Claude-Code-Usage-Monitor](https://github.com/Maciek-roboblog/Claude-Code-Usage-Monitor), [ccusage](https://github.com/ryoppippi/ccusage) | text interface and reports for usage and cost; Claude-Code-Usage-Monitor: limits, no tray, can read several config folders; ccusage: 5-hour blocks and a status line hook |
| Built into Claude Code | `claude agents`, `/usage`, the status line, hooks | `claude agents` is an agent view in the terminal to monitor background sessions; limits reach the status line; TrayHawk builds on the status line and the hooks |
| Web | [claudecodeui](https://github.com/siteboon/claudecodeui) | browser interface that finds sessions in `~/.claude` |

If something here is out of date, please open an issue.

## Privacy

No network, no telemetry, no update check. TrayHawk reads the transcripts under your Claude Code folders read-only and
never reads `.credentials.json` or any token. Details of everything it reads and writes: [PRIVACY.md](PRIVACY.md).

## Limitations

- Windows 10 (version 1703 or newer) and Windows 11, x64 build only.
- Usage limits come only from interactive sessions through the status line (Pro, Max and Ultra plans), and only after the
  first reply of a session.
- Waiting states need the hooks turned on. Without them a session is only running or done.
- `settings.json` points to `trayhawk-cli.exe` in the folder you run TrayHawk from. Keep that folder in place (not in
  Downloads or Temp) after turning limits and alerts on; if you move it, turn them off and on again (the menu then shows
  the account as "partly on").
- When a path has a space and the drive has no 8.3 short names, the status line is written for the shell Claude Code uses
  at that moment. If you install or remove Git for Windows after turning limits on, turn them off and on again.
- The tray balloon is shown without an app identity, so on some systems it may not appear.
- The exe is not code signed yet.
- Prices are built in (checked 8 December 2026). A model released later shows its tokens without a price until a new TrayHawk version.

## FAQ

**Does it send anything out?** No. It has no network code. A link you click opens in your browser, which is the only
thing that leaves it.

**Does it read my token?** No. It never opens `.credentials.json`. It reads transcripts and the images they point to,
`settings.json` when you turn limits and alerts on or off, and `.claude.json` only if you use an `{email}` template in
the settings.

**Does it slow down Claude Code?** The hook takes about 10 ms and the status line only passes along what Claude Code gives
it. Neither waits for the window.

**How do I remove it all?** Undo for each account (tray menu or `trayhawk-cli undo`), then delete the program folder,
`%LOCALAPPDATA%\TrayHawk`, `%APPDATA%\TrayHawk` and `%TEMP%\TrayHawk`, and your startup shortcut if you made one.

**More than one account?** Yes, that is the point. Every `.claude*` folder is found, you can add more with "Add account..."
and put them in your own order. See [Multiple accounts](#multiple-accounts).

**Slovak?** Yes. The window follows your Windows language, or set `language` in the settings.

## License

MIT, see [LICENSE](LICENSE). See also [CHANGELOG.md](CHANGELOG.md), [CONTRIBUTING.md](CONTRIBUTING.md) and
[SECURITY.md](SECURITY.md).

Not affiliated with Anthropic. Claude and Claude Code are trademarks of Anthropic.

Made by ARLing s. r. o.
