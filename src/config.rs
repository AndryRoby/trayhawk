// Settings: %APPDATA%\TrayHawk\config.json, or the file given with --config. Read here; only the settings window writes
// it (crate::config_write), never anything else.
// A missing file means defaults. Invalid JSON or a field of the wrong type also means defaults, and the window shows the error.
// Unknown fields are ignored. Folder paths expand %NAME% variables and turn / into \.
use crate::json::{self, J};
use crate::limits::WindowKey;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LangSetting {
    #[default]
    Auto,
    En,
    Sk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeSetting {
    #[default]
    Auto,
    Light,
    Dark,
}

/// How the windows are drawn ("look"), independent of light and dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Look {
    /// Yellow only on the bars and in the sign. Also the look of settings written before 0.4.0, which have none.
    #[default]
    Calm,
    /// A yellow header with the hawk, large numbers.
    Classic,
    /// The whole left panel in yellow or ink; an account that runs out is an inverted card.
    Bold,
}

impl Look {
    pub const ALL: [Look; 3] = [Look::Calm, Look::Classic, Look::Bold];

    pub fn name(self) -> &'static str {
        match self {
            Look::Calm => "calm",
            Look::Classic => "classic",
            Look::Bold => "bold",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AccountKind {
    /// Paid by a Claude subscription: usage limits, costs shown as the API equivalent.
    #[default]
    Subscription,
    /// Paid per token from API credit: a monthly budget instead of usage limits.
    Api,
}

/// Settings of one account folder.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountConfig {
    /// Account folder (the one that would be in CLAUDE_CONFIG_DIR).
    pub path: PathBuf,
    /// Name template; None = default_name.
    pub name: Option<String>,
    pub kind: AccountKind,
    /// Monthly budget in USD; a bar is drawn only for a number above zero.
    pub monthly_budget_usd: Option<f64>,
    /// false: no started and finished balloons for this account.
    pub watch: bool,
    /// false: the window never selects a new or default session of this account by itself.
    pub auto_select: bool,
    /// Ascending sort key; on a tie the account with newer activity goes first.
    pub order: i64,
    /// `order` is written in the file (with account_order "manual" an account without it goes last).
    pub order_set: bool,
    /// The account is neither shown nor scanned.
    pub hidden: bool,
    /// Template of the key in the limits CSV; None = default_limits_key.
    pub limits_key: Option<String>,
}

impl AccountConfig {
    pub fn new(path: PathBuf) -> AccountConfig {
        AccountConfig {
            path,
            name: None,
            kind: AccountKind::Subscription,
            monthly_budget_usd: None,
            watch: true,
            auto_select: true,
            order: 0,
            order_set: false,
            hidden: false,
            limits_key: None,
        }
    }
}

/// Column names of the limits CSV (the public format by default).
#[derive(Clone, Debug, PartialEq)]
pub struct CsvColumns {
    pub time: String,
    pub account: String,
    pub window: String,
    pub percent: String,
    pub resets_at: String,
}

impl Default for CsvColumns {
    fn default() -> Self {
        CsvColumns { time: "time".into(), account: "account".into(), window: "window".into(), percent: "percent".into(), resets_at: "resets_at".into() }
    }
}

/// A limits CSV file and how its columns and window values map to the public format.
#[derive(Clone, Debug, PartialEq)]
pub struct CsvConfig {
    pub path: PathBuf,
    pub columns: CsvColumns,
    /// Value in the file to "five_hour", "seven_day" or "seven_day:<model>" (the week of one model). The public names
    /// always map to themselves.
    pub windows: Vec<(String, String)>,
}

impl CsvConfig {
    pub fn new(path: PathBuf) -> CsvConfig {
        CsvConfig { path, columns: CsvColumns::default(), windows: Vec::new() }
    }
    /// Window of a value in the file, None for an unknown value.
    pub fn window(&self, value: &str) -> Option<WindowKey> {
        let mapped = self.windows.iter().find(|(k, _)| k == value).map(|(_, v)| v.as_str()).unwrap_or(value);
        WindowKey::parse(mapped)
    }
}

/// What the tray icon shows ("tray_icon").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TrayIcon {
    /// The TrayHawk logo.
    #[default]
    Logo,
    /// The week's usage in percent of one account, coloured by the forecast (crate::tray_icon).
    Usage,
}

/// How much the account header says about the limits ("limits_detail").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LimitsDetail {
    /// Percent, reset and one forecast sentence.
    #[default]
    Compact,
    /// Also the pace (24 h, 3 h, average), the budget to the reset and the model windows.
    Full,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub language: LangSetting,
    pub theme: ThemeSetting,
    pub look: Look,
    pub accounts: Vec<AccountConfig>,
    pub extra_dirs: Vec<PathBuf>,
    pub default_name: String,
    pub default_limits_key: String,
    pub title_pattern: Option<String>,
    pub limits_csv: Option<CsvConfig>,
    pub show_costs: bool,
    /// The line "API-equivalent: … this month" under a subscription account (needs show_costs).
    pub show_account_cost: bool,
    /// How the accounts are ordered in the window ("account_order").
    pub account_order: AccountOrder,
    pub notifications: Notifications,
    pub tray_icon: TrayIcon,
    /// Account whose week the usage icon shows: its limits key or its name (any case); None = the highest week.
    pub tray_usage_account: Option<String>,
    pub limits_detail: LimitsDetail,
    /// "Refresh limits now": the program and its arguments, started without a shell (crate::refresh). None or an empty
    /// array = no menu item.
    pub limits_refresh_command: Option<Vec<String>>,
    /// Messages to a session of the Claude app go to this file, for a session that reads it itself. None: like to any other.
    pub app_messages_file: Option<PathBuf>,
}

/// "auto": by `order`, then by the last activity; "manual": by `order` only (set by dragging in the settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AccountOrder {
    #[default]
    Auto,
    Manual,
}

/// Which tray balloons are shown ("notifications" in config.json). All on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notifications {
    /// A session waits for approval or for a reply (needs the hooks, docs/limits.md).
    pub waiting: bool,
    /// A new session started on a watched account.
    pub started: bool,
    /// A session on a watched account finished.
    pub finished: bool,
}

impl Default for Notifications {
    fn default() -> Self {
        Notifications { waiting: true, started: true, finished: true }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            language: LangSetting::Auto,
            theme: ThemeSetting::Auto,
            look: Look::Calm,
            accounts: Vec::new(),
            extra_dirs: Vec::new(),
            default_name: "{folder}".into(),
            default_limits_key: "{name}".into(),
            title_pattern: None,
            limits_csv: None,
            show_costs: true,
            show_account_cost: true,
            account_order: AccountOrder::Auto,
            notifications: Notifications::default(),
            tray_icon: TrayIcon::Logo,
            tray_usage_account: None,
            limits_detail: LimitsDetail::Compact,
            limits_refresh_command: None,
            app_messages_file: None,
        }
    }
}

/// %APPDATA%\TrayHawk\config.json, None without APPDATA.
pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|a| PathBuf::from(a).join("TrayHawk").join("config.json"))
}

/// Reads the settings. A missing file gives defaults without an error; a bad file gives defaults and the error text.
pub fn load(path: &Path) -> (Config, Option<String>) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Config::default(), None),
        Err(e) => return (Config::default(), Some(e.to_string())),
    };
    let Ok(text) = String::from_utf8(bytes) else { return (Config::default(), Some("not UTF-8".into())) };
    match parse(&text) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

/// Parses the settings text (a UTF-8 BOM is allowed); paths are expanded with the real environment.
pub fn parse(text: &str) -> Result<Config, String> {
    parse_with(text, &|name| std::env::var(name).ok())
}

/// Like parse, with a given variable lookup (tests).
pub fn parse_with(text: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, String> {
    let root = json::parse(json::strip_bom(text)).ok_or_else(|| "invalid JSON".to_string())?;
    if !matches!(root, J::Obj(_)) {
        return Err("the top level must be an object".into());
    }
    let mut c = Config::default();
    let path = |v: &J, field: &str| -> Result<PathBuf, String> {
        let s = v.s().filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("{field}: expected a path"))?;
        Ok(PathBuf::from(expand_env_with(s.trim(), env).replace('/', "\\")))
    };
    if let Some(v) = present(&root, "language") {
        c.language = match v.s() {
            Some("auto") => LangSetting::Auto,
            Some("en") => LangSetting::En,
            Some("sk") => LangSetting::Sk,
            _ => return Err("language: expected \"auto\", \"en\" or \"sk\"".into()),
        };
    }
    if let Some(v) = present(&root, "theme") {
        c.theme = match v.s() {
            Some("auto") => ThemeSetting::Auto,
            Some("light") => ThemeSetting::Light,
            Some("dark") => ThemeSetting::Dark,
            _ => return Err("theme: expected \"auto\", \"light\" or \"dark\"".into()),
        };
    }
    // a look this version does not know (a newer version, a typing error) is not worth losing all other settings: Calm
    let look = root.get("look").s().map(|s| s.trim().to_lowercase());
    c.look = Look::ALL.into_iter().find(|l| Some(l.name()) == look.as_deref()).unwrap_or_default();
    if let Some(v) = present(&root, "accounts") {
        let J::Arr(list) = v else { return Err("accounts: expected an array".into()) };
        for (i, a) in list.iter().enumerate() {
            let field = |n: &str| format!("accounts[{i}].{n}");
            if !matches!(a, J::Obj(_)) {
                return Err(format!("accounts[{i}]: expected an object"));
            }
            let mut ac = AccountConfig::new(path(a.get("path"), &field("path"))?);
            ac.name = opt_string(a, "name", &field("name"))?;
            if let Some(k) = present(a, "kind") {
                ac.kind = match k.s() {
                    Some("subscription") => AccountKind::Subscription,
                    Some("api") => AccountKind::Api,
                    _ => return Err(format!("{}: expected \"subscription\" or \"api\"", field("kind"))),
                };
            }
            if let Some(b) = present(a, "monthly_budget_usd") {
                ac.monthly_budget_usd = Some(b.n().filter(|n| n.is_finite()).ok_or_else(|| format!("{}: expected a number", field("monthly_budget_usd")))?);
            }
            ac.watch = opt_bool(a, "watch", &field("watch"))?.unwrap_or(true);
            ac.auto_select = opt_bool(a, "auto_select", &field("auto_select"))?.unwrap_or(true);
            ac.hidden = opt_bool(a, "hidden", &field("hidden"))?.unwrap_or(false);
            if let Some(o) = present(a, "order") {
                ac.order = o.as_i64().ok_or_else(|| format!("{}: expected a whole number", field("order")))?;
                ac.order_set = true;
            }
            ac.limits_key = opt_string(a, "limits_key", &field("limits_key"))?;
            c.accounts.push(ac);
        }
    }
    if let Some(v) = present(&root, "extra_dirs") {
        let J::Arr(list) = v else { return Err("extra_dirs: expected an array".into()) };
        for (i, d) in list.iter().enumerate() {
            c.extra_dirs.push(path(d, &format!("extra_dirs[{i}]"))?);
        }
    }
    if let Some(s) = opt_string(&root, "default_name", "default_name")? {
        c.default_name = s;
    }
    if let Some(s) = opt_string(&root, "default_limits_key", "default_limits_key")? {
        c.default_limits_key = s;
    }
    c.title_pattern = opt_string(&root, "title_pattern", "title_pattern")?.filter(|s| !s.is_empty());
    if let Some(v) = present(&root, "limits_csv") {
        c.limits_csv = Some(match v {
            J::Str(_) => CsvConfig::new(path(v, "limits_csv")?),
            J::Obj(_) => {
                let mut csv = CsvConfig::new(path(v.get("path"), "limits_csv.path")?);
                if let Some(cols) = present(v, "columns") {
                    if !matches!(cols, J::Obj(_)) {
                        return Err("limits_csv.columns: expected an object".into());
                    }
                    let col = |n: &str, default: &str| -> Result<String, String> {
                        Ok(opt_string(cols, n, &format!("limits_csv.columns.{n}"))?.unwrap_or_else(|| default.into()))
                    };
                    let d = CsvColumns::default();
                    csv.columns = CsvColumns {
                        time: col("time", &d.time)?,
                        account: col("account", &d.account)?,
                        window: col("window", &d.window)?,
                        percent: col("percent", &d.percent)?,
                        resets_at: col("resets_at", &d.resets_at)?,
                    };
                }
                if let Some(w) = present(v, "windows") {
                    let J::Obj(pairs) = w else { return Err("limits_csv.windows: expected an object".into()) };
                    for (k, val) in pairs {
                        match val.s().filter(|s| WindowKey::parse(s).is_some()) {
                            Some(s) => csv.windows.push((k.clone(), s.trim().to_string())),
                            _ => return Err(format!("limits_csv.windows.{k}: expected \"five_hour\", \"seven_day\" or \"seven_day:<model>\"")),
                        }
                    }
                }
                csv
            }
            _ => return Err("limits_csv: expected a path or an object".into()),
        });
    }
    c.show_costs = opt_bool(&root, "show_costs", "show_costs")?.unwrap_or(true);
    c.show_account_cost = opt_bool(&root, "show_account_cost", "show_account_cost")?.unwrap_or(true);
    if let Some(v) = present(&root, "account_order") {
        c.account_order = match v.s() {
            Some("auto") => AccountOrder::Auto,
            Some("manual") => AccountOrder::Manual,
            _ => return Err("account_order: expected \"auto\" or \"manual\"".into()),
        };
    }
    if let Some(v) = present(&root, "notifications") {
        if !matches!(v, J::Obj(_)) {
            return Err("notifications: expected an object".into());
        }
        let n = &mut c.notifications;
        n.waiting = opt_bool(v, "waiting", "notifications.waiting")?.unwrap_or(true);
        n.started = opt_bool(v, "started", "notifications.started")?.unwrap_or(true);
        n.finished = opt_bool(v, "finished", "notifications.finished")?.unwrap_or(true);
    }
    if let Some(v) = present(&root, "tray_icon") {
        c.tray_icon = match v.s() {
            Some("logo") => TrayIcon::Logo,
            Some("usage") => TrayIcon::Usage,
            _ => return Err("tray_icon: expected \"logo\" or \"usage\"".into()),
        };
    }
    c.tray_usage_account = opt_string(&root, "tray_usage_account", "tray_usage_account")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(v) = present(&root, "limits_detail") {
        c.limits_detail = match v.s() {
            Some("compact") => LimitsDetail::Compact,
            Some("full") => LimitsDetail::Full,
            _ => return Err("limits_detail: expected \"compact\" or \"full\"".into()),
        };
    }
    c.app_messages_file = opt_string(&root, "app_messages_file", "app_messages_file")?
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(expand_env_with(s.trim(), env).replace('/', "\\")));
    if let Some(v) = present(&root, "limits_refresh_command") {
        let J::Arr(list) = v else { return Err("limits_refresh_command: expected an array of strings".into()) };
        let mut args = Vec::new();
        for (i, a) in list.iter().enumerate() {
            match a.s() {
                // taken literally: no %NAME% expansion, so "%PATH%" reaches the program as written
                Some(s) if !s.contains('\0') => args.push(s.to_string()),
                _ => return Err(format!("limits_refresh_command[{i}]: expected a string")),
            }
        }
        if args.first().is_some_and(|p| p.trim().is_empty()) {
            return Err("limits_refresh_command[0]: expected a program".into());
        }
        c.limits_refresh_command = Some(args).filter(|a| !a.is_empty());
    }
    Ok(c)
}

/// The field when it is present and not null.
fn present<'a>(o: &'a J, k: &str) -> Option<&'a J> {
    match o.get(k) {
        J::Null => None,
        v => Some(v),
    }
}

fn opt_string(o: &J, k: &str, field: &str) -> Result<Option<String>, String> {
    match present(o, k) {
        None => Ok(None),
        Some(J::Str(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{field}: expected a string")),
    }
}

fn opt_bool(o: &J, k: &str, field: &str) -> Result<Option<bool>, String> {
    match present(o, k) {
        None => Ok(None),
        Some(J::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("{field}: expected true or false")),
    }
}

/// Expands %NAME% with the real environment.
pub fn expand_env(s: &str) -> String {
    expand_env_with(s, &|name| std::env::var(name).ok())
}

/// Expands %NAME% (letters, digits and _ only); an unknown variable stays as written.
pub fn expand_env_with(s: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let name_len = after.find('%');
        match name_len {
            Some(n) if n > 0 && after[..n].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => match env(&after[..n]) {
                Some(v) => {
                    out.push_str(&v);
                    rest = &after[n + 1..];
                }
                None => {
                    out.push_str(&rest[i..i + n + 2]);
                    rest = &after[n + 1..];
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = include_str!("../tests/fixtures/config-full.json");
    const EMPTY: &str = include_str!("../tests/fixtures/config-empty.json");
    const BAD: &str = include_str!("../tests/fixtures/config-bad.json");
    const BOM: &str = include_str!("../tests/fixtures/config-bom.json");

    fn env(name: &str) -> Option<String> {
        match name {
            "USERPROFILE" => Some(r"C:\Users\Alice".into()),
            "LOCALAPPDATA" => Some(r"C:\Users\Alice\AppData\Local".into()),
            _ => None,
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join("trayhawk").join(format!("test-{name}-{}", std::process::id()))
    }

    #[test]
    fn notifications_defaults_and_parse() {
        let d = parse_with("{}", &env).unwrap().notifications;
        assert_eq!(d, Notifications { waiting: true, started: true, finished: true });
        let n = parse_with(r#"{"notifications":{"waiting":false,"finished":false}}"#, &env).unwrap().notifications;
        assert_eq!(n, Notifications { waiting: false, started: true, finished: false });
        assert_eq!(parse_with(r#"{"notifications":null}"#, &env).unwrap().notifications, Notifications::default());
        assert!(parse_with(r#"{"notifications":true}"#, &env).is_err());
        assert!(parse_with(r#"{"notifications":{"waiting":"yes"}}"#, &env).is_err());
    }

    #[test]
    fn config_parse_full_empty_bad_bom() {
        let c = parse_with(FULL, &env).unwrap();
        assert_eq!(c.language, LangSetting::En);
        assert_eq!(c.theme, ThemeSetting::Auto);
        assert_eq!(c.accounts.len(), 3);
        let work = &c.accounts[0];
        assert_eq!(work.path, PathBuf::from(r"C:\Users\Alice\.claude-work"));
        assert_eq!(work.name.as_deref(), Some("Work"));
        assert_eq!(work.kind, AccountKind::Subscription);
        assert!(work.watch && work.auto_select && !work.hidden);
        let api = &c.accounts[1];
        assert_eq!(api.kind, AccountKind::Api);
        assert_eq!(api.monthly_budget_usd, Some(50.0));
        assert_eq!(api.order, 1);
        let main = &c.accounts[2];
        assert_eq!(main.path, PathBuf::from(r"C:\Users\Alice\.claude"));
        assert_eq!(main.order, 10);
        assert!(!main.watch && !main.auto_select);
        assert_eq!(main.limits_key.as_deref(), Some("personal"));
        assert_eq!(c.default_name, "{folder}");
        assert_eq!(c.default_limits_key, "{name}");
        assert_eq!(c.title_pattern.as_deref(), Some("Open the brief {file}"));
        assert_eq!(c.extra_dirs, vec![PathBuf::from(r"C:\Users\Alice\AppData\Local\claude-extra")]);
        assert!(c.limits_csv.is_none());
        assert!(c.show_costs && c.show_account_cost);

        // empty object = defaults
        assert_eq!(parse_with(EMPTY, &env).unwrap(), Config::default());
        // UTF-8 BOM at the start is allowed
        assert!(BOM.starts_with('\u{feff}'));
        let b = parse_with(BOM, &env).unwrap();
        assert_eq!(b.language, LangSetting::Sk);
        assert_eq!(b.theme, ThemeSetting::Dark);
        // broken JSON and wrong types are errors
        assert!(parse_with(BAD, &env).is_err());
        assert!(parse_with("[]", &env).is_err());
        let e = parse_with(r#"{"accounts":[{"path":"C:\\a","watch":"yes"}]}"#, &env).unwrap_err();
        assert!(e.contains("accounts[0].watch"), "{e}");
        assert!(parse_with(r#"{"accounts":[{"name":"no path"}]}"#, &env).is_err());
        assert!(parse_with(r#"{"accounts":[{"path":"C:\\a","order":1.5}]}"#, &env).is_err());
        assert!(parse_with(r#"{"accounts":[{"path":"C:\\a","kind":"team"}]}"#, &env).is_err());
        assert!(parse_with(r#"{"language":"de"}"#, &env).is_err());
        assert!(parse_with(r#"{"show_costs":1}"#, &env).is_err());
        assert!(parse_with(r#"{"show_account_cost":"no"}"#, &env).is_err());
        let hidden = parse_with(r#"{"show_account_cost":false}"#, &env).unwrap();
        assert!(!hidden.show_account_cost && hidden.show_costs, "only the account line goes, costs stay");
        // null is the same as a missing field; unknown fields are ignored
        let n =
            parse_with(r#"{"title_pattern":null,"default_name":null,"future_field":{"x":1},"accounts":[{"path":"C:/a/b/","monthly_budget_usd":null}]}"#, &env)
                .unwrap();
        assert_eq!(n.default_name, "{folder}");
        assert_eq!(n.accounts[0].path, PathBuf::from(r"C:\a\b\"));
        assert_eq!(n.accounts[0].monthly_budget_usd, None);
        // limits_csv as a path and as an object with remapped columns
        let s = parse_with(r#"{"limits_csv":"%USERPROFILE%/limits.csv"}"#, &env).unwrap();
        assert_eq!(s.limits_csv, Some(CsvConfig::new(PathBuf::from(r"C:\Users\Alice\limits.csv"))));
        let o = parse_with(r#"{"limits_csv":{"path":"D:\\l.csv","columns":{"time":"t","account":"acct","window":"win","percent":"pct","resets_at":"rst"},"windows":{"week":"seven_day","5h":"five_hour"}}}"#, &env).unwrap();
        let csv = o.limits_csv.unwrap();
        assert_eq!(csv.columns.account, "acct");
        assert_eq!(csv.columns.resets_at, "rst");
        assert_eq!(csv.window("week"), Some(WindowKey::SevenDay));
        assert_eq!(csv.window("5h"), Some(WindowKey::FiveHour));
        assert_eq!(csv.window("seven_day"), Some(WindowKey::SevenDay));
        assert_eq!(csv.window("week-other"), None);
        assert!(parse_with(r#"{"limits_csv":{"path":"D:\\l.csv","windows":{"week":"month"}}}"#, &env).is_err());

        // load: missing file = defaults without an error, bad file = defaults with an error, BOM file read
        let d = temp_dir("config");
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(load(&d.join("missing.json")), (Config::default(), None));
        std::fs::write(d.join("bad.json"), BAD).unwrap();
        let (c, e) = load(&d.join("bad.json"));
        assert_eq!(c, Config::default());
        assert!(e.is_some());
        std::fs::write(d.join("bom.json"), BOM.as_bytes()).unwrap();
        assert_eq!(load(&d.join("bom.json")).0.language, LangSetting::Sk);
        std::fs::write(d.join("latin.json"), [b'{', 0xE9, b'}']).unwrap();
        assert!(load(&d.join("latin.json")).1.is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn account_order_parse() {
        assert_eq!(parse_with("{}", &env).unwrap().account_order, AccountOrder::Auto);
        assert_eq!(parse_with(r#"{"account_order":"auto"}"#, &env).unwrap().account_order, AccountOrder::Auto);
        assert_eq!(parse_with(r#"{"account_order":"manual"}"#, &env).unwrap().account_order, AccountOrder::Manual);
        assert_eq!(parse_with(r#"{"account_order":null}"#, &env).unwrap().account_order, AccountOrder::Auto);
        let e = parse_with(r#"{"account_order":"by name"}"#, &env).unwrap_err();
        assert_eq!(e, "account_order: expected \"auto\" or \"manual\"");
        assert!(parse_with(r#"{"account_order":1}"#, &env).is_err());
    }

    #[test]
    fn model_windows_in_the_csv_mapping() {
        let o = parse_with(
            r#"{"limits_csv":{"path":"D:\\l.csv","windows":{"week":"seven_day","week-fable":"seven_day:Fable","wm":" seven_day:Model 2.1 "}}}"#,
            &env,
        )
        .unwrap();
        let csv = o.limits_csv.unwrap();
        assert_eq!(csv.window("week-fable"), Some(WindowKey::Model("Fable".into())));
        assert_eq!(csv.window("wm"), Some(WindowKey::Model("Model 2.1".into())));
        // written straight into the file, without a mapping, a model window is known too
        assert_eq!(csv.window("seven_day:Fable"), Some(WindowKey::Model("Fable".into())));
        assert_eq!(csv.window("five_hour:Fable"), None, "only weeks of a model");
        for bad in [r#""seven_day:""#, r#""seven_day:a,b""#, r#""seven_day:a\"b""#, r#""Fable""#, "1"] {
            let e = parse_with(&format!(r#"{{"limits_csv":{{"path":"D:\\l.csv","windows":{{"w":{bad}}}}}}}"#), &env).unwrap_err();
            assert!(e.contains("seven_day:<model>"), "{bad}: {e}");
        }
        assert_eq!(WindowKey::parse(&format!("seven_day:{}", "m".repeat(41))), None);
        assert_eq!(WindowKey::Model("Fable".into()).name(), "seven_day:Fable");
        assert_eq!(WindowKey::Model("Fable".into()).length(), 7 * 24 * 3600);
        assert_eq!(WindowKey::FiveHour.length(), 5 * 3600);
    }

    #[test]
    fn tray_icon_usage_account_detail_and_refresh_command() {
        let d = parse_with("{}", &env).unwrap();
        assert_eq!(
            (d.tray_icon, d.tray_usage_account.clone(), d.limits_detail, d.limits_refresh_command.clone()),
            (TrayIcon::Logo, None, LimitsDetail::Compact, None)
        );
        let c = parse_with(
            r#"{"tray_icon":"usage","tray_usage_account":" Work ","limits_detail":"full","limits_refresh_command":["node","C:\\a b\\x.mjs","--force","%PATH%"]}"#,
            &env,
        )
        .unwrap();
        assert_eq!(c.tray_icon, TrayIcon::Usage);
        assert_eq!(c.tray_usage_account.as_deref(), Some("Work"));
        assert_eq!(c.limits_detail, LimitsDetail::Full);
        assert_eq!(c.limits_refresh_command, Some(vec!["node".to_string(), r"C:\a b\x.mjs".into(), "--force".into(), "%PATH%".into()]), "taken literally");
        let n = parse_with(r#"{"tray_icon":null,"tray_usage_account":"","limits_detail":null,"limits_refresh_command":[]}"#, &env).unwrap();
        assert_eq!((n.tray_icon, n.tray_usage_account, n.limits_detail, n.limits_refresh_command), (TrayIcon::Logo, None, LimitsDetail::Compact, None));
        for (bad, field) in [
            (r#"{"tray_icon":"number"}"#, "tray_icon: expected \"logo\" or \"usage\""),
            (r#"{"tray_icon":true}"#, "tray_icon: expected \"logo\" or \"usage\""),
            (r#"{"tray_usage_account":1}"#, "tray_usage_account: expected a string"),
            (r#"{"limits_detail":"all"}"#, "limits_detail: expected \"compact\" or \"full\""),
            (r#"{"limits_refresh_command":"node x.mjs"}"#, "limits_refresh_command: expected an array of strings"),
            (r#"{"limits_refresh_command":["node",1]}"#, "limits_refresh_command[1]: expected a string"),
            (r#"{"limits_refresh_command":[" ","x"]}"#, "limits_refresh_command[0]: expected a program"),
        ] {
            assert_eq!(parse_with(bad, &env).unwrap_err(), field, "{bad}");
        }
    }

    #[test]
    fn order_set_flag() {
        let c = parse_with(r#"{"accounts":[{"path":"C:\\a","order":0},{"path":"C:\\b"},{"path":"C:\\c","order":null}]}"#, &env).unwrap();
        assert!(c.accounts[0].order_set && c.accounts[0].order == 0);
        assert!(!c.accounts[1].order_set && c.accounts[1].order == 0);
        assert!(!c.accounts[2].order_set, "null is the same as missing");
    }

    #[test]
    fn expand_env() {
        assert_eq!(expand_env_with(r"%USERPROFILE%\.claude-work", &env), r"C:\Users\Alice\.claude-work");
        assert_eq!(expand_env_with("%LOCALAPPDATA%/x/%USERPROFILE%", &env), r"C:\Users\Alice\AppData\Local/x/C:\Users\Alice");
        // unknown variable, empty name, invalid characters and a lone % stay as written
        assert_eq!(expand_env_with(r"%NOPE%\a", &env), r"%NOPE%\a");
        assert_eq!(expand_env_with("100%% sure", &env), "100%% sure");
        assert_eq!(expand_env_with("%MY VAR%", &env), "%MY VAR%");
        assert_eq!(expand_env_with("50% off", &env), "50% off");
        assert_eq!(expand_env_with("a%USERPROFILE%", &env), r"aC:\Users\Alice");
        assert_eq!(expand_env_with("", &env), "");
        assert_eq!(expand_env_with("%", &env), "%");
    }
}
