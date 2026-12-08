// Accounts: every Claude Code configuration folder the window watches.
// Found in %USERPROFILE%\.claude* (folders with a projects subfolder), in CLAUDE_CONFIG_DIR and in the settings
// (extra_dirs, accounts[].path). Name, kind, budget, notifications and order come from the settings.
use crate::config::{AccountConfig, AccountKind, Config};
use crate::json;
use crate::limits::Limits;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Name of the account in the folder %USERPROFILE%\.claude when the settings give none (the {folder} value).
pub const DEFAULT_ACCOUNT_NAME: &str = "default";

#[derive(Clone, Debug)]
pub struct Account {
    pub dir: PathBuf,
    /// Fingerprint of the folder (fingerprint()); stable key of the account.
    pub id: String,
    /// The {folder} value: "work" for .claude-work, DEFAULT_ACCOUNT_NAME for .claude, otherwise the last path part.
    pub folder: String,
    /// Final name shown in the window.
    pub name: String,
    /// E-mail of the signed-in account; read only when a template asks for {email}, never for API accounts.
    pub email: Option<String>,
    pub kind: AccountKind,
    pub monthly_budget_usd: Option<f64>,
    pub watch: bool,
    pub auto_select: bool,
    pub order: i64,
    /// `order` is written in config.json (in the manual order an account without it goes last).
    pub order_set: bool,
    /// Key of the account in the limits CSV.
    pub limits_key: String,
    /// Usage limits (crate::limits::assign_limits); always empty for API accounts.
    pub limits: Limits,
    /// In config.json but without a `projects` folder yet (just added, not signed in): shown at once as "No sessions yet".
    pub is_new: bool,
}

impl Account {
    /// Account with default settings for a folder (tests and folders without settings).
    pub fn sample(dir: &str, name: &str) -> Account {
        let dir = PathBuf::from(dir);
        Account {
            id: fingerprint(&dir),
            folder: folder_name(&dir),
            dir,
            name: name.into(),
            email: None,
            kind: AccountKind::Subscription,
            monthly_budget_usd: None,
            watch: true,
            auto_select: true,
            order: 0,
            order_set: false,
            limits_key: name.into(),
            limits: Limits::default(),
            is_new: false,
        }
    }
    pub fn is_api(&self) -> bool {
        self.kind == AccountKind::Api
    }
    /// Last part of the folder path as written on disk (".claude-work").
    pub fn dir_name(&self) -> String {
        self.dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| self.dir.display().to_string())
    }
}

/// Folder path in one comparable form: absolute, without \\?\, with \ only, without a trailing \ (except C:\), lower case.
/// No canonicalize: it is slow and breaks network paths.
pub fn normalize_dir(p: &Path) -> String {
    let abs = if p.is_absolute() || p.to_string_lossy().starts_with('\\') {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|c| c.join(p)).unwrap_or_else(|_| p.to_path_buf())
    };
    let mut s = abs.to_string_lossy().replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '\\' && out.ends_with('\\') {
            continue;
        }
        out.push(c);
    }
    while out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }
    out.to_lowercase()
}

/// FNV-1a 64 over the normalized folder path, 16 lower-case hex characters. The same value names the limits file of the folder.
pub fn fingerprint(p: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in normalize_dir(p).bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The {folder} value: ".claude" gives DEFAULT_ACCOUNT_NAME, ".claude-x", ".claude_x" and ".claude.x" give "x",
/// any other folder its last path part.
pub fn folder_name(dir: &Path) -> String {
    let last = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
    if last.len() >= 7 && last.is_char_boundary(7) && last[..7].eq_ignore_ascii_case(".claude") {
        let rest = &last[7..];
        if rest.is_empty() {
            return DEFAULT_ACCOUNT_NAME.into();
        }
        if let Some(x) = rest.strip_prefix(['-', '_', '.']).filter(|x| !x.is_empty()) {
            return x.to_string();
        }
    }
    last
}

/// Whether the folder is a direct child of home whose name starts with ".claude" (any case).
fn is_claude_name(name: &str) -> bool {
    name.len() >= 7 && name.is_char_boundary(7) && name[..7].eq_ignore_ascii_case(".claude")
}

/// File with the e-mail of the account: home\.claude.json for home\.claude, otherwise <dir>\.claude.json.
pub fn email_file(home: Option<&Path>, dir: &Path) -> PathBuf {
    match home {
        Some(h) if normalize_dir(&h.join(".claude")) == normalize_dir(dir) => h.join(".claude.json"),
        _ => dir.join(".claude.json"),
    }
}

/// oauthAccount.emailAddress from a .claude.json file (nothing else is read from it).
pub fn read_email(file: &Path) -> Option<String> {
    let t = std::fs::read_to_string(file).ok()?;
    let o = json::parse(json::strip_bom(&t))?;
    let e = o.get("oauthAccount").get("emailAddress").s()?.trim().to_string();
    (!e.is_empty()).then_some(e)
}

/// E-mails by file, read again only when the file's change time changes (.claude.json can be large).
#[derive(Default)]
pub struct EmailCache {
    files: HashMap<PathBuf, (Option<std::time::SystemTime>, Option<String>)>,
}

impl EmailCache {
    pub fn get(&mut self, file: &Path) -> Option<String> {
        let m = std::fs::metadata(file).and_then(|m| m.modified()).ok();
        if let Some((seen, e)) = self.files.get(file) {
            if *seen == m {
                return e.clone();
            }
        }
        let e = if m.is_some() { read_email(file) } else { None };
        self.files.insert(file.to_path_buf(), (m, e.clone()));
        e
    }
}

/// Fills a name or key template: {folder}, {email} (part before @, without an e-mail the folder value) and {name}.
pub fn render_template(template: &str, folder: &str, email: Option<&str>, name: Option<&str>) -> String {
    let user = email.and_then(|e| e.split('@').next()).filter(|u| !u.is_empty()).unwrap_or(folder);
    let mut s = template.replace("{folder}", folder).replace("{email}", user);
    if let Some(n) = name {
        s = s.replace("{name}", n);
    }
    let s = s.trim().to_string();
    if s.is_empty() {
        folder.to_string()
    } else {
        s
    }
}

/// Finds the accounts (reads the disk, the e-mail through EmailCache). The caller passes the environment (USERPROFILE, CLAUDE_CONFIG_DIR).
pub fn find_accounts(home: Option<&Path>, env_config_dir: Option<&Path>, cfg: &Config, emails: &mut EmailCache) -> Vec<Account> {
    find_accounts_with(home, env_config_dir, cfg, &mut |f| emails.get(f))
}

/// Like find_accounts with a given e-mail reader (tests count its calls).
pub fn find_accounts_with(home: Option<&Path>, env_config_dir: Option<&Path>, cfg: &Config, email: &mut dyn FnMut(&Path) -> Option<String>) -> Vec<Account> {
    // 1. folders .claude* in home with projects (files such as .claude.json are not folders)
    let mut found: Vec<PathBuf> = Vec::new();
    if let Some(h) = home {
        if let Ok(rd) = std::fs::read_dir(h) {
            let mut v: Vec<PathBuf> = rd
                .flatten()
                .filter(|e| is_claude_name(&e.file_name().to_string_lossy()) && e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.path())
                .filter(|p| p.join("projects").is_dir())
                .collect();
            v.sort_by_key(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()));
            found.extend(v);
        }
    }
    // 2. CLAUDE_CONFIG_DIR with projects
    if let Some(d) = env_config_dir.filter(|d| d.join("projects").is_dir()) {
        found.push(d.to_path_buf());
    }
    // 3. folders from the settings, also without projects (a new account shows up at once)
    for d in cfg.extra_dirs.iter().chain(cfg.accounts.iter().map(|a| &a.path)) {
        if d.is_dir() {
            found.push(d.clone());
        }
    }
    // 4. duplicates by the normalized path, the first one wins; 5. settings of the folder, hidden ones dropped
    let mut seen = std::collections::HashSet::new();
    let defaults = AccountConfig::new(PathBuf::new());
    let mut out = Vec::new();
    for dir in found {
        let key = normalize_dir(&dir);
        if !seen.insert(key.clone()) {
            continue;
        }
        let ac = cfg.accounts.iter().find(|a| normalize_dir(&a.path) == key).unwrap_or(&defaults);
        if ac.hidden {
            continue;
        }
        let in_config = cfg.accounts.iter().any(|a| normalize_dir(&a.path) == key);
        let dir_has_projects = dir.join("projects").is_dir();
        let folder = folder_name(&dir);
        let name_t = ac.name.as_deref().unwrap_or(&cfg.default_name);
        let key_t = ac.limits_key.as_deref().unwrap_or(&cfg.default_limits_key);
        let api = ac.kind == AccountKind::Api;
        // the e-mail is personal data: read only when a template asks for it, and never for API accounts
        let mail = if !api && (name_t.contains("{email}") || key_t.contains("{email}")) { email(&email_file(home, &dir)) } else { None };
        let name = render_template(name_t, &folder, mail.as_deref(), None);
        let limits_key = render_template(key_t, &folder, mail.as_deref(), Some(&name));
        // the key above keeps the plain value; only the shown name of the unnamed main folder is translated
        let name = if name == DEFAULT_ACCOUNT_NAME { crate::i18n::tr(crate::i18n::Key::AccountDefault).to_string() } else { name };
        out.push(Account {
            id: fingerprint(&dir),
            dir,
            folder,
            name,
            email: mail,
            kind: ac.kind,
            monthly_budget_usd: ac.monthly_budget_usd.filter(|b| *b > 0.0),
            watch: ac.watch,
            auto_select: ac.auto_select,
            order: ac.order,
            order_set: ac.order_set,
            limits_key,
            limits: Limits::default(),
            is_new: !dir_has_projects && in_config,
        });
    }
    // 7. by order; the window sorts equal orders by the newest activity after the scan
    out.sort_by_key(|a| a.order);
    out
}

/// Display order of account indexes. Automatic: ascending order, then the newest activity first. Manual
/// (account_order "manual"): ascending order only, the activity is ignored; an account without `order` goes last.
pub fn display_order(accounts: &[Account], last_activity: &[Option<i64>], indexes: &mut [usize], manual: bool) {
    if manual {
        indexes.sort_by_key(|&i| (if accounts[i].order_set { accounts[i].order } else { i64::MAX }, i));
    } else {
        indexes.sort_by_key(|&i| (accounts[i].order, std::cmp::Reverse(last_activity.get(i).copied().flatten().unwrap_or(0))));
    }
}

/// Why a short account name (Add account…) was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum NameError {
    /// Not 1 to 30 letters, digits or hyphens, or a hyphen at the start or the end.
    Bad,
    /// A name Windows reserves for devices (CON, NUL, COM1…) or "default" (the name of the main .claude folder).
    Reserved(String),
}

/// Longest short account name.
pub const ACCOUNT_NAME_MAX: usize = 30;

/// Checks a short account name before anything else is done with it: trimmed, 1 to 30 ASCII letters, digits or
/// hyphens, no hyphen at the start or the end, not a reserved name. Only such a name ever goes into a folder name.
pub fn validate_account_name(s: &str) -> Result<String, NameError> {
    let s = s.trim();
    let ok =
        !s.is_empty() && s.len() <= ACCOUNT_NAME_MAX && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !s.starts_with('-') && !s.ends_with('-');
    if !ok {
        return Err(NameError::Bad);
    }
    let up = s.to_ascii_uppercase();
    let device = matches!(up.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((up.starts_with("COM") || up.starts_with("LPT")) && up.len() == 4 && up.as_bytes()[3].is_ascii_digit() && up.as_bytes()[3] != b'0');
    if device || up == DEFAULT_ACCOUNT_NAME.to_ascii_uppercase() {
        return Err(NameError::Reserved(s.to_string()));
    }
    Ok(s.to_string())
}

/// The folder of a new account: home\.claude-<name> (the name already checked by validate_account_name).
pub fn new_account_dir(home: &Path, name: &str) -> PathBuf {
    home.join(format!(".claude-{name}"))
}

/// Creates home\.claude-<name> when it does not exist. Returns the folder and whether it was created now (an existing
/// folder is fine; a file with that name is an error). Nothing inside the folder is read or written.
pub fn create_account_dir(home: &Path, name: &str) -> Result<(PathBuf, bool), String> {
    let name = validate_account_name(name).map_err(|_| "bad name".to_string())?;
    let dir = new_account_dir(home, &name);
    #[cfg(test)]
    {
        let root = std::env::temp_dir().join("trayhawk");
        assert!(dir.starts_with(&root), "tests write only under {}: {}", root.display(), dir.display());
    }
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() => Ok((dir, false)),
        Ok(_) => Err(format!("{} exists and is not a folder", dir.display())),
        Err(_) => {
            if !home.is_dir() {
                return Err(format!("{} is not a folder", home.display()));
            }
            std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
            Ok((dir, true))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_with;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn account_dir(d: &Path) {
        std::fs::create_dir_all(d.join("projects")).unwrap();
    }

    fn config(json: &str) -> Config {
        parse_with(json, &|_| None).unwrap()
    }

    /// A JSON string literal of a path (backslashes escaped).
    fn js(p: &Path) -> String {
        json::write(&json::J::Str(p.display().to_string()))
    }

    #[test]
    fn find_accounts_dirs_env_extra_dedupe() {
        let root = temp_dir("accounts");
        let home = root.join("home");
        account_dir(&home.join(".claude"));
        account_dir(&home.join(".claude-work"));
        account_dir(&home.join(".Claude_Lab"));
        std::fs::create_dir_all(home.join(".claude-empty")).unwrap(); // no projects: not an account
        std::fs::create_dir_all(home.join("other").join("projects")).unwrap(); // not .claude*: not an account
        std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"alice@example.com"}}"#).unwrap();
        std::fs::write(home.join(".claude.json.backup"), "{}").unwrap();
        let env_dir = root.join("elsewhere").join("cc-config");
        account_dir(&env_dir);
        let extra = root.join("extra-account");
        std::fs::create_dir_all(&extra).unwrap(); // from the settings: shown even without projects
        let missing = root.join("missing");
        // the same folder written differently: forward slashes, other case and a trailing slash
        let work_again = home.join(".claude-work").display().to_string().replace('\\', "/").to_uppercase() + "/";
        let cfg = config(&format!(
            r#"{{"extra_dirs":[{},{},{}],"accounts":[{{"path":{},"name":"Work","order":-1}},{{"path":{},"name":"Env"}}]}}"#,
            js(&extra),
            js(&missing),
            js(Path::new(&work_again)),
            js(Path::new(&work_again)),
            js(&env_dir),
        ));
        let mut calls = 0;
        let v = find_accounts_with(Some(&home), Some(&env_dir), &cfg, &mut |_| {
            calls += 1;
            None
        });
        let names: Vec<&str> = v.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Work", "default", "Lab", "Env", "extra-account"], "{names:?}");
        assert_eq!(calls, 0, "no {{email}} template: .claude.json is never opened");
        // the first spelling of a folder wins and keeps its own path
        assert_eq!(v[0].dir, home.join(".claude-work"));
        assert_eq!(v[0].id, fingerprint(&home.join(".claude-work")));
        assert_eq!(v[0].dir_name(), ".claude-work");
        // CLAUDE_CONFIG_DIR given twice (environment and settings) appears once
        assert_eq!(v.iter().filter(|a| a.dir == env_dir).count(), 1);
        // without home only the environment and settings folders remain
        let v = find_accounts_with(None, Some(&env_dir), &cfg, &mut |_| None);
        assert_eq!(v.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Work", "Env", "extra-account"]);
        // environment folder without projects is ignored
        let no_projects = root.join("no-projects");
        std::fs::create_dir_all(&no_projects).unwrap();
        let v = find_accounts_with(Some(&home), Some(&no_projects), &Config::default(), &mut |_| None);
        assert_eq!(v.len(), 3);
        // an empty home gives no accounts
        let empty = root.join("empty-home");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(find_accounts_with(Some(&empty), None, &Config::default(), &mut |_| None).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_name_and_fingerprint() {
        assert_eq!(folder_name(Path::new(r"C:\Users\Alice\.claude")), DEFAULT_ACCOUNT_NAME);
        assert_eq!(folder_name(Path::new(r"C:\Users\Alice\.claude-work")), "work");
        assert_eq!(folder_name(Path::new(r"C:\Users\Alice\.claude_lab")), "lab");
        assert_eq!(folder_name(Path::new(r"C:\Users\Alice\.CLAUDE.x")), "x");
        assert_eq!(folder_name(Path::new(r"C:\Users\Alice\.claude-")), ".claude-");
        assert_eq!(folder_name(Path::new(r"C:\Users\Alice\.claudex")), ".claudex");
        assert_eq!(folder_name(Path::new(r"D:\cc\team-config")), "team-config");
        assert_eq!(folder_name(Path::new(r"D:\cc\team-config\")), "team-config");
        // one folder, three spellings: one fingerprint
        let a = fingerprint(Path::new(r"C:\Users\Alice\.claude"));
        assert_eq!(a, fingerprint(Path::new("c:/users/alice/.claude/")));
        assert_eq!(a, fingerprint(Path::new(r"\\?\C:\Users\Alice\.claude")));
        assert_eq!(a, fingerprint(Path::new(r"C:\Users\\Alice\.claude")));
        assert_ne!(a, fingerprint(Path::new(r"C:\Users\Alice\.claude-work")));
        assert_eq!(a.len(), 16);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(normalize_dir(Path::new(r"C:\")), r"c:\");
        assert_eq!(normalize_dir(Path::new("C:/A/B//")), r"c:\a\b");
        // FNV-1a 64 of the empty input is the offset basis; of "a" the published test vector
        let fnv = |s: &str| s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3));
        assert_eq!(fnv("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fingerprint(Path::new(r"C:\x")), format!("{:016x}", fnv(r"c:\x")));
    }

    #[test]
    fn name_templates_email_opt_in() {
        let root = temp_dir("email");
        let home = root.join("home");
        account_dir(&home.join(".claude"));
        account_dir(&home.join(".claude-work"));
        account_dir(&home.join(".claude-billing"));
        let read: std::cell::RefCell<Vec<PathBuf>> = Default::default();
        let mut reader = |f: &Path| {
            read.borrow_mut().push(f.to_path_buf());
            if f.parent() == Some(home.as_path()) {
                Some("Alice.Smith@example.com".to_string())
            } else {
                None
            }
        };
        // default templates: no e-mail is read
        let v = find_accounts_with(Some(&home), None, &Config::default(), &mut reader);
        assert_eq!(v.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["default", "billing", "work"]);
        assert_eq!(v.iter().map(|a| a.limits_key.as_str()).collect::<Vec<_>>(), vec!["default", "billing", "work"], "{{name}} is the final name");
        assert!(v.iter().all(|a| a.email.is_none()));
        assert!(read.borrow().is_empty());
        // {email} in the name: read for subscription accounts only; .claude reads home\.claude.json
        let cfg = config(&format!(
            r#"{{"default_name":"{{email}}","accounts":[{{"path":{},"name":"{{email}} · main","limits_key":"main"}},{{"path":{},"kind":"api","name":"API"}}]}}"#,
            js(&home.join(".claude")),
            js(&home.join(".claude-billing")),
        ));
        let v = find_accounts_with(Some(&home), None, &cfg, &mut reader);
        let by = |d: &str| v.iter().find(|a| a.dir_name() == d).unwrap();
        assert_eq!(by(".claude").name, "Alice.Smith · main");
        assert_eq!(by(".claude").email.as_deref(), Some("Alice.Smith@example.com"));
        assert_eq!(by(".claude").limits_key, "main");
        assert_eq!(by(".claude-work").name, "work", "without an e-mail {{email}} falls back to the folder");
        assert_eq!(by(".claude-billing").name, "API");
        assert!(by(".claude-billing").email.is_none());
        assert_eq!(*read.borrow(), vec![home.join(".claude.json"), home.join(".claude-work").join(".claude.json")]);
        // only the key asks for {email}: read as well
        read.borrow_mut().clear();
        let cfg = config(r#"{"default_limits_key":"{email}"}"#);
        let v = find_accounts_with(Some(&home), None, &cfg, &mut reader);
        assert_eq!(read.borrow().len(), 3);
        assert_eq!(v.iter().find(|a| a.dir_name() == ".claude").unwrap().limits_key, "Alice.Smith");
        assert_eq!(render_template("{email} ({folder})", "work", Some("bob@example.com"), None), "bob (work)");
        assert_eq!(render_template("  ", "work", None, None), "work");
        // the real reader takes only oauthAccount.emailAddress, a BOM is allowed
        let f = root.join("c.json");
        std::fs::write(&f, "\u{feff}{\"numStartups\":3,\"oauthAccount\":{\"emailAddress\":\"carol@example.com\"}}").unwrap();
        assert_eq!(read_email(&f).as_deref(), Some("carol@example.com"));
        let mut cache = EmailCache::default();
        assert_eq!(cache.get(&f).as_deref(), Some("carol@example.com"));
        assert_eq!(cache.get(&root.join("none.json")), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn order_and_hidden() {
        let root = temp_dir("order");
        let home = root.join("home");
        for d in [".claude", ".claude-a", ".claude-b", ".claude-secret"] {
            account_dir(&home.join(d));
        }
        let cfg = config(&format!(
            r#"{{"accounts":[{{"path":{},"order":100,"name":"main"}},{{"path":{},"hidden":true}},{{"path":{},"order":-5,"kind":"api","monthly_budget_usd":190}},{{"path":{},"monthly_budget_usd":0}}]}}"#,
            js(&home.join(".claude")),
            js(&home.join(".claude-secret")),
            js(&home.join(".claude-b")),
            js(&home.join(".claude-a")),
        ));
        let v = find_accounts_with(Some(&home), None, &cfg, &mut |_| None);
        assert_eq!(v.iter().map(|a| a.dir_name()).collect::<Vec<_>>(), vec![".claude-b", ".claude-a", ".claude"]);
        assert!(v[0].is_api());
        assert_eq!(v[0].monthly_budget_usd, Some(190.0));
        assert_eq!(v[1].monthly_budget_usd, None, "a budget of 0 draws no bar");
        // equal order: the newer activity first; the main account stays last
        let mut idx = vec![0, 1, 2];
        let mut accounts = v.clone();
        accounts[0].order = 0;
        display_order(&accounts, &[Some(10), Some(50), Some(99)], &mut idx, false);
        assert_eq!(idx, vec![1, 0, 2]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn display_order_manual_ignores_activity_unset_last() {
        let mut accounts: Vec<Account> = ["a", "b", "c", "d"].iter().map(|n| Account::sample(&format!("C:\\{n}"), n)).collect();
        for (a, o) in accounts.iter_mut().zip([Some(20), None, Some(10), Some(10)]) {
            a.order = o.unwrap_or(0);
            a.order_set = o.is_some();
        }
        let activity = [Some(1), Some(999), Some(5), Some(500)];
        let mut idx = vec![0, 1, 2, 3];
        display_order(&accounts, &activity, &mut idx, true);
        // by order only (equal orders keep their place), the new folder without order last, activity ignored
        assert_eq!(idx, vec![2, 3, 0, 1]);
        // the automatic order: b (order 0) first, then by order with the newer activity first
        let mut idx = vec![0, 1, 2, 3];
        display_order(&accounts, &activity, &mut idx, false);
        assert_eq!(idx, vec![1, 3, 2, 0]);
    }

    #[test]
    fn account_name_rules() {
        let thirty = "a".repeat(30);
        for ok in ["work", "a", "w-1", " work ", thirty.as_str(), "Work2"] {
            assert_eq!(validate_account_name(ok), Ok(ok.trim().to_string()), "{ok}");
        }
        let long = "a".repeat(31);
        for bad in ["", "   ", long.as_str(), "-x", "x-", "a b", "\u{fc}", "a/b", "..", "a\\b", "a.b", "a_b", "a;b", "a'b", "a\"b", "j\u{e1}n"] {
            assert_eq!(validate_account_name(bad), Err(NameError::Bad), "{bad}");
        }
        for r in ["con", "LPT1", "Default", "nul", "com9", "Aux"] {
            assert!(matches!(validate_account_name(r), Err(NameError::Reserved(_))), "{r}");
        }
        // COM0 and COM10 are not devices
        assert!(validate_account_name("com0").is_ok() && validate_account_name("com10").is_ok());
        assert_eq!(new_account_dir(Path::new("C:\\Users\\J\u{e1}n"), "work"), PathBuf::from("C:\\Users\\J\u{e1}n\\.claude-work"));
    }

    #[test]
    fn create_account_dir_and_new_account_without_projects() {
        let root = std::env::temp_dir().join("trayhawk").join(format!("acc-new-{}", std::process::id()));
        let home = root.join("sonda \u{10d} 1");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&home).unwrap();
        let (d, created) = create_account_dir(&home, "work").unwrap();
        assert!(created && d.is_dir() && d.ends_with(".claude-work"));
        assert_eq!(create_account_dir(&home, "work").unwrap(), (d.clone(), false));
        std::fs::write(home.join(".claude-file"), b"x").unwrap();
        assert!(create_account_dir(&home, "file").is_err());
        assert!(create_account_dir(&home, "-bad").is_err());
        assert!(!home.join(".claude--bad").exists());
        // a folder in config.json without projects is found at once and marked new ("No sessions yet")
        let mut cfg = Config::default();
        cfg.accounts.push(AccountConfig::new(d.clone()));
        let found = find_accounts_with(None, None, &cfg, &mut |_| None);
        assert_eq!(found.len(), 1);
        assert!(found[0].is_new);
        std::fs::create_dir(d.join("projects")).unwrap();
        assert!(!find_accounts_with(None, None, &cfg, &mut |_| None)[0].is_new);
        let _ = std::fs::remove_dir_all(&root);
    }
}
