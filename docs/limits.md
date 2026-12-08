# Usage limits

TrayHawk can show the usage limits of your Claude subscription (Pro, Max and Ultra plans) next to each account:

- the **7-day** share on the right of the account name and as the bar under it;
- a line "week · resets Thu 10 Dec 12:00 · measured 13 min ago" (a value older than 6 hours is drawn faint);
- when the **5-hour** window is known, a second line "5 h · 23.5% · resets 22:15";
- a window whose reset time has passed says "after reset" instead of an old share.

TrayHawk never reads credentials or tokens and never calls any server. It only learns your limits from what Claude Code
already hands to its own status line, or from a CSV file you keep yourself. Without either, the account shows
"Limits off. Turn them on in the tray menu: Enable limits and alerts". API key accounts (`"kind": "api"` in `config.json`) have no usage
limit and show their monthly budget instead.

## Option 1: the status line (recommended)

Claude Code runs a [status line command](https://code.claude.com/docs/en/statusline) after each reply and passes it a
JSON document on stdin. For subscription accounts that document contains `rate_limits` with `five_hour` and `seven_day`
(`used_percentage` from 0 to 100 and `resets_at` in Unix seconds), after the first reply of a session.

`trayhawk-cli.exe statusline` reads that JSON, keeps the limits for the window and prints a short line such as
`Opus | 5h 23.5% | 7d 36.4%`. (`trayhawk.exe statusline` works too, but Windows PowerShell does not wait for a windowed
program, so use the console `trayhawk-cli.exe` that sits next to it.)

### Turn it on with one command

`trayhawk-cli.exe setup` adds the status line and the hooks for the waiting state (below) to the `settings.json` of one
account folder. It only prints what it would change until you add `--yes`:

```
trayhawk-cli setup --dir "%USERPROFILE%\.claude"          # shows the plan, changes nothing
trayhawk-cli setup --dir "%USERPROFILE%\.claude" --yes    # applies it
trayhawk-cli status --dir "%USERPROFILE%\.claude"         # on, off or partial
trayhawk-cli undo --dir "%USERPROFILE%\.claude" --yes     # puts the file back
```

What `setup --yes` does:

- It copies `settings.json` to `settings.json.trayhawk-backup-<YYYYMMDD-HHMMSS>` in the same folder first (a missing
  file is created instead, and Undo deletes it again).
- It adds one entry for each of `Notification`, `PermissionRequest`, `UserPromptSubmit`, `Stop`, `StopFailure`,
  `SessionStart` and `SessionEnd` under `"hooks"`. Your own hooks stay first; ours runs
  `trayhawk-cli.exe hook --config-dir <folder>` with a 5 second timeout.
- It sets `"statusLine"`. When you already have a status line command, TrayHawk runs first and then your command with the
  same input (`--then-base64`, see below); `padding` and every other field of your `statusLine` stay as they were.
- Every other key, its order, the indentation, the line ends and a byte order mark stay byte for byte the same: the file
  is edited as text, not rewritten. A file with comments or trailing commas is refused; change it by hand then.
- The status line command is written so that Git Bash and PowerShell both run it unchanged, because Claude Code uses Git
  Bash when it is installed and PowerShell otherwise, and that can change later:
  `C:/path/trayhawk-cli.exe statusline --config-dir C:/Users/you/.claude --then-shell bash --then-base64 <your command>`.
  The paths have forward slashes and no quotes; a folder with a space or a character like `'`, `&` or `(` is written with
  its 8.3 short name (`C:/PROGRA~1/...`). Your own command goes in base64url (letters, digits, `-` and `_`), so neither
  shell changes it, and `--then-shell` keeps the shell it was written for. Only when a path has such a character and
  the drive has no 8.3 names, the command is quoted for the shell Claude Code uses now (`--shell bash` or
  `--shell powershell` overrides the guess); `status` then says `partial` when Claude Code would use the other shell.
  If you install or remove Git for Windows after turning limits on, turn them off and on again.
- It takes effect in new Claude Code sessions.

`undo --yes` restores the exact old bytes when `settings.json` did not change since. When you edited it in the meantime,
it removes only TrayHawk's hook entries and puts your old status line back, and keeps your edits. The backups stay; you
can delete them. A note of each change is kept in `%LOCALAPPDATA%\TrayHawk\setup\<fingerprint>.json`.

`status` says `partial` when only some of TrayHawk's entries are there (for example you removed one hook in `/hooks`),
when they point to an old location of `trayhawk-cli.exe`, or when the status line was written for the other shell. The
menu then shows the account as "partly on" and offers Undo, which removes the rest. Turning it on again from the console
(`trayhawk-cli setup`) in that state completes the entries, and a later Undo still returns the file from before the first setup when nothing else changed.

Known limitation: TrayHawk compares `settings.json` with the plan right before it writes, but the compare and the
rename are not one atomic step. If Claude Code (or you) saves `settings.json` in that same moment, that save can be
lost. The backup made just before always holds the earlier content. A file larger than 4 MB is refused. The commands
point to `trayhawk-cli.exe` in the folder TrayHawk runs from: do not move that folder while it is on, or turn it off and
on again after moving it.

### Turn it on by hand

Add this to the `settings.json` of each Claude Code account (`%USERPROFILE%\.claude\settings.json`, or the
`settings.json` in the folder you use as `CLAUDE_CONFIG_DIR`). Use forward slashes in the path: Claude Code runs the
command through Git Bash when it is installed, and Git Bash drops backslashes.

```json
{
  "statusLine": {
    "type": "command",
    "command": "C:/path/to/trayhawk-cli.exe statusline",
    "padding": 0
  }
}
```

`--config-dir <folder>` names the account folder explicitly; without it, TrayHawk uses `CLAUDE_CONFIG_DIR` or
`%USERPROFILE%\.claude`.

Every account gets its own file, so one TrayHawk window shows the limits of all your accounts.

### Keep your own status line

If you already have a status line command, let TrayHawk run it after it has read the JSON. Your command gets the same
stdin, and its output and exit code are passed through unchanged:

```json
"command": "C:/path/to/trayhawk-cli.exe statusline --then \"~/.claude/statusline.sh\""
```

`--then-base64 <base64 of the UTF-8 command>` is the same as `--then` and needs no quoting in either shell. Setup writes
base64url without padding (only letters, digits, `-` and `_`, so Git Bash does not take it for a path); standard base64
with `+`, `/` and `=` is read too.

`--then-shell` picks how your command is started:

| Value | Runs |
|---|---|
| `auto` (default) | `bash.exe -c "<command>"` when TrayHawk was started from Git Bash (`MSYSTEM` is set) and `bash.exe` is found (`CLAUDE_CODE_GIT_BASH_PATH`, `PATH`, `%ProgramFiles%\Git\bin`), otherwise `cmd /C "<command>"` |
| `bash` | `bash.exe -c "<command>"` (falls back to `cmd` when no Git Bash is found) |
| `cmd` | `cmd /D /S /C "<command>"` |
| `powershell` | `powershell -NoProfile -NonInteractive -Command "<command>"` |

Your command gets 10 seconds. If it cannot start or takes longer, it is stopped and TrayHawk prints its own short line,
so a broken command never leaves your status line empty. If Claude Code cancels the status line (a newer update came in),
your command is stopped together with TrayHawk.

### Where the data goes

- `%LOCALAPPDATA%\TrayHawk\limits\<fingerprint>.json`, one file per Claude Code folder. The fingerprint is FNV-1a 64 of
  the normalized folder path (absolute, backslashes, no trailing backslash, lower case) as 16 hex digits. The folder is
  `CLAUDE_CONFIG_DIR` when it is set, otherwise `%USERPROFILE%\.claude`.
- `%LOCALAPPDATA%\TrayHawk\statusline-error.txt`: the last error, if any (a bad input, a folder that cannot be written).
- Set `TRAYHAWK_DATA_DIR` to use another data folder (tests do this).
- The status line and the hooks never write into a `.claude*` folder. Only setup and undo change `settings.json` there, after you agree (see above).

File format (version 1):

```json
{
  "version": 1,
  "config_dir": "C:\\Users\\alice\\.claude",
  "written_at": 1795012345,
  "session_id": "abc123",
  "model_id": "claude-opus-5-5",
  "model_name": "Opus",
  "session_cost_usd": 0.01234,
  "five_hour": { "used_percentage": 23.5, "resets_at": 1795020000, "updated_at": 1795012345 },
  "seven_day": { "used_percentage": 36.4, "resets_at": 1795400000, "updated_at": 1795012345 }
}
```

A window that is missing from the input (an API key, the start of a session, a window that has just reset) is kept from
the previous file with its old `updated_at`. The file is replaced atomically.

### Troubleshooting

- **The account still says "Limits off".** The file appears after the first reply in a session that runs with the new
  setting. Check `statusline-error.txt` in the data folder.
- **"No limits reported yet".** The status line runs, but Claude Code sent no `rate_limits`: the account uses an API key,
  or no reply has arrived yet in the session.
- **PowerShell without Git Bash.** Windows PowerShell does not wait for a windowed program like `trayhawk.exe`: the
  status line text still arrives, but the exit code is lost. Use `trayhawk-cli.exe`.

## Waiting for you: hooks

With [hooks](https://code.claude.com/docs/en/hooks) TrayHawk also shows when a session waits for you: an orange dot and
"waiting for approval" when Claude asks for a permission, a blue dot and "waiting for your reply" when it is idle or asks
a question. A tray balloon tells you once per wait (turn it off with `"notifications": {"waiting": false}` in
[config.md](config.md)). Without hooks a session is only running or done.

`trayhawk-cli setup` (above) adds the hooks. By hand, add this to `settings.json` for each of `Notification` (with the
matcher), `PermissionRequest`, `UserPromptSubmit`, `Stop`, `StopFailure`, `SessionStart` and `SessionEnd` (without a
matcher):

```json
"hooks": {
  "Notification": [
    {
      "matcher": "permission_prompt|idle_prompt|elicitation_dialog|elicitation_url_dialog|agent_needs_input",
      "hooks": [
        { "type": "command", "command": "C:\\path\\to\\trayhawk-cli.exe", "args": ["hook", "--config-dir", "C:\\Users\\alice\\.claude"], "timeout": 5 }
      ]
    }
  ],
  "PermissionRequest": [
    { "hooks": [ { "type": "command", "command": "C:\\path\\to\\trayhawk-cli.exe", "args": ["hook", "--config-dir", "C:\\Users\\alice\\.claude"], "timeout": 5 } ] }
  ]
}
```

`trayhawk-cli hook` reads the hook input and appends one line to `%LOCALAPPDATA%\TrayHawk\events\<fingerprint>.jsonl`:
the session id, the event name, the notification type, the time and, for an event from a sub-agent, its `agent_id`,
nothing else (no message, prompt, tool input or path). It prints nothing, always exits with 0 and takes about 10 ms, so it never blocks or slows Claude Code. A
file above 256 KB is renamed to `<fingerprint>.jsonl.1`. Errors go to `hook-error.txt` in the data folder.

```json
{"v":1,"time_ms":1796669980000,"session_id":"4f9c2a1e-…","hook_event_name":"Notification","notification_type":"permission_prompt"}
```

A wait ends with the next prompt, stop or session start, when the session's transcript is written again (you approved
or answered), or after 24 hours.

## Option 2: a CSV file

If you track limits some other way, point `limits_csv` in `config.json` to a CSV file and append rows to it:

```
time,account,window,percent,resets_at,source
2026-11-18T14:22:07+02:00,work,seven_day,61.4,2026-11-21T08:30:00+02:00,log
2026-11-18T09:05:51+02:00,work,five_hour,27.5,2026-11-18T12:00:00+02:00,log
```

- Comma separated, no quotes: a field must not contain a comma or a quote. The first line is the header. Columns can be in any order and other columns are ignored.
- Required: `account`, `window` (`five_hour` or `seven_day`, other values are ignored), `percent` (with a decimal point).
  Optional: `time` (when the value was measured) and `resets_at`, both ISO 8601 with `Z` or `+HH:MM`, or Unix seconds.
- The file is a log: for each account and window the last row wins. Bad rows are skipped. Of a file larger than 1 MiB
  only the last 1 MiB is read.
- `account` is compared with the account's limits key (any case). The key is `limits_key` of the account in
  `config.json`, otherwise `default_limits_key` (by default the account name).
- When both the status line and the CSV have a value for the same window, the newer one (by `updated_at` and `time`)
  wins.

Other column names or window values can be mapped:

```json
"limits_csv": {
  "path": "%USERPROFILE%\\limits.csv",
  "columns": { "time": "t", "account": "acct", "window": "win", "percent": "pct", "resets_at": "rst" },
  "windows": { "week": "seven_day", "5h": "five_hour" }
}
```

## Sharing limits between folders

Limits belong to the signed-in Claude account, not to the folder. When two folders are signed in with the same e-mail and
only one has limit data, the other shows the same values. The e-mail is read from `.claude.json` only when a name or key
template in `config.json` uses `{email}`.
