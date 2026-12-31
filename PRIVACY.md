# Privacy

TrayHawk runs on your PC and talks to nobody. This page lists everything it reads and writes.

## No network

TrayHawk has no network code. It makes no request, sends no telemetry and does not check for updates. The only thing
that leaves the program is a link you click (for example in the documentation), which opens in your default browser.
It never talks to an Anthropic service and never reads a token: `.credentials.json` is not opened. TrayHawk only looks
whether that file exists, to leave folders without a sign-in out of the tray tooltip and of "Number shows".

## What it reads

- **Session transcripts**, read-only: `<account folder>\projects\**\*.jsonl` under each Claude Code folder it watches
  (`.claude*` in your profile, `CLAUDE_CONFIG_DIR`, folders you add). This is where the sessions, timelines, tokens and
  costs come from. Windows tells TrayHawk the names of the files that change in these account folders, so that it opens
  only the transcripts that did change; names of other files are dropped at once.
- **Images** that the transcripts point to, for thumbnails. Images on a network share and images inside a `.secrets`
  folder are never read.
- **`.claude.json`** only when you use an `{email}` template in the settings (in `name`, `limits_key`,
  `default_name` or `default_limits_key`; a default template covers every subscription folder); only the e-mail address
  is kept from it.
- **`settings.json`** of an account folder only when you turn the limits and alerts or the messages on, undo them or ask for their
  status, and while a message waits: whether the account has the hook (then also `.claude\settings.json` and
  `.claude\settings.local.json` of the folder the session works in).
- **`<account folder>\sessions\*.json`** and the command line of the process named there, for the session you have open: whether it runs, and whether
  a script, a terminal or an app holds it. To hand over a message, TrayHawk also reads the command lines of all running
  `claude*` processes and the `sessions` files for other sessions that have a message waiting, to see whether
  another process already runs the session; all of this stays on your PC.
- **The environment of one `claude -p` process**, only when you press Send now. It goes straight into the process that continues the
  session and is neither kept nor shown. The command lines of the shells that session started are read then too (for PowerShell
  the command stands in the environment of its shell), to find the step that is stopped.
- **The Windows light or dark mode** of the apps and of the taskbar from the registry, read-only. At a start
  without a settings file sometimes also the list of tray icons Windows 11 remembers (`Control Panel\NotifyIconSettings`), only to see
  whether TrayHawk ran here before; nothing of it is kept.
- **Your limits CSV**, read-only, when you set `limits_csv`.
- **`%APPDATA%\TrayHawk\config.json`**, your own settings file (see [docs/config.md](docs/config.md)).
- **What Claude Code hands to the status line and the hooks** (the usage limits; the hook input, of which only the fields
  named below are kept).

## What it writes

- **`%LOCALAPPDATA%\TrayHawk\limits`**: one small file per account with the usage limits that the status line command
  received (see [docs/limits.md](docs/limits.md)).
  The window adds `history-<fingerprint>.csv` there: the time, window, percent and reset of each status line reading
  (no session, prompt or path), at most 8 days back, for the pace and forecast.
- **`%LOCALAPPDATA%\TrayHawk\events`**: one line per hook event with only the session id, the event name, the
  notification type, the time and, for an event from a sub-agent, its `agent_id` (a short identifier of the sub-agent).
  No message, prompt, tool input or path is stored. Events TrayHawk does not use are not written. A file above 256 KiB
  is renamed to `.jsonl.1`, replacing an older one.
- **`%USERPROFILE%\.trayhawk\messages`**: only when you write to a session: your messages, when they were read, and which session
  they belong to; after Send now also what the continued session printed and the options it
  was started with, and until the session has read it which commands were stopped. Options can hold secrets: a key written into
  `--mcp-config` or `--settings` on the command line stands in the file `<number>.options` as it was given there. Deleted after 30 days. They are handed to Claude Code on this computer (by its hook, or by starting
  `claude --resume` for a finished session), which then works with them like with anything else you type there.
- **The file of `app_messages_file`**, only when you set it in `config.json`: your messages to sessions that are open in the
  Claude app, with the time, the title and the id of the session. TrayHawk only appends to it and never deletes it.
- **`%LOCALAPPDATA%\TrayHawk\sums.bin`**: only with costs switched on: the counted tokens and amounts, with the paths of the
  transcripts and how far each was counted. Nothing of what was said. You can delete it; the next start counts again.
- **`%LOCALAPPDATA%\TrayHawk\setup`**: a note of each change made to a `settings.json` so that Undo can reverse it.
- **Error notes** in `%LOCALAPPDATA%\TrayHawk` (for example `hook-error.txt`) when the status line or a hook fails. A note can contain
  the path of a file, which may include your Windows user name. Notes stay on your PC.
- **`%TEMP%\TrayHawk\images`**: when you click a thumbnail whose image exists only inside the transcript, a copy is saved
  here so that your image viewer can open it. Copies older than 7 days are deleted at the next start.
- **`%TEMP%\TrayHawk\demo-<number>`**: the made-up data of `--demo`, removed when the demo ends (after a crash, by a
  later start of the demo).
- **`settings.json` and `settings.json.trayhawk-backup-<time>`** in an account folder, only after you agreed (tray menu
  or `trayhawk-cli setup --yes`) and only to add or remove TrayHawk's own entries. This is the only place where
  TrayHawk writes into a Claude Code folder.
- **`%USERPROFILE%\.claude-<name>`**: an empty folder, created only when you use "Add account..." in the settings window
  and give a name. TrayHawk writes nothing into it; Claude Code does, when you sign in there. A folder TrayHawk created
  is removed again if starting the terminal fails.
- **`%APPDATA%\TrayHawk\config.json`** (or the file given with `--config`) only when you change something in the
  settings window or pick a look in the tray menu, and once at the first start of a new installation (the look it starts with). Only the changed setting changes (other fields and their order stay); the file is written again in a uniform format. The previous file is copied to `config.json.bak` next to it first,
  the new text goes to a temporary file `config.json.tmp-<number>` that is renamed over the old file. A file that is not
  valid settings is never overwritten. The folder is created only by that first change or when you click "Open config
  folder" in the tray menu (the "Open config.json" button in the settings window only opens a file that already
  exists). In `--demo` the settings window saves nothing.
- **`TrayHawk.lnk`** in your Startup folder (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup`) only when you
  tick "Start with Windows" in the settings window, and deleted when you untick it. It points to `trayhawk.exe --tray`.
  TrayHawk does not write to the registry.

## Masking

Secret-looking strings (API keys and tokens of well-known shapes, and long unbroken random strings) in prompts, commands
and file names are replaced by dots before they are shown in the window.

## Thinking

The content of Claude's thinking is never shown. The timeline only shows that a thinking step happened.

## Starting other programs

TrayHawk starts only what you ask for: a message to a finished session starts `claude -p --resume`, **Send now** ends the process of
the open session and the step it was at, and starts the session again the same way (see [docs/messages.md](docs/messages.md)); a clicked link opens in your browser, a clicked thumbnail opens in your image
viewer, and the status line runs the command you gave with `--then` or `--then-base64`, if any. "Refresh limits now"
in the tray menu runs the program of `limits_refresh_command` from your settings, only when you set it and click it
(without a shell and a window, ended after 60 seconds). "Add account..." and
"Open Claude Code" start a terminal (Windows Terminal, otherwise PowerShell) that runs `claude` with `CLAUDE_CONFIG_DIR`
set to the account's folder. You sign in inside Claude Code; TrayHawk does not see your password or token and never
opens `.credentials.json`.

## Questions

Open an issue on the project page. To report a security problem, see [SECURITY.md](SECURITY.md).
