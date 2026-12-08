# Changelog

All notable changes to this project are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Ideas for later (no promise)

- A winget package.
- Code signing of the executables.
- A cache for the cost scan.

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

[0.2.0]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.2.0
[0.1.0]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.1.0
