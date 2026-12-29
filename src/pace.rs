// Usage pace and forecast of the limit windows: from a history of measurements (time, percent, reset) of one account,
// the pace in percentage points per hour over the last 24 h, the last 3 h and on average since the window started,
// when the window reaches 100 % at the 24 h pace, the budget that uses exactly 100 % by the reset, and the colour and
// number of the usage tray icon. Pure functions: no files, no Win32, the local time comes in as a function.
//
// The rules:
// - only samples of the current window count (the same reset within 30 min); the start of the window (reset minus its
//   length) is a known point with 0 %, so the window average exists after a single reading;
// - the 3 h pace needs 30 min between its points, the 24 h pace 3 h, the window average 30 min since the start;
// - the forecast uses the 24 h pace, without it the window average, without that the 3 h pace;
// - a pace is never negative; a drop of the percent (a reset without a known reset time) starts a new segment.
use crate::data::LocalTime;
use crate::i18n::{self, Key, Lang};
use crate::limits::{LimitWindow, Limits, WindowKey};
use std::collections::BTreeMap;

/// From this share the icon is orange and the tooltip says "over 85%".
pub const THRESHOLD: f64 = 85.0;
/// From this share the icon is red.
pub const RED_FROM: f64 = 95.0;
/// A reading older than this is grey, in the icon and in the window: a reader that runs every 15 minutes has stopped by
/// then, and the number should not look current.
pub const STALE_AFTER_S: i64 = 2 * 3600;
/// The tooltip names the age of a reading older than this.
pub const TIP_AGE_AFTER_S: i64 = 45 * 60;
/// A drop of more than this many points between two samples starts a new segment.
pub const RESET_DROP: f64 = 0.5;
const MIN: i64 = 60;
const HOUR: i64 = 3600;

/// One measurement of a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// Unix seconds.
    pub time: i64,
    pub percent: f64,
    pub resets_at: Option<i64>,
}

/// Measurements of one account by window, each list sorted by time, at most one sample per window and second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub windows: BTreeMap<WindowKey, Vec<Sample>>,
}

impl History {
    /// Adds a sample; a sample of the same window and second replaces the old one. Returns true when the history changed.
    pub fn add(&mut self, key: &WindowKey, s: Sample) -> bool {
        if !s.percent.is_finite() {
            return false;
        }
        let list = self.windows.entry(key.clone()).or_default();
        match list.binary_search_by_key(&s.time, |x| x.time) {
            Ok(i) if list[i] == s => false,
            Ok(i) => {
                list[i] = s;
                true
            }
            Err(i) => {
                list.insert(i, s);
                true
            }
        }
    }

    /// Adds every window of `l` that has a measurement time. Returns how many samples were new or changed.
    pub fn add_limits(&mut self, l: &Limits) -> usize {
        l.windows().into_iter().filter(|(k, w)| self.add_window(k, w)).count()
    }

    fn add_window(&mut self, key: &WindowKey, w: &LimitWindow) -> bool {
        match w.measured_at {
            Some(time) => self.add(key, Sample { time, percent: w.percent, resets_at: w.resets_at }),
            None => false,
        }
    }

    /// Adds all samples of `other`.
    pub fn merge(&mut self, other: &History) {
        for (k, list) in &other.windows {
            for s in list {
                self.add(k, *s);
            }
        }
    }

    /// Drops samples older than `oldest` (Unix seconds) and windows left empty.
    pub fn prune(&mut self, oldest: i64) {
        for list in self.windows.values_mut() {
            list.retain(|s| s.time >= oldest);
        }
        self.windows.retain(|_, l| !l.is_empty());
    }

    pub fn samples(&self, key: &WindowKey) -> &[Sample] {
        self.windows.get(key).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Number of samples over all windows.
    pub fn len(&self) -> usize {
        self.windows.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Which pace a forecast uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceBasis {
    Day,
    ThreeHours,
    WindowAverage,
}

/// The pace of one window in percentage points per hour (None = not enough data for that span).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    /// The newest sample of the current window.
    pub last: Sample,
    pub per_3h: Option<f64>,
    pub per_24h: Option<f64>,
    /// Since the start of the window (reset minus its length).
    pub window_average: Option<f64>,
    /// The pace of the forecast: the last 3 h when there are readings for it (at least three over at least 30 min),
    /// otherwise 24 h, otherwise the window average, otherwise what two readings of the last 3 h give.
    pub forecast: Option<(f64, PaceBasis)>,
}

/// The pace of a window that resets at `resets_at` and lasts `length` seconds, from its samples (any order).
/// None when no sample belongs to this window.
pub fn pace(samples: &[Sample], resets_at: i64, length: i64) -> Option<Pace> {
    let start = resets_at - length;
    let mut v: Vec<Sample> =
        samples.iter().filter(|s| s.resets_at.is_none_or(|r| (r - resets_at).abs() <= 30 * MIN) && s.time >= start - MIN).copied().collect();
    v.sort_by_key(|s| s.time);
    // the percent dropped: a reset (or a correction) in between, only what came after counts
    if let Some(i) = (1..v.len()).rev().find(|&i| v[i].percent < v[i - 1].percent - RESET_DROP) {
        v.drain(..i);
    }
    let last = *v.last()?;
    let hours = |a: i64, b: i64| (b - a) as f64 / HOUR as f64;
    let slope = |range: i64, min_span: i64| -> Option<f64> {
        let from = last.time - range;
        let (t0, p0) = if start >= from { (start, 0.0) } else { v.iter().find(|s| s.time >= from).map(|s| (s.time, s.percent))? };
        if last.time - t0 < min_span {
            return None;
        }
        Some(((last.percent - p0) / hours(t0, last.time)).max(0.0))
    };
    // the line through all readings of the last 3 h (least squares): what happens now, not an average with days of rest
    let recent = v.iter().filter(|s| s.time >= last.time - 3 * HOUR).copied().collect::<Vec<_>>();
    let fresh = (recent.len() >= 3 && last.time - recent[0].time >= 30 * MIN).then(|| {
        let known_start = (start >= last.time - 3 * HOUR && recent[0].time > start).then_some((start, 0.0));
        let points: Vec<(f64, f64)> =
            known_start.into_iter().chain(recent.iter().map(|s| (s.time, s.percent))).map(|(t, p)| (hours(last.time, t), p)).collect();
        let n = points.len() as f64;
        let (mx, my) = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
        let across: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
        let along: f64 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
        (across / along).max(0.0)
    });
    let per_3h = fresh.or_else(|| slope(3 * HOUR, 30 * MIN));
    let per_24h = slope(24 * HOUR, 3 * HOUR);
    let window_average = (last.time - start >= 30 * MIN).then(|| (last.percent / hours(start, last.time)).max(0.0));
    let forecast = fresh
        .map(|p| (p, PaceBasis::ThreeHours))
        .or(per_24h.map(|p| (p, PaceBasis::Day)))
        .or(window_average.map(|p| (p, PaceBasis::WindowAverage)))
        .or(per_3h.map(|p| (p, PaceBasis::ThreeHours)));
    Some(Pace { last, per_3h, per_24h, window_average, forecast })
}

/// What happens to a window by its reset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outlook {
    /// The reset has passed; waiting for a new reading.
    AfterReset,
    /// 100 % is used.
    Spent,
    /// Not enough data for a pace.
    Unknown,
    /// Nothing used lately (pace at most 0.005 points per hour); the window ends at the share it has now.
    Idle { at_reset: f64 },
    /// Reaches 100 % at `at` (Unix seconds), `before_reset` seconds before the reset.
    Reaches { at: i64, before_reset: i64 },
    /// Lasts until the reset and ends at about `at_reset` percent.
    Lasts { at_reset: f64 },
}

/// The outlook and the budget: how many points per hour can still be used so that exactly 100 % is used at the reset
/// (None after the reset).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Forecast {
    pub outlook: Outlook,
    pub budget: Option<f64>,
}

/// Forecast of a window at `percent` measured at `from`, resetting at `resets_at`, at `pace` points per hour.
pub fn forecast(percent: f64, from: i64, resets_at: i64, pace: Option<f64>) -> Forecast {
    let to_reset_h = (resets_at - from) as f64 / HOUR as f64;
    if to_reset_h <= 0.0 {
        return Forecast { outlook: Outlook::AfterReset, budget: None };
    }
    let budget = Some(((100.0 - percent) / to_reset_h).max(0.0));
    if percent >= 100.0 {
        return Forecast { outlook: Outlook::Spent, budget: Some(0.0) };
    }
    let outlook = match pace {
        None => Outlook::Unknown,
        Some(p) if p <= 0.005 => Outlook::Idle { at_reset: percent },
        Some(p) => {
            let at = from + ((100.0 - percent) / p * HOUR as f64).round() as i64;
            if at < resets_at {
                Outlook::Reaches { at, before_reset: resets_at - at }
            } else {
                Outlook::Lasts { at_reset: (percent + p * to_reset_h).min(100.0) }
            }
        }
    };
    Forecast { outlook, budget }
}

/// Everything the header, the tooltip and the icon say about one window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowPace {
    pub key: WindowKey,
    /// Share of the newest sample.
    pub percent: f64,
    pub measured_at: i64,
    pub resets_at: i64,
    pub per_3h: Option<f64>,
    pub per_24h: Option<f64>,
    pub window_average: Option<f64>,
    /// The pace the forecast uses and where it comes from.
    pub pace: Option<(f64, PaceBasis)>,
    pub outlook: Outlook,
    pub budget: Option<f64>,
}

impl WindowPace {
    /// The reset has passed (`now` or later).
    pub fn is_expired(&self, now: i64) -> bool {
        self.resets_at <= now
    }
}

/// The state of one window from its samples at `now`. None without a sample, or when the newest sample has no reset
/// time (the start of the window is not known then). A window past its reset gets Outlook::AfterReset.
pub fn window_pace(key: &WindowKey, samples: &[Sample], now: i64) -> Option<WindowPace> {
    let newest = samples.iter().max_by_key(|s| s.time)?;
    let resets_at = newest.resets_at?;
    let p = pace(samples, resets_at, key.length())?;
    let rate = p.forecast.map(|(r, _)| r);
    let mut f = forecast(p.last.percent, p.last.time, resets_at, rate);
    if resets_at <= now {
        f = Forecast { outlook: Outlook::AfterReset, budget: None };
    }
    Some(WindowPace {
        key: key.clone(),
        percent: p.last.percent,
        measured_at: p.last.time,
        resets_at,
        per_3h: p.per_3h,
        per_24h: p.per_24h,
        window_average: p.window_average,
        pace: p.forecast,
        outlook: f.outlook,
        budget: f.budget,
    })
}

/// All windows of an account: the week (also after its reset, it then says so), the five hours and the model weeks
/// (both left out after their reset, until a new reading).
pub fn account_pace(h: &History, now: i64) -> Vec<WindowPace> {
    h.windows.iter().filter_map(|(k, list)| window_pace(k, list, now)).filter(|w| w.key == WindowKey::SevenDay || !w.is_expired(now)).collect()
}

/// The week of an account in the result of `account_pace`.
pub fn week(windows: &[WindowPace]) -> Option<&WindowPace> {
    windows.iter().find(|w| w.key == WindowKey::SevenDay)
}

// --- Tray icon ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconColor {
    /// Lasts until the reset.
    Green,
    /// Over 85 %, or at this pace it runs out before the reset.
    Orange,
    /// Over 95 %, or used up.
    Red,
    /// No week, past its reset, or the reading is older than STALE_AFTER_S.
    Gray,
}

/// Colour of the usage icon for the week of the chosen account.
pub fn icon_color(week: Option<&WindowPace>, now: i64) -> IconColor {
    let Some(w) = week else { return IconColor::Gray };
    if w.is_expired(now) || w.outlook == Outlook::AfterReset || now - w.measured_at > STALE_AFTER_S {
        return IconColor::Gray;
    }
    share_color(w.percent, Some(w.outlook))
}

/// A share as the window writes it, with one decimal: 94.96 reads "95.0%", so it also counts as 95 for the colours.
pub fn shown_share(percent: f64) -> f64 {
    format!("{percent:.1}").parse().unwrap_or(percent)
}

/// The share reached THRESHOLD, as it is written.
pub fn over_threshold(percent: f64) -> bool {
    shown_share(percent) >= THRESHOLD
}

/// The one colour scale of a subscription limit, for the tray icon and for the number and bar in the window: red from
/// RED_FROM or used up, orange from THRESHOLD or when it runs out before the reset at this pace, otherwise green.
/// `outlook` None (no history for a forecast) decides by the share alone. Never Gray (staleness is the caller's).
pub fn share_color(percent: f64, outlook: Option<Outlook>) -> IconColor {
    if shown_share(percent) >= RED_FROM || outlook == Some(Outlook::Spent) {
        IconColor::Red
    } else if over_threshold(percent) || matches!(outlook, Some(Outlook::Reaches { .. })) {
        IconColor::Orange
    } else {
        IconColor::Green
    }
}

/// The share the icon shows: None without a week or after its reset (a stale reading still shows its number, in grey).
pub fn icon_percent(week: Option<&WindowPace>, now: i64) -> Option<f64> {
    week.filter(|w| !w.is_expired(now)).map(|w| w.percent)
}

/// The highest of the week shares, a tie keeps the first; None when none is known.
pub fn highest_week(weeks: impl Iterator<Item = Option<f64>>) -> Option<usize> {
    weeks
        .enumerate()
        .filter_map(|(i, p)| p.map(|p| (i, p)))
        .fold(None, |best: Option<(usize, f64)>, (i, p)| match best {
            Some((_, b)) if b >= p => best,
            _ => Some((i, p)),
        })
        .map(|(i, _)| i)
}

// --- Texts ---

/// A number with at most `places` decimals, trailing zeros dropped, in the decimal mark of the language
/// ("78.6", "79"; Slovak "78,6").
pub fn number(lang: Lang, x: f64, places: usize) -> String {
    let m = 10f64.powi(places as i32);
    let mut s = format!("{:.*}", places, (x * m).round() / m);
    if places > 0 {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" {
        s = "0".into();
    }
    match lang {
        Lang::En => s,
        Lang::Sk => s.replace('.', ","),
    }
}

/// A share with at most one decimal: English "97%", "41.2%", Slovak "97 %", "41,2 %".
pub fn percent_short(lang: Lang, x: f64) -> String {
    match lang {
        Lang::En => format!("{}%", number(lang, x, 1)),
        Lang::Sk => format!("{} %", number(lang, x, 1)),
    }
}

/// A pace: "0.3 pp/h", Slovak "0,3 b/h"; below 0.095 two decimals, so that 0.04 does not read 0.
pub fn pace_value(lang: Lang, x: f64) -> String {
    let places = if x > 0.0 && x < 0.095 { 2 } else { 1 };
    i18n::tf(lang, Key::PaceUnit, &[&number(lang, x, places)])
}

/// The pace line: "24 h 0.3 pp/h · 3 h 0.1 pp/h · week average 0.7 pp/h" (the five hours say "window average");
/// only the known parts; "pace not known yet" without any.
pub fn pace_line(lang: Lang, w: &WindowPace) -> String {
    let average = if w.key == WindowKey::FiveHour { Key::PaceWindowAverage } else { Key::PaceWeekAverage };
    let parts: Vec<String> = [(Key::PaceDay, w.per_24h), (Key::PaceThreeHours, w.per_3h), (average, w.window_average)]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| i18n::tf(lang, k, &[&pace_value(lang, v)])))
        .collect();
    if parts.is_empty() {
        i18n::t(lang, Key::PaceUnknown).to_string()
    } else {
        parts.join(" · ")
    }
}

/// Weekday, date and time rounded to the minute ("Wed 9 Dec 19:48", Slovak "st 9. 12. 19:48").
pub fn day_and_time(lang: Lang, t: i64, local: &dyn Fn(i64) -> LocalTime) -> String {
    i18n::day_and_time(lang, local(t + 30))
}

/// Weekday and time rounded to the minute ("Wed 19:48", Slovak "st 19:48"), for the tooltip.
pub fn day_and_time_short(lang: Lang, t: i64, local: &dyn Fn(i64) -> LocalTime) -> String {
    let c = local(t + 30);
    format!("{} {}:{:02}", i18n::weekday_short(lang, c.weekday), c.h, c.m)
}

/// A length of time rounded to the minute ("3 h 12 min", "1 d 20 h").
pub fn duration(lang: Lang, s: i64) -> String {
    i18n::duration(lang, (s + 30).div_euclid(60) * 60)
}

/// The forecast sentence: "reaches 100% on Wed 9 Dec 19:48, 3 h 12 min before reset", "lasts until reset (~97%)", …
/// With `basis` it starts with the pace it uses, without its number, which the pace line above already gives ("at the
/// pace of the last 24 h reaches …").
pub fn forecast_text(lang: Lang, w: &WindowPace, basis: bool, local: &dyn Fn(i64) -> LocalTime) -> String {
    let core = match w.outlook {
        Outlook::Reaches { at, before_reset } => i18n::tf(lang, Key::ForecastReaches, &[&day_and_time(lang, at, local), &duration(lang, before_reset)]),
        Outlook::Lasts { at_reset } => i18n::tf(lang, Key::ForecastLasts, &[&percent_short(lang, at_reset.round())]),
        Outlook::Idle { .. } => return i18n::t(lang, Key::ForecastIdle).to_string(),
        Outlook::Spent => return i18n::t(lang, Key::ForecastSpent).to_string(),
        Outlook::AfterReset => return i18n::t(lang, Key::ForecastAfterReset).to_string(),
        Outlook::Unknown => return i18n::t(lang, Key::PaceUnknown).to_string(),
    };
    match (basis, w.pace) {
        (true, Some((_, b))) => {
            let key = match b {
                PaceBasis::Day => Key::AtPaceDay,
                PaceBasis::ThreeHours => Key::AtPaceThreeHours,
                PaceBasis::WindowAverage if w.key == WindowKey::FiveHour => Key::AtPaceWindowAverage,
                PaceBasis::WindowAverage => Key::AtPaceWeekAverage,
            };
            format!("{} {core}", i18n::t(lang, key))
        }
        _ => core,
    }
}

/// "budget to reset: 0.3 pp/h to use exactly 100%"; None after the reset.
pub fn budget_text(lang: Lang, w: &WindowPace) -> Option<String> {
    w.budget.map(|b| i18n::tf(lang, Key::BudgetToReset, &[&pace_value(lang, b)]))
}

/// A model week: "week Fable 0%" (Slovak with a space before the %).
pub fn model_week_text(lang: Lang, model: &str, percent: f64) -> String {
    i18n::tf(lang, Key::ModelWeek, &[model, &percent_short(lang, percent)])
}

/// Parts of a tooltip line, so that a long tooltip can drop the less important ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Over,
    Main,
    Reset,
    Age,
}

fn tooltip_parts(lang: Lang, week: &WindowPace, now: i64, local: &dyn Fn(i64) -> LocalTime) -> Vec<(Part, String)> {
    let short = |t: i64| day_and_time_short(lang, t, local);
    let reset = short(week.resets_at);
    let mut parts = Vec::new();
    if over_threshold(week.percent) {
        parts.push((Part::Over, i18n::t(lang, Key::TipOver85).to_string()));
    }
    if week.outlook == Outlook::Spent || week.percent >= 100.0 {
        parts.push((Part::Main, i18n::tf(lang, Key::TipSpentUntil, &[&reset])));
    } else {
        if let Some((rate, _)) = week.pace {
            parts.push((Part::Main, pace_value(lang, rate)));
        }
        match week.outlook {
            Outlook::Reaches { at, .. } => {
                parts.push((Part::Main, i18n::tf(lang, Key::TipReaches, &[&short(at)])));
                parts.push((Part::Reset, i18n::tf(lang, Key::TipReset, &[&reset])));
            }
            Outlook::Lasts { at_reset } => parts.push((Part::Main, i18n::tf(lang, Key::TipLasts, &[&reset, &percent_short(lang, at_reset.round())]))),
            Outlook::Idle { .. } => parts.push((Part::Main, i18n::tf(lang, Key::TipIdle, &[&reset]))),
            _ => parts.push((Part::Reset, i18n::tf(lang, Key::TipReset, &[&reset]))),
        }
    }
    if now - week.measured_at > TIP_AGE_AFTER_S {
        parts.push((Part::Age, i18n::tf(lang, Key::TipRead, &[&duration(lang, now - week.measured_at)])));
    }
    parts
}

/// One tooltip line of an account: "Main 79% · 0.8 pp/h · 100% Tue 2:42 · reset Wed 23:00", or "Main: no data".
/// `level` 2 says everything, 1 leaves out "over 85%", 0 also the reset.
fn tooltip_line_at(lang: Lang, name: &str, week: Option<&WindowPace>, now: i64, local: &dyn Fn(i64) -> LocalTime, level: u8) -> String {
    let Some(w) = week else { return format!("{name}: {}", i18n::t(lang, Key::TipNoData)) };
    if w.is_expired(now) || w.outlook == Outlook::AfterReset {
        return format!("{name}: {}", i18n::t(lang, Key::TipAfterReset));
    }
    let rest: Vec<String> = tooltip_parts(lang, w, now, local)
        .into_iter()
        .filter(|(p, _)| (level >= 2 || *p != Part::Over) && (level >= 1 || *p != Part::Reset))
        .map(|(_, s)| s)
        .collect();
    format!("{name} {} · {}", percent_short(lang, w.percent), rest.join(" · "))
}

/// One tooltip line with everything.
pub fn tooltip_line(lang: Lang, name: &str, week: Option<&WindowPace>, now: i64, local: &dyn Fn(i64) -> LocalTime) -> String {
    tooltip_line_at(lang, name, week, now, local, 2)
}

/// One tooltip line at a shortening level (tests of the whole tip in the window).
#[cfg(test)]
pub fn tooltip_line_at_level(lang: Lang, name: &str, week: Option<&WindowPace>, now: i64, local: &dyn Fn(i64) -> LocalTime, level: u8) -> String {
    tooltip_line_at(lang, name, week, now, local, level)
}

/// Longest tray tooltip in UTF-16 units (NOTIFYICONDATAW.szTip holds 128 with the trailing zero).
pub const TOOLTIP_MAX: usize = 127;

/// The tray tooltip within TOOLTIP_MAX (see `tooltip_within`).
pub fn tooltip(lang: Lang, accounts: &[(&str, Option<&WindowPace>)], now: i64, local: &dyn Fn(i64) -> LocalTime) -> String {
    tooltip_within(lang, accounts, now, local, TOOLTIP_MAX)
}

/// The tray tooltip within `max` UTF-16 units (the caller takes off what it puts above, such as "TrayHawk: 1 waiting"):
/// one line per account (name and its week), shortened step by step (level 2, 1, 0); when even the shortest lines do
/// not fit, a name too long for its line is shortened with "…" (the numbers stay), then whole lines are left out from
/// the end and "…" on its own line says that more follows (`cut_tip_to`).
pub fn tooltip_within(lang: Lang, accounts: &[(&str, Option<&WindowPace>)], now: i64, local: &dyn Fn(i64) -> LocalTime, max: usize) -> String {
    let lines = |level: u8| accounts.iter().map(|(n, w)| tooltip_line_at(lang, n, *w, now, local, level)).collect::<Vec<_>>().join("\n");
    for level in [2u8, 1, 0] {
        let t = lines(level);
        if t.encode_utf16().count() <= max {
            return t;
        }
    }
    let units = |s: &str| s.encode_utf16().count();
    // room for "\n…" when more accounts follow
    let room = if accounts.len() > 1 { max.saturating_sub(2) } else { max };
    let fitted: Vec<String> = accounts
        .iter()
        .map(|(name, w)| {
            let line = tooltip_line_at(lang, name, *w, now, local, 0);
            match units(&line).saturating_sub(room) {
                0 => line,
                over => tooltip_line_at(lang, &short_name(name, units(name).saturating_sub(over)), *w, now, local, 0),
            }
        })
        .collect();
    cut_tip_to(&fitted.join("\n"), max)
}

/// A name cut to `max` UTF-16 units with "…" at the end (never half a surrogate pair, no space before the "…").
fn short_name(name: &str, max: usize) -> String {
    if name.encode_utf16().count() <= max {
        return name.to_string();
    }
    let mut out = String::new();
    let mut n = 1;
    for c in name.chars() {
        n += c.len_utf16();
        if n > max {
            break;
        }
        out.push(c);
    }
    format!("{}\u{2026}", out.trim_end())
}

/// `cut_tip_to` with TOOLTIP_MAX.
pub fn cut_tip(all: &str) -> String {
    cut_tip_to(all, TOOLTIP_MAX)
}

/// A tooltip text cut to `max` UTF-16 units, never inside a word: the whole lines that fit and "…" on its own line.
/// When not even the first line fits, its whole words with "…" after the last one (a separator "·" before the cut is
/// dropped); a single word longer than everything is cut by characters (never half a surrogate pair).
pub fn cut_tip_to(all: &str, max: usize) -> String {
    let len = |s: &str| s.encode_utf16().count();
    if len(all) <= max {
        return all.to_string();
    }
    let ell = "\u{2026}";
    let lines: Vec<&str> = all.split('\n').collect();
    let mut kept = String::new();
    for line in &lines {
        let tried = if kept.is_empty() { line.to_string() } else { format!("{kept}\n{line}") };
        // room for "\n…"
        if len(&tried) + 2 > max {
            break;
        }
        kept = tried;
    }
    if !kept.is_empty() {
        return format!("{kept}\n{ell}");
    }
    let mut out = String::new();
    for word in lines[0].split(' ') {
        let tried = if out.is_empty() { word.to_string() } else { format!("{out} {word}") };
        if len(&tried) + 1 > max {
            break;
        }
        out = tried;
    }
    let out = out.trim_end_matches([' ', '\u{b7}']);
    if !out.is_empty() {
        return format!("{out}{ell}");
    }
    let mut s = String::new();
    for c in lines[0].chars() {
        if len(&s) + c.len_utf16() + 1 > max {
            break;
        }
        s.push(c);
    }
    s + ell
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = HOUR;
    const D: i64 = 24 * HOUR;
    /// 7 Dec 2026 00:00 UTC (1:00 in Central Europe).
    const T: i64 = 1_796_601_600;
    const WEEK: i64 = 7 * D;

    /// Local time for tests: UTC plus one hour, without the system time zone.
    fn cet(t: i64) -> LocalTime {
        let l = t + 3600;
        let days = l.div_euclid(86_400);
        let secs = l.rem_euclid(86_400);
        // civil date from days since 1970 (H. Hinnant)
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        LocalTime {
            year: year as u16,
            month: month as u16,
            day: day as u16,
            weekday: (days + 4).rem_euclid(7) as u16,
            h: (secs / 3600) as u16,
            m: (secs % 3600 / 60) as u16,
            s: (secs % 60) as u16,
        }
    }

    fn s(time: i64, percent: f64, resets_at: i64) -> Sample {
        Sample { time, percent, resets_at: Some(resets_at) }
    }

    fn close(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() < 1e-9)
    }

    #[test]
    fn test_clock_is_right() {
        let c = cet(T);
        assert_eq!((c.year, c.month, c.day, c.weekday, c.h, c.m), (2026, 12, 7, 1, 1, 0), "Monday 7 Dec 2026 1:00");
    }

    #[test]
    fn pace_one_point_per_hour_over_24_h_and_the_forecast() {
        // a point every 15 min for 30 h, 1 point per hour
        let reset = T + 50 * H;
        let samples: Vec<Sample> = (0..=120).map(|k| s(T - 30 * H + k * 15 * MIN, 40.0 + k as f64 * 0.25, reset)).collect();
        let p = pace(&samples, reset, WEEK).unwrap();
        assert!(close(p.per_24h, 1.0) && close(p.per_3h, 1.0), "{p:?}");
        assert_eq!(p.forecast.map(|f| f.1), Some(PaceBasis::ThreeHours));
        let f = forecast(70.0, T, reset, p.forecast.map(|f| f.0));
        assert_eq!(f.outlook, Outlook::Reaches { at: T + 30 * H, before_reset: 20 * H });
        assert!(close(f.budget, 30.0 / 50.0));
        assert!(matches!(forecast(70.0, T, reset, Some(0.1)).outlook, Outlook::Lasts { .. }));
        assert_eq!(forecast(70.0, T, T - 1, Some(1.0)), Forecast { outlook: Outlook::AfterReset, budget: None });
    }

    #[test]
    fn pace_of_the_last_hours_after_days_of_rest() {
        // an account rested for four days, then works: percent by minutes from the first reading
        let readings = [(0, 0.0), (18, 0.0), (33, 0.6), (47, 1.1), (62, 2.8), (82, 4.6), (97, 6.9), (118, 9.6), (137, 11.9), (153, 13.7)];
        let reset = T + 64 * H;
        let v: Vec<Sample> = readings.iter().map(|&(m, p)| s(T - 153 * MIN + m * MIN, p, reset)).collect();
        let w = window_pace(&WindowKey::SevenDay, &v, T).unwrap();
        let (rate, basis) = w.pace.unwrap();
        assert!(rate > 5.5 && rate < 7.5 && basis == PaceBasis::ThreeHours, "{rate} {basis:?}");
        assert!(w.window_average.unwrap() < 0.2, "the week average says nothing here");
        assert!(matches!(w.outlook, Outlook::Reaches { at, .. } if at < T + 16 * H), "{:?}", w.outlook);
        // two readings, or three within half an hour, are not enough: the week average, and it says so
        assert_eq!(pace(&v[8..], reset, WEEK).unwrap().forecast.map(|f| f.1), Some(PaceBasis::WindowAverage));
        let close_together = [s(T - 20 * MIN, 12.0, reset), s(T - 10 * MIN, 13.0, reset), s(T, 13.7, reset)];
        assert_eq!(pace(&close_together, reset, WEEK).unwrap().forecast.map(|f| f.1), Some(PaceBasis::WindowAverage));
        // work stopped 3 h ago: idle now, whatever the day was like
        let mut rest = v.clone();
        rest.extend((0..=12).map(|k| s(T + k * 15 * MIN, 13.7, reset)));
        assert!(matches!(window_pace(&WindowKey::SevenDay, &rest, T + 3 * H).unwrap().outlook, Outlook::Idle { .. }));
    }

    #[test]
    fn pace_ignores_the_last_week_and_falls_back_to_the_week_average() {
        // the week started 4 days ago; a reading of the previous week does not count
        let reset = T + 3 * D;
        let old = s(T - 5 * D, 99.0, reset - WEEK);
        // nor one of another window in the same days (its reset is 2 h off)
        let other = s(T - D, 10.0, reset + 2 * H);
        let p = pace(&[old, other, s(T, 48.0, reset)], reset, WEEK).unwrap();
        assert_eq!(p.forecast.map(|f| f.1), Some(PaceBasis::WindowAverage));
        assert!(close(p.forecast.map(|f| f.0), 0.5));
        assert_eq!((p.per_24h, p.per_3h), (None, None));
        // a reset 30 min off is the same window (the reset time moves by seconds between readings)
        let near = s(T - D, 10.0, reset + 30 * MIN);
        assert!(close(pace(&[near, s(T, 48.0, reset)], reset, WEEK).unwrap().per_24h, 38.0 / 24.0));
    }

    #[test]
    fn pace_across_a_reset_without_reset_times() {
        // a CSV without resets_at: 60 % before, then the percent drops to 2 and grows by 1 point per hour
        let mut v: Vec<Sample> = (0..10).map(|k| Sample { time: T - 20 * H + k * H, percent: 50.0 + k as f64, resets_at: None }).collect();
        v.extend((0..=8).map(|k| Sample { time: T - 8 * H + k * H, percent: 2.0 + k as f64, resets_at: None }));
        // a window that started two days ago, so its start is no point of the 24 h span
        let reset = T + 5 * D;
        let p = pace(&v, reset, WEEK).unwrap();
        assert!(close(p.per_3h, 1.0), "{p:?}");
        // 24 h reaches back past the drop: only the new segment counts, from its first sample (8 h)
        assert!(close(p.per_24h, 1.0), "{p:?}");
        // a small correction (0.3 points) is no reset: 24 h from the first sample, 2 points in 4 h
        let w = [
            Sample { time: T - 4 * H, percent: 10.0, resets_at: None },
            Sample { time: T - 2 * H, percent: 9.7, resets_at: None },
            Sample { time: T, percent: 12.0, resets_at: None },
        ];
        assert!(close(pace(&w, reset, WEEK).unwrap().per_24h, 0.5));
        // never negative
        let down = [s(T - 2 * H, 10.0, reset), s(T, 9.8, reset)];
        assert_eq!(pace(&down, reset, WEEK).unwrap().per_3h, Some(0.0));
    }

    #[test]
    fn pace_across_a_reset_with_reset_times() {
        // the week reset 2 h ago at 97 %; since then 3 points
        let reset = T - 2 * H + WEEK;
        let mut v: Vec<Sample> = (0..20).map(|k| s(T - 30 * H + k * H, 77.0 + k as f64, T - 2 * H)).collect();
        v.push(s(T - H, 1.5, reset));
        v.push(s(T, 3.0, reset));
        let w = window_pace(&WindowKey::SevenDay, &v, T).unwrap();
        assert_eq!(w.percent, 3.0);
        assert!(close(w.window_average, 1.5), "{w:?}");
        assert!(close(w.per_3h, 1.5), "the start of the window (0 %) is the first point");
        assert_eq!(w.per_24h, None, "a 24 h pace needs 3 h, the window is 2 h old");
        assert_eq!(w.pace.map(|p| p.1), Some(PaceBasis::WindowAverage));
    }

    #[test]
    fn little_data_means_no_pace() {
        let reset = T + 3 * D;
        // nothing
        assert!(window_pace(&WindowKey::SevenDay, &[], T).is_none());
        // no reset time in the newest sample: the start of the window is unknown
        assert!(window_pace(&WindowKey::SevenDay, &[Sample { time: T, percent: 5.0, resets_at: None }], T).is_none());
        // a window that started 10 min ago, one reading: no pace at all
        let w = window_pace(&WindowKey::FiveHour, &[s(T, 4.0, T + 5 * H - 10 * MIN)], T).unwrap();
        assert_eq!((w.per_3h, w.per_24h, w.window_average, w.pace), (None, None, None, None));
        assert_eq!(w.outlook, Outlook::Unknown);
        assert_eq!(pace_line(Lang::En, &w), "pace not known yet");
        assert_eq!(forecast_text(Lang::Sk, &w, true, &cet), "tempo zatia\u{13e} nevieme");
        // two readings 20 min apart in an old week: only the average
        let w = window_pace(&WindowKey::SevenDay, &[s(T - 20 * MIN, 47.0, reset), s(T, 48.0, reset)], T).unwrap();
        assert_eq!((w.per_3h, w.per_24h), (None, None));
        assert!(close(w.window_average, 0.5));
    }

    #[test]
    fn forecast_before_and_after_the_reset() {
        let reset = T + 70 * H;
        // 79 % at 0.8 points per hour: 100 % in 26 h 15 min, 43 h 45 min before the reset
        let v = [s(T - 24 * H, 79.0 - 19.2, reset), s(T, 79.0, reset)];
        let w = window_pace(&WindowKey::SevenDay, &v, T).unwrap();
        assert!(close(w.per_24h, 0.8));
        assert_eq!(w.outlook, Outlook::Reaches { at: T + 26 * H + 15 * MIN, before_reset: 43 * H + 45 * MIN });
        assert_eq!(forecast_text(Lang::En, &w, false, &cet), "reaches 100% on Tue 8 Dec 3:15, 1 d 19 h before reset");
        assert_eq!(forecast_text(Lang::Sk, &w, false, &cet), "dosiahne 100 % v ut 8. 12. 3:15, 1 d 19 h pred resetom");
        assert_eq!(forecast_text(Lang::Sk, &w, true, &cet), "pri tempe posledn\u{fd}ch 24 h dosiahne 100 % v ut 8. 12. 3:15, 1 d 19 h pred resetom");
        assert_eq!(icon_color(Some(&w), T), IconColor::Orange, "runs out before the reset");
        // the same week after its reset: grey, no budget, "after reset"
        let after = window_pace(&WindowKey::SevenDay, &v, reset).unwrap();
        assert_eq!((after.outlook, after.budget), (Outlook::AfterReset, None));
        assert_eq!(forecast_text(Lang::En, &after, true, &cet), "reset passed, waiting for a new reading");
        assert_eq!(icon_color(Some(&after), reset), IconColor::Gray);
        assert_eq!(icon_percent(Some(&after), reset), None);
        // the five hours and a model week disappear after their reset, the week stays
        let mut h = History::default();
        for x in v {
            h.add(&WindowKey::SevenDay, x);
            h.add(&WindowKey::FiveHour, Sample { resets_at: Some(T + H), ..x });
            h.add(&WindowKey::Model("Fable".into()), Sample { percent: 0.0, ..x });
        }
        assert_eq!(account_pace(&h, T).len(), 3);
        let later: Vec<WindowKey> = account_pace(&h, T + 2 * H).into_iter().map(|w| w.key).collect();
        assert_eq!(later, vec![WindowKey::SevenDay, WindowKey::Model("Fable".into())]);
        let last: Vec<WindowKey> = account_pace(&h, reset + 1).into_iter().map(|w| w.key).collect();
        assert_eq!(last, vec![WindowKey::SevenDay]);
    }

    #[test]
    fn forecast_lasts_idle_spent() {
        let reset = T + 10 * H;
        // 90 % and 0.7 points per hour: 97 % at the reset
        let w = window_pace(&WindowKey::SevenDay, &[s(T - 24 * H, 90.0 - 16.8, reset), s(T, 90.0, reset)], T).unwrap();
        assert!(matches!(w.outlook, Outlook::Lasts { at_reset } if (at_reset - 97.0).abs() < 1e-9), "{w:?}");
        assert_eq!(forecast_text(Lang::En, &w, false, &cet), "lasts until reset (~97%)");
        assert_eq!(forecast_text(Lang::Sk, &w, false, &cet), "vydr\u{17e}\u{ed} do resetu (~97 %)");
        assert_eq!(icon_color(Some(&w), T), IconColor::Orange, "over 85 %");
        // nothing used: idle
        let i = window_pace(&WindowKey::SevenDay, &[s(T - 24 * H, 40.0, reset), s(T, 40.0, reset)], T).unwrap();
        assert_eq!(i.outlook, Outlook::Idle { at_reset: 40.0 });
        assert_eq!(icon_color(Some(&i), T), IconColor::Green);
        // used up: red, budget 0
        let x = window_pace(&WindowKey::SevenDay, &[s(T - 24 * H, 80.0, reset), s(T, 100.0, reset)], T).unwrap();
        assert_eq!((x.outlook, x.budget), (Outlook::Spent, Some(0.0)));
        assert_eq!(icon_color(Some(&x), T), IconColor::Red);
        assert_eq!(forecast_text(Lang::En, &x, true, &cet), "limit used up");
    }

    #[test]
    fn budget_to_the_reset() {
        // 70 % with 50 h to go: 0.6 points per hour use exactly 100 %
        let reset = T + 50 * H;
        let w = window_pace(&WindowKey::SevenDay, &[s(T, 70.0, reset)], T).unwrap();
        assert!(close(w.budget, 0.6));
        assert_eq!(budget_text(Lang::En, &w).unwrap(), "budget to reset: 0.6 pp/h to use exactly 100%");
        assert_eq!(budget_text(Lang::Sk, &w).unwrap(), i18n::tf(Lang::Sk, Key::BudgetToReset, &["0,6 b/h"]));
        assert!(i18n::t(Lang::Sk, Key::BudgetToReset).starts_with("rozpo\u{10d}et do resetu: {}, "));
        // over 100 % the budget is 0, never negative
        assert_eq!(forecast(104.0, T, reset, None).budget, Some(0.0));
    }

    #[test]
    fn icon_colours() {
        let reset = T + 70 * H;
        let at = |p: f64, rate: f64, measured: i64| {
            let v = [s(measured - 24 * H, p - rate * 24.0, reset), s(measured, p, reset)];
            window_pace(&WindowKey::SevenDay, &v, T).unwrap()
        };
        assert_eq!(icon_color(Some(&at(50.0, 0.1, T)), T), IconColor::Green);
        assert_eq!(icon_color(Some(&at(84.9, 0.1, T)), T), IconColor::Green);
        assert_eq!(icon_color(Some(&at(85.0, 0.1, T)), T), IconColor::Orange);
        assert_eq!(icon_color(Some(&at(60.0, 1.0, T)), T), IconColor::Orange, "100 % in 40 h, before the reset in 70 h");
        assert_eq!(icon_color(Some(&at(94.9, 0.0, T)), T), IconColor::Orange);
        assert_eq!(icon_color(Some(&at(95.0, 0.0, T)), T), IconColor::Red);
        // the colour follows the number as it is written: 94.96 reads "95.0%", 84.96 reads "85.0%"
        assert_eq!(icon_color(Some(&at(94.96, 0.0, T)), T), IconColor::Red);
        assert_eq!(icon_color(Some(&at(94.94, 0.0, T)), T), IconColor::Orange);
        assert_eq!(icon_color(Some(&at(84.96, 0.0, T)), T), IconColor::Orange);
        assert_eq!(icon_color(Some(&at(84.94, 0.0, T)), T), IconColor::Green);
        assert_eq!(icon_color(Some(&at(50.0, 0.1, T - STALE_AFTER_S - 1)), T), IconColor::Gray, "stale reading");
        assert_eq!(icon_color(Some(&at(50.0, 0.1, T - STALE_AFTER_S)), T), IconColor::Green);
        assert_eq!(icon_color(None, T), IconColor::Gray);
        assert_eq!(icon_percent(Some(&at(79.6, 0.1, T - STALE_AFTER_S - 1)), T), Some(79.6), "a stale number still shows, in grey");
    }

    #[test]
    fn highest_week_of_the_known_ones() {
        let h = |v: &[Option<f64>]| highest_week(v.iter().copied());
        assert_eq!(h(&[Some(79.0), Some(86.0), None]), Some(1));
        assert_eq!(h(&[None, Some(0.0)]), Some(1));
        assert_eq!((h(&[None]), h(&[])), (None, None));
        assert_eq!(h(&[Some(5.0), Some(5.0)]), Some(0), "a tie keeps the first");
    }

    #[test]
    fn texts_numbers_and_pace_lines() {
        assert_eq!(number(Lang::Sk, 78.6, 1), "78,6");
        assert_eq!(number(Lang::En, 79.0, 1), "79");
        assert_eq!(number(Lang::En, 97.4, 0), "97");
        assert_eq!(number(Lang::En, -0.01, 1), "0");
        assert_eq!(pace_value(Lang::Sk, 0.04), "0,04 b/h");
        assert_eq!(pace_value(Lang::En, 0.8), "0.8 pp/h");
        assert_eq!(pace_value(Lang::En, 0.0), "0 pp/h");
        assert_eq!(percent_short(Lang::En, 0.0), "0%");
        assert_eq!(percent_short(Lang::Sk, 41.25), "41,3 %");
        let w = WindowPace {
            key: WindowKey::SevenDay,
            percent: 89.3,
            measured_at: T,
            resets_at: T + D,
            per_3h: Some(0.1),
            per_24h: Some(0.3),
            window_average: Some(0.7),
            pace: Some((0.3, PaceBasis::Day)),
            outlook: Outlook::Lasts { at_reset: 96.5 },
            budget: Some(0.45),
        };
        assert_eq!(pace_line(Lang::En, &w), "24 h 0.3 pp/h \u{b7} 3 h 0.1 pp/h \u{b7} week average 0.7 pp/h");
        assert_eq!(pace_line(Lang::Sk, &w), "24 h 0,3 b/h \u{b7} 3 h 0,1 b/h \u{b7} priemer t\u{fd}\u{17e}d\u{148}a 0,7 b/h");
        let five = WindowPace { key: WindowKey::FiveHour, per_24h: None, ..w.clone() };
        assert_eq!(pace_line(Lang::En, &five), "3 h 0.1 pp/h \u{b7} window average 0.7 pp/h");
        assert_eq!(pace_line(Lang::Sk, &five), format!("3 h 0,1 b/h \u{b7} {}", i18n::tf(Lang::Sk, Key::PaceWindowAverage, &["0,7 b/h"])));
        assert_eq!(model_week_text(Lang::En, "Fable", 0.0), "week Fable 0%");
        assert_eq!(model_week_text(Lang::Sk, "Fable", 0.0), "t\u{fd}\u{17e}de\u{148} Fable 0 %");
        assert_eq!(duration(Lang::En, 3 * H + 12 * MIN + 31), "3 h 13 min");
        assert_eq!(day_and_time(Lang::En, T + 2 * D + 18 * H + 47 * MIN + 31, &cet), "Wed 9 Dec 19:48");
        assert_eq!(day_and_time_short(Lang::Sk, T + 3 * D + 11 * H, &cet), "\u{161}t 12:00");
    }

    #[test]
    fn tooltip_lines_and_length() {
        // two accounts: 79 % running out before the reset, 86 % lasting
        let reset_a = T + 70 * H;
        let reset_b = T + 83 * H;
        let a = window_pace(&WindowKey::SevenDay, &[s(T - 24 * H - 5 * MIN, 79.0 - 19.2, reset_a), s(T - 5 * MIN, 79.0, reset_a)], T).unwrap();
        let b = window_pace(&WindowKey::SevenDay, &[s(T - 24 * H - 5 * MIN, 86.0 - 3.12, reset_b), s(T - 5 * MIN, 86.0, reset_b)], T).unwrap();
        assert_eq!(tooltip_line(Lang::Sk, "Main", Some(&a), T, &cet), "Main 79 % \u{b7} 0,8 b/h \u{b7} strop ut 3:10 \u{b7} reset st 23:00");
        assert_eq!(
            tooltip_line(Lang::Sk, "Second", Some(&b), T, &cet),
            "Second 86 % \u{b7} nad 85 % \u{b7} 0,1 b/h \u{b7} vydr\u{17e}\u{ed} do \u{161}t 12:00 (~97 %)"
        );
        assert_eq!(tooltip_line(Lang::En, "Main", Some(&a), T, &cet), "Main 79% \u{b7} 0.8 pp/h \u{b7} 100% Tue 3:10 \u{b7} reset Wed 23:00");
        assert_eq!(tooltip_line(Lang::En, "Main", None, T, &cet), "Main: no data");
        assert_eq!(tooltip_line(Lang::En, "Main", Some(&a), reset_a, &cet), "Main: after reset, waiting for a new reading");
        assert!(tooltip_line(Lang::En, "Main", Some(&a), T + 2 * H, &cet).ends_with(" \u{b7} read 2 h 05 min ago"));
        let t = tooltip(Lang::Sk, &[("Main", Some(&a)), ("Second", Some(&b))], T, &cet);
        assert!(t.encode_utf16().count() <= TOOLTIP_MAX, "{t}");
        assert!(t.starts_with("Main 79 % \u{b7} 0,8 b/h \u{b7} strop ut 3:10"), "{t}");
        assert!(t.contains("\nSecond 86 %"), "{t}");
        // many accounts: shortened, at last cut with an ellipsis
        let long: Vec<(&str, Option<&WindowPace>)> = (0..6).map(|_| ("A rather long account name", Some(&b))).collect();
        let t = tooltip(Lang::En, &long, T, &cet);
        assert!(t.encode_utf16().count() <= TOOLTIP_MAX, "{t}");
        assert!(t.ends_with('\u{2026}') && !t.contains("over 85%"), "{t}");
        // never a cut inside a line: every line is a whole account line, or "…" alone at the end
        for lang in [Lang::En, Lang::Sk] {
            for n in 1..=8 {
                let accounts: Vec<(&str, Option<&WindowPace>)> = (0..n).map(|_| ("A rather long account name", Some(&b))).collect();
                let whole: Vec<String> = (0..=2).map(|l| tooltip_line_at(lang, "A rather long account name", Some(&b), T, &cet, l)).collect();
                for max in [TOOLTIP_MAX, TOOLTIP_MAX - 20, 90] {
                    let t = tooltip_within(lang, &accounts, T, &cet, max);
                    assert!(t.encode_utf16().count() <= max, "{n} {max}: {t}");
                    let lines: Vec<&str> = t.lines().collect();
                    for (i, line) in lines.iter().enumerate() {
                        assert!(whole.iter().any(|w| w == line) || (i == lines.len() - 1 && *line == "\u{2026}"), "{n} {max}: {line:?}");
                    }
                }
            }
        }
        assert_eq!(cut_tip("short"), "short");
        // a name longer than the whole tip is shortened, its numbers stay whole
        let name = "a very long account name ".repeat(8);
        for accounts in [vec![(name.as_str(), Some(&b))], vec![(name.as_str(), Some(&b)), ("Main", Some(&a))]] {
            for max in [TOOLTIP_MAX, TOOLTIP_MAX - 22] {
                let t = tooltip_within(Lang::En, &accounts, T, &cet, max);
                assert!(t.encode_utf16().count() <= max, "{t}");
                let first = t.lines().next().unwrap();
                assert!(
                    first.starts_with("a very long account name") && first.contains("\u{2026} 86% \u{b7} 0.1 pp/h \u{b7} lasts to Thu 12:00 (~97%)"),
                    "{t}"
                );
            }
        }
        assert_eq!(short_name("Main", 10), "Main");
        assert_eq!(short_name("Main account", 6), "Main\u{2026}");
        assert_eq!(short_name(&"\u{1F600}".repeat(5), 4), "\u{1F600}\u{2026}");
    }

    #[test]
    fn tip_cut_keeps_whole_lines_and_words() {
        let (a1, a2) = ("a".repeat(60), "b".repeat(60));
        // whole lines and "…" alone
        assert_eq!(cut_tip(&format!("{a1}\n{a2}\n{}", "c".repeat(40))), format!("{a1}\n{a2}\n\u{2026}"));
        assert_eq!(cut_tip(&format!("{a1}\n{}\n{}", "b".repeat(30), "c".repeat(60))), format!("{a1}\n{}\n\u{2026}", "b".repeat(30)));
        // one long line: whole words, a separator before the cut dropped
        let line = "A very long account name for a tip 79% \u{b7} 0.8 pp/h \u{b7} 100% Tue 3:10 \u{b7} reset Wed 23:00";
        let t = cut_tip_to(line, 50);
        assert!(t.encode_utf16().count() <= 50 && t.ends_with('\u{2026}'), "{t}");
        let body = t.trim_end_matches('\u{2026}');
        assert!(line.starts_with(body) && line[body.len()..].starts_with(' ') && !body.ends_with('\u{b7}'), "{t}");
        // a single word longer than everything; a surrogate pair is never cut in half
        assert_eq!(cut_tip(&"x".repeat(200)).encode_utf16().count(), TOOLTIP_MAX);
        assert!(!cut_tip(&"\u{1F600}".repeat(100)).contains('\u{fffd}'));
    }

    #[test]
    fn history_add_merge_prune() {
        let mut h = History::default();
        let k = WindowKey::SevenDay;
        assert!(h.add(&k, s(T, 1.0, T + D)));
        assert!(!h.add(&k, s(T, 1.0, T + D)), "the same sample twice is no change");
        assert!(h.add(&k, s(T, 1.5, T + D)), "the same second: the new value replaces the old one");
        assert!(h.add(&k, s(T - H, 0.5, T + D)));
        assert!(!h.add(&k, Sample { time: T + 1, percent: f64::NAN, resets_at: None }));
        assert_eq!(h.samples(&k).iter().map(|x| x.time).collect::<Vec<_>>(), vec![T - H, T]);
        let mut l = Limits::default();
        l.set_window(&WindowKey::Model("Fable".into()), LimitWindow { percent: 0.0, resets_at: Some(T + D), measured_at: Some(T) });
        l.set_window(&WindowKey::FiveHour, LimitWindow { percent: 3.0, resets_at: None, measured_at: None });
        assert_eq!(h.add_limits(&l), 1, "a window without a time is no sample");
        assert_eq!(h.add_limits(&l), 0);
        let mut other = History::default();
        other.add(&k, s(T + H, 2.0, T + D));
        h.merge(&other);
        assert_eq!(h.len(), 4);
        h.prune(T);
        assert_eq!(h.len(), 3);
        h.prune(T + 2 * H);
        assert!(h.is_empty() && h.windows.is_empty());
    }
}
