// Usage limits of subscription accounts (five-hour and seven-day windows).
// Two sources, both read only: files written by `trayhawk statusline` (<data>\limits\<fingerprint>.json, docs/limits.md)
// and an optional CSV log from the settings (limits_csv). For every window the newer value wins.
use crate::accounts::{normalize_dir, Account};
use crate::config::CsvConfig;
use crate::data::unix_from_iso;
use crate::json::{self, J};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A CSV log larger than this is read only from its last part (the header still comes from the first line).
pub const CSV_TAIL_BYTES: u64 = 1 << 20;

/// One limit window: used share in percent (0 to 100), reset time and when the value was measured (Unix seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct LimitWindow {
    pub percent: f64,
    pub resets_at: Option<i64>,
    pub measured_at: Option<i64>,
}

impl LimitWindow {
    /// The window has reset since the value was measured (Claude Code drops a window after its reset).
    pub fn is_expired(&self, now: i64) -> bool {
        self.resets_at.is_some_and(|r| r <= now)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LimitSource {
    #[default]
    StatusLine,
    Csv,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits {
    pub five_hour: Option<LimitWindow>,
    pub seven_day: Option<LimitWindow>,
    /// Source of the newest window.
    pub source: LimitSource,
    /// The status line wrote a file for this account (written_at), even when it carried no limit window
    /// (API key, or before the first reply of a session).
    pub status_seen_at: Option<i64>,
}

impl Limits {
    /// No window at all.
    pub fn is_empty(&self) -> bool {
        self.five_hour.is_none() && self.seven_day.is_none()
    }

    /// Newest measurement time over both windows.
    pub fn measured_at(&self) -> Option<i64> {
        self.five_hour.iter().chain(self.seven_day.iter()).filter_map(|w| w.measured_at).max()
    }

    /// Takes every window of `other` that is newer than ours (a window without a time is older than one with a time).
    pub fn merge_newer(&mut self, other: &Limits) {
        fn newer(a: &Option<LimitWindow>, b: &Option<LimitWindow>) -> bool {
            match (a, b) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(x), Some(y)) => y.measured_at.unwrap_or(i64::MIN) > x.measured_at.unwrap_or(i64::MIN),
            }
        }
        let mut took = false;
        if newer(&self.five_hour, &other.five_hour) {
            self.five_hour = other.five_hour.clone();
            took = true;
        }
        if newer(&self.seven_day, &other.seven_day) {
            self.seven_day = other.seven_day.clone();
            took = true;
        }
        // the source follows the newest window
        if took && self.measured_at() == other.measured_at() {
            self.source = other.source;
        }
        self.status_seen_at = self.status_seen_at.max(other.status_seen_at);
    }
}

/// Data folder of TrayHawk: TRAYHAWK_DATA_DIR (tests and snapshots), otherwise %LOCALAPPDATA%\TrayHawk.
pub fn data_dir() -> Option<PathBuf> {
    let env = |n: &str| std::env::var_os(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    env("TRAYHAWK_DATA_DIR").or_else(|| env("LOCALAPPDATA").map(|l| l.join("TrayHawk")))
}

/// Folder of the status line files inside the data folder.
pub fn limits_dir(data: &Path) -> PathBuf {
    data.join("limits")
}

/// Time as Unix seconds: a number, a numeric string or ISO 8601.
fn time_value(v: &J) -> Option<i64> {
    match v {
        J::Num(n) if n.is_finite() => Some(n.round() as i64),
        J::Str(s) => {
            let s = s.trim();
            s.parse::<i64>().ok().or_else(|| unix_from_iso(s))
        }
        _ => None,
    }
}

fn window_from_file(v: &J) -> Option<LimitWindow> {
    let percent = v.get("used_percentage").n().filter(|p| p.is_finite())?;
    Some(LimitWindow { percent, resets_at: time_value(v.get("resets_at")), measured_at: time_value(v.get("updated_at")) })
}

/// Limits from a file written by `trayhawk statusline` (format version 1, docs/limits.md). A bad file gives no limits.
pub fn limits_from_status_file(text: &str) -> Limits {
    let Some(v) = json::parse(json::strip_bom(text)) else { return Limits::default() };
    let written = time_value(v.get("written_at"));
    let fill = |mut w: LimitWindow| {
        w.measured_at = w.measured_at.or(written);
        w
    };
    Limits {
        five_hour: window_from_file(v.get("five_hour")).map(fill),
        seven_day: window_from_file(v.get("seven_day")).map(fill),
        source: LimitSource::StatusLine,
        status_seen_at: written.or(Some(0)),
    }
}

/// A status line file in memory: its change time, the limits in it and its normalized config_dir.
#[derive(Clone, Debug, Default)]
pub struct StatusFile {
    pub mtime: Option<SystemTime>,
    pub limits: Limits,
    pub config_dir: Option<String>,
}

/// Reads the status line files of the data folder again where they changed (one cheap directory listing per call).
/// The key is the file name without .json (the fingerprint of the account folder). Returns true when anything changed.
pub fn refresh_status_files(data: Option<&Path>, files: &mut HashMap<String, StatusFile>) -> bool {
    let Some(dir) = data.map(limits_dir) else {
        let changed = !files.is_empty();
        files.clear();
        return changed;
    };
    let mut seen: Vec<String> = Vec::new();
    let mut changed = false;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            let mtime = e.metadata().and_then(|m| m.modified()).ok();
            seen.push(stem.clone());
            if files.get(&stem).is_some_and(|f| f.mtime == mtime) {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let config_dir = json::parse(json::strip_bom(&text)).and_then(|v| v.get("config_dir").s().map(|d| normalize_dir(Path::new(d))));
            files.insert(stem, StatusFile { mtime, limits: limits_from_status_file(&text), config_dir });
            changed = true;
        }
    }
    let before = files.len();
    files.retain(|k, _| seen.contains(k));
    changed || files.len() != before
}

/// Reads a CSV log; above CSV_TAIL_BYTES only its last part (first incomplete line dropped) under the header of the file.
pub fn read_csv(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len <= CSV_TAIL_BYTES {
        let mut b = Vec::new();
        f.read_to_end(&mut b)?;
        return Ok(String::from_utf8_lossy(&b).into_owned());
    }
    let mut head = vec![0u8; 4096.min(len as usize)];
    let n = f.read(&mut head)?;
    head.truncate(n);
    let header_end = head.iter().position(|&b| b == b'\n').unwrap_or(head.len());
    let header = String::from_utf8_lossy(&head[..header_end]).trim_end().to_string();
    f.seek(SeekFrom::Start(len - CSV_TAIL_BYTES))?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail)?;
    let start = tail.iter().position(|&b| b == b'\n').map(|i| i + 1).unwrap_or(tail.len());
    Ok(format!("{header}\n{}", String::from_utf8_lossy(&tail[start..])))
}

/// Limits from a CSV log by account key (lower case). Column names and window values come from the settings
/// (public format by default: time, account, window, percent, resets_at). For each account and window the last row wins.
/// Bad rows and unknown windows are skipped.
pub fn limits_from_csv(text: &str, map: &CsvConfig) -> HashMap<String, Limits> {
    let mut out: HashMap<String, Limits> = HashMap::new();
    let mut header: Vec<String> = Vec::new();
    let c = &map.columns;
    for (i, line) in text.lines().enumerate() {
        let cells: Vec<&str> = line.trim().split(',').collect();
        if i == 0 {
            header = cells.iter().map(|s| s.trim().trim_start_matches('\u{feff}').to_string()).collect();
            continue;
        }
        let cell = |n: &str| header.iter().position(|h| h == n).and_then(|j| cells.get(j)).map(|s| s.trim());
        let Some(window) = cell(&c.window).and_then(|w| map.window(w)) else { continue };
        let Some(account) = cell(&c.account).filter(|a| !a.is_empty()) else { continue };
        let Some(percent) = cell(&c.percent).and_then(|p| p.parse::<f64>().ok()).filter(|p| p.is_finite()) else { continue };
        let time = |v: Option<&str>| v.filter(|s| !s.is_empty()).and_then(|s| s.parse::<i64>().ok().or_else(|| unix_from_iso(s)));
        let w = LimitWindow { percent, resets_at: time(cell(&c.resets_at)), measured_at: time(cell(&c.time)) };
        let l = out.entry(account.to_lowercase()).or_insert_with(|| Limits { source: LimitSource::Csv, ..Default::default() });
        if window == "five_hour" {
            l.five_hour = Some(w);
        } else {
            l.seven_day = Some(w);
        }
    }
    out
}

/// Gives every subscription account its limits: the status line file of its folder (by fingerprint, otherwise by the
/// config_dir written in the file) and its CSV rows (by limits_key, any case), the newer value per window.
/// An account without any value borrows from an account with the same e-mail. API accounts have no usage limit.
pub fn assign_limits(accounts: &mut [Account], csv: &HashMap<String, Limits>, files: &HashMap<String, StatusFile>) {
    for u in accounts.iter_mut() {
        u.limits = Limits::default();
        if u.is_api() {
            continue;
        }
        let file = files.get(&u.id).or_else(|| {
            let dir = normalize_dir(&u.dir);
            files.values().find(|f| f.config_dir.as_deref() == Some(dir.as_str()))
        });
        if let Some(f) = file {
            u.limits = f.limits.clone();
        }
        if let Some(c) = csv.get(&u.limits_key.to_lowercase()) {
            u.limits.merge_newer(c);
        }
    }
    let by_email: Vec<(String, Limits)> =
        accounts.iter().filter(|u| !u.is_api() && !u.limits.is_empty()).filter_map(|u| Some((u.email.as_ref()?.to_lowercase(), u.limits.clone()))).collect();
    for u in accounts.iter_mut().filter(|u| !u.is_api() && u.limits.is_empty()) {
        if let Some(e) = u.email.as_ref().map(|e| e.to_lowercase()) {
            if let Some((_, l)) = by_email.iter().find(|(m, _)| *m == e) {
                let seen = u.limits.status_seen_at;
                u.limits = l.clone();
                u.limits.status_seen_at = u.limits.status_seen_at.max(seen);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::fingerprint;
    use crate::config::{AccountKind, CsvColumns};

    const STATUS_FILE: &str = r#"{"version":1,"config_dir":"C:\\Users\\Alice\\.claude","written_at":1795012345,"session_id":"abc123",
"model_id":"claude-opus-5-5","model_name":"Opus","session_cost_usd":0.01234,
"five_hour":{"used_percentage":23.5,"resets_at":1795020000,"updated_at":1795012345},
"seven_day":{"used_percentage":36.4,"resets_at":1795400000,"updated_at":1795001200}}"#;

    #[test]
    fn status_file_windows_and_times() {
        let l = limits_from_status_file(STATUS_FILE);
        let f = l.five_hour.clone().unwrap();
        assert_eq!((f.percent, f.resets_at, f.measured_at), (23.5, Some(1_795_020_000), Some(1_795_012_345)));
        let s = l.seven_day.clone().unwrap();
        assert_eq!((s.percent, s.measured_at), (36.4, Some(1_795_001_200)));
        assert_eq!(l.measured_at(), Some(1_795_012_345));
        assert_eq!(l.status_seen_at, Some(1_795_012_345));
        assert!(f.is_expired(1_795_020_000) && !f.is_expired(1_795_019_999));
        // a file without windows (API key, before the first reply) still tells the status line runs
        let none = limits_from_status_file(r#"{"version":1,"written_at":5}"#);
        assert!(none.is_empty());
        assert_eq!(none.status_seen_at, Some(5));
        assert_eq!(limits_from_status_file("not json"), Limits::default());
        // a window without updated_at takes written_at
        let w = limits_from_status_file("\u{feff}{\"written_at\":7,\"seven_day\":{\"used_percentage\":10,\"resets_at\":\"1795400000\"}}");
        assert_eq!(w.seven_day.unwrap().measured_at, Some(7));
    }

    #[test]
    fn csv_public_format() {
        let t = include_str!("../tests/fixtures/limits.csv");
        let l = limits_from_csv(t, &CsvConfig::new(PathBuf::new()));
        assert_eq!(l.len(), 2, "{l:?}");
        let work = &l["work"];
        assert_eq!(work.seven_day.as_ref().unwrap().percent, 63.8, "the last row of an account and window wins");
        assert_eq!(work.seven_day.as_ref().unwrap().measured_at, unix_from_iso("2026-11-18T12:40:10Z"));
        assert_eq!(work.five_hour.as_ref().unwrap().percent, 27.5);
        assert_eq!(work.five_hour.as_ref().unwrap().resets_at, unix_from_iso("2026-11-18T10:00:00Z"));
        assert_eq!(work.source, LimitSource::Csv);
        let p = &l["personal"];
        assert_eq!(p.seven_day.as_ref().unwrap().resets_at, Some(1_795_400_000), "Unix seconds are accepted too");
        assert_eq!(p.seven_day.as_ref().unwrap().measured_at, Some(1_795_001_200));
        assert!(p.five_hour.is_none());
    }

    #[test]
    fn csv_remapped_columns_and_bad_rows() {
        // made-up column names and window values
        let mut map = CsvConfig::new(PathBuf::new());
        map.columns = CsvColumns { time: "t".into(), account: "acct".into(), window: "win".into(), percent: "pct".into(), resets_at: "rst".into() };
        map.windows = vec![("week".into(), "seven_day".into()), ("5h".into(), "five_hour".into())];
        let t = "\u{feff}t,acct,win,pct,rst,src\n\
2026-11-18T09:05:51+02:00,Main,week,58,2026-11-21T08:30:00+02:00,x\n\
2026-11-18T09:05:51+02:00,main,week-other,0,,x\n\
2026-11-18T09:06:00+02:00,main,5h,12,,x\n\
2026-11-18T09:07:00+02:00,main,week,oops,,x\n\
2026-11-18T09:07:00+02:00,,week,5,,x\n\
broken\n";
        let l = limits_from_csv(t, &map);
        assert_eq!(l.len(), 1);
        let m = &l["main"];
        assert_eq!(m.seven_day.as_ref().unwrap().percent, 58.0);
        assert_eq!(m.seven_day.as_ref().unwrap().resets_at, unix_from_iso("2026-11-21T06:30:00Z"));
        assert_eq!(m.five_hour.as_ref().unwrap().percent, 12.0);
        assert_eq!(m.five_hour.as_ref().unwrap().resets_at, None);
    }

    #[test]
    fn csv_larger_than_tail_is_read_from_the_end() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-csv-tail-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("limits.csv");
        let mut t = String::from("time,account,window,percent,resets_at,source\n");
        let row = "2026-12-01T10:00:00Z,old,seven_day,10,,manual\n";
        while (t.len() as u64) < CSV_TAIL_BYTES + 5000 {
            t += row;
        }
        t += "2026-12-07T10:00:00Z,work,seven_day,55.5,,manual\n";
        std::fs::write(&p, &t).unwrap();
        let text = read_csv(&p).unwrap();
        assert!(text.starts_with("time,account,window,percent,resets_at,source\n"));
        assert!((text.len() as u64) <= CSV_TAIL_BYTES + 100);
        let l = limits_from_csv(&text, &CsvConfig::new(PathBuf::new()));
        assert_eq!(l["work"].seven_day.as_ref().unwrap().percent, 55.5);
        assert_eq!(l["old"].seven_day.as_ref().unwrap().percent, 10.0, "the first, cut line is dropped, full rows remain");
        // a small file is read whole
        std::fs::write(&p, "time,account,window,percent\nx,a,five_hour,1\n").unwrap();
        assert_eq!(read_csv(&p).unwrap(), "time,account,window,percent\nx,a,five_hour,1\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn status_files_from_the_data_folder() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-status-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut files = HashMap::new();
        assert!(!refresh_status_files(Some(&d), &mut files), "missing folder: nothing");
        std::fs::create_dir_all(limits_dir(&d)).unwrap();
        std::fs::write(limits_dir(&d).join("0123456789abcdef.json"), STATUS_FILE).unwrap();
        std::fs::write(limits_dir(&d).join("notes.txt"), "x").unwrap();
        assert!(refresh_status_files(Some(&d), &mut files));
        assert_eq!(files.len(), 1);
        assert_eq!(files["0123456789abcdef"].config_dir.as_deref(), Some(r"c:\users\alice\.claude"));
        assert!(!refresh_status_files(Some(&d), &mut files), "unchanged files are not read again");
        std::fs::remove_file(limits_dir(&d).join("0123456789abcdef.json")).unwrap();
        assert!(refresh_status_files(Some(&d), &mut files));
        assert!(files.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn window(percent: f64, measured_at: i64) -> Option<LimitWindow> {
        Some(LimitWindow { percent, resets_at: None, measured_at: Some(measured_at) })
    }

    #[test]
    fn assignment_newer_wins_api_none_email_shared() {
        let mut main = Account::sample(r"C:\Users\Alice\.claude", "alice");
        main.limits_key = "PERSONAL".into();
        main.email = Some("alice@example.com".into());
        let mut twin = Account::sample(r"C:\Users\Alice\.claude-two", "alice2");
        twin.email = Some("Alice@Example.com".into());
        let mut api = Account::sample(r"C:\Users\Alice\.claude-billing", "personal");
        api.kind = AccountKind::Api;
        api.email = Some("alice@example.com".into());
        let work = Account::sample(r"C:\Users\Alice\.claude-work", "work");
        let moved = Account::sample(r"D:\cfg\claude-moved", "moved");
        let mut accounts = vec![main.clone(), work, twin, api.clone(), Account::sample(r"C:\x\.claude-new", "newcomer"), moved];

        let mut files = HashMap::new();
        // the status line file of the main folder: seven days newer than the CSV, five hours older
        files.insert(
            main.id.clone(),
            StatusFile {
                mtime: None,
                limits: Limits { five_hour: window(20.0, 100), seven_day: window(40.0, 300), source: LimitSource::StatusLine, status_seen_at: Some(300) },
                config_dir: None,
            },
        );
        // a file under another fingerprint (folder given through another path form) is found by its config_dir
        files.insert(
            "ffffffffffffffff".into(),
            StatusFile {
                mtime: None,
                limits: Limits { seven_day: window(66.0, 50), ..Default::default() },
                config_dir: Some(normalize_dir(Path::new(r"d:/CFG/claude-moved/"))),
            },
        );
        // an API folder's file is ignored
        files.insert(api.id.clone(), StatusFile { mtime: None, limits: Limits { seven_day: window(99.0, 50), ..Default::default() }, config_dir: None });
        let mut csv = HashMap::new();
        csv.insert(
            "personal".to_string(),
            Limits { five_hour: window(30.0, 200), seven_day: window(35.0, 250), source: LimitSource::Csv, status_seen_at: None },
        );
        csv.insert("work".to_string(), Limits { seven_day: window(63.8, 10), source: LimitSource::Csv, ..Default::default() });

        assign_limits(&mut accounts, &csv, &files);
        let a = &accounts[0].limits;
        assert_eq!(a.seven_day.as_ref().unwrap().percent, 40.0, "the newer file value beats the older CSV value");
        assert_eq!(a.five_hour.as_ref().unwrap().percent, 30.0, "the newer CSV value beats the older file value");
        assert_eq!(accounts[1].limits.seven_day.as_ref().unwrap().percent, 63.8);
        assert_eq!(accounts[1].limits.source, LimitSource::Csv);
        assert_eq!(accounts[2].limits.seven_day.as_ref().unwrap().percent, 40.0, "same e-mail shares the limits");
        assert!(accounts[3].limits.is_empty(), "an API account has no usage limit");
        assert!(accounts[4].limits.is_empty());
        assert_eq!(accounts[5].limits.seven_day.as_ref().unwrap().percent, 66.0);
        assert_eq!(fingerprint(&accounts[0].dir), accounts[0].id);
    }
}
