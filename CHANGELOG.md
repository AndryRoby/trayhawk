# Changelog

All notable changes to this project are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Ideas for later (no promise)

- A winget package.
- Code signing of the executables.
- A cache for the cost scan.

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

[0.1.0]: https://github.com/AndryRoby/trayhawk/releases/tag/v0.1.0
