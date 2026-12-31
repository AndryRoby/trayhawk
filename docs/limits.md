# Usage limits

TrayHawk can show the usage limits of your Claude subscription next to each account:

- the **7-day** share on the right of the account name and as the bar under it;
- a line "week · resets Thu 10 Dec 12:00 (in 2 d 3 h) · measured 13 min ago";
- the [forecast](#pace-and-forecast) in bold under it;
- when the **5-hour** window is known, a line "5 h · 23.5% · resets 22:15";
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
.\trayhawk-cli setup --dir "$env:USERPROFILE\.claude"          # shows the plan, changes nothing
.\trayhawk-cli setup --dir "$env:USERPROFILE\.claude" --yes    # applies it
.\trayhawk-cli status --dir "$env:USERPROFILE\.claude"         # on, off or partial
.\trayhawk-cli undo --dir "$env:USERPROFILE\.claude" --yes     # puts the file back
```

In Command Prompt write `trayhawk-cli` without `.\`, `%USERPROFILE%` instead of `$env:USERPROFILE`, and leave out the notes after `#`.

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
lost. The backup made just before always holds the earlier content. A file larger than 4 MiB is refused. The commands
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

Your command gets 10 seconds (or `TRAYHAWK_THEN_SECONDS`, see below). If it cannot start or takes longer, it is stopped
and TrayHawk prints its own short line, so a broken command never leaves your status line empty. If Claude Code cancels the status line (a newer update came in),
your command is stopped together with TrayHawk.

### Where the data goes

- `%LOCALAPPDATA%\TrayHawk\limits\<fingerprint>.json`, one file per Claude Code folder. The fingerprint is FNV-1a 64 of
  the normalized folder path (absolute, backslashes, no trailing backslash, lower case) as 16 hex digits. The folder is
  `CLAUDE_CONFIG_DIR` when it is set, otherwise `%USERPROFILE%\.claude`.
- `%LOCALAPPDATA%\TrayHawk\limits\history-<fingerprint>.csv`, written by the TrayHawk window (never by the status line):
  the readings of that file over time, for the pace and forecast (see [History](#history-of-the-readings)).
- `%LOCALAPPDATA%\TrayHawk\statusline-error.txt`: the last error, if any (a bad input, a folder that cannot be written).
- Set `TRAYHAWK_DATA_DIR` to use another data folder (tests do this). `TRAYHAWK_THEN_SECONDS`, 1 to 600, is another time
  limit for your own status line command.
- The status line and the hooks never write into a `.claude*` folder. Only setup and undo change `settings.json` there, after you agree (see above).

File format (version 1):

```json
{
  "version": 1,
  "config_dir": "C:\\Users\\alice\\.claude",
  "written_at": 1795012345,
  "session_id": "abc123",
  "model_id": "claude-opus-5-6",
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
nothing else (no message, prompt, tool input or path). It prints nothing and always exits with 0, so it never blocks Claude Code. A
file above 256 KiB is renamed to `<fingerprint>.jsonl.1`. Errors go to `hook-error.txt` in the data folder.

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

- Comma separated, no quotes: a field must not contain a comma or a quote. Quotes are not removed (`"work"` does not
  match the account `work`), and a comma inside a value shifts the columns of that row. The first line is the header. Columns can be in any order and other columns are ignored.
- Required: `account`, `window` (`five_hour`, `seven_day` or `seven_day:<model>`, other values are ignored), `percent`
  (with a decimal point).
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
  "windows": { "week": "seven_day", "5h": "five_hour", "week-fable": "seven_day:Fable" }
}
```

**Model windows.** Some plans have a separate weekly limit for one model. Claude Code does not hand it to the status
line, so it can only come from the CSV: a window `seven_day:<model>` (directly in the file, or mapped as above). The model
name is 1 to 40 letters, digits, spaces, dots, hyphens or underscores. A model window always lasts a week. With
`"limits_detail": "full"` the header shows it as "week Fable 0%" while it has not reset.

## Pace and forecast

- **Pace** in percentage points per hour (pp/h): over the last 24 hours, over the last 3 hours, and the week average
  since the week started (its reset minus 7 days, counted from 0%). The 3-hour pace is the line through all readings of
  these hours (least squares) and needs readings at least 30 minutes apart, the 24-hour pace at least 3 hours apart, the
  average 30 minutes since the start of the week. With too few readings the header says "pace not known yet".
- **Forecast** at the pace of the last 3 hours, when there are at least three readings in them. So an account that rested
  for days and then works shows what happens now. Without fresh readings it uses the 24-hour pace, then the week average;
  `"full"` says which one. Example: "reaches 100% on Wed 9 Dec 19:48, 3 h 12 min before reset", or "lasts until reset
  (~97%)".
- **Budget to the reset**: how many points per hour you can still use so that exactly 100% is used when it resets.
- **Model weeks** such as "week Fable 0%", when your limits CSV has them (see [Model windows](#option-2-a-csv-file)).

`"limits_detail": "compact"` (the default) shows the forecast as one sentence. `"full"` names the pace it uses
("forecast: at the pace of the last 3 h ...") and adds a line each for the pace, the budget and the model weeks. The
first account also explains the unit: "pp/h = percentage points per hour".

The forecast is written in bold: orange when the week runs out before the reset, red from 95% and when it is used up,
in the normal text colour when it lasts. An old reading (see below) makes it grey and thin again.

## Usage tray icon

`"tray_icon": "usage"` (or "Week in %" in Settings) replaces the logo with the week's percent of one account in Bold
Bahnschrift (Segoe UI where Bahnschrift is missing), at the size the tray of your screen asks for. The number is the one
in the window without its decimal: 88.9% shows 88. The colour follows the table [below](#colours). Without a reading and
after the reset it shows a dash. `tray_usage_account` picks the account by its limits key, name or folder path; without
it the account with the highest week is shown.

"Number shows" in Settings and the tooltip list each subscription once. A folder with only an API key, or without a
sign-in and without a known week, is left out, and a new folder appears by itself once you sign in there. Folders with
the same e-mail (known when a template uses `{email}`), otherwise with the same limits key, count as one account. When
two accounts have the same name, the part of the e-mail before the `@` is shown instead, then the whole address, then
the folder.

The tooltip of the icon, also of the logo, lists the subscription accounts with their week, pace and forecast. Windows
allows 127 characters, so a long tooltip leaves out details first, shortens a very long account name with "…", and says
with "…" on its own line that more accounts follow. "TrayHawk: 2 waiting" stands on top when sessions wait.

## Refresh limits now

TrayHawk has no network and never reads a token, so it cannot fetch the limits by itself. If you have your own program
that reads them and writes your limits CSV, put it into `limits_refresh_command`. The tray menu then offers "Refresh
limits now". It runs the program without a shell and without a window for at most 60 seconds, then reads the CSV again.
Meanwhile "refreshing…" stands in the accent colour where the age of the reading was. A failure shows in a balloon and on
top of the account list. The rules for the program are in [config.md](config.md#limits_refresh_command).

## History of the readings

The pace, the forecast and the usage tray icon need more than the last reading. TrayHawk takes the readings from two
places and merges them per account:

- **Every row of the limits CSV** (the part that is read, see above), with its `time`. A row without `time` gives no
  history, only the current value.
- **Its own history of the status line.** The window (never `trayhawk-cli statusline`, which runs after every reply and
  stays a quick read and rename) appends each new reading of `limits\<fingerprint>.json` to
  `limits\history-<fingerprint>.csv` in the data folder:

  ```
  time,window,percent,resets_at
  1796660000,seven_day,40.1,1796943600
  1796667200,five_hour,23.5,1796677800
  ```

  Unix seconds, the window name as in the CSV, the percent with a decimal point, the reset (empty when unknown). Rows
  older than 8 days are dropped on every write; the same percent and reset is stored again only after 10 minutes. The
  file is read again right before each write and replaced through a temporary file, so two TrayHawk windows do not mix
  their lines. When TrayHawk does not run, nothing is recorded; the week average and the CSV cover the gap.

Only readings of the current window count (the same reset within 30 minutes). The start of a week (its reset minus 7
days) counts as 0%, so the week average is known after one reading. A drop of the share by more than half a point
starts over from the drop, also in a CSV without `resets_at`.

**Age of a reading.** When the reading is older than **2 hours**, its number and bar in the window and the usage tray
icon turn grey, and the forecast loses its colour: the number should not look current. The number stays, and the window
says how old it is ("measured 3 h 20 min ago"). A new reading (a reply in Claude Code, your CSV reader, or "Refresh limits
now") brings the colour back.

## Colours

A subscription account has one colour scale everywhere: the number and the bar of the week in the window, the forecast
sentence and the usage tray icon. The colour belongs to the number as it is written: 94.96 is shown as 95.0%, so it is red.

| Colour | When |
|---|---|
| Red | 95% or more, or the limit is used up |
| Orange | 85% or more, or at the current pace the week runs out before its reset |
| Yellow | otherwise (the number in the window has the colour of the text) |
| Grey | the reading is older than 2 hours; the icon also without a reading and after the reset (a dash) |

The number and bar of a week at 92% that lasts until the reset are orange, not red, and its forecast sentence keeps the
text colour. Red and grey also have a sign next to the name of the account. In the Bold look orange is an inverted card
(yellow on dark, dark on yellow), and so is its tray icon. The 5 h line under the week uses the same thresholds, 85% and 95% (it has no forecast of its own). When the week is
not known, the 5 h share is the number on the right and is coloured by these thresholds too.

The monthly budget of an **API key account** keeps its own scale: orange from 75% and red from 90% of the budget you
set in `monthly_budget_usd`.

## Sharing limits between folders

Limits belong to the signed-in Claude account, not to the folder. When two folders are signed in with the same e-mail and
only one has limit data, the other shows the same values. The e-mail is read from `.claude.json` only when a name or key
template in `config.json` uses `{email}`.

## Known limitations of messages and Send now

These are about [messages to a session](messages.md), not about usage limits:

- The number of agents next to Send now can be too high: an agent that was stopped still counts for up to 30 minutes after
  its last step.
- "Waits for the next step" means the session's own next step: while only its agents work, their steps do not take the
  message, so it can wait longer than the line suggests.
- When a session could not be started again after Send now, its header can still say "running" for a short while, although the
  line under the message already says that it stands still.
