# Changelog

All notable changes to this project are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Ideas for later (no promise)

- A winget package.
- Code signing of the executables.
- A cache for the cost scan, so that a start does not read the whole month again.

## [0.3.2] - 2026-12-27

TrayHawk needs far less CPU and memory with a lot of real data. Nothing changes in your settings.

Measured on real data (73 GB of transcripts, 73 sessions in the last 3 days, several of them at work), both
versions side by side for 330 seconds. CPU is the share of one core, memory is private memory.

| | 0.3.1 | 0.3.2 | 0.3.2, `show_account_cost`: `false` |
| --- | --- | --- | --- |
| In the tray, window never opened | 8.7%, 137 MB | 0.6%, 27 MB | 0.7%, 13 MB |
| Window visible | 10.5%, 144 MB | 1.9%, 39 MB | 1.8%, 25 MB |

### Fixed

- CPU: every two seconds TrayHawk opened every agent transcript of the last hour only to ask when it last changed, and it listed all
  project folders every second. Now Windows reports which files change (`ReadDirectoryChangesW`) and only those are read. The
  project folders and the agents of recent sessions are still listed once a minute as a safety net.
- The window is drawn again only when something in it changes, not whenever a running session writes a line.
- Memory: the open session kept room for everything it had read once, up to 24 MB for each transcript. A counted request takes 30
  bytes instead of at least 41 bytes in two places, and a session that rested for a day keeps only its sum.
- With `show_account_cost` set to `false`, the transcripts that only the hidden monthly sum of a subscription account needed are
  not read any more. After a start that was 18.8 GB instead of 44.7 GB here.
- The tokens of an agent that went on for more than an hour while its session rested could be missing until the session went on.
- The duration of a running session and of a wait changes on time instead of up to a minute later.

### Changed

- The tokens of a session that goes on in a project without a change in the last hour show within about 5 seconds instead of up to a
  minute.
- `trayhawk.exe` is 1.98 MB (1,975,296 bytes, in 0.3.1 1,816,576).
- The README and [docs/performance.md](https://github.com/AndryRoby/trayhawk/blob/main/docs/performance.md) give numbers measured on
  real data. The numbers of 0.3.1 came from the small demo data and did not show what real data costs.

## [0.3.1] - 2026-12-25

Version 0.3.0 was never released on its own; its changes are part of this version. Coming from 0.2.0, your
`config.json`, your order of accounts and the limits and alerts you turned on stay as they are.

### Added

- Usage pace and forecast under the week of a subscription account: "reaches 100% on ..., ... before reset" or "lasts until
  reset (~...%)" at the pace of the last 24 hours (without it the week average, then the 3-hour pace), in bold and in the
  colour of the limit. "pace not known yet" with too few readings.
- `limits_detail`: `compact` (default, that one sentence) or `full` (also the pace over 24 hours, 3 hours and the week, the
  budget per hour that uses exactly 100% by the reset, and the weeks of single models).
- `tray_icon`: `logo` (default) or `usage`, the week's percent of one account as the tray icon: green, orange (85% or more,
  or runs out before the reset), red (95% or more, or used up) or grey (no reading, after the reset, or older than 2
  hours). `tray_usage_account` picks the account; without it the highest week.
- The tray tooltip lists the subscription accounts with their percent, pace and forecast when any of them is known, as many
  whole lines as fit in 127 characters.
- `limits_refresh_command`: "Refresh limits now" in the tray menu runs your own program (an array of arguments, no shell, no
  window, at most 60 seconds, one at a time, in a job object that ends everything it started), then reads the limits CSV
  again. Only a `.exe` or `.com` file on this PC runs.
- History of readings: every row of the limits CSV, and the window's own record of the status line readings in
  `%LOCALAPPDATA%\TrayHawk\limits\history-<fingerprint>.csv` (at most 8 days).
- Model weeks from the limits CSV: the window value `seven_day:<model>`, also through the `windows` mapping.
- Settings window: a Usage limits part with the tray icon, whose week it shows and the week details.
- Prices of Claude Opus 5.6 and Claude Sonnet 5.6. The whole price table was checked again on 25 December 2026.
- `TRAYHAWK_THEN_SECONDS`, 1 to 600: another time limit for your own status line command (without it 10 seconds).
- An Uninstall section in the README, step by step.

### Changed

- Closing the window (X or Alt+F4) hides it and TrayHawk stays in the tray, so the waiting alerts and the history for the
  forecast go on. Before, it quit without a word. Quit is in the right-click menu of the tray icon.
- `trayhawk.exe` with an option it does not know says so and ends. Before, a mistyped `--demo` opened the window with your
  real sessions. `trayhawk-cli setup`, `undo` and `status` refuse unknown options too.
- The number and bar of a subscription week turn orange from 85% or when the week runs out before the reset, and red from
  95% or when it is used up (before: orange from 75%, red from 90%). The "5 h" line under the week turns orange from 85%
  and red from 95% (before: 75% and 90%). API key budgets keep orange from 75% and red from 90%.
- A reading older than 2 hours is grey: number, bar and forecast (before: the text under the bar turned faint after 6 hours
  and the number kept its colour).
- The week line says how long until the reset: "week · resets Wed 9 Dec 23:00 (in 1 d 7 h)".
- The C runtime is linked into both exes, so they do not need `VCRUNTIME140.dll` (the Visual C++ Redistributable).
  `trayhawk.exe` is now 1.82 MB (1,816,576 bytes, in 0.2.0 1,501,696) and `trayhawk-cli.exe` 0.67 MB (671,744 bytes, in 0.2.0
  572,416).
- The `--demo` data has a week of readings, so it shows a pace and a forecast.
- The README is shorter and shows more. The details moved to [docs/limits.md](https://github.com/AndryRoby/trayhawk/blob/main/docs/limits.md).

### Fixed

- A setting that could not be saved says so where you are on the page. The message was only under the title, out of view
  when the settings were scrolled down.
- The Slovak hint for limits that are off fits into the column.
- `--benchmark` prints decimal MB and kB, as the documents say.
- In a narrow window an image in the timeline is scaled down as a whole instead of being cut off on the right.
- Without any account folder the left column says so.
- PRIVACY.md and the README said that limits can be appended to a CSV file. TrayHawk only reads that file. PRIVACY.md also
  names the Windows accent colour, which is read from the registry.
- The performance numbers were measured again on the exe that is in the zip.

## [0.2.0] - 2026-12-08

Version 0.1.1 was never released on its own; its changes are part of this version.

### Added

- Your own order of accounts: drag the grip (three lines) on the left of an account in Settings, or press Alt+Up or
  Alt+Down on the selected account. Esc cancels a drag. While you drag, the other cards move aside and open the place
  where the account will land (a 140 ms animation, none when Windows animations are off). The first move switches to
  `"account_order": "manual"` and keeps any `order` you wrote by hand in `auto_order`; "Reset to automatic" puts
  those numbers back and returns to the order by last activity.
- The settings window does not overwrite a `config.json` that was changed outside TrayHawk since it was read: it reads
  the file again, saves nothing and says so.
- "Add account..." in Settings: asks for a short name (letters, digits and hyphens, 1 to 30), creates
  `%USERPROFILE%\.claude-<name>` if it does not exist, adds the account to `config.json` and opens a terminal with
  Claude Code for that folder, where you type `/login` once. TrayHawk never sees your password or token.
- "Open Claude Code" on every account in Settings and in a new right-click menu on an account header in the window
  (with "Open folder" and "Settings..."). It starts Windows Terminal if it is installed, otherwise PowerShell, with
  `CLAUDE_CONFIG_DIR` set to that account's folder (the default `.claude` runs without it). If `claude` is not found
  in PATH, a short hint is shown and nothing is started.
- An account that is in `config.json` but has no sessions yet shows "No sessions yet. Open Claude Code and type /login."
- A gear button on the right of the TrayHawk title opens Settings from the window (as the tray menu and Ctrl+,), with
  a hover highlight, a hand cursor and the tooltip "Settings (Ctrl+,)".
- Setting `show_account_cost` (default `true`): `false` hides the line "API-equivalent: ... this month" under a
  subscription account. Tokens and prices of sessions stay.
- Setting `account_order` (`"auto"` or `"manual"`), see [docs/config.md](docs/config.md).

### Changed

- API key accounts show this month's sum on the right of the account name ("124.79 USD"), coloured like the budget
  bar, with the caption "of 190 USD this month" under the bar.
- Subscription accounts show the 7-day share on the right without the "7d" prefix and one bar. The caption reads
  "week · resets Thu 10 Dec 12:00 · measured 13 min ago", and a second line "5 h · 23.5% · resets 22:15" appears
  when the 5-hour window is known; the "5 h" line is drawn in the limit colour from 75 %.
- One English date format in the whole window: "Sat 5 Dec 17:57" (last seen and resets alike).
- The settings window scrolls when the accounts do not fit.

### Fixed

- Within the last three days, accounts are ordered by their last session with a message from you. A transcript from the last three days without a
  message from you (for example a periodic `/usage` check) no longer moves its account up the list, even while it
  runs; the session itself still shows as running.
- Clicking the gear no longer shows its tooltip over the settings window a moment later.
- A monthly budget of 0 or below counts as no budget: no "of 0 USD" caption and no empty bar.
- A change of `show_costs` or `show_account_cost` in `config.json` shows within a second, not within a minute.
- A reset at 11:59:59 reads "12:00", not "11:59".
- The tooltip of the gear is drawn above the search field.
- `docs/limits.md` quotes the real text shown when limits are off, and the budget bar is described as it works.
- "Add account..." checks that `config.json` can be saved before it creates the folder or opens a terminal, and the
  new account's `order` is based on `config.json` as it is at that moment, not on the copy Settings read earlier.
- "Open Claude Code" refuses an account folder that is not a full path or that contains a control character, in
  Windows Terminal and in PowerShell alike, and "Add folder" in Settings refuses a relative path. The terminal gets
  `NoDefaultCurrentDirectoryInExePath=1`, so `cmd.exe` never runs a `claude` from the working folder.
- An idle account in the collapsed list has the same right-click menu as an active one, and a header scrolled under
  the title no longer answers a right click on the title.
- The performance numbers and the exe size in the README and in `docs/performance.md` were measured again on this
  version.

## [0.1.0] - 2026-12-08

First public release.

### Added

- A native Win32 window and a tray icon with a live view of all your Claude Code accounts and sessions.
- A step-by-step timeline of a session, including agents (sub-agents) and workflows, with image thumbnails.
- A settings window (tray menu Settings or Ctrl+,): account folders (add by path or Browse, rename, kind, budget,
  watch, enable or undo limits and alerts, remove), language, appearance, notifications and Start with Windows (a
  shortcut in the Startup folder, no registry). Changes are saved at once into `config.json`, keeping unknown fields
  and their order, with a backup `config.json.bak` and an atomic replace.
- Search with Ctrl+F across session titles and steps: the list is filtered, matching steps are highlighted, F3 and
  Shift+F3 jump to the next and previous match, Esc closes the search.
- Usage limits (5 hours and 7 days) from the status line, with an optional CSV log.
- Waiting states ("waiting for approval", "waiting for your reply") from Claude Code hooks, with a tray balloon.
- Turning limits and alerts on and off for an account from the tray menu or with `trayhawk-cli setup`, `undo` and
  `status`, with a backup of `settings.json` and an Undo that restores the old bytes when nothing else changed.
- API-equivalent cost and tokens computed from local transcripts, with a compiled-in price table.
- `trayhawk-cli.exe`, the console twin for the status line, the hooks and the commands above.
- `--demo` mode with made-up accounts and sessions, and `--benchmark` to time one round of reading.
- English and Slovak, light and dark, per-monitor DPI.
- Masking of secret-looking strings. No network access.

[0.3.2]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.3.2
[0.3.1]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.3.1
[0.2.0]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.2.0
[0.1.0]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.1.0
