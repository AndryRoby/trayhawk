# Settings

TrayHawk works without any settings of yours: it finds every Claude Code folder by itself and follows the language and the light
or dark theme of Windows. A settings file is only needed to rename accounts, mark API key accounts, set a monthly budget
or point to a limits CSV file.

## Where the file is

- `%APPDATA%\TrayHawk\config.json`, or the file you pass with `trayhawk.exe --config <file>`.
- The settings window (tray menu Settings, or Ctrl+, in the window) creates and changes it: one setting per change (the file is written again in a uniform format),
  keeping every other field, unknown fields and their order, with a backup `config.json.bak`. You can also edit the
  file by hand.
- The window notices when you save the file (within a second) and reloads it, no restart needed.
- At the first start of a new installation TrayHawk creates the file with one field, `"look": "classic"`. Where an earlier
  version ran, nothing is written and the look stays `calm`.
- A missing file means the defaults below. A file that is not valid JSON, or has a field of the wrong type, also means
  the defaults, and the window shows a line with the error and the file name at the top of the left column. Unknown
  fields are ignored. A UTF-8 byte order mark at the start is fine.
- In every path, `%NAME%` is replaced by the environment variable `NAME` (for example `%USERPROFILE%`) and `/` is the
  same as `\`. In JSON write a backslash twice: `"C:\\Users\\alice\\.claude-work"`.

## All fields

```json
{
  "language": "auto",
  "theme": "auto",
  "look": "classic",
  "accounts": [
    {
      "path": "%USERPROFILE%\\.claude-work",
      "name": "Work",
      "kind": "subscription",
      "monthly_budget_usd": null,
      "watch": true,
      "auto_select": true,
      "order": 0,
      "hidden": false,
      "limits_key": null
    }
  ],
  "extra_dirs": [],
  "default_name": "{folder}",
  "default_limits_key": "{name}",
  "title_pattern": null,
  "limits_csv": null,
  "show_costs": true,
  "show_account_cost": true,
  "account_order": "auto",
  "notifications": { "waiting": true, "started": true, "finished": true },
  "tray_icon": "logo",
  "tray_usage_account": null,
  "limits_detail": "compact",
  "limits_refresh_command": null,
  "app_messages_file": null
}
```

| Field | Type | Default | Meaning |
|---|---|---|---|
| `language` | `"auto"`, `"en"`, `"sk"` | `"auto"` | Language of the window. `auto` follows the Windows display language (Slovak for Slovak, English otherwise). |
| `theme` | `"auto"`, `"light"`, `"dark"` | `"auto"` | `auto` follows the Windows app mode. The switches `--light` and `--dark` win over this field. |
| `look` | `"calm"`, `"classic"`, `"bold"` | `"calm"` | How the windows, the menus and the tray icon are drawn, light or dark by `theme`. A name this version does not know means `calm`, the other fields still apply. The switch `--look` wins over this field. |
| `accounts` | array | `[]` | Settings of single folders, see below. A folder listed here that was not found by itself is added when it exists. |
| `extra_dirs` | array of paths | `[]` | More Claude Code folders to show, with default settings. |
| `default_name` | text | `"{folder}"` | Name template of accounts that have no `name`. |
| `default_limits_key` | text | `"{name}"` | Key template used to find an account in the limits CSV file. |
| `title_pattern` | text or `null` | `null` | How a session gets its title, see below. |
| `limits_csv` | path or object or `null` | `null` | A CSV file with usage limits, see [limits.md](limits.md). |
| `show_costs` | `true` or `false` | `true` | `false` shows no tokens and no prices and does not read the transcripts for them. |
| `show_account_cost` | `true` or `false` | `true` | `false` hides the line "API-equivalent: … this month" under a subscription account, so its header shows only the limits. Tokens and prices of sessions and the monthly sum of API accounts stay (they follow `show_costs`). With `false` TrayHawk also reads less after a start and needs less memory, see [performance.md](performance.md#after-a-start). |
| `account_order` | `"auto"` or `"manual"` | `"auto"` | How the accounts are ordered, see [Order of accounts](#order-of-accounts). Dragging an account in the settings sets `"manual"`. |
| `notifications` | object | all `true` | Tray balloons: `waiting` (a session waits for approval or for your reply; needs the hooks from [limits.md](limits.md)), `started` (a new session on a watched account), `finished` (a session on a watched account ended). A missing field is `true`. |
| `tray_icon` | `"logo"` or `"usage"` | `"logo"` | `usage` draws the week's percent of one account as the tray icon, yellow, orange, red or grey by the forecast (see [Usage tray icon](limits.md#usage-tray-icon)). A change shows within a second. |
| `tray_usage_account` | text or `null` | `null` | The account whose week the usage icon shows: its limits key, its name or its folder path, any case. `null`, an empty text or a name no account has: the subscription account with the highest week. The settings window offers each signed-in subscription once, see [limits.md](limits.md#usage-tray-icon). |
| `limits_detail` | `"compact"` or `"full"` | `"compact"` | What the header of a subscription account says under the week line. `compact`: one forecast sentence. `full`: the forecast with the pace it uses, the pace (24 h, 3 h, week average), the budget to the reset and the model weeks of the limits CSV. |
| `limits_refresh_command` | array of texts or `null` | `null` | Adds "Refresh limits now" to the tray menu, see [below](#limits_refresh_command). An empty array is the same as `null`. Not in the settings window. |
| `app_messages_file` | path or `null` | `null` | Messages to a session that is open in the Claude app are appended to this file, one line each: time, title and id of the session, the text. For a session that reads such a file itself. `null`: they come through the hook, see [messages.md](messages.md). Not in the settings window. |

### One account (`accounts[]`)

| Field | Type | Default | Meaning |
|---|---|---|---|
| `path` | path | required | The Claude Code folder (the one you would give to `CLAUDE_CONFIG_DIR`). |
| `name` | text or `null` | `null` | Name template. `null` uses `default_name`. |
| `kind` | `"subscription"` or `"api"` | `"subscription"` | `api` marks an account that pays per token: it shows the label "API billing" and a bar against the monthly budget, is never collapsed, and has no usage limits. A subscription shows its limits and the label "API-equivalent" next to the price. |
| `monthly_budget_usd` | number or `null` | `null` | Monthly budget in USD. The budget bar is drawn only when this is above 0 and this month's sum is known (`show_costs` on); 0 or below counts as no budget. |
| `watch` | `true` or `false` | `true` | `false` shows no balloon when a session of this account starts or finishes. |
| `auto_select` | `true` or `false` | `true` | `false` keeps the window from selecting a new session of this account by itself. |
| `order` | whole number | `0` | Accounts are sorted by this number, lowest first. With `account_order` `"auto"` the one with newer activity comes first on the same number; with `"manual"` an account without `order` goes last. Dragging in the settings writes it for you. |
| `auto_order` | whole number | none | Written by TrayHawk: your own `order` from before the first drag. Reset to automatic puts it back into `order` and removes it. It does not change the order by itself. |
| `hidden` | `true` or `false` | `false` | The account is not shown and not scanned. |
| `limits_key` | text or `null` | `null` | Key template for the limits CSV file. `null` uses `default_limits_key`. |

### Name and key templates

- `{folder}`: the name of the folder. `.claude` is "default", `.claude-work`, `.claude_work` and `.claude.work` are
  "work", any other folder gives its last path component.
- `{email}`: the part of the account e-mail before the `@`, read from `.claude.json`. The file is opened only when a
  template of the folder or a default template contains `{email}`; without an e-mail `{folder}` is used.
- `{name}`: the final name of the account (only in key templates).
- Any other text is copied as it is, for example `"{email} (work)"`.

## Which sessions and accounts show at once

- Every session that wrote something in the last 10 minutes always shows, however many there are. The others of an
  account show by 5: "Show 10", then "Show all (23)", and "Less" goes back.
- Folders signed in to the same account (the same e-mail when a template uses `{email}`, otherwise the same limits key)
  are one section with the sessions of all of them. An API key account is always its own section.
- Accounts without a session in the last 3 days stand behind one row at the bottom, "Accounts without sessions: 3". A
  signed-in subscription stays on top for 7 days, so that its limits are in view.

## Which folders are shown

1. Every folder in `%USERPROFILE%` whose name starts with `.claude` and that has a `projects` subfolder.
2. The folder in the environment variable `CLAUDE_CONFIG_DIR`, when it has a `projects` subfolder.
3. Every `extra_dirs` entry and every `accounts[].path` that exists.

The same folder written in two ways is shown once. Accounts that are signed in with the same e-mail share their usage
limits.

## Order of accounts

Accounts with a session in the last 7 days (and every API account) are on top; the others are collapsed at the
bottom. Within these two groups:

- **Automatic** (`"account_order": "auto"`, the default): by `order`, then the account with newer activity first.
- **Your own** (`"account_order": "manual"`): by `order` only, activity does not move anything. A folder without
  `order` (for example one found later) goes last.

In the settings, every account has a handle (≡) on its left. Drag it up or down: the other cards move aside and leave
an empty place where the account lands, Esc cancels. Without a mouse, click a card (or select one with Up and Down) and press Alt+Up or
Alt+Down. The first move saves your own order at once: every account in the settings gets `order` 10, 20, 30… in the
order you see, and `"account_order": "manual"` is written (with the backup `config.json.bak`, as every change). The
main window takes it within a second. Hidden accounts keep what they had. Before that first move writes the new
numbers, an `order` you wrote by hand (for example `"order": 100` to keep an account last) is copied to `auto_order`
of the same account; later moves do not change `auto_order`.

**Reset to automatic** (shown next to Add account… only with your own order) removes `account_order`, gives every
account back the `order` kept in `auto_order` (an account without it loses `order`) and removes `auto_order`. Your
hand-written numbers from before the first move apply again, then the order by last activity.

## `title_pattern`

By default a session is titled with the first 60 characters of your first message. Some people start every session with
the same sentence that names a task file. `title_pattern` turns that into the title:

```json
"title_pattern": "Open the brief {file}"
```

- The text before `{file}` is searched, exactly (upper and lower case count), anywhere in the first message. Without
  `{file}` the whole text is the search text.
- The word after it (up to the first space, without quotes, brackets, commas and one final dot) is taken as a path. Its
  last component without the extension is the title, with anything that looks like a key or token hidden.
- When the text is not found, the first 60 characters of the message are used.

## `limits_refresh_command`

TrayHawk has no network and never reads a token, so it cannot fetch the limits by itself. When you have your own
program that reads them and writes your limits CSV ([limits.md](limits.md), option 2), TrayHawk can start it for you:

```json
"limits_refresh_command": ["C:\\Program Files\\nodejs\\node.exe", "C:\\tools\\read-limits.mjs", "--now"]
```

- The first item is the program, the others are its arguments, each one passed as it is (spaces, quotes and `&` or `|`
  inside an argument stay part of it). Nothing runs through a shell.
- The program is a `.exe` or `.com` file: a full path that exists, or a bare name found in a folder of your `PATH`
  (`"node"` finds `node.exe`). Every other file is refused, also as a full path: a `.bat` or `.cmd` would run in
  `cmd.exe`, and `.js`, `.ps1` and the like are not programs. A file name that ends in a dot or a space (`run.bat.`) is
  refused too, because Windows would drop those characters and open `run.bat`. A relative path is refused as well. To
  run a script, give its interpreter as the program and the script as an argument, as in the example above.
- `%NAME%` is **not** expanded here (unlike the paths in this file), so a literal `%PATH%` reaches the program as it is;
  write full paths.
- "Refresh limits now" in the tray menu starts it without a window, in TrayHawk's working folder and environment. Only
  one runs at a time (the item is grayed meanwhile, and the week line in the window says "refreshing…"). It runs in a
  Windows job object: after 60 seconds it is ended together with everything it started. When Windows cannot give
  that job object, or cannot put the program into it, the program does not run and the error says so.
- A network path is refused, like a relative path: `\\server\share\…`, `//server/share/…`, any mix of the two slashes, and a
  drive letter that is a mapped network drive.
- Exit code 0: TrayHawk reads the limits CSV again at once. Anything else (not found, refused, exit code, time limit) shows
  "Refreshing the limits failed: …" in a balloon and on top of the account list until the next refresh.
- Not available in `--demo`, and not in the settings window.

## Examples

Two accounts, one of them paid per token with a budget:

```json
{
  "accounts": [
    { "path": "%USERPROFILE%\\.claude", "name": "Personal" },
    { "path": "%USERPROFILE%\\.claude-billing", "name": "API", "kind": "api", "monthly_budget_usd": 50 }
  ]
}
```

A folder outside your profile, no balloons for it, listed last:

```json
{
  "accounts": [
    { "path": "D:\\work\\claude-home", "name": "Work PC", "watch": false, "order": 100 }
  ]
}
```
