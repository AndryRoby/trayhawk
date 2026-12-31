# TrayHawk

See which Claude Code session is waiting for you, and whether this week's limit will last until it resets.

A small native Windows tray app that shows all your Claude Code sessions and accounts live, step by step. It makes no
network calls and never reads a token. Windows 10 and 11, x64, MIT license.

**[Download the latest release](https://github.com/AndryRoby/trayhawk/releases/latest)** ·
[Turn on alerts and limits](#turn-on-alerts-and-limits) · [Uninstall](#uninstall)

![A session of the personal account starts waiting for approval, its week reaches 100% before the reset, then the same window in the other looks](docs/demo.gif)

<table>
<tr>
<td><img src="docs/look-calm.png" alt="Calm: a quiet window with thin yellow bars"></td>
<td><img src="docs/look-classic.png" alt="Classic: a yellow header with an engraved hawk and large numbers"></td>
<td><img src="docs/look-bold.png" alt="Bold: a dark window with yellow numbers, the account that runs out is a yellow card"></td>
</tr>
<tr><td align="center"><b>Calm</b></td><td align="center"><b>Classic</b></td><td align="center"><b>Bold</b></td></tr>
</table>

Three looks, each light and dark. Switch them in Settings or in the tray menu.

All pictures show made-up demo data. `trayhawk.exe --demo` shows the same data on your PC and reads nothing of yours. To end
it, right-click its tray icon and pick **Quit**.

> **Like it?** TrayHawk is free and open source. If it saves you some time, you can [buy us a coffee on Ko-fi](https://ko-fi.com/arling).

## New in 0.7.0: Send now

Write to a Claude Code session that a script started with `claude -p`, press **Send now**, and it goes on with your message
instead of finishing its step first.

- **The click stops** the step that is running with everything that step started (a build, a test), the answer being written, and
  all agents that work for the session, also those of a workflow. The line above the button names the step and the agents before you click.
- **It does not stop** what the session had started in the background before, or anything the session did not start.
- Claude is told which commands were stopped. A stopped command may have done a part of its work.

<img src="docs/message.png" width="500" alt="A message among the steps: Follow the Windows setting by default, please. Under it: waits for the next step, Send now: stops the running step and the agents at work (2), and the buttons Send now and Cancel. Below them the line Write to this session">

Sessions open in a terminal, in the Claude app or in another program cannot be interrupted this way. How it works, step by step:
[docs/messages.md](docs/messages.md).

## What you see

**A session waits for you.** "Waiting for approval" in orange, or "waiting for your reply" in blue, under the session (a
filled label in Classic and Bold), and one tray balloon per wait. Needs the hooks, which you [turn on once per account](#turn-on-alerts-and-limits).

<img src="docs/waiting.png" width="560" alt="Session list: Migrate the photo library to the new folder layout, with the orange label waiting for approval">

**Will the week last?** Under each subscription account: how much of the week is used, when it resets and a forecast.
It turns orange when the week runs out before the reset at your current pace.

<img src="docs/forecast.png" width="560" alt="Account header: 88.0%, week resets Wed 9 Dec 2:00, reaches 100% on Tue 8 Dec 12:01, 13 h 59 min before reset, in orange">

**The number in the tray.** If you like, the week's percent of one account replaces the logo, in the colour of the
forecast.

<img src="docs/tray-icons.png" width="560" alt="Tray icons on a dark and a light taskbar: 41 on yellow, 88 on orange, 97 on red, 63 on grey">

**Every step, live.** The prompt, commands, files read and edited, searches, agents and their own steps, images and
errors of the session you select.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshot-dark.png">
  <img alt="The TrayHawk window: accounts and sessions on the left, the timeline of one session on the right" src="docs/screenshot-light.png">
</picture>

**Write to a session.** Click the quiet line under the steps, write a sentence and press Enter: a working session takes it after
its next step, a finished one is woken with it, and [Send now](#new-in-070-send-now) (Ctrl+Enter) does not wait for the step. The
line under the message says when it comes, and **Cancel** takes it back. Working sessions take messages through a hook that
you [turn on once per account](docs/messages.md).

Also in the window:

- every `.claude*` folder in your profile, `CLAUDE_CONFIG_DIR` and any folder you add, with the sessions of the last 3 days;
- tokens and cost per session and per month, labeled "API-equivalent" on a subscription, and a monthly budget for API key accounts;
- search: start typing the name of a session of the last 7 days, or a word from the steps of the last 3 days;
- English and Slovak, light and dark, sharp on every display scale;
- strings that look like keys or tokens are masked before they are shown.

## Install

1. Download the zip from [Releases](https://github.com/AndryRoby/trayhawk/releases/latest) and unpack it into a folder that will stay, for example `C:\Users\alice\TrayHawk`.
2. Run `trayhawk.exe`. The exe is not code signed, so Windows SmartScreen may stop it once: click "More info", then "Run anyway".

Your sessions show right away. Their tokens and prices follow once the transcripts have been read (a few minutes with many
gigabytes). Keep `trayhawk-cli.exe` next to `trayhawk.exe`: it is the console twin for the status
line, the hooks and the commands below. No other runtime is needed.

Closing the window does not quit TrayHawk: it stays in the tray, so the alerts keep coming. **Quit** is in the right-click
menu of the tray icon. Windows 11 may keep a new icon behind the small arrow next to the clock, drag it out to see it.

- **Check the download:** compare `Get-FileHash` of the zip with the line in `SHA256SUMS` from the same release page.
- **Start with Windows:** tick it in Settings.
- **Update:** right-click the tray icon, pick **Quit**, unpack the new zip over the old files in the same folder and start it
  again. Your settings, your order of accounts and the alerts and limits you turned on stay.
- **Build it yourself:** `cargo build --release` with the toolchain pinned in `rust-toolchain.toml`. There are no third-party
  crates, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Turn on alerts and limits

Claude Code tells only its own hooks when it waits for you, and hands the usage limits only to its own status line.
TrayHawk can add itself to both. Nothing changes until you agree.

Right-click the tray icon, open **Enable limits and alerts** and pick an account. TrayHawk shows the exact list of
changes and asks first. Or use PowerShell in the folder with the exe:

```
.\trayhawk-cli setup --dir "$env:USERPROFILE\.claude"          # prints the plan, changes nothing
.\trayhawk-cli setup --dir "$env:USERPROFILE\.claude" --yes    # applies it
.\trayhawk-cli status --dir "$env:USERPROFILE\.claude"         # on, off or partial
.\trayhawk-cli undo --dir "$env:USERPROFILE\.claude" --yes     # puts the file back
```

In Command Prompt write `trayhawk-cli` without `.\`, `%USERPROFILE%` instead of `$env:USERPROFILE`, and leave out the notes after `#`.

What changes in the `settings.json` of that account folder:

- a backup `settings.json.trayhawk-backup-<YYYYMMDD-HHMMSS>` is made in the same folder first (a missing file is created);
- one hook entry is added after your own hooks for each of `Notification`, `PermissionRequest`, `UserPromptSubmit`,
  `Stop`, `StopFailure`, `SessionStart` and `SessionEnd`;
- the status line runs TrayHawk, and then your own status line command with the same input, if you have one.

Everything else in the file stays byte for byte the same. It takes effect in new Claude Code sessions, and the limits
appear after the first reply. The hook keeps only the session id, the event name, the notification type, the time and a
sub-agent's id, and always exits with 0, so it never blocks Claude Code.

**Undo:** pick the same account again in the tray menu. When `settings.json` has not changed since, the exact old bytes
come back; when you edited it, only TrayHawk's entries are removed and your edits stay. All the details, and how to set
it up by hand, are in [docs/limits.md](docs/limits.md).

## Limits and forecast

- **Forecast:** "reaches 100% on Tue 8 Dec 12:01, 13 h 59 min before reset" or "lasts until reset (~75%)", at the pace of the
  last 3 hours. With too few fresh readings it uses the last 24 hours, then the week average (Full says which one), or
  says "pace not known yet".
- **Week details** in Settings: Compact shows that one sentence. Full also shows the pace in percentage points per hour,
  how fast you can go to use exactly 100% by the reset, and the weeks of single models.
- **Tray icon** in Settings: the logo, or the week's percent of the account with the highest week or of one you pick.
- **Tooltip** of the tray icon: the subscription accounts with their week, pace and forecast, as many as fit into the 127
  characters Windows allows.

| Colour | When |
| --- | --- |
| Red | 95% or more, or used up |
| Orange | 85% or more, or it runs out before the reset at this pace |
| Yellow | otherwise |
| Grey | the reading is older than 2 hours |

In the Bold look an account that would be orange is an inverted card, yellow on dark and dark on yellow.

How the pace is worked out, limits from your own CSV file and "Refresh limits now" are in [docs/limits.md](docs/limits.md#pace-and-forecast).

## Use

| | |
| --- | --- |
| Click the tray icon | show the window, click again to hide it |
| Close the window (X or Alt+F4) | hide it, TrayHawk keeps running in the tray |
| Right-click the tray icon | Show, Settings, Look, Enable limits and alerts, Messages to working sessions, Open config folder, **Quit** |
| Right-click an account header | Open Claude Code, Open folder, Settings |
| Type, or Ctrl+F | search by name and in the steps; Up and Down walk through the sessions |
| F3 or Shift+F3 | the next or previous matching step |
| Enter | write to the open session, Enter again sends |
| Ctrl+Enter | send now: interrupt the session for the message |
| Esc | close the search, then hide the window |
| Up, Down, PgUp, PgDn, Home, End | scroll the timeline |
| F5 | reload |
| Ctrl+, or the gear | Settings |
| `trayhawk.exe --tray` | start with only the tray icon |

## Settings

None are needed. The settings window renames accounts, puts them in your own order (drag them), marks API key accounts with
a monthly budget, and sets the language, light or dark, the look, notifications, the tray icon and the week details. Every change is
saved at once into `%APPDATA%\TrayHawk\config.json`. Every field is described in [docs/config.md](docs/config.md).

<img alt="The settings window while the account API key is dragged to a new place" src="docs/screenshot-settings.png" width="560">

## Several accounts

Claude Code keeps its settings, sessions and login in one folder, and the environment variable
[`CLAUDE_CONFIG_DIR`](https://code.claude.com/docs/en/env-vars) sends it to another one. TrayHawk makes that a click:

1. **Add account...** in Settings asks for a short name, creates `%USERPROFILE%\.claude-<name>` and opens a terminal with
   Claude Code for that folder.
2. Type `/login` there once. The login stays in that folder. TrayHawk never sees your password or token.
3. **Open Claude Code** on the account, in Settings or in the right-click menu on its header, starts Claude Code with it
   next time.

TrayHawk uses Windows Terminal if it is installed, otherwise PowerShell, and needs `claude` in your PATH.

## Performance

Measured on real data on 27 December 2026: about 15,000 transcripts (73 GB) and 73 sessions in the last 3
days, several of them at work. Both versions ran side by side for 330 seconds. CPU is the share of one core, memory is private memory.

| | 0.3.1 | 0.3.2 | 0.3.2 without the monthly sum |
| --- | --- | --- | --- |
| In the tray, window never opened | 8.7%, 137 MB | 0.6%, 27 MB | 0.7%, 13 MB |
| Window visible | 10.5%, 144 MB | 1.9%, 39 MB | 1.8%, 25 MB |

The last column is with `show_account_cost` set to `false` in [the settings file](docs/config.md). When you close the window, the
memory stays about as high as with the window visible.

After each start, and when a new month begins, TrayHawk reads the transcripts of the month to count tokens and prices. For 45 GB that
took two and a half minutes of one core. `trayhawk.exe` is 2.9 MB (2.0 MB before the looks came) and `trayhawk-cli.exe` 0.7 MB.
Side by side on the demo data 0.4.0 needs as much memory as 0.3.3 (10.5 and 10.4 MB of private memory). How it was measured, and how to
check it on your PC, is in [docs/performance.md](docs/performance.md).

## Privacy

No network, no telemetry, no update check. TrayHawk reads the transcripts in your Claude Code folders and never opens
`.credentials.json`. A link you click opens in your browser. Everything it reads and writes is listed in
[PRIVACY.md](PRIVACY.md).

## Uninstall

1. If you turned on alerts and limits: right-click the tray icon, open **Enable limits and alerts** and pick each account with a check
   mark to undo it. The same for **Messages to working sessions**. Do this first, because it needs `trayhawk-cli.exe`. Then restart the Claude Code sessions that are still open.
2. If you ticked "Start with Windows": untick it in Settings. (It is the shortcut `TrayHawk.lnk` in the folder that `shell:startup` opens.)
3. Right-click the tray icon and pick **Quit**.
4. Delete the folder you unpacked, and these four:
   - `%APPDATA%\TrayHawk` (your settings)
   - `%LOCALAPPDATA%\TrayHawk` (limits, hook events, undo notes)
   - `%TEMP%\TrayHawk` (images you opened, demo data)
   - `%USERPROFILE%\.trayhawk` (messages you wrote to sessions)

There is no installer and TrayHawk writes nothing to the registry (without a settings file it only looks there whether an earlier version ran here). Two things stay on purpose: the backups
`settings.json.trayhawk-backup-*` in your Claude Code folders, which you can delete, and the account folders
`.claude-<name>`, which hold your Claude Code login and sessions.

## Limitations

- Windows 10 (version 1703 or newer) and Windows 11, x64 only.
- Limits come from the status line of interactive sessions on a subscription, after the first reply. Without TrayHawk
  running, no history is recorded for the pace.
- Without the hooks a session is only running or done.
- Send now works for sessions started with `claude -p`. A session in a terminal, in the Claude app or in another program cannot be
  interrupted from outside. Three smaller ones are in [docs/limits.md](docs/limits.md#known-limitations-of-messages-and-send-now).
- The timeline keeps at most about the last 100,000 steps of a session.
- `settings.json` points to `trayhawk-cli.exe` in the folder TrayHawk runs from. If you move that folder, the account shows as
  "partly on": undo it and turn it on again.
- The tray balloon is shown without an app identity, so on some systems it may not appear.
- Prices are built in (checked 25 December 2026). A model released later shows its tokens without a price until a new version.

## License

MIT, see [LICENSE](LICENSE). See also [CHANGELOG.md](CHANGELOG.md), [CONTRIBUTING.md](CONTRIBUTING.md) and
[SECURITY.md](SECURITY.md).

The hawk is redrawn from the plate "Goshawk and Stanley Hawk" (1832) in John James Audubon's The Birds of America, a work in
the public domain, after the scan of the National Gallery of Art in Washington.

Not affiliated with Anthropic. Claude and Claude Code are trademarks of Anthropic.

Made by [ARLing s. r. o.](https://arling.sk) Our other small tools for Windows:
[dimlark](https://github.com/AndryRoby/dimlark) dims every external monitor from the tray, and
[yieldwren](https://github.com/AndryRoby/yieldwren) keeps the PC quick while AI agents and builds run.
