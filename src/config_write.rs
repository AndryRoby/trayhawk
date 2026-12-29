// Writing config.json from the settings window. Every change is one ConfigEdit applied to the file as it is on disk right
// now, so a change made elsewhere in the meantime stays. Only the touched key changes: unknown fields and the order of
// keys stay (the file is written again with its own indentation and line ends; a UTF-8 BOM stays).
// Fails closed: a file that is not valid JSON, not an object or not valid settings is never overwritten. The old file is
// copied to config.json.bak first, the new text goes to a temporary file that is flushed and renamed over config.json,
// then read back; when it does not give the expected settings, the original bytes are put back.
use crate::accounts::normalize_dir;
use crate::config::{self, AccountKind, LangSetting, LimitsDetail, Look, ThemeSetting, TrayIcon};
use crate::json::{self, J};
use std::path::{Path, PathBuf};

/// Largest settings file the window edits (the same limit as settings.json).
const MAX_BYTES: u64 = 4 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum ConfigEdit {
    Language(LangSetting),
    Theme(ThemeSetting),
    /// "look": "calm", "classic" or "bold".
    Look(Look),
    /// "waiting", "started" or "finished" in "notifications".
    Notification(&'static str, bool),
    AddAccount(PathBuf),
    RemoveAccount(PathBuf),
    /// One field of an account found by its normalized path; J::Null removes the field.
    AccountField {
        path: PathBuf,
        field: &'static str,
        value: J,
    },
    /// Your own order (dragging in the settings): the accounts get `order` 10, 20, 30… in this order (a found folder
    /// that is not in the file yet is added) and the root gets "account_order": "manual". Hidden accounts stay as they are.
    SetOrder(Vec<PathBuf>),
    /// Back to the automatic order: removes "account_order"; every account gets back the `order` kept in
    /// `auto_order` by the first SetOrder (or loses `order`), and `auto_order` is removed.
    ResetOrder,
    /// Only in the manual order (read from the file as it is now): the account at the path gets `order` 10 more than the
    /// largest `order` in the file, so it lands last. In the automatic order nothing changes.
    AppendOrder(PathBuf),
    /// "tray_icon": "logo" or "usage".
    TrayIcon(TrayIcon),
    /// "tray_usage_account": the limits key or name of an account; None (or an empty text) removes the key, so the
    /// icon follows the account with the highest week.
    TrayUsageAccount(Option<String>),
    /// "limits_detail": "compact" or "full".
    LimitsDetail(LimitsDetail),
}

#[derive(Clone, Debug, PartialEq)]
pub enum WriteError {
    /// The file is not valid settings; nothing was written.
    Invalid(String),
    Io(String),
    /// The file read back did not give the change; the original was put back.
    Verify,
    /// The file changed since it was read (by hand or another program); nothing was written.
    Changed,
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            WriteError::Invalid(e) => write!(f, "config.json is not valid, nothing was saved: {e}"),
            WriteError::Io(e) => write!(f, "config.json could not be saved: {e}"),
            WriteError::Verify => write!(f, "config.json did not read back as saved, the previous file was restored"),
            WriteError::Changed => write!(f, "config.json changed outside TrayHawk, nothing was saved"),
        }
    }
}

/// The value of an AccountKind in the file.
pub fn kind_value(k: AccountKind) -> J {
    J::Str(if k == AccountKind::Api { "api" } else { "subscription" }.into())
}

/// A monthly budget as typed: empty = no budget, "12,5" and "12.5" = 12.5; negative or not a number = Err.
pub fn parse_budget(s: &str) -> Result<Option<f64>, &'static str> {
    let t = s.trim().replace(',', ".");
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(Some(v)),
        _ => Err("expected a number of 0 or more"),
    }
}

fn set(obj: &mut Vec<(String, J)>, key: &str, value: J) {
    match obj.iter_mut().find(|(k, _)| k == key) {
        Some(slot) if value == J::Null => {
            let k = slot.0.clone();
            obj.retain(|(x, _)| *x != k);
        }
        Some(slot) => slot.1 = value,
        None if value == J::Null => {}
        None => obj.push((key.to_string(), value)),
    }
}

fn same_dir(raw: &J, target: &Path) -> bool {
    raw.get("path").s().is_some_and(|s| {
        let p = PathBuf::from(config::expand_env(s.trim()).replace('/', "\\"));
        normalize_dir(&p) == normalize_dir(target)
    })
}

/// Indentation unit and line end of a settings text (two spaces and \n by default).
fn style(t: &str) -> (String, &'static str) {
    let nl = if t.contains("\r\n") { "\r\n" } else { "\n" };
    let unit = t
        .lines()
        .skip(1)
        .find_map(|l| {
            let ws: String = l.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            (!ws.is_empty() && l[ws.len()..].starts_with('"')).then_some(ws)
        })
        .unwrap_or_else(|| "  ".into());
    (unit, nl)
}

/// The new text of a settings file after one edit (pure; `text` is the current file, "" for a missing one).
pub fn edit_text(text: &str, edit: &ConfigEdit) -> Result<String, WriteError> {
    let body = json::strip_bom(text);
    let bom = if body.len() < text.len() { "\u{feff}" } else { "" };
    let mut root = if body.trim().is_empty() { J::Obj(Vec::new()) } else { json::parse(body).ok_or_else(|| WriteError::Invalid("invalid JSON".into()))? };
    config::parse(body).map_err(WriteError::Invalid).or_else(|e| if body.trim().is_empty() { Ok(config::Config::default()) } else { Err(e) })?;
    let J::Obj(obj) = &mut root else { return Err(WriteError::Invalid("the top level must be an object".into())) };
    let str_value = |s: &str| J::Str(s.into());
    match edit {
        ConfigEdit::Language(l) => set(
            obj,
            "language",
            str_value(match l {
                LangSetting::Auto => "auto",
                LangSetting::En => "en",
                LangSetting::Sk => "sk",
            }),
        ),
        ConfigEdit::Theme(t) => set(
            obj,
            "theme",
            str_value(match t {
                ThemeSetting::Auto => "auto",
                ThemeSetting::Light => "light",
                ThemeSetting::Dark => "dark",
            }),
        ),
        ConfigEdit::Look(l) => set(obj, "look", str_value(l.name())),
        ConfigEdit::TrayIcon(i) => set(
            obj,
            "tray_icon",
            str_value(match i {
                TrayIcon::Logo => "logo",
                TrayIcon::Usage => "usage",
            }),
        ),
        ConfigEdit::TrayUsageAccount(a) => {
            set(obj, "tray_usage_account", a.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str_value).unwrap_or(J::Null))
        }
        ConfigEdit::LimitsDetail(d) => set(
            obj,
            "limits_detail",
            str_value(match d {
                LimitsDetail::Compact => "compact",
                LimitsDetail::Full => "full",
            }),
        ),
        ConfigEdit::Notification(k, on) => {
            if !obj.iter().any(|(x, _)| x == "notifications") {
                obj.push(("notifications".into(), J::Obj(Vec::new())));
            }
            if let Some((_, J::Obj(n))) = obj.iter_mut().find(|(x, _)| x == "notifications") {
                set(n, k, J::Bool(*on));
            }
        }
        ConfigEdit::AddAccount(p) | ConfigEdit::RemoveAccount(p) | ConfigEdit::AccountField { path: p, .. } => {
            if !obj.iter().any(|(x, _)| x == "accounts") {
                obj.push(("accounts".into(), J::Arr(Vec::new())));
            }
            let Some((_, J::Arr(list))) = obj.iter_mut().find(|(x, _)| x == "accounts") else {
                return Err(WriteError::Invalid("accounts: expected an array".into()));
            };
            match edit {
                // adding a folder that is already there (perhaps hidden by Remove) shows it again
                ConfigEdit::AddAccount(_) => match list.iter_mut().find(|a| same_dir(a, p)) {
                    Some(J::Obj(a)) => set(a, "hidden", J::Null),
                    Some(_) => {}
                    None => list.push(J::Obj(vec![("path".into(), str_value(&p.to_string_lossy()))])),
                },
                ConfigEdit::RemoveAccount(_) => list.retain(|a| !same_dir(a, p)),
                ConfigEdit::AccountField { field, value, .. } => match list.iter_mut().find(|a| same_dir(a, p)) {
                    Some(J::Obj(a)) => set(a, field, value.clone()),
                    _ => return Err(WriteError::Invalid(format!("no account {} in config.json", p.display()))),
                },
                _ => {}
            }
        }
        ConfigEdit::SetOrder(dirs) => {
            if !obj.iter().any(|(x, _)| x == "accounts") {
                obj.push(("accounts".into(), J::Arr(Vec::new())));
            }
            let manual = obj.iter().any(|(x, v)| x == "account_order" && matches!(v, J::Str(s) if s == "manual"));
            let Some((_, J::Arr(list))) = obj.iter_mut().find(|(x, _)| x == "accounts") else {
                return Err(WriteError::Invalid("accounts: expected an array".into()));
            };
            // on the first switch to the manual order, a hand-written `order` is kept in `auto_order`,
            // so that Reset to automatic can bring it back
            if !manual {
                for a in list.iter_mut() {
                    if let J::Obj(a) = a {
                        let keep = a.iter().find(|(x, _)| x == "order").map(|(_, v)| v.clone());
                        if let Some(v) = keep.filter(|v| !matches!(v, J::Null)) {
                            if !a.iter().any(|(x, _)| x == "auto_order") {
                                a.push(("auto_order".into(), v));
                            }
                        }
                    }
                }
            }
            for (k, p) in dirs.iter().enumerate() {
                let order = J::Num(((k + 1) * 10) as f64);
                match list.iter_mut().find(|a| same_dir(a, p)) {
                    Some(J::Obj(a)) => set(a, "order", order),
                    Some(_) => {}
                    None => list.push(J::Obj(vec![("path".into(), str_value(&p.to_string_lossy())), ("order".into(), order)])),
                }
            }
            set(obj, "account_order", str_value("manual"));
        }
        ConfigEdit::AppendOrder(p) => {
            let manual = obj.iter().any(|(x, v)| x == "account_order" && matches!(v, J::Str(s) if s == "manual"));
            if let (true, Some((_, J::Arr(list)))) = (manual, obj.iter_mut().find(|(x, _)| x == "accounts")) {
                let order_of = |a: &J| match a {
                    J::Obj(a) => a.iter().find(|(x, _)| x == "order").and_then(|(_, v)| v.as_i64()),
                    _ => None,
                };
                let max = list.iter().filter(|a| !same_dir(a, p)).filter_map(order_of).max().unwrap_or(0);
                match list.iter_mut().find(|a| same_dir(a, p)) {
                    Some(J::Obj(a)) => set(a, "order", J::Num((max + 10) as f64)),
                    _ => return Err(WriteError::Invalid(format!("no account {} in config.json", p.display()))),
                }
            }
        }
        ConfigEdit::ResetOrder => {
            let manual = obj.iter().any(|(x, v)| x == "account_order" && matches!(v, J::Str(s) if s == "manual"));
            set(obj, "account_order", J::Null);
            if let Some((_, J::Arr(list))) = obj.iter_mut().find(|(x, _)| x == "accounts") {
                for a in list.iter_mut() {
                    if let J::Obj(a) = a {
                        // the hand-written order from before the first drag comes back; in the automatic
                        // order (a second Reset) a hand-written `order` is not touched
                        match a.iter().find(|(x, _)| x == "auto_order").map(|(_, v)| v.clone()) {
                            Some(back) => set(a, "order", back),
                            None if manual => set(a, "order", J::Null),
                            None => {}
                        }
                        set(a, "auto_order", J::Null);
                    }
                }
            }
        }
    }
    let (unit, nl) = style(body);
    let out = format!("{bom}{}{nl}", json::write_pretty(&root, &unit, 0, nl));
    // the result must be valid settings, otherwise nothing is written
    config::parse(&out).map_err(WriteError::Invalid)?;
    Ok(out)
}

/// A settings text for a Config made in code (the demo): language, theme, notifications and the accounts.
pub fn config_text(c: &config::Config) -> String {
    let s = |v: &str| J::Str(v.into());
    let accounts = c
        .accounts
        .iter()
        .map(|a| {
            let mut o = vec![("path".to_string(), s(&a.path.to_string_lossy()))];
            if let Some(n) = &a.name {
                o.push(("name".into(), s(n)));
            }
            o.push(("kind".into(), kind_value(a.kind)));
            if let Some(b) = a.monthly_budget_usd {
                o.push(("monthly_budget_usd".into(), J::Num(b)));
            }
            o.push(("watch".into(), J::Bool(a.watch)));
            o.push(("hidden".into(), J::Bool(a.hidden)));
            if a.order_set || a.order != 0 {
                o.push(("order".into(), J::Num(a.order as f64)));
            }
            J::Obj(o)
        })
        .collect();
    let n = &c.notifications;
    let mut root = J::Obj(vec![
        (
            "language".into(),
            s(match c.language {
                LangSetting::Auto => "auto",
                LangSetting::En => "en",
                LangSetting::Sk => "sk",
            }),
        ),
        (
            "theme".into(),
            s(match c.theme {
                ThemeSetting::Auto => "auto",
                ThemeSetting::Light => "light",
                ThemeSetting::Dark => "dark",
            }),
        ),
        ("look".into(), s(c.look.name())),
        (
            "notifications".into(),
            J::Obj(vec![("waiting".into(), J::Bool(n.waiting)), ("started".into(), J::Bool(n.started)), ("finished".into(), J::Bool(n.finished))]),
        ),
        ("accounts".into(), J::Arr(accounts)),
    ]);
    if c.account_order == config::AccountOrder::Manual {
        if let J::Obj(o) = &mut root {
            o.push(("account_order".into(), s("manual")));
        }
    }
    format!("{}\n", json::write_pretty(&root, "  ", 0, "\n"))
}

#[cfg(test)]
fn test_guard(p: &Path) {
    let root = std::env::temp_dir().join("trayhawk");
    assert!(p.starts_with(&root), "tests write only under {}: {}", root.display(), p.display());
}

fn write_flushed(p: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = std::fs::File::create(p)?;
    std::io::Write::write_all(&mut f, bytes)?;
    f.sync_all()
}

/// Writes `bytes` to `<dir>/<name>.tmp-<pid>` and renames it over `path`.
fn replace_atomic(dir: &Path, name: &str, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp-{}", std::process::id()));
    let r = write_flushed(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Removes `<name>.tmp-*` files left behind by an earlier crash.
fn remove_stale_tmp(dir: &Path, name: &str) {
    let prefix = format!("{name}.tmp-");
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy().starts_with(&prefix) && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Applies one edit to the settings file at `path` (created with its folder when missing).
pub fn apply(path: &Path, edit: &ConfigEdit) -> Result<(), WriteError> {
    apply_all(path, std::slice::from_ref(edit))
}

/// Applies all edits in memory and writes the settings file once, so either all or none land.
pub fn apply_all(path: &Path, edits: &[ConfigEdit]) -> Result<(), WriteError> {
    apply_checked(path, None, edits)
}

/// Like `apply_all`, but only when the file still holds `expected` (a missing file counts as empty): a list built
/// from an older copy never overwrites what was saved since. Compared right before the write, in one step.
pub fn apply_all_if(path: &Path, expected: &[u8], edits: &[ConfigEdit]) -> Result<(), WriteError> {
    apply_checked(path, Some(expected), edits)
}

/// The bytes of the settings file now (empty when it is missing or unreadable).
pub fn current_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// Everything `apply_all` checks before it writes (size, UTF-8, the edits, the result is valid), without writing: so a
/// caller can find out that a save would fail before it starts something it cannot take back.
pub fn check_all(path: &Path, edits: &[ConfigEdit]) -> Result<(), WriteError> {
    prepare(path, None, edits).map(|_| ())
}

type Prepared = (Option<Vec<u8>>, String, config::Config);

fn prepare(path: &Path, expected: Option<&[u8]>, edits: &[ConfigEdit]) -> Result<Prepared, WriteError> {
    let io = |e: std::io::Error| WriteError::Io(e.to_string());
    let original = match std::fs::metadata(path) {
        Ok(m) if m.len() > MAX_BYTES => return Err(WriteError::Invalid("larger than 4 MB".into())),
        Ok(_) => Some(std::fs::read(path).map_err(io)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
    };
    if expected.is_some_and(|e| original.as_deref().unwrap_or_default() != e) {
        return Err(WriteError::Changed);
    }
    let text = match &original {
        Some(b) => String::from_utf8(b.clone()).map_err(|_| WriteError::Invalid("not UTF-8".into()))?,
        None => String::new(),
    };
    let mut new = text;
    for edit in edits {
        new = edit_text(&new, edit)?;
    }
    let parsed = config::parse(&new).map_err(WriteError::Invalid)?;
    Ok((original, new, parsed))
}

fn apply_checked(path: &Path, expected: Option<&[u8]>, edits: &[ConfigEdit]) -> Result<(), WriteError> {
    #[cfg(test)]
    test_guard(path);
    let io = |e: std::io::Error| WriteError::Io(e.to_string());
    let (original, new, expected) = prepare(path, expected, edits)?;
    let dir = path.parent().ok_or_else(|| WriteError::Io("no folder".into()))?;
    std::fs::create_dir_all(dir).map_err(io)?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "config.json".into());
    remove_stale_tmp(dir, &name);
    if let Some(b) = &original {
        let bak = dir.join(format!("{name}.bak"));
        write_flushed(&bak, b).map_err(io)?;
        if std::fs::read(&bak).ok().as_deref() != Some(b.as_slice()) {
            return Err(WriteError::Io("the backup does not match".into()));
        }
    }
    replace_atomic(dir, &name, path, new.as_bytes()).map_err(io)?;
    let back = std::fs::read(path).ok().and_then(|b| String::from_utf8(b).ok()).and_then(|t| config::parse(&t).ok());
    if back.as_ref() != Some(&expected) {
        let _ = match &original {
            Some(b) => replace_atomic(dir, &name, path, b),
            None => std::fs::remove_file(path),
        };
        return Err(WriteError::Verify);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("cw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn edit_keeps_unknown_fields_and_order() {
        let t = "{\r\n    \"zeta\": {\"x\": [1, 2]},\r\n    \"theme\": \"light\",\r\n    \"alpha\": true\r\n}\r\n";
        let out = edit_text(t, &ConfigEdit::Theme(ThemeSetting::Dark)).unwrap();
        let v = json::parse(&out).unwrap();
        let J::Obj(o) = &v else { panic!() };
        let keys: Vec<&str> = o.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["zeta", "theme", "alpha"]);
        assert_eq!(v.get("theme").s(), Some("dark"));
        assert_eq!(v.get("zeta").get("x").arr().len(), 2);
        assert!(out.contains("\r\n    \"theme\""), "{out}");
        // a BOM stays
        let b = edit_text("\u{feff}{}", &ConfigEdit::Language(LangSetting::Sk)).unwrap();
        assert!(b.starts_with('\u{feff}'));
    }

    #[test]
    fn edit_language_theme_notifications() {
        let a = edit_text("", &ConfigEdit::Language(LangSetting::Sk)).unwrap();
        let b = edit_text(&a, &ConfigEdit::Theme(ThemeSetting::Light)).unwrap();
        let c = edit_text(&b, &ConfigEdit::Notification("started", false)).unwrap();
        let cfg = config::parse(&c).unwrap();
        assert_eq!(cfg.language, LangSetting::Sk);
        assert_eq!(cfg.theme, ThemeSetting::Light);
        assert!(!cfg.notifications.started && cfg.notifications.waiting && cfg.notifications.finished);
        let d = edit_text(&c, &ConfigEdit::Notification("started", true)).unwrap();
        assert!(config::parse(&d).unwrap().notifications.started);
    }

    #[test]
    fn account_add_remove_by_normalized_path() {
        let t = "{\"accounts\": [{\"path\": \"C:/Users/Ann/.claude\", \"name\": \"work\", \"future\": 1}]}";
        // the same folder written differently is not added twice, and a field is set on it
        let same = edit_text(t, &ConfigEdit::AddAccount(PathBuf::from("c:\\users\\ann\\.claude\\"))).unwrap();
        assert_eq!(config::parse(&same).unwrap().accounts.len(), 1);
        let api =
            edit_text(&same, &ConfigEdit::AccountField { path: "C:\\Users\\Ann\\.claude".into(), field: "kind", value: kind_value(AccountKind::Api) }).unwrap();
        let budget =
            edit_text(&api, &ConfigEdit::AccountField { path: "C:\\Users\\Ann\\.claude".into(), field: "monthly_budget_usd", value: J::Num(12.5) }).unwrap();
        let c = config::parse(&budget).unwrap();
        assert_eq!((c.accounts[0].kind, c.accounts[0].monthly_budget_usd), (AccountKind::Api, Some(12.5)));
        assert!(budget.contains("\"future\""));
        // J::Null removes the field
        let unnamed = edit_text(&budget, &ConfigEdit::AccountField { path: "C:\\Users\\Ann\\.claude".into(), field: "name", value: J::Null }).unwrap();
        assert_eq!(config::parse(&unnamed).unwrap().accounts[0].name, None);
        // hidden by the window's Remove, shown again by adding the same folder
        let hidden = edit_text(&unnamed, &ConfigEdit::AccountField { path: "C:\\Users\\Ann\\.claude".into(), field: "hidden", value: J::Bool(true) }).unwrap();
        assert!(config::parse(&hidden).unwrap().accounts[0].hidden);
        let unnamed = edit_text(&hidden, &ConfigEdit::AddAccount(PathBuf::from("C:/Users/Ann/.claude"))).unwrap();
        assert!(!config::parse(&unnamed).unwrap().accounts[0].hidden);
        let two = edit_text(&unnamed, &ConfigEdit::AddAccount(PathBuf::from("D:\\other"))).unwrap();
        assert_eq!(config::parse(&two).unwrap().accounts.len(), 2);
        let one = edit_text(&two, &ConfigEdit::RemoveAccount(PathBuf::from("C:\\USERS\\ann\\.claude"))).unwrap();
        let c = config::parse(&one).unwrap();
        assert_eq!(c.accounts.len(), 1);
        assert_eq!(c.accounts[0].path, PathBuf::from("D:\\other"));
        // an unknown account is an error
        assert!(edit_text(&one, &ConfigEdit::AccountField { path: "E:\\x".into(), field: "watch", value: J::Bool(false) }).is_err());
    }

    #[test]
    fn config_text_round_trip() {
        let mut c = config::Config { language: LangSetting::Sk, ..Default::default() };
        let mut a = config::AccountConfig::new(PathBuf::from("C:\\x\\.claude"));
        a.name = Some("work".into());
        a.kind = AccountKind::Api;
        a.monthly_budget_usd = Some(50.0);
        a.order = 2;
        a.order_set = true;
        c.accounts.push(a);
        // an account without an order is written without one
        c.accounts.push(config::AccountConfig::new(PathBuf::from("C:\\y")));
        c.account_order = config::AccountOrder::Manual;
        c.notifications.started = false;
        let back = config::parse(&config_text(&c)).unwrap();
        assert_eq!(back.accounts, c.accounts);
        assert_eq!((back.language, back.notifications, back.account_order), (c.language, c.notifications, c.account_order));
    }

    #[test]
    fn budget_parse() {
        assert_eq!(parse_budget("12,5"), Ok(Some(12.5)));
        assert_eq!(parse_budget(" 12.5 "), Ok(Some(12.5)));
        assert_eq!(parse_budget(""), Ok(None));
        assert!(parse_budget("abc").is_err());
        assert!(parse_budget("-3").is_err());
    }

    #[test]
    fn invalid_file_not_overwritten() {
        let d = dir("invalid");
        let p = d.join("config.json");
        for bad in ["{\"theme\": ", "[1, 2]", "{\"theme\": \"pink\"}"] {
            std::fs::write(&p, bad).unwrap();
            assert!(matches!(apply(&p, &ConfigEdit::Language(LangSetting::En)), Err(WriteError::Invalid(_))), "{bad}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), bad);
            assert!(!d.join("config.json.bak").exists());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_tmp_left_and_backup_made() {
        let d = dir("tmp");
        let p = d.join("sub").join("config.json");
        // a missing file and folder are created
        apply(&p, &ConfigEdit::Theme(ThemeSetting::Dark)).unwrap();
        assert_eq!(config::load(&p).0.theme, ThemeSetting::Dark);
        assert!(!p.with_file_name("config.json.bak").exists());
        let first = std::fs::read(&p).unwrap();
        apply(&p, &ConfigEdit::Theme(ThemeSetting::Light)).unwrap();
        assert_eq!(std::fs::read(p.with_file_name("config.json.bak")).unwrap(), first);
        let names: Vec<String> = std::fs::read_dir(p.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert!(names.iter().all(|n| !n.contains("tmp")), "{names:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_all_if_writes_only_onto_the_expected_file() {
        let d = dir("if");
        let p = d.join("config.json");
        // a missing file counts as empty
        assert_eq!(apply_all_if(&p, b"{}", &[ConfigEdit::Theme(ThemeSetting::Dark)]), Err(WriteError::Changed));
        assert!(!p.exists());
        apply_all_if(&p, b"", &[ConfigEdit::Theme(ThemeSetting::Dark)]).unwrap();
        let read = current_bytes(&p);
        apply(&p, &ConfigEdit::Language(LangSetting::Sk)).unwrap();
        let outside = std::fs::read(&p).unwrap();
        assert_eq!(apply_all_if(&p, &read, &[ConfigEdit::Theme(ThemeSetting::Light)]), Err(WriteError::Changed));
        assert_eq!(std::fs::read(&p).unwrap(), outside);
        apply_all_if(&p, &outside, &[ConfigEdit::Theme(ThemeSetting::Light)]).unwrap();
        assert_eq!(config::load(&p).0.theme, ThemeSetting::Light);
    }

    #[test]
    fn tray_icon_usage_account_and_limits_detail() {
        let d = dir("tray");
        let p = d.join("config.json");
        std::fs::write(&p, "{\r\n  \"limits_refresh_command\": [\"node\", \"x.mjs\"],\r\n  \"theme\": \"dark\"\r\n}\r\n").unwrap();
        let read = current_bytes(&p);
        let edits = [ConfigEdit::TrayIcon(TrayIcon::Usage), ConfigEdit::TrayUsageAccount(Some(" work ".into())), ConfigEdit::LimitsDetail(LimitsDetail::Full)];
        apply_all_if(&p, &read, &edits).unwrap();
        let c = config::load(&p).0;
        assert_eq!((c.tray_icon, c.tray_usage_account.as_deref(), c.limits_detail), (TrayIcon::Usage, Some("work"), LimitsDetail::Full));
        assert_eq!(c.limits_refresh_command, Some(vec!["node".to_string(), "x.mjs".into()]), "other keys stay");
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\r\n  \"tray_icon\": \"usage\""), "{text}");
        // back: logo, the highest week (the key goes), compact
        let read = current_bytes(&p);
        let back = [ConfigEdit::TrayIcon(TrayIcon::Logo), ConfigEdit::TrayUsageAccount(None), ConfigEdit::LimitsDetail(LimitsDetail::Compact)];
        apply_all_if(&p, &read, &back).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("tray_usage_account"), "{text}");
        let c = config::load(&p).0;
        assert_eq!((c.tray_icon, c.tray_usage_account, c.limits_detail), (TrayIcon::Logo, None, LimitsDetail::Compact));
        assert_eq!(edit_text(&text, &ConfigEdit::TrayUsageAccount(Some("  ".into()))).unwrap(), text, "an empty name is no name");
        // a stale copy writes nothing
        assert_eq!(apply_all_if(&p, &read, &[ConfigEdit::TrayIcon(TrayIcon::Usage)]), Err(WriteError::Changed));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_all_is_all_or_nothing_and_clears_stale_tmp() {
        let d = dir("all");
        let p = d.join("config.json");
        apply(&p, &ConfigEdit::Theme(ThemeSetting::Dark)).unwrap();
        let before = std::fs::read(&p).unwrap();
        std::fs::write(d.join("config.json.tmp-1"), "left by a crash").unwrap();
        let missing = ConfigEdit::AccountField { path: d.join("nope"), field: "name", value: J::Str("x".into()) };
        let r = apply_all(&p, &[ConfigEdit::Theme(ThemeSetting::Light), missing]);
        assert!(matches!(r, Err(WriteError::Invalid(_))));
        assert_eq!(std::fs::read(&p).unwrap(), before);
        apply_all(&p, &[ConfigEdit::Theme(ThemeSetting::Light), ConfigEdit::Language(LangSetting::Sk)]).unwrap();
        let c = config::load(&p).0;
        assert!(c.theme == ThemeSetting::Light && c.language == LangSetting::Sk);
        assert!(!d.join("config.json.tmp-1").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn external_change_between_edits_kept() {
        let d = dir("external");
        let p = d.join("config.json");
        apply(&p, &ConfigEdit::Language(LangSetting::Sk)).unwrap();
        // someone edits the file by hand in the meantime
        let hand = std::fs::read_to_string(&p).unwrap().replace("\"language\"", "\"show_costs\": false,\n  \"mine\": [1],\n  \"language\"");
        std::fs::write(&p, &hand).unwrap();
        apply(&p, &ConfigEdit::Notification("waiting", false)).unwrap();
        let t = std::fs::read_to_string(&p).unwrap();
        let c = config::parse(&t).unwrap();
        assert!(!c.show_costs && !c.notifications.waiting && c.language == LangSetting::Sk);
        assert!(t.contains("\"mine\""));
        let _ = std::fs::remove_dir_all(&d);
    }

    const ORDER_TEXT: &str = "{\n    \"mine\": 1,\n    \"accounts\": [\n        {\"path\": \"C:\\\\a\", \"order\": 100, \"x\": true},\n        {\"path\": \"C:\\\\h\", \"hidden\": true, \"order\": 5},\n        {\"path\": \"C:\\\\b\"}\n    ],\n    \"theme\": \"dark\"\n}\n";

    #[test]
    fn set_order_writes_all_and_manual() {
        let set = ConfigEdit::SetOrder(vec![PathBuf::from("C:\\b"), PathBuf::from("c:\\found\\"), PathBuf::from("C:/a")]);
        let out = edit_text(ORDER_TEXT, &set).unwrap();
        let c = config::parse(&out).unwrap();
        assert_eq!(c.account_order, config::AccountOrder::Manual);
        let get = |p: &str| c.accounts.iter().find(|a| a.path == Path::new(p)).unwrap_or_else(|| panic!("{p}"));
        assert_eq!((get("C:\\b").order, get("c:\\found\\").order, get("C:\\a").order), (10, 20, 30));
        assert!(get("C:\\b").order_set && get("c:\\found\\").order_set);
        // the hidden account is unchanged
        assert!(get("C:\\h").hidden && get("C:\\h").order == 5);
        // unknown fields and the order of keys stay; the indentation of the file stays
        assert!(out.contains("\"x\": true") && out.contains("\"mine\": 1"));
        let (mine, accounts, theme, mode) = (out.find("\"mine\""), out.find("\"accounts\""), out.find("\"theme\""), out.find("\"account_order\""));
        assert!(mine < accounts && accounts < theme && theme < mode, "{out}");
        assert!(out.contains("\n    \"theme\""), "{out}");
        assert_eq!(c.accounts.len(), 4, "the found folder is added once");
        // the same order again changes nothing
        assert_eq!(edit_text(&out, &set).unwrap(), out);
    }

    #[test]
    fn reset_order_removes_orders_and_mode() {
        let manual = edit_text(ORDER_TEXT, &ConfigEdit::SetOrder(vec![PathBuf::from("C:\\b"), PathBuf::from("C:\\a")])).unwrap();
        let out = edit_text(&manual, &ConfigEdit::ResetOrder).unwrap();
        let c = config::parse(&out).unwrap();
        assert_eq!(c.account_order, config::AccountOrder::Auto);
        let get = |p: &str| c.accounts.iter().find(|a| a.path == Path::new(p)).unwrap();
        // the hand-written orders from before the drag come back, the others are gone
        assert_eq!((get("C:\\a").order, get("C:\\h").order), (100, 5), "{out}");
        assert!(!get("C:\\b").order_set && get("C:\\b").order == 0, "{out}");
        assert!(!out.contains("account_order") && !out.contains("auto_order"), "{out}");
        assert!(c.accounts.iter().any(|a| a.hidden), "the hidden account stays hidden");
        assert!(out.contains("\"x\": true"));
        // a second reset (automatic order already) changes nothing
        assert_eq!(edit_text(&out, &ConfigEdit::ResetOrder).unwrap(), out);
        // through the safe write: a backup is made
        let d = dir("order");
        let p = d.join("config.json");
        std::fs::write(&p, ORDER_TEXT).unwrap();
        apply(&p, &ConfigEdit::SetOrder(vec![PathBuf::from("C:\\b")])).unwrap();
        assert_eq!(std::fs::read_to_string(p.with_file_name("config.json.bak")).unwrap(), ORDER_TEXT);
        assert_eq!(config::load(&p).0.account_order, config::AccountOrder::Manual);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reset_order_brings_back_hand_written_order() {
        let text = "{\"accounts\": [{\"path\": \"C:\\\\a\", \"order\": 100}, {\"path\": \"C:\\\\b\"}]}\n";
        let (a, b) = (PathBuf::from("C:\\a"), PathBuf::from("C:\\b"));
        let manual = edit_text(text, &ConfigEdit::SetOrder(vec![b.clone(), a.clone()])).unwrap();
        // a second drag in the manual order does not touch the kept value
        let again = edit_text(&manual, &ConfigEdit::SetOrder(vec![a.clone(), b.clone()])).unwrap();
        assert!(again.contains("\"auto_order\": 100") && !again.contains("\"auto_order\": 10,"), "{again}");
        assert_eq!(again.matches("auto_order").count(), 1, "{again}");
        let out = edit_text(&again, &ConfigEdit::ResetOrder).unwrap();
        let c = config::parse(&out).unwrap();
        let get = |p: &PathBuf| c.accounts.iter().find(|x| &x.path == p).unwrap();
        assert!(get(&a).order_set && get(&a).order == 100, "{out}");
        assert!(!get(&b).order_set, "{out}");
        assert!(!out.contains("auto_order") && !out.contains("account_order"), "{out}");
    }

    #[test]
    fn a_look_is_written_next_to_everything_else() {
        let text = "{\n  \"mine\": 1,\n  \"theme\": \"dark\",\n  \"look\": \"something newer\"\n}\n";
        for look in Look::ALL {
            let new = edit_text(text, &ConfigEdit::Look(look)).unwrap();
            let c = config::parse(&new).unwrap();
            assert_eq!((c.look, c.theme), (look, ThemeSetting::Dark));
            assert_eq!(new, text.replace("something newer", look.name()));
        }
        let c = config::Config { look: Look::Bold, ..Default::default() };
        assert_eq!(config::parse(&config_text(&c)).unwrap().look, Look::Bold);
    }
}
