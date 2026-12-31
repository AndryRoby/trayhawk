// The menu of the tray icon (right click): Show, Refresh limits now (only with limits_refresh_command), Settings, Enable
// limits and alerts (one item per account), Open config folder, Quit. Only the item list and the command ids live here (no Win32), so the tests cover them; the window builds
// the Win32 menu from the list and runs the command.
use crate::config::Look;
use crate::i18n::{t, tf, Key, Lang};
use crate::setup::Plan;
use std::path::{Path, PathBuf};

const ID_SHOW: u32 = 1;
const ID_SETTINGS: u32 = 2;
const ID_OPEN_CONFIG: u32 = 3;
const ID_QUIT: u32 = 4;
const ID_REFRESH: u32 = 6;
/// Account i of the "Enable limits and alerts" submenu has the id TOGGLE_BASE + i.
/// The three looks from here on, in the order of Look::ALL.
const LOOK_BASE: u32 = 20;
const TOGGLE_BASE: u32 = 100;
const TOGGLE_MAX: u32 = 900;
/// Account i of the "Messages to working sessions" submenu.
const MESSAGES_BASE: u32 = 1000;
const MESSAGES_MAX: u32 = 1800;

/// Ids of the menu on an account header in the main window (right click or Shift+F10).
pub const HDR_OPEN_CLAUDE: u32 = 10;
pub const HDR_OPEN_FOLDER: u32 = 11;
pub const HDR_SETTINGS: u32 = 12;

/// A command of the account header menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderCmd {
    OpenClaude,
    OpenFolder,
    Settings,
}

/// The account header menu: Open Claude Code, Open folder, Settings…. In the demo the first two are grayed (the
/// made-up folders are not real accounts).
pub fn header_menu_in(lang: Lang, demo: bool) -> Vec<MenuItem> {
    let mut v = vec![MenuItem::command(HDR_OPEN_CLAUDE, t(lang, Key::MenuOpenClaude)), MenuItem::command(HDR_OPEN_FOLDER, t(lang, Key::MenuOpenFolder))];
    if demo {
        for it in &mut v {
            it.enabled = false;
        }
    }
    v.push(MenuItem { separator: true, ..Default::default() });
    v.push(MenuItem::command(HDR_SETTINGS, t(lang, Key::MenuSettingsDots)));
    v
}

/// The command of an account header menu id.
pub fn header_command(id: u32) -> Option<HeaderCmd> {
    match id {
        HDR_OPEN_CLAUDE => Some(HeaderCmd::OpenClaude),
        HDR_OPEN_FOLDER => Some(HeaderCmd::OpenFolder),
        HDR_SETTINGS => Some(HeaderCmd::Settings),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCmd {
    Show,
    Settings,
    /// Turn the limits and alerts of account i on (with consent) or off (Undo).
    Toggle(usize),
    /// Turn the messages to working sessions of account i on (with consent) or off (Undo).
    Messages(usize),
    OpenConfigFolder,
    Quit,
    /// Run `limits_refresh_command` (crate::refresh).
    RefreshLimits,
    /// Draw the windows in this look.
    Look(Look),
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MenuItem {
    /// 0 for separators, submenus and grayed notes.
    pub id: u32,
    pub text: String,
    pub checked: bool,
    /// One of a group of which exactly one is checked (a dot instead of a check mark).
    pub one_of: bool,
    pub enabled: bool,
    pub separator: bool,
    pub children: Vec<MenuItem>,
}

impl MenuItem {
    fn command(id: u32, text: &str) -> MenuItem {
        MenuItem { id, text: text.into(), enabled: true, ..Default::default() }
    }
    fn note(text: &str) -> MenuItem {
        MenuItem { text: text.into(), ..Default::default() }
    }
}

/// An account in the submenu: its name, folder and whether TrayHawk is on in its settings.json.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuAccount {
    pub name: String,
    pub dir: PathBuf,
    /// Some of our entries are there (on or partly on): checked, and a click offers Undo.
    pub on: bool,
    /// Only partly on (an entry was removed by hand): the item says so.
    pub partial: bool,
    /// Its sessions take messages while they work.
    pub messages: bool,
}

/// "Refresh limits now" in the menu: not there without `limits_refresh_command`, grayed ("Refreshing limits…") while the
/// command runs, so a second click cannot start a second process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refresh {
    Off,
    Ready,
    Running,
}

/// The menu in the current language.
pub fn build(accounts: &[MenuAccount], cli_found: bool, demo: bool, refresh: Refresh, look: Look) -> Vec<MenuItem> {
    let lang = crate::i18n::lang();
    let items = with_messages(lang, build_in(lang, accounts, cli_found, demo), accounts);
    with_refresh(lang, with_look(lang, items, look), refresh)
}

/// The menu with the submenu "Messages to working sessions" under the one of the limits: the same accounts, or the same
/// note when there is nothing to choose.
pub fn with_messages(lang: Lang, mut items: Vec<MenuItem>, accounts: &[MenuAccount]) -> Vec<MenuItem> {
    let Some(at) = items.iter().position(|i| !i.children.is_empty()) else { return items };
    let same = &items[at].children;
    let children = if same.iter().any(|c| c.id >= TOGGLE_BASE) {
        let one = |(i, a): (usize, &MenuAccount)| MenuItem {
            checked: a.messages,
            ..MenuItem::command(MESSAGES_BASE + i as u32, &format!("{} ({})", a.name, a.dir.display()))
        };
        accounts.iter().take((MESSAGES_MAX - MESSAGES_BASE) as usize).enumerate().map(one).collect()
    } else {
        same.clone()
    };
    items.insert(at + 1, MenuItem { text: t(lang, Key::MenuMessages).into(), enabled: true, children, ..Default::default() });
    items
}

/// The menu with the submenu "Look" under Settings; the look in use has a dot.
pub fn with_look(lang: Lang, mut items: Vec<MenuItem>, look: Look) -> Vec<MenuItem> {
    let name = |l: Look| match l {
        Look::Calm => Key::SetLookCalm,
        Look::Classic => Key::SetLookClassic,
        Look::Bold => Key::SetLookBold,
    };
    let children = Look::ALL
        .into_iter()
        .enumerate()
        .map(|(i, l)| MenuItem { checked: l == look, one_of: true, ..MenuItem::command(LOOK_BASE + i as u32, t(lang, name(l))) })
        .collect();
    let at = items.iter().position(|i| i.id == ID_SETTINGS).map_or(items.len(), |i| i + 1);
    items.insert(at, MenuItem { text: t(lang, Key::MenuLook).into(), enabled: true, children, ..Default::default() });
    items
}

/// The menu with "Refresh limits now" under Show (only when the command is set).
pub fn with_refresh(lang: Lang, mut items: Vec<MenuItem>, refresh: Refresh) -> Vec<MenuItem> {
    let item = match refresh {
        Refresh::Off => return items,
        Refresh::Ready => MenuItem::command(ID_REFRESH, t(lang, Key::MenuRefreshLimits)),
        Refresh::Running => MenuItem { enabled: false, ..MenuItem::command(ID_REFRESH, t(lang, Key::MenuRefreshRunning)) },
    };
    items.insert(1.min(items.len()), item);
    items
}

/// The menu in a given language. Without trayhawk-cli.exe next to the exe, and in the demo, the submenu has one grayed note.
pub fn build_in(lang: Lang, accounts: &[MenuAccount], cli_found: bool, demo: bool) -> Vec<MenuItem> {
    let children = if demo {
        vec![MenuItem::note(t(lang, Key::MenuDemo))]
    } else if !cli_found {
        vec![MenuItem::note(t(lang, Key::MenuNoCli))]
    } else if accounts.is_empty() {
        vec![MenuItem::note(t(lang, Key::MenuNoAccounts))]
    } else {
        accounts
            .iter()
            .take((TOGGLE_MAX - TOGGLE_BASE) as usize)
            .enumerate()
            .map(|(i, a)| {
                let label = format!("{} ({})", a.name, a.dir.display());
                let label = if a.partial { tf(lang, Key::MenuPartial, &[&label]) } else { label };
                MenuItem { checked: a.on || a.partial, ..MenuItem::command(TOGGLE_BASE + i as u32, &label) }
            })
            .collect()
    };
    vec![
        MenuItem::command(ID_SHOW, t(lang, Key::MenuShow)),
        MenuItem::command(ID_SETTINGS, t(lang, Key::MenuSettings)),
        MenuItem { text: t(lang, Key::MenuEnable).into(), enabled: true, children, ..Default::default() },
        MenuItem::command(ID_OPEN_CONFIG, t(lang, Key::MenuOpenConfig)),
        MenuItem { separator: true, ..Default::default() },
        MenuItem::command(ID_QUIT, t(lang, Key::MenuQuit)),
    ]
}

/// The consent question before enabling: the file, the exact list of changes (English, as `trayhawk-cli setup` prints
/// them), the backup and how to undo.
pub fn consent_body(lang: Lang, dir: &Path, plan: &Plan) -> String {
    let changes: Vec<String> = plan.changes.iter().map(|c| format!("- {c}")).collect();
    let backup = if plan.existed { tf(lang, Key::ConsentBackup, &[&dir.display().to_string()]) } else { String::new() };
    tf(lang, Key::ConsentBody, &[&plan.settings.display().to_string(), &changes.join("\n"), &backup])
}

/// The question before the messages are turned on, like `consent_body`.
pub fn messages_body(lang: Lang, dir: &Path, name: &str, plan: &Plan) -> String {
    let changes: Vec<String> = plan.changes.iter().map(|c| format!("- {c}")).collect();
    let backup = if plan.existed { tf(lang, Key::ConsentBackup, &[&dir.display().to_string()]) } else { String::new() };
    tf(lang, Key::MsgBody, &[name, &plan.settings.display().to_string(), &changes.join("\n"), &backup])
}

/// The command of a chosen menu id (0 = the menu was closed without a choice).
pub fn command(id: u32) -> Option<MenuCmd> {
    match id {
        ID_SHOW => Some(MenuCmd::Show),
        ID_SETTINGS => Some(MenuCmd::Settings),
        ID_OPEN_CONFIG => Some(MenuCmd::OpenConfigFolder),
        ID_QUIT => Some(MenuCmd::Quit),
        ID_REFRESH => Some(MenuCmd::RefreshLimits),
        i if (LOOK_BASE..LOOK_BASE + 3).contains(&i) => Some(MenuCmd::Look(Look::ALL[(i - LOOK_BASE) as usize])),
        i if (TOGGLE_BASE..TOGGLE_MAX).contains(&i) => Some(MenuCmd::Toggle((i - TOGGLE_BASE) as usize)),
        i if (MESSAGES_BASE..MESSAGES_MAX).contains(&i) => Some(MenuCmd::Messages((i - MESSAGES_BASE) as usize)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts() -> Vec<MenuAccount> {
        vec![
            MenuAccount { name: "work".into(), dir: PathBuf::from("C:\\Users\\a\\.claude-work"), on: true, partial: false, messages: false },
            MenuAccount { name: "personal".into(), dir: PathBuf::from("C:\\Users\\a\\.claude"), on: false, partial: false, messages: true },
        ]
    }

    #[test]
    fn partly_on_is_checked_and_named() {
        let mut a = accounts();
        a[1].partial = true;
        let m = build_in(Lang::En, &a, true, false);
        assert_eq!(m[2].children[1].text, "personal (C:\\Users\\a\\.claude) (partly on)");
        assert!(m[2].children[1].checked, "a click on a partly on folder offers Undo, so it shows checked");
        let sk = build_in(Lang::Sk, &a, true, false);
        assert_eq!(sk[2].children[1].text, "personal (C:\\Users\\a\\.claude) (\u{10d}iasto\u{10d}ne zapnut\u{e9})");
    }

    #[test]
    fn items_en_sk_order_and_checks() {
        let m = build_in(Lang::En, &accounts(), true, false);
        let texts: Vec<&str> = m.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["Show", "Settings", "Enable limits and alerts", "Open config folder", "", "Quit"]);
        assert!(m[4].separator && !m.iter().enumerate().any(|(i, x)| i != 4 && x.separator));
        assert_eq!(m.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 0, 3, 0, 4]);
        let sub = &m[2].children;
        assert_eq!(sub.len(), 2);
        assert_eq!(sub[0].text, "work (C:\\Users\\a\\.claude-work)");
        assert_eq!((sub[0].id, sub[0].checked, sub[0].enabled), (100, true, true));
        assert_eq!((sub[1].id, sub[1].checked, sub[1].enabled), (101, false, true));
        let sk = build_in(Lang::Sk, &accounts(), true, false);
        let texts: Vec<&str> = sk.iter().map(|i| i.text.as_str()).collect();
        let keys = [Key::MenuShow, Key::MenuSettings, Key::MenuEnable, Key::MenuOpenConfig];
        let want: Vec<&str> = keys.iter().map(|k| t(Lang::Sk, *k)).chain(["", t(Lang::Sk, Key::MenuQuit)]).collect();
        assert_eq!(texts, want);
        assert_ne!(texts[0], "Show");
        assert_eq!(sk[2].children[1].text, "personal (C:\\Users\\a\\.claude)");
    }

    #[test]
    fn grayed_without_cli_and_in_demo() {
        for (cli, demo, key) in [(false, false, Key::MenuNoCli), (true, true, Key::MenuDemo), (false, true, Key::MenuDemo)] {
            let m = build_in(Lang::En, &accounts(), cli, demo);
            let sub = &m[2].children;
            assert_eq!(sub.len(), 1);
            assert_eq!(sub[0].text, t(Lang::En, key));
            assert!(!sub[0].enabled && sub[0].id == 0 && !sub[0].checked);
            // the rest of the menu still works
            assert!(m[0].enabled && m[5].enabled);
        }
        let none = build_in(Lang::En, &[], true, false);
        assert_eq!(none[2].children[0].text, "No account folders found");
        assert!(!none[2].children[0].enabled);
    }

    #[test]
    fn consent_en_sk() {
        let dir = PathBuf::from("C:\\Users\\a\\.claude-work");
        let mut plan = Plan {
            settings: dir.join("settings.json"),
            existed: true,
            original: Vec::new(),
            new_bytes: Vec::new(),
            changes: vec!["add hooks: Stop".into(), "set statusLine".into()],
            already_on: false,
            status_line_before: None,
            hooks_existed: false,
            added_events: Vec::new(),
            status_command: String::new(),
        };
        let en = consent_body(Lang::En, &dir, &plan);
        assert!(en.starts_with("TrayHawk will change C:\\Users\\a\\.claude-work\\settings.json:\n- add hooks: Stop\n- set statusLine\nA backup"), "{en}");
        assert!(en.ends_with("Change the file now?"));
        let sk = consent_body(Lang::Sk, &dir, &plan);
        let backup = tf(Lang::Sk, Key::ConsentBackup, &["C:\\Users\\a\\.claude-work"]);
        let want = tf(Lang::Sk, Key::ConsentBody, &["C:\\Users\\a\\.claude-work\\settings.json", "- add hooks: Stop\n- set statusLine", &backup]);
        assert_eq!(sk, want);
        assert_ne!(sk, en);
        // a new file has no backup line
        plan.existed = false;
        assert!(!consent_body(Lang::En, &dir, &plan).contains("backup"));
    }

    #[test]
    fn messages_submenu_under_the_limits() {
        for lang in [Lang::En, Lang::Sk] {
            let m = with_messages(lang, build_in(lang, &accounts(), true, false), &accounts());
            assert_eq!((m[2].text.as_str(), m[3].text.as_str()), (t(lang, Key::MenuEnable), t(lang, Key::MenuMessages)));
            assert_eq!(
                m[3].children.iter().map(|c| (c.checked, command(c.id))).collect::<Vec<_>>(),
                [(false, Some(MenuCmd::Messages(0))), (true, Some(MenuCmd::Messages(1)))]
            );
            assert_eq!(m[3].children[1].text, "personal (C:\\Users\\a\\.claude)");
            // nothing to choose: the same grayed note
            for (cli, demo) in [(false, false), (true, true)] {
                let m = with_messages(lang, build_in(lang, &accounts(), cli, demo), &accounts());
                assert_eq!(m[3].children, m[2].children);
            }
        }
        assert_eq!((command(999), command(1799), command(1800)), (None, Some(MenuCmd::Messages(799)), None));
    }

    #[test]
    fn command_ids() {
        assert_eq!(command(0), None);
        assert_eq!(command(1), Some(MenuCmd::Show));
        assert_eq!(command(2), Some(MenuCmd::Settings));
        assert_eq!(command(3), Some(MenuCmd::OpenConfigFolder));
        assert_eq!(command(4), Some(MenuCmd::Quit));
        assert_eq!(command(5), None);
        assert_eq!(command(100), Some(MenuCmd::Toggle(0)));
        assert_eq!(command(101), Some(MenuCmd::Toggle(1)));
        assert_eq!(command(899), Some(MenuCmd::Toggle(799)));
        assert_eq!(command(900), None);
        // every id of a built menu maps back to its command
        let m = build_in(Lang::En, &accounts(), true, false);
        for (i, c) in m[2].children.iter().enumerate() {
            assert_eq!(command(c.id), Some(MenuCmd::Toggle(i)));
        }
    }

    #[test]
    fn look_submenu_under_settings_with_one_dot() {
        for (lang, name, names) in
            [(Lang::En, "Look", ["Calm", "Classic", "Bold"]), (Lang::Sk, "\u{160}t\u{fd}l", ["Pokojn\u{fd}", "Stredn\u{fd}", "Odv\u{e1}\u{17e}ny"])]
        {
            for look in Look::ALL {
                let m = with_look(lang, build_in(lang, &[], true, false), look);
                let i = m.iter().position(|i| i.text == name).unwrap();
                assert_eq!(command(m[i - 1].id), Some(MenuCmd::Settings));
                assert_eq!(m[i].children.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), names);
                let on: Vec<_> = m[i].children.iter().filter(|c| c.checked).map(|c| command(c.id)).collect();
                assert_eq!(on, [Some(MenuCmd::Look(look))]);
                assert!(m[i].children.iter().all(|c| c.one_of && c.enabled));
            }
        }
    }

    #[test]
    fn refresh_item_only_when_set_en_sk() {
        let texts = |v: &[MenuItem]| v.iter().map(|i| i.text.clone()).collect::<Vec<_>>();
        // not set: the menu is exactly the one without the item
        let base = build_in(Lang::En, &accounts(), true, false);
        assert_eq!(with_refresh(Lang::En, base.clone(), Refresh::Off), base);
        assert!(!texts(&base).iter().any(|s| s.contains("Refresh")));
        // set: under Show, its id runs the command, nothing else moves
        let m = with_refresh(Lang::En, base.clone(), Refresh::Ready);
        assert_eq!(texts(&m), ["Show", "Refresh limits now", "Settings", "Enable limits and alerts", "Open config folder", "", "Quit"]);
        assert!(m[1].enabled && !m[1].checked && m[1].children.is_empty());
        assert_eq!(command(m[1].id), Some(MenuCmd::RefreshLimits));
        assert_eq!(m[3].children, base[2].children);
        // running: grayed, so a second click does not start a second process
        let r = with_refresh(Lang::En, base, Refresh::Running);
        assert_eq!((r[1].text.as_str(), r[1].enabled), ("Refreshing limits\u{2026}", false));
        // Slovak: the same place, the Slovak texts
        let sk = with_refresh(Lang::Sk, build_in(Lang::Sk, &accounts(), true, false), Refresh::Ready);
        assert_eq!(sk[1].text, t(Lang::Sk, Key::MenuRefreshLimits));
        assert_ne!(sk[1].text, "Refresh limits now");
        assert_eq!(with_refresh(Lang::Sk, build_in(Lang::Sk, &accounts(), true, false), Refresh::Running)[1].text, t(Lang::Sk, Key::MenuRefreshRunning));
        // in the demo too (the demo never sets a command, the window decides that)
        assert_eq!(with_refresh(Lang::En, build_in(Lang::En, &accounts(), true, true), Refresh::Ready).len(), 7);
        assert_eq!(command(6), Some(MenuCmd::RefreshLimits));
    }

    #[test]
    fn header_menu_items_en_sk_ids_demo() {
        let texts = |v: &[MenuItem]| v.iter().map(|i| i.text.clone()).collect::<Vec<_>>();
        let en = header_menu_in(Lang::En, false);
        assert_eq!(texts(&en), vec!["Open Claude Code", "Open folder", "", "Settings…"]);
        assert!(en.iter().filter(|i| !i.separator).all(|i| i.enabled));
        assert_eq!(en.iter().map(|i| i.id).collect::<Vec<_>>(), vec![HDR_OPEN_CLAUDE, HDR_OPEN_FOLDER, 0, HDR_SETTINGS]);
        let sk = header_menu_in(Lang::Sk, false);
        assert_eq!(texts(&sk), vec!["Otvori\u{165} Claude Code", "Otvori\u{165} prie\u{10d}inok", "", "Nastavenia\u{2026}"]);
        let demo = header_menu_in(Lang::En, true);
        assert!(!demo[0].enabled && !demo[1].enabled && demo[3].enabled);
        assert_eq!(header_command(HDR_OPEN_CLAUDE), Some(HeaderCmd::OpenClaude));
        assert_eq!(header_command(HDR_OPEN_FOLDER), Some(HeaderCmd::OpenFolder));
        assert_eq!(header_command(HDR_SETTINGS), Some(HeaderCmd::Settings));
        assert_eq!(header_command(0), None);
        // the ids never meet the tray menu ones
        assert!(command(HDR_OPEN_CLAUDE).is_none() && command(HDR_SETTINGS).is_none());
    }
}
