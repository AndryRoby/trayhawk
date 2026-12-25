// An update from 0.2.0 keeps the settings: a config.json with every field of 0.2.0 (and two fields TrayHawk does not
// know) is read the same, is not written by reading it, and a change of one setting leaves all the others.
use std::path::{Path, PathBuf};
use trayhawk::config::{self, AccountKind, AccountOrder, LangSetting, LimitsDetail, ThemeSetting, TrayIcon};
use trayhawk::config_write::{self, ConfigEdit};
use trayhawk::limits::WindowKey;

const OLD: &str = include_str!("fixtures/config-0.2.0.json");

/// Every value the file sets, and the 0.3 fields it does not have at their defaults.
fn check(c: &config::Config, theme: ThemeSetting) {
    assert_eq!((c.language, c.theme), (LangSetting::Sk, theme));
    assert_eq!((c.default_name.as_str(), c.default_limits_key.as_str()), ("{folder}", "{name}"));
    assert_eq!(c.title_pattern.as_deref(), Some("Open the brief {file}"));
    assert_eq!(c.extra_dirs, [PathBuf::from(r"C:\claude\extra")]);
    assert_eq!(c.account_order, AccountOrder::Manual);
    assert_eq!((c.show_costs, c.show_account_cost), (true, false));
    assert_eq!((c.notifications.waiting, c.notifications.started, c.notifications.finished), (true, false, false));
    let a = &c.accounts;
    assert_eq!(a.iter().map(|a| a.path.as_path()).collect::<Vec<_>>(), ["work", "billing", "personal", "old"].map(|n| Path::new(r"C:\claude").join(n)));
    assert_eq!(a.iter().map(|a| a.name.as_deref()).collect::<Vec<_>>(), [Some("Work"), Some("API"), Some("{email} (personal)"), None]);
    assert_eq!(a.iter().map(|a| a.order_set.then_some(a.order)).collect::<Vec<_>>(), [Some(20), Some(10), Some(30), None]);
    assert_eq!((a[1].kind, a[1].monthly_budget_usd), (AccountKind::Api, Some(12.5)));
    assert_eq!((a[2].limits_key.as_deref(), a[2].watch, a[2].auto_select), (Some("personal"), false, false));
    assert_eq!(a.iter().map(|a| a.hidden).collect::<Vec<_>>(), [false, false, false, true]);
    let csv = c.limits_csv.as_ref().unwrap();
    assert_eq!(csv.path, Path::new(r"C:\claude\limits.csv"));
    let col = &csv.columns;
    assert_eq!([&col.time, &col.account, &col.window, &col.percent, &col.resets_at], ["t", "acct", "win", "pct", "rst"]);
    assert_eq!((csv.window("week"), csv.window("5h")), (Some(WindowKey::SevenDay), Some(WindowKey::FiveHour)));
    // new since 0.3: everything stays as it was until you turn it on
    assert_eq!((c.tray_icon, c.limits_detail), (TrayIcon::Logo, LimitsDetail::Compact));
    assert!(c.tray_usage_account.is_none() && c.limits_refresh_command.is_none());
}

#[test]
fn settings_of_0_2_0_stay() {
    let dir = std::env::temp_dir().join("trayhawk").join(format!("test-upgrade-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    std::fs::write(&path, OLD).unwrap();

    let (c, error) = config::load(&path);
    assert_eq!(error, None);
    check(&c, ThemeSetting::Dark);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD, "reading writes nothing");

    // one setting changed in the settings window: every other value stays, also the fields TrayHawk does not know
    config_write::apply(&path, &ConfigEdit::Theme(ThemeSetting::Light)).unwrap();
    let new = std::fs::read_to_string(&path).unwrap();
    let (c, error) = config::load(&path);
    assert_eq!(error, None);
    check(&c, ThemeSetting::Light);
    for kept in ["my_own_note", "a field TrayHawk does not know", "auto_order", "colour"] {
        assert!(new.contains(kept), "{kept} is gone:\n{new}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
