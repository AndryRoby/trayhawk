# Settings

TrayHawk works without any settings: it finds every Claude Code folder by itself and follows the language and the light
or dark theme of Windows. A settings file is only needed to rename accounts, mark API key accounts, set a monthly budget
or point to a limits CSV file.

## Where the file is

- `%APPDATA%\TrayHawk\config.json`, or the file you pass with `trayhawk.exe --config <file>`.
- The settings window (tray menu Settings, or Ctrl+, in the window) creates and changes it: one setting per change (the file is written again in a uniform format),
  keeping every other field, unknown fields and their order, with a backup `config.json.bak`. You can also edit the
  file by hand.
- The window notices when you save the file (within a second) and reloads it, no restart needed.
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
  "notifications": { "waiting": true, "started": true, "finished": true }
}
```

| Field | Type | Default | Meaning |
|---|---|---|---|
| `language` | `"auto"`, `"en"`, `"sk"` | `"auto"` | Language of the window. `auto` follows the Windows display language (Slovak for Slovak, English otherwise). |
| `theme` | `"auto"`, `"light"`, `"dark"` | `"auto"` | `auto` follows the Windows app mode. The switches `--light` and `--dark` win over this field. |
| `accounts` | array | `[]` | Settings of single folders, see below. A folder listed here that was not found by itself is added when it exists. |
| `extra_dirs` | array of paths | `[]` | More Claude Code folders to show, with default settings. |
| `default_name` | text | `"{folder}"` | Name template of accounts that have no `name`. |
| `default_limits_key` | text | `"{name}"` | Key template used to find an account in the limits CSV file. |
| `title_pattern` | text or `null` | `null` | How a session gets its title, see below. |
| `limits_csv` | path or object or `null` | `null` | A CSV file with usage limits, see [limits.md](limits.md). |
| `show_costs` | `true` or `false` | `true` | `false` shows no tokens and no prices and does not read the month of transcripts for them. |
| `notifications` | object | all `true` | Tray balloons: `waiting` (a session waits for approval or for your reply; needs the hooks from [limits.md](limits.md)), `started` (a new session on a watched account), `finished` (a session on a watched account ended). A missing field is `true`. |

### One account (`accounts[]`)

| Field | Type | Default | Meaning |
|---|---|---|---|
| `path` | path | required | The Claude Code folder (the one you would give to `CLAUDE_CONFIG_DIR`). |
| `name` | text or `null` | `null` | Name template. `null` uses `default_name`. |
| `kind` | `"subscription"` or `"api"` | `"subscription"` | `api` marks an account that pays per token: it shows the label "API billing" and a bar against the monthly budget, is never collapsed, and has no usage limits. A subscription shows its limits and the label "API-equivalent" next to the price. |
| `monthly_budget_usd` | number or `null` | `null` | Monthly budget in USD. The budget bar is drawn only when this is above 0. |
| `watch` | `true` or `false` | `true` | `false` shows no balloon when a session of this account starts or finishes. |
| `auto_select` | `true` or `false` | `true` | `false` keeps the window from selecting a new session of this account by itself. |
| `order` | whole number | `0` | Accounts are sorted by this number, lowest first; with the same number the one with newer activity comes first. |
| `hidden` | `true` or `false` | `false` | The account is not shown and not scanned. |
| `limits_key` | text or `null` | `null` | Key template for the limits CSV file. `null` uses `default_limits_key`. |

### Name and key templates

- `{folder}`: the name of the folder. `.claude` is "default", `.claude-work`, `.claude_work` and `.claude.work` are
  "work", any other folder gives its last path component.
- `{email}`: the part of the account e-mail before the `@`, read from `.claude.json`. The file is opened only when a
  template contains `{email}`; without an e-mail `{folder}` is used.
- `{name}`: the final name of the account (only in key templates).
- Any other text is copied as it is, for example `"{email} (work)"`.

## Which folders are shown

1. Every folder in `%USERPROFILE%` whose name starts with `.claude` and that has a `projects` subfolder.
2. The folder in the environment variable `CLAUDE_CONFIG_DIR`, when it has a `projects` subfolder.
3. Every `extra_dirs` entry and every `accounts[].path` that exists.

The same folder written in two ways is shown once. Accounts that are signed in with the same e-mail share their usage
limits.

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
