// Writing config.json from the settings window. Every change is one ConfigEdit applied to the file as it is on disk right
// now, so a change made elsewhere in the meantime stays. Only the touched key changes: unknown fields and the order of
// keys stay (the file is written again with its own indentation and line ends; a UTF-8 BOM stays).
// Fails closed: a file that is not valid JSON, not an object or not valid settings is never overwritten. The old file is
// copied to config.json.bak first, the new text goes to a temporary file that is flushed and renamed over config.json,
// then read back; when it does not give the expected settings, the original bytes are put back.
use crate::accounts::normalize_dir;
use crate::config::{self, AccountKind, LangSetting, ThemeSetting};
use crate::json::{self, J};
use std::path::{Path, PathBuf};

/// Largest settings file the window edits (the same limit as settings.json).
const MAX_BYTES: u64 = 4 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum ConfigEdit {
    Language(LangSetting),
    Theme(ThemeSetting),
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
}

#[derive(Clone, Debug, PartialEq)]
pub enum WriteError {
    /// The file is not valid settings; nothing was written.
    Invalid(String),
    Io(String),
    /// The file read back did not give the change; the original was put back.
    Verify,
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            WriteError::Invalid(e) => write!(f, "config.json is not valid, nothing was saved: {e}"),
            WriteError::Io(e) => write!(f, "config.json could not be saved: {e}"),
            WriteError::Verify => write!(f, "config.json did not read back as saved, the previous file was restored"),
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
            o.push(("order".into(), J::Num(a.order as f64)));
            J::Obj(o)
        })
        .collect();
    let n = &c.notifications;
    let root = J::Obj(vec![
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
        (
            "notifications".into(),
            J::Obj(vec![("waiting".into(), J::Bool(n.waiting)), ("started".into(), J::Bool(n.started)), ("finished".into(), J::Bool(n.finished))]),
        ),
        ("accounts".into(), J::Arr(accounts)),
    ]);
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
    #[cfg(test)]
    test_guard(path);
    let io = |e: std::io::Error| WriteError::Io(e.to_string());
    let original = match std::fs::metadata(path) {
        Ok(m) if m.len() > MAX_BYTES => return Err(WriteError::Invalid("larger than 4 MB".into())),
        Ok(_) => Some(std::fs::read(path).map_err(io)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
    };
    let text = match &original {
        Some(b) => String::from_utf8(b.clone()).map_err(|_| WriteError::Invalid("not UTF-8".into()))?,
        None => String::new(),
    };
    let mut new = text;
    for edit in edits {
        new = edit_text(&new, edit)?;
    }
    let expected = config::parse(&new).map_err(WriteError::Invalid)?;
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
        c.accounts.push(a);
        c.notifications.started = false;
        let back = config::parse(&config_text(&c)).unwrap();
        assert_eq!(back.accounts, c.accounts);
        assert_eq!((back.language, back.notifications), (c.language, c.notifications));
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
}
