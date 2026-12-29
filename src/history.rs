// History of limit measurements for the pace and the forecast (crate::pace). Two sources:
// - the rows of the limits CSV from the settings (limits_csv): every row of the part `limits::read_csv` reads;
// - our own history of the status line files, kept by the window in <data>\limits\history-<fingerprint>.csv
//   (one file per status line file, at most KEEP_DAYS days back).
//
// Who writes the own history: the window, when a status line file changed (never `trayhawk statusline`, which runs after
// every reply of Claude Code in many sessions at once and must stay a read, a merge and a rename). The window reads the
// history file once, then before every write reads it again and merges, so lines another TrayHawk wrote stay; the new
// text goes to <file>.tmp-<pid> and is renamed over the old file, so a reader never sees half a file and two writers
// never mix their lines. At worst one sample of the other writer is lost, never the file.
//
// File format: a header `time,window,percent,resets_at`, then one sample per line: Unix seconds, "five_hour",
// "seven_day" or "seven_day:<model>", the percent with a decimal point, Unix seconds or empty. Bad lines are skipped.
use crate::accounts::{normalize_dir, Account};
use crate::config::CsvConfig;
use crate::limits::{csv_rows, limits_dir, Limits, StatusFile, WindowKey};
use crate::pace::{History, Sample};
use crate::statusline::write_atomic;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// How many days the own history keeps (a week plus a day, so the 24 h pace works across a reset).
pub const KEEP_DAYS: i64 = 8;
const KEEP_S: i64 = KEEP_DAYS * 86_400;
/// A reading with the same percent and reset as the last stored sample of its window is stored only after this long.
pub const THIN_S: i64 = 600;
pub const HEADER: &str = "time,window,percent,resets_at";

/// <data>\limits\history-<id>.csv
pub fn history_path(data: &Path, id: &str) -> PathBuf {
    limits_dir(data).join(format!("history-{id}.csv"))
}

/// The own history from its file text (a BOM, a missing header and bad lines are allowed).
pub fn parse_history(text: &str) -> History {
    let mut h = History::default();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let cells: Vec<&str> = line.trim().split(',').map(str::trim).collect();
        let [time, window, percent, resets_at] = cells[..] else { continue };
        let (Ok(time), Some(window), Ok(percent)) = (time.parse::<i64>(), WindowKey::parse(window), percent.parse::<f64>()) else { continue };
        let resets_at = match resets_at {
            "" => None,
            r => match r.parse::<i64>() {
                Ok(r) => Some(r),
                Err(_) => continue,
            },
        };
        h.add(&window, Sample { time, percent, resets_at });
    }
    h
}

/// The file text of a history: the header, then the samples by time (and window).
pub fn format_history(h: &History) -> String {
    let mut rows: Vec<(i64, String, String)> = Vec::new();
    for (k, list) in &h.windows {
        for s in list {
            let reset = s.resets_at.map(|r| r.to_string()).unwrap_or_default();
            rows.push((s.time, k.name(), format!("{},{},{},{}", s.time, k.name(), s.percent, reset)));
        }
    }
    rows.sort();
    let mut out = String::with_capacity(32 * (rows.len() + 1));
    out.push_str(HEADER);
    out.push('\n');
    for (_, _, r) in rows {
        out.push_str(&r);
        out.push('\n');
    }
    out
}

/// The windows of `l` worth storing on top of `h`: measured at a time `h` does not have yet, not older than KEEP_DAYS,
/// and not the same percent and reset as the last sample less than THIN_S before.
pub fn new_samples(h: &History, l: &Limits, now: i64) -> Vec<(WindowKey, Sample)> {
    let mut out = Vec::new();
    for (k, w) in l.windows() {
        let Some(time) = w.measured_at else { continue };
        if time < now - KEEP_S || !w.percent.is_finite() {
            continue;
        }
        let list = h.samples(&k);
        if list.iter().any(|s| s.time == time) {
            continue;
        }
        if let Some(last) = list.iter().filter(|s| s.time <= time).max_by_key(|s| s.time) {
            if time - last.time < THIN_S && last.percent == w.percent && last.resets_at == w.resets_at {
                continue;
            }
        }
        out.push((k, Sample { time, percent: w.percent, resets_at: w.resets_at }));
    }
    out
}

fn load(path: &Path, now: i64) -> History {
    let mut h = std::fs::read(path).map(|b| parse_history(&String::from_utf8_lossy(&b))).unwrap_or_default();
    h.prune(now - KEEP_S);
    h
}

/// A file name part we write: the fingerprint of a folder (letters and digits only).
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The own history of the status line files in memory, by fingerprint (the name of the status line file).
#[derive(Clone, Debug, Default)]
pub struct OwnHistory {
    pub files: HashMap<String, History>,
}

impl OwnHistory {
    /// Stores the windows of every status line file that are new (see `new_samples`) in its history file. Call it after
    /// `limits::refresh_status_files`; a file is read from disk the first time only. Returns true when a sample was
    /// added. A history whose status line file is gone is dropped from memory (its file stays and ages out).
    pub fn update(&mut self, data: Option<&Path>, files: &HashMap<String, StatusFile>, now: i64) -> bool {
        let Some(data) = data else { return false };
        let mut changed = false;
        for (id, f) in files.iter().filter(|(id, _)| safe_id(id)) {
            let path = history_path(data, id);
            let h = self.files.entry(id.clone()).or_insert_with(|| load(&path, now));
            let new = new_samples(h, &f.limits, now);
            if new.is_empty() {
                continue;
            }
            // read again right before the write: what another TrayHawk wrote in the meantime stays
            let mut merged = load(&path, now);
            merged.merge(h);
            for (k, s) in &new {
                merged.add(k, *s);
            }
            merged.prune(now - KEEP_S);
            let written = std::fs::create_dir_all(limits_dir(data)).and_then(|_| write_atomic(&path, &format_history(&merged)));
            *h = merged;
            changed |= written.is_ok();
        }
        self.files.retain(|id, _| files.contains_key(id));
        changed
    }

    pub fn get(&self, id: &str) -> Option<&History> {
        self.files.get(id)
    }
}

/// The history of every account key (lower case) in a limits CSV: every good row with a time.
pub fn history_from_csv(text: &str, map: &CsvConfig) -> HashMap<String, History> {
    let mut out: HashMap<String, History> = HashMap::new();
    for r in csv_rows(text, map) {
        if let Some(time) = r.value.measured_at {
            out.entry(r.account).or_default().add(&r.window, Sample { time, percent: r.value.percent, resets_at: r.value.resets_at });
        }
    }
    out
}

/// The history of every subscription account by account id, found the way `limits::assign_limits` finds its limits:
/// the own history of its status line file (by fingerprint, otherwise by the config_dir in the file), the CSV rows of
/// its limits key (any case) and its current limits (call this after assign_limits). An account without any sample
/// borrows the history of an account with the same e-mail. API accounts get none.
pub fn assign_history(accounts: &[Account], csv: &HashMap<String, History>, own: &OwnHistory, files: &HashMap<String, StatusFile>) -> HashMap<String, History> {
    let mut out: HashMap<String, History> = HashMap::new();
    for u in accounts.iter().filter(|u| !u.is_api()) {
        let mut h = History::default();
        let dir = normalize_dir(&u.dir);
        let stem = if files.contains_key(&u.id) || own.files.contains_key(&u.id) {
            Some(u.id.as_str())
        } else {
            files.iter().find(|(_, f)| f.config_dir.as_deref() == Some(dir.as_str())).map(|(k, _)| k.as_str())
        };
        if let Some(o) = stem.and_then(|s| own.get(s)) {
            h.merge(o);
        }
        if let Some(c) = csv.get(&u.limits_key.to_lowercase()) {
            h.merge(c);
        }
        h.add_limits(&u.limits);
        out.insert(u.id.clone(), h);
    }
    let by_email: Vec<(String, History)> = accounts
        .iter()
        .filter(|u| !u.is_api() && out.get(&u.id).is_some_and(|h| !h.is_empty()))
        .filter_map(|u| Some((u.email.as_ref()?.to_lowercase(), out[&u.id].clone())))
        .collect();
    for u in accounts.iter().filter(|u| !u.is_api()) {
        let empty = out.get(&u.id).is_none_or(History::is_empty);
        if let (true, Some(e)) = (empty, u.email.as_ref().map(|e| e.to_lowercase())) {
            if let Some((_, h)) = by_email.iter().find(|(m, _)| *m == e) {
                out.insert(u.id.clone(), h.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AccountKind;
    use crate::limits::{LimitSource, LimitWindow};
    use crate::pace::{account_pace, PaceBasis};

    const H: i64 = 3600;
    const D: i64 = 86_400;
    /// 18 Nov 2026 12:00 UTC (made up).
    const T: i64 = 1_795_003_200;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn week(percent: f64, measured: i64, reset: i64) -> Option<LimitWindow> {
        Some(LimitWindow { percent, resets_at: Some(reset), measured_at: Some(measured) })
    }

    fn status(seven: Option<LimitWindow>, five: Option<LimitWindow>) -> StatusFile {
        StatusFile { mtime: None, limits: Limits { seven_day: seven, five_hour: five, ..Default::default() }, config_dir: None }
    }

    #[test]
    fn history_file_parse_and_format() {
        let text = "\u{feff}time,window,percent,resets_at\n\
1795003200,seven_day,41.2,1795400000\n\
1795003200,five_hour,12,\n\
1795003260,seven_day:Fable,0,1795400000\n\
1795003300,seven_day,oops,1795400000\n\
1795003300,monthly,5,\n\
1795003300,seven_day,5\n\
x,seven_day,5,\n\
1795003300,seven_day,5,later\n\
\n\
1795003200,seven_day,41.3,1795400000\n";
        let h = parse_history(text);
        assert_eq!(h.len(), 3, "{h:?}");
        assert_eq!(
            h.samples(&WindowKey::SevenDay),
            &[Sample { time: T, percent: 41.3, resets_at: Some(1_795_400_000) }],
            "the same second: the later line wins"
        );
        assert_eq!(h.samples(&WindowKey::FiveHour)[0].resets_at, None);
        assert_eq!(h.samples(&WindowKey::Model("Fable".into()))[0].time, T + 60);
        let out = format_history(&h);
        assert_eq!(
            out,
            "time,window,percent,resets_at\n1795003200,five_hour,12,\n1795003200,seven_day,41.3,1795400000\n1795003260,seven_day:Fable,0,1795400000\n"
        );
        assert_eq!(parse_history(&out), h, "round trip");
        assert!(parse_history("").is_empty());
    }

    #[test]
    fn own_history_is_kept_8_days_without_duplicates() {
        let d = temp("own");
        let reset = T + 3 * D;
        let mut files = HashMap::new();
        let mut own = OwnHistory::default();
        // an old history file: one sample 9 days old, one 7 days old
        std::fs::create_dir_all(limits_dir(&d)).unwrap();
        let path = history_path(&d, "0123456789abcdef");
        std::fs::write(&path, format!("{HEADER}\n{},seven_day,1,{}\n{},seven_day,2,{}\n", T - 9 * D, reset - 7 * D, T - 7 * D, reset)).unwrap();
        files.insert("0123456789abcdef".to_string(), status(week(40.0, T, reset), None));
        assert!(own.update(Some(&d), &files, T));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{HEADER}\n{},seven_day,2,{reset}\n{T},seven_day,40,{reset}\n", T - 7 * D), "older than 8 days is gone");
        // the same status file again: nothing new, the file is not written
        assert!(!own.update(Some(&d), &files, T + 60));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // the same value 5 min later: thinned out; 11 min later: stored; a new percent: stored at once
        files.insert("0123456789abcdef".to_string(), status(week(40.0, T + 300, reset), None));
        assert!(!own.update(Some(&d), &files, T + 300));
        files.insert("0123456789abcdef".to_string(), status(week(40.0, T + 660, reset), week(3.0, T + 660, T + 2 * H)));
        assert!(own.update(Some(&d), &files, T + 660));
        files.insert("0123456789abcdef".to_string(), status(week(40.1, T + 700, reset), week(3.0, T + 660, T + 2 * H)));
        assert!(own.update(Some(&d), &files, T + 700));
        let h = parse_history(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(h.samples(&WindowKey::SevenDay).iter().map(|s| s.time).collect::<Vec<_>>(), vec![T - 7 * D, T, T + 660, T + 700]);
        assert_eq!(h.samples(&WindowKey::FiveHour).len(), 1, "an unchanged five hours is not stored twice");
        // a name that is no fingerprint is never written
        files.insert("..\\evil".to_string(), status(week(1.0, T, reset), None));
        own.update(Some(&d), &files, T + 800);
        assert!(!limits_dir(&d).join("history-..\\evil.csv").exists());
        assert!(std::fs::read_dir(limits_dir(&d)).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().contains(".tmp-")), "no temporary file is left");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn two_writers_keep_each_others_lines() {
        let d = temp("two");
        let reset = T + 3 * D;
        let id = "00000000000000aa".to_string();
        let (mut a, mut b) = (OwnHistory::default(), OwnHistory::default());
        let mut files = HashMap::new();
        files.insert(id.clone(), status(week(10.0, T, reset), None));
        assert!(a.update(Some(&d), &files, T));
        assert!(b.update(Some(&d), &files, T) || b.get(&id).is_some(), "b reads what a wrote");
        // each writer sees another reading; b loaded the file before a's second write
        files.insert(id.clone(), status(week(11.0, T + 700, reset), None));
        assert!(a.update(Some(&d), &files, T + 700));
        files.insert(id.clone(), status(week(12.0, T + 1400, reset), None));
        assert!(b.update(Some(&d), &files, T + 1400));
        let h = parse_history(&std::fs::read_to_string(history_path(&d, &id)).unwrap());
        assert_eq!(h.samples(&WindowKey::SevenDay).iter().map(|s| s.percent).collect::<Vec<_>>(), vec![10.0, 11.0, 12.0]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn csv_history_every_row_model_windows_and_a_reset() {
        let mut map = CsvConfig::new(PathBuf::new());
        map.windows = vec![("week".into(), "seven_day".into()), ("week-fable".into(), "seven_day:Fable".into())];
        // the old week resets at 08:00 UTC on 18 Nov, the new one starts then
        let old = "2026-11-18T08:00:00Z";
        let new = "2026-11-25T08:00:00Z";
        let mut t = String::from("\u{feff}time,account,window,percent,resets_at,source\n");
        for h in 0..10 {
            t += &format!("2026-11-17T{:02}:00:00Z,Work,week,{},{old},log\n", 10 + h, 80 + h);
        }
        for h in 0..=4 {
            t += &format!("2026-11-18T{:02}:00:00Z,work,week,{},{new},log\n", 8 + h, h);
            t += &format!("2026-11-18T{:02}:00:00Z,work,week-fable,0,{new},log\n", 8 + h);
        }
        t += "2026-11-18T12:30:00Z,work,week,oops,,log\nbroken\n2026-11-18T12:30:00Z,work,monthly,4,,log\n,work,week,4,,log\n";
        let all = history_from_csv(&t, &map);
        let h = &all["work"];
        assert_eq!(h.samples(&WindowKey::SevenDay).len(), 15, "every row, both weeks");
        assert_eq!(h.samples(&WindowKey::Model("Fable".into())).len(), 5);
        let w = account_pace(h, unix_from("2026-11-18T12:00:00Z"));
        assert_eq!(w.len(), 2);
        // 4 points in the 4 h since the reset; the old week does not count
        assert!((w[0].percent - 4.0).abs() < 1e-9 && w[0].per_3h.is_some_and(|p| (p - 1.0).abs() < 1e-9), "{:?}", w[0]);
        // the start of the new week (0 %) is the first point of the 24 h pace
        assert!(w[0].per_24h.is_some_and(|p| (p - 1.0).abs() < 1e-9), "{:?}", w[0]);
        assert_eq!(w[0].pace.map(|p| p.1), Some(PaceBasis::ThreeHours));
        assert_eq!(w[1].key, WindowKey::Model("Fable".into()));
        assert_eq!(w[1].percent, 0.0);
    }

    fn unix_from(s: &str) -> i64 {
        crate::data::unix_from_iso(s).unwrap()
    }

    #[test]
    fn history_of_accounts_like_their_limits() {
        let reset = T + 3 * D;
        let mut main = Account::sample(r"C:\Users\Alice\.claude", "alice");
        main.limits_key = "PERSONAL".into();
        main.email = Some("alice@example.com".into());
        main.limits = Limits { seven_day: week(41.0, T + 60, reset), source: LimitSource::StatusLine, ..Default::default() };
        let mut twin = Account::sample(r"C:\Users\Alice\.claude-two", "alice2");
        twin.email = Some("ALICE@example.com".into());
        let mut api = Account::sample(r"C:\Users\Alice\.claude-billing", "personal");
        api.kind = AccountKind::Api;
        let moved = Account::sample(r"D:\cfg\claude-moved", "moved");
        let accounts = vec![main.clone(), twin.clone(), api.clone(), moved.clone()];

        let mut own = OwnHistory::default();
        let mut mine = History::default();
        mine.add(&WindowKey::SevenDay, Sample { time: T - H, percent: 40.0, resets_at: Some(reset) });
        own.files.insert(main.id.clone(), mine);
        let mut far = History::default();
        far.add(&WindowKey::SevenDay, Sample { time: T, percent: 66.0, resets_at: Some(reset) });
        own.files.insert("ffffffffffffffff".into(), far);
        let mut files = HashMap::new();
        files.insert("ffffffffffffffff".to_string(), StatusFile { config_dir: Some(normalize_dir(Path::new(r"d:/CFG/claude-moved/"))), ..Default::default() });
        let mut csv = HashMap::new();
        let mut c = History::default();
        c.add(&WindowKey::SevenDay, Sample { time: T - 2 * H, percent: 39.0, resets_at: Some(reset) });
        csv.insert("personal".to_string(), c);

        let all = assign_history(&accounts, &csv, &own, &files);
        let m = &all[&main.id];
        assert_eq!(m.samples(&WindowKey::SevenDay).iter().map(|s| s.percent).collect::<Vec<_>>(), vec![39.0, 40.0, 41.0], "CSV, own file and the limits now");
        assert_eq!(all[&twin.id], *m, "same e-mail shares the history");
        assert!(!all.contains_key(&api.id), "no history for an API account");
        assert_eq!(all[&moved.id].samples(&WindowKey::SevenDay)[0].percent, 66.0, "found by the config_dir of its status file");
    }
}
