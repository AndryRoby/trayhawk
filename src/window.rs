// The TrayHawk window (Win32 without crates).
// Left: accounts with their usage limits (5 hours and 7 days) and their sessions of the last 3 days. Right: the live timeline of the selected session.
// Files are checked once per second, drawing happens only on change. The only file written is the own history of the
// limits (<data>\limits\history-<fingerprint>.csv, crate::history), so the pace and forecast survive a restart.
use crate::accounts::{display_order, find_accounts, EmailCache};
use crate::config::{self, Config, LimitsDetail, ThemeSetting, TrayIcon};
use crate::costs::{self, CostReport, CostWorker, Summary};
use crate::data::*;
use crate::draw::{self, *};
use crate::ffi::*;
use crate::history::{self, OwnHistory};
use crate::hooks::{self, EventLog, Wait};
use crate::i18n::{self, Key, Lang};
use crate::limits::{self, LimitWindow, Limits, StatusFile};
use crate::pace::{self, History, IconColor, WindowPace};
use crate::refresh::{self, RefreshError};
use crate::scrollbar::{self, BarState, Metrics, ScrollState};
use crate::search::{self, EditKey, Search, SearchWorker};
use crate::setup;
use crate::thumbnails::{self, Decoder, Request, ThumbCache};
use crate::tray_menu::{self, MenuCmd, MenuItem};
use crate::tray_toggle::{self, Action as TrayAction, OnClose, TrayToggle};
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;

const CLASS_NAME: &str = "TrayHawk";
const TEST_CLASS_NAME: &str = "TrayHawkTest";
const APP_NAME: &str = "TrayHawk";
const TIMER_TICK: usize = 1;
const TIMER_SNAPSHOT: usize = 2;
const TIMER_SCROLL_REPEAT: usize = 3;
const TIMER_TIP: usize = 4;
/// Test snapshot of the account header menu: fires inside the menu's own message loop.
const TIMER_MENU_SHOT: usize = 5;
/// Delay before the tooltip of the settings button appears (as Windows tooltips).
const TIP_DELAY_MS: u32 = 500;
const WM_TRAY: u32 = WM_APP + 1;
/// A worker thread finished a thumbnail.
const WM_THUMBNAIL: u32 = WM_APP + 2;
/// The cost worker counted new transcript lines.
const WM_COSTS: u32 = WM_APP + 3;
/// The search worker found sessions or finished (window message).
const WM_SEARCH: u32 = WM_APP + 4;
/// "Refresh limits now" ended (its thread posts this; the result waits in App::refresh_rx).
const WM_REFRESH: u32 = WM_APP + 5;
const HTCLIENT: u32 = 1;
const DT_EDITCONTROL: u32 = 0x2000;
const DT_EXPANDTABS: u32 = 0x0040;
/// Opened in the browser by a click on the "limits off" hint (the app itself never uses the network).
const LIMITS_DOCS_URL: &str = "https://github.com/AndryRoby/trayhawk/blob/main/docs/limits.md";

/// Hidden test switch --snapshot-scale: the scale a snapshot is drawn at instead of the scale of the screen.
static SNAPSHOT_SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();

/// A picture at its own scale: the windows open left of the screen and cover nothing on it.
pub fn snapshot_off_screen() -> bool {
    SNAPSHOT_SCALE.get().is_some()
}

/// The scale of a window: of its screen, or the one set for a snapshot.
pub fn scale_of(h: HWND) -> f32 {
    SNAPSHOT_SCALE.get().copied().unwrap_or(unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0)
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// A click on the tray icon toggles the window (crate::tray_toggle); kept outside App so it also works during a nested message.
    static TOGGLE: RefCell<TrayToggle> = RefCell::new(TrayToggle::default());
}

/// The tray icon is wanted (normal run, not a snapshot); the timer adds it again when it is missing.
static TRAY_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The "TaskbarCreated" message Explorer broadcasts after it restarts (0 until registered).
static WM_TASKBARCREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Monotonic time in ms for the tray toggle.
fn ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Shows the window (even minimized or hidden) and brings it to the front.
unsafe fn show_window_front(h: HWND) {
    ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
    SetForegroundWindow(h);
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

struct Fonts {
    title: Font,
    text: Font,
    bold: Font,
    small: Font,
    small_bold: Font,
    icons: Font,
    icons_small: Font,
}

impl Fonts {
    fn new(scale: f32) -> Fonts {
        let p = |v: f32| (v * scale).round() as i32;
        Fonts {
            title: Font::new(p(20.0), FW_SEMIBOLD),
            text: Font::new(p(14.0), FW_NORMAL),
            bold: Font::new(p(14.0), FW_SEMIBOLD),
            small: Font::new(p(12.0), FW_NORMAL),
            small_bold: Font::new(p(12.0), FW_SEMIBOLD),
            icons: draw::icon_font(p(16.0), false),
            icons_small: draw::icon_font(p(13.0), false),
        }
    }
}

#[derive(Clone)]
enum Hit {
    Session(PathBuf),
    Expand(String),
    /// A link opened in the default browser.
    Link(String),
    /// The header of account i (right click or Shift+F10: Open Claude Code, Open folder, Settings…).
    Header(usize),
}

/// How many sessions of an account are shown without expanding.
const COLLAPSED_SESSIONS: usize = 5;

pub struct Options {
    pub snapshot: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
    /// Test window: drawn at this scale instead of the scale of the screen.
    pub snapshot_scale: Option<f32>,
    pub dark: Option<bool>,
    /// Test window: select the session whose title contains this text.
    pub session: Option<String>,
    /// Test window: scroll to the last step whose text contains this text.
    pub row: Option<String>,
    /// After Windows start (--tray): no window is shown, only the tray icon; a click shows it, the next one hides it.
    pub tray_only: bool,
    /// Settings file (--config, otherwise %APPDATA%\TrayHawk\config.json); None = defaults without a file.
    pub config: Option<PathBuf>,
    /// Language forced from the command line (--lang), otherwise the `language` setting decides.
    pub lang: Option<Lang>,
    /// Test snapshot only: how both scrollbars look (hover: both; drag: the right one dragged, the left one under the mouse).
    pub scrollbar: Option<BarState>,
    /// Test snapshot only: scroll position of both panels in percent of their maximum (auto-follow off).
    pub scroll: Option<i32>,
    /// --demo: made-up accounts and sessions (crate::demo); the real home, CLAUDE_CONFIG_DIR, settings file and data
    /// folder are never read.
    pub demo: Option<crate::demo::DemoEnv>,
    /// --demo --test-instance: a normal window with a tray icon, but of the class TrayHawkTest (tools find it there).
    pub test_instance: bool,
    /// Test snapshot only: the search field is open with this text (--snapshot-search).
    pub search: Option<String>,
    /// Test snapshot only: open the settings window and take the snapshot of it.
    pub settings: bool,
    /// Test snapshot only: the settings button under the mouse, with its tooltip.
    pub settings_hover: bool,
    /// Test snapshot only: the settings window with card `from` dragged over `slot` (--snapshot-settings-drag from,slot).
    pub settings_drag: Option<(usize, usize)>,
    /// Test snapshot only: the settings window with the Add account panel open and this name typed.
    pub add_account: Option<String>,
    /// Test snapshot only: the menu on the first account header, open.
    pub header_menu: bool,
    /// Test snapshot only: the tray menu open over the window, and the tray tip text in `<snapshot>.tip.txt`.
    pub tray_menu: bool,
    /// Test snapshot only: "Refresh limits now" runs (it never ends; nothing is started).
    pub refreshing: bool,
}

/// The class of the interactive demo: it never meets a running TrayHawk.
const DEMO_CLASS_NAME: &str = "TrayHawkDemo";

/// What a press of the left button started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MouseDown {
    /// The thumb is dragged: capture the mouse.
    Drag,
    /// The track is held: capture the mouse and repeat page steps by a timer.
    Repeat,
    /// A click on the content changed something.
    Redraw,
    Nothing,
}

/// One of the two scrolled panels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Panel {
    Left,
    Right,
}

/// Delay before a held click on the track repeats, then the repeat interval (as the Windows scrollbar).
const REPEAT_FIRST_MS: u32 = 400;
const REPEAT_NEXT_MS: u32 = 50;
/// Scroll line in logical px: the wheel moves `wheel_lines` of these per notch, the arrow keys use KEY_LINE.
const WHEEL_LINE: f32 = 20.0;
const KEY_LINE: f32 = 40.0;
/// Width of the area where a scrollbar can be grabbed (the drawn bar is 3 to 8 logical px).
const SCROLL_HIT_W: f32 = 16.0;
/// Smallest thumb height in logical px.
const MIN_THUMB: f32 = 32.0;

/// Key of a thumbnail's size (step); the row height is recomputed by it when the thumbnail is read.
fn image_id(o: &ImageRef) -> String {
    format!("{}|{}", o.id, o.file)
}

/// Key of a step and its source (transcript line or disk); the original image size is remembered under it.
fn source_key(o: &ImageRef) -> String {
    match &o.transcript {
        Some((p, pos)) => format!("{}|{}@{}", image_id(o), p.display(), pos),
        None => format!("{}|disk", image_id(o)),
    }
}

/// Key of a thumbnail in memory: step, source and frame size.
fn thumb_key(o: &ImageRef, (w, h): (u32, u32)) -> String {
    format!("{}|{w}x{h}", source_key(o))
}

/// A thumbnail error (image missing, unreadable) is retried after this time.
const THUMB_RETRY_S: i64 = 60;

struct App {
    hwnd: HWND,
    scale: f32,
    theme: Theme,
    fonts: Fonts,
    /// USERPROFILE and CLAUDE_CONFIG_DIR, read once at start (None when missing or empty).
    home: Option<PathBuf>,
    env_config_dir: Option<PathBuf>,
    /// Settings, their file, its change time (checked every tick) and the error of the last read.
    config: Config,
    config_path: Option<PathBuf>,
    config_mtime: Option<std::time::SystemTime>,
    config_error: Option<String>,
    emails: EmailCache,
    accounts: Vec<Account>,
    accounts_refreshed: i64,
    csv_mtime: Option<std::time::SystemTime>,
    /// Limits from the CSV log of the settings by account key, and the status line files of the data folder.
    csv_limits: HashMap<String, Limits>,
    status_files: HashMap<String, StatusFile>,
    /// The history of every account key in the limits CSV, the own history of the status line files (written to
    /// <data>\limits\history-<fingerprint>.csv), and the pace and forecast of each subscription account by account id.
    /// `pace_key` holds what they were computed from, so they are computed again only when that changes.
    csv_history: HashMap<String, History>,
    own_history: OwnHistory,
    own_version: u64,
    paces: HashMap<String, Vec<WindowPace>>,
    pace_key: u64,
    /// The usage tray icon now (number, colour, size; None with the logo) and its handle (0 = the logo).
    usage_icon: Option<(Option<String>, IconColor, i32)>,
    usage_hicon: HICON,
    /// The tray tooltip as last set.
    tip: String,
    /// "Refresh limits now": the result of the running command (Some while it runs) and the error of the last one.
    refresh_rx: Option<std::sync::mpsc::Receiver<Result<bool, RefreshError>>>,
    refresh_error: Option<String>,
    /// TRAYHAWK_DATA_DIR, otherwise %LOCALAPPDATA%\TrayHawk (read once at start).
    data_dir: Option<PathBuf>,
    scanner: Scanner,
    sessions: Vec<Session>,
    last_activity: Vec<Option<i64>>,
    selected: Option<PathBuf>,
    timeline: Option<Timeline>,
    row_heights: Vec<i32>,
    row_heights_key: (i32, u32),
    /// Scrolling of the account list (left) and the timeline (right) with their scrollbars.
    left: ScrollState,
    right: ScrollState,
    follow_end: bool,
    /// The thumb of this panel is dragged, grabbed this many px below its top (mouse captured).
    drag: Option<(Panel, i32)>,
    /// The track of this panel is held: a page step repeats by a timer (mouse captured).
    repeat: Option<Panel>,
    /// Panel of the arrow and page keys: the last one clicked or scrolled with the wheel.
    focus_panel: Panel,
    /// Lines per wheel notch (Windows setting, -1 = a page).
    wheel_lines: i32,
    /// TrackMouseEvent asked for WM_MOUSELEAVE.
    tracking_mouse: bool,
    /// The settings button in the left header is under the mouse; its tooltip shows after TIP_DELAY_MS.
    settings_hover: bool,
    settings_tip: bool,
    /// Test snapshot: the hover and the tooltip stay on (--snapshot-settings-hover).
    snapshot_settings_hover: bool,
    /// Test snapshot: the menu on the first account header instead of the window alone (--snapshot-header-menu).
    snapshot_header_menu: bool,
    /// Test snapshot: the tray menu and the tray tip text (--snapshot-tray-menu).
    snapshot_tray_menu: bool,
    /// Test snapshot: scrollbar look and scroll position in percent of the maximum (--snapshot-scrollbar, --snapshot-scroll).
    snapshot_bar: Option<BarState>,
    snapshot_scroll: Option<i32>,
    /// Drawing surface kept between paints (dragging repaints many times a second); replaced on a size change.
    canvas: Option<Canvas>,
    hits_left: Vec<(Rect, Hit)>,
    expanded: HashSet<String>,
    watcher: Watcher,
    signature: u64,
    tray: bool,
    icon: HICON,
    snapshot: Option<PathBuf>,
    width: i32,
    height: i32,
    /// Image thumbnails: decoded off the window thread, memory of downscaled thumbnails (at most 64 MB).
    decoder: Option<Decoder>,
    thumb_cache: ThumbCache,
    /// Original image size by step and source (kept after a thumbnail is evicted from memory, so the row height does not jump).
    image_sizes: HashMap<String, (u32, u32)>,
    /// Thumbnails that cannot be shown (thumbnail key to error and attempt time).
    thumb_errors: HashMap<String, (thumbnails::ThumbError, i64)>,
    /// Steps whose thumbnail was read: recompute the row height.
    changed_images: HashSet<String>,
    hits_thumbs: Vec<(Rect, ImageRef)>,
    target_session: Option<String>,
    target_row: Option<String>,
    snapshot_wait: u32,
    /// Scroll anchor when the user scrolled up: (sequence number of the first visible row, offset inside it).
    /// A change of heights (a thumbnail read, agent rows reordered) then does not move the content under the eyes.
    anchor: Option<(u64, i32)>,
    /// Tokens and API-equivalent cost: the worker thread (only with show_costs), its last report and a counter of reports.
    costs: Option<CostWorker>,
    cost_report: Option<CostReport>,
    costs_version: u64,
    /// Language forced by --lang; wins over the settings.
    lang_override: Option<Lang>,
    /// Waiting states from the hook events (<data>\events).
    events: EventLog,
    /// When the window started (ms): older waits get no balloon.
    started_ms: i64,
    /// Waits already announced: (account id, session id, since).
    announced: HashSet<(String, String, i64)>,
    /// The session of the last waiting balloon: a click on the balloon selects it.
    pending_balloon_session: Option<PathBuf>,
    /// Number of waiting sessions in the tray tip.
    tip_waiting: usize,
    /// --demo: made-up data, the "Enable limits and alerts" submenu is grayed; the root of the demo folder.
    demo: Option<PathBuf>,
    /// How often the icon was added again after Explorer restarted (TaskbarCreated).
    tray_adds: u32,
    /// Search (Ctrl+F): the field and its results, the worker reading the step texts (started on the first search),
    /// the session paths of the last request, a row to scroll to, F3 direction after a session change, a pending
    /// high surrogate of WM_CHAR.
    search: Search,
    search_worker: Option<SearchWorker>,
    search_paths: Vec<PathBuf>,
    search_jump: Option<usize>,
    search_backward: bool,
    high_surrogate: Option<u16>,
}

/// How a session row looks: a wait wins over running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowState {
    Approval,
    Reply,
    Running,
    Done,
}

fn row_state(running: bool, wait: Option<Wait>) -> RowState {
    match (wait, running) {
        (Some(Wait::Approval), _) => RowState::Approval,
        (Some(Wait::Reply), _) => RowState::Reply,
        (None, true) => RowState::Running,
        (None, false) => RowState::Done,
    }
}

/// A session that waits now, for the balloon decision.
struct WaitNotice {
    account_id: String,
    session_id: String,
    since_ms: i64,
    wait: Wait,
    watch: bool,
    account: String,
    title: String,
    path: PathBuf,
}

/// Balloon texts for waits that began after the window started, once per wait, on watched accounts, when
/// "notifications.waiting" is on. Returns (text, session path).
fn waiting_balloons(items: &[WaitNotice], started_ms: i64, enabled: bool, announced: &mut HashSet<(String, String, i64)>) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for w in items {
        if !enabled || !w.watch || w.since_ms <= started_ms {
            continue;
        }
        if announced.insert((w.account_id.clone(), w.session_id.clone(), w.since_ms)) {
            let key = if w.wait == Wait::Approval { Key::BalloonWaitingApproval } else { Key::BalloonWaitingReply };
            out.push((i18n::trf(key, &[&w.account, &w.title]), w.path.clone()));
        }
    }
    out
}

/// "waiting for approval · 3 min" (None without a wait).
fn wait_text(wait: Option<(Wait, i64)>, t: i64) -> Option<String> {
    let (w, since_ms) = wait?;
    let key = if w == Wait::Approval { Key::WaitingApproval } else { Key::WaitingReply };
    Some(format!("{} · {}", i18n::tr(key), duration((t - since_ms.div_euclid(1000)).max(0))))
}

/// The tray tip: "TrayHawk", or "TrayHawk: 2 waiting".
fn tip_text(waiting: usize) -> String {
    if waiting == 0 {
        APP_NAME.to_string()
    } else {
        i18n::trf(Key::TipWaiting, &[&waiting.to_string()])
    }
}

/// Room for the account lines under an optional first line ("TrayHawk: 2 waiting" and its line break), in UTF-16 units:
/// the accounts are shortened against this, so that the first line is counted before anything is cut.
fn tip_room(first: Option<&str>) -> usize {
    pace::TOOLTIP_MAX.saturating_sub(first.map_or(0, |f| f.encode_utf16().count() + 1))
}

/// The tray tip with an optional first line ("TrayHawk: 2 waiting") above the accounts (already fitted to
/// `tip_room`), at most pace::TOOLTIP_MAX UTF-16 units (szTip holds no more); a longer text is cut at whole lines or
/// words (pace::cut_tip), never inside a word.
fn fit_tip(first: Option<String>, accounts: &str) -> String {
    let all = match first {
        Some(f) => format!("{f}\n{accounts}"),
        None => accounts.to_string(),
    };
    pace::cut_tip(&all)
}

/// Greedy word wrap for the account header: lines of at most `width` pixels by `measure`, split at spaces; a unit
/// ("%", "pp/h", "b/h", "h", "min", "d") stays with its number, and a day, date and time ("Wed 9 Dec 19:48",
/// "st 9. 12. 19:57") stay on one line, an estimate "(~97 %)" with the word before it; a single word wider than the line
/// stays whole (it is drawn with an ellipsis).
fn wrap_text(text: &str, width: i32, measure: &dyn Fn(&str) -> i32) -> Vec<String> {
    const UNITS: [&str; 6] = ["%", "pp/h", "b/h", "h", "min", "d"];
    const WEEKDAYS: [&str; 14] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun", "po", "ut", "st", "\u{161}t", "pi", "so", "ne"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    // "9." of a Slovak date
    let day_dot = |p: &str| p.len() >= 2 && p.ends_with('.') && digits(&p[..p.len() - 1]);
    // "19:57" with what follows it ("19:57," "19:57)")
    let time = |p: &str| {
        let core = p.trim_end_matches([',', '.', ')', ';']);
        core.split_once(':').is_some_and(|(h, m)| (1..=2).contains(&h.len()) && digits(h) && m.len() == 2 && digits(m))
    };
    let mut words: Vec<String> = Vec::new();
    for w in text.split(' ').filter(|w| !w.is_empty()) {
        let unit = UNITS.iter().any(|u| w.trim_end_matches([',', '.', ')']) == *u);
        let digit_first = w.bytes().next().is_some_and(|b| b.is_ascii_digit());
        let month_name = MONTHS.contains(&w.trim_end_matches([',', '.']));
        let join = match words.last() {
            None => false,
            Some(prev) => {
                let last = prev.rsplit(' ').next().unwrap_or(prev);
                (unit && last.chars().last().is_some_and(|c| c.is_ascii_digit()))
                    || (digit_first && w.ends_with('.') && day_dot(last))
                    || (digit_first && WEEKDAYS.contains(&last))
                    // a duration stays whole ("17 h 19 min", "1 d 4 h")
                    || (digit_first && ["h", "d"].contains(&last))
                    || (month_name && digits(last))
                    || time(w)
                    // the estimate in brackets stays with the word before it ("resetu (~97 %)"), never alone on a line
                    || w.starts_with("(~")
                    // a one-letter Slovak preposition never ends a line ("v st 9. 12.")
                    || ["v", "k", "s", "z", "o", "u", "a", "i"].contains(&last)
            }
        };
        match words.last_mut() {
            Some(prev) if join => *prev = format!("{prev} {w}"),
            _ => words.push(w.to_string()),
        }
    }
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in &words {
        let tried = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if line.is_empty() || measure(&tried) <= width {
            line = tried;
        } else {
            lines.push(std::mem::replace(&mut line, word.to_string()));
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

impl Drop for App {
    fn drop(&mut self) {
        if self.usage_hicon != 0 {
            unsafe { DestroyIcon(self.usage_hicon) };
        }
    }
}

impl App {
    /// Sets the language of all texts from --lang or the settings (auto = the Windows display language).
    fn apply_language(&self) {
        i18n::set_lang(self.lang_override.unwrap_or_else(|| i18n::resolve(self.config.language)));
    }

    fn new(hwnd: HWND, scale: f32, v: &Options, icon: HICON) -> App {
        // the demo brings its own settings, home and data folder; nothing real is read
        let config_path = if v.demo.is_some() { None } else { v.config.clone() };
        let (config, config_error) = match &v.demo {
            Some(d) => (d.config.clone(), None),
            None => config_path.as_deref().map(config::load).unwrap_or_default(),
        };
        let config_mtime = config_path.as_deref().and_then(file_mtime);
        // --dark and --light win over the settings
        let dark = v.dark.or(match config.theme {
            ThemeSetting::Light => Some(false),
            ThemeSetting::Dark => Some(true),
            ThemeSetting::Auto => None,
        });
        let theme = match dark {
            Some(t) => Theme::new(t, accent_color().map(from_cref)),
            None => Theme::from_windows(),
        };
        let env_dir = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut scanner = Scanner::default();
        scanner.set_title_pattern(config.title_pattern.as_deref());
        let mut search = Search::default();
        if let Some(q) = &v.search {
            search.open();
            search.edit.insert(q);
            search.set_query();
        }
        App {
            hwnd,
            scale,
            theme,
            fonts: Fonts::new(scale),
            home: match &v.demo {
                Some(d) => Some(d.home.clone()),
                None => env_dir("USERPROFILE"),
            },
            env_config_dir: if v.demo.is_some() { None } else { env_dir("CLAUDE_CONFIG_DIR") },
            config,
            config_path,
            config_mtime,
            config_error,
            emails: EmailCache::default(),
            accounts: Vec::new(),
            accounts_refreshed: 0,
            csv_mtime: None,
            csv_limits: HashMap::new(),
            status_files: HashMap::new(),
            csv_history: HashMap::new(),
            own_history: OwnHistory::default(),
            own_version: 0,
            paces: HashMap::new(),
            pace_key: 0,
            usage_icon: None,
            usage_hicon: 0,
            tip: APP_NAME.to_string(),
            refresh_rx: None,
            refresh_error: None,
            data_dir: match &v.demo {
                Some(d) => Some(d.data.clone()),
                None => limits::data_dir(),
            },
            scanner,
            sessions: Vec::new(),
            last_activity: Vec::new(),
            selected: None,
            timeline: None,
            row_heights: Vec::new(),
            row_heights_key: (0, 0),
            // a snapshot of the hover or drag look shows the left bar under the mouse and the right one as asked
            left: ScrollState {
                state: if matches!(v.scrollbar, Some(BarState::Hover | BarState::Drag)) { BarState::Hover } else { BarState::Rest },
                ..Default::default()
            },
            right: ScrollState { state: v.scrollbar.unwrap_or_default(), ..Default::default() },
            follow_end: v.scroll.is_none(),
            drag: None,
            repeat: None,
            focus_panel: Panel::Right,
            wheel_lines: if hwnd == 0 { 3 } else { wheel_scroll_lines() },
            tracking_mouse: false,
            settings_hover: v.settings_hover,
            settings_tip: v.settings_hover,
            snapshot_settings_hover: v.settings_hover,
            snapshot_header_menu: false,
            snapshot_tray_menu: false,
            snapshot_bar: v.scrollbar,
            snapshot_scroll: v.scroll.map(|p| p.clamp(0, 100)),
            canvas: None,
            hits_left: Vec::new(),
            expanded: HashSet::new(),
            watcher: Watcher::default(),
            signature: 0,
            tray: false,
            icon,
            snapshot: v.snapshot.clone(),
            width: 0,
            height: 0,
            decoder: None,
            thumb_cache: ThumbCache::new(thumbnails::MAX_MEMORY),
            image_sizes: HashMap::new(),
            thumb_errors: HashMap::new(),
            changed_images: HashSet::new(),
            hits_thumbs: Vec::new(),
            target_session: v.session.clone(),
            target_row: v.row.clone(),
            snapshot_wait: 0,
            anchor: None,
            costs: None,
            cost_report: None,
            costs_version: 0,
            lang_override: v.lang,
            events: EventLog::default(),
            started_ms: now().saturating_mul(1000),
            announced: HashSet::new(),
            pending_balloon_session: None,
            tip_waiting: 0,
            demo: v.demo.as_ref().map(|d| d.root.clone()),
            tray_adds: 0,
            search,
            search_worker: None,
            search_paths: Vec::new(),
            search_jump: None,
            search_backward: false,
            high_surrogate: None,
        }
    }

    // --- Search (Ctrl+F) ---

    /// Sends the current query to the worker for the listed sessions (or nothing without a query).
    fn search_request(&mut self) {
        self.search_paths = self.sessions.iter().map(|s| s.path.clone()).collect();
        if !self.search.active() {
            return;
        }
        let list: Vec<(PathBuf, Vec<PathBuf>)> = self.sessions.iter().map(|s| (s.path.clone(), s.agents.clone())).collect();
        let (hwnd, version) = (self.hwnd, self.search.version);
        self.search_worker.get_or_insert_with(|| SearchWorker::start(hwnd, WM_SEARCH)).request(version, &self.search.query, list);
    }

    /// The text of the field changed.
    fn search_changed(&mut self) {
        self.search.set_query();
        self.search_request();
    }

    /// The list of sessions changed while searching: search the new list.
    fn search_sessions_changed(&mut self) {
        if self.search.active() && self.sessions.iter().map(|s| &s.path).ne(self.search_paths.iter()) {
            self.search.set_query();
            self.search_request();
        }
    }

    /// Results of the worker (WM_SEARCH); true when something changed.
    fn take_search(&mut self) -> bool {
        match self.search_worker.as_ref().map(|w| w.take()) {
            Some((v, found, done)) if !found.is_empty() || (done && !self.search.done) => self.search.accept(v, found, done),
            _ => false,
        }
    }

    /// Matching rows of the selected timeline (recomputed when the timeline or the query changed). A new query or
    /// session jumps to its first match (the last one after Shift+F3).
    fn update_search_rows(&mut self) {
        if !self.search.active() {
            return;
        }
        let Some(tl) = self.timeline.as_ref() else { return };
        let key = (tl.path.clone(), tl.version, tl.rows.len(), self.search.version);
        if self.search.rows_key.as_ref() == Some(&key) {
            return;
        }
        let fresh = self.search.rows_key.as_ref().is_none_or(|k| k.0 != key.0 || k.3 != key.3);
        self.search.rows_in(tl.rows.iter().map(|r| r.step.text.as_str()));
        self.search.rows_key = Some(key);
        if fresh && self.search.current.is_none() {
            self.search_jump = self.search.step(!self.search_backward);
        }
        self.search_backward = false;
    }

    /// F3 and Shift+F3: the next or previous matching step; without one in this session the next matching session.
    fn search_step(&mut self, forward: bool) {
        self.update_search_rows();
        if !self.search.rows.is_empty() {
            self.search_jump = self.search.step(forward);
            return;
        }
        let found: Vec<PathBuf> = self
            .sessions
            .iter()
            .filter(|s| search::session_visible(&s.title, &s.path, &self.search.query, &self.search.hits, false))
            .map(|s| s.path.clone())
            .collect();
        if found.is_empty() {
            return;
        }
        let at = self.selected.as_ref().and_then(|p| found.iter().position(|f| f == p));
        let n = found.len();
        let next = match at {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => 0,
        };
        if self.selected.as_ref() != Some(&found[next]) {
            self.search_backward = !forward;
            self.select(found[next].clone());
            self.tick();
            self.update_search_rows();
        }
    }

    /// Keys of the search; true when the key belongs to it (the window redraws).
    fn search_key(&mut self, vk: usize, ctrl: bool, shift: bool) -> bool {
        const VK_F: usize = 0x46;
        const VK_V: usize = 0x56;
        if ctrl && vk == VK_F {
            self.search.open();
            self.search_request();
            return true;
        }
        if vk == VK_F3 {
            if !self.search.open {
                self.search.open();
                self.search_request();
            }
            self.search_step(!shift);
            return true;
        }
        if !self.search.open {
            return false;
        }
        let edit = match vk {
            VK_ESCAPE => {
                self.search.close();
                self.search_request();
                return true;
            }
            VK_RETURN => {
                self.search_step(!shift);
                return true;
            }
            VK_V if ctrl => {
                if let Some(s) = clipboard_text(self.hwnd) {
                    if self.search.edit.insert(&s) {
                        self.search_changed();
                    }
                }
                return true;
            }
            VK_BACK if ctrl => EditKey::CtrlBack,
            VK_BACK => EditKey::Back,
            VK_DELETE => EditKey::Delete,
            VK_LEFT if ctrl => EditKey::CtrlLeft,
            VK_LEFT => EditKey::Left,
            VK_RIGHT if ctrl => EditKey::CtrlRight,
            VK_RIGHT => EditKey::Right,
            VK_HOME => EditKey::Home,
            VK_END => EditKey::End,
            _ => return false,
        };
        let before = self.search.edit.text.clone();
        self.search.edit.key(edit);
        if self.search.edit.text != before {
            self.search_changed();
        }
        true
    }

    /// A typed character (WM_CHAR, UTF-16 with surrogate pairs); control characters are ignored.
    fn search_char(&mut self, unit: u16) -> bool {
        if !self.search.open {
            return false;
        }
        let units = match (self.high_surrogate.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                self.high_surrogate = Some(unit);
                return false;
            }
            (Some(h), 0xDC00..=0xDFFF) => vec![h, unit],
            (_, u) => vec![u],
        };
        let s: String = char::decode_utf16(units).filter_map(Result::ok).collect();
        if self.search.edit.insert(&s) {
            self.search_changed();
            return true;
        }
        false
    }

    /// Explorer restarted (TaskbarCreated): the old icon is gone, add it again.
    fn on_taskbar_created(&mut self) {
        self.tray = false;
        self.add_tray();
        self.tray_adds += 1;
    }

    /// The accounts of the tray submenu with their state in settings.json (read when the menu opens; never in the demo).
    fn menu_accounts(&self) -> Vec<tray_menu::MenuAccount> {
        self.accounts
            .iter()
            .map(|u| {
                let st = if self.demo.is_none() { self.data_dir.as_deref().map(|d| setup::status(&u.dir, d)) } else { None };
                tray_menu::MenuAccount {
                    name: u.name.clone(),
                    dir: u.dir.clone(),
                    on: st.as_ref().is_some_and(setup::SetupStatus::has_ours),
                    partial: matches!(st, Some(setup::SetupStatus::Partial(_))),
                }
            })
            .collect()
    }

    /// The folder "Open config folder" opens: the folder of the settings file (in the demo the demo folder).
    fn config_folder(&self) -> Option<PathBuf> {
        match &self.demo {
            Some(root) => Some(root.clone()),
            None => self.config_path.as_deref().and_then(Path::parent).map(Path::to_path_buf),
        }
    }

    /// What the session waits for now and since when (ms), from the hook events. None without hooks.
    fn session_wait(&self, s: &Session, t: i64) -> Option<(Wait, i64)> {
        let id = &self.accounts.get(s.account)?.id;
        let sid = s.path.file_stem()?.to_string_lossy();
        let w = self.events.get(id, &sid)?;
        hooks::effective_wait(w, s.end, t).map(|k| (k, w.since_ms))
    }

    /// Starts or stops the cost worker by show_costs and hands it the account folders (a window is needed for its messages).
    fn update_cost_worker(&mut self) {
        if !self.config.show_costs || self.hwnd == 0 {
            if self.costs.take().is_some() || self.cost_report.is_some() {
                self.cost_report = None;
                self.costs_version += 1;
            }
            return;
        }
        // the monthly sum needs every transcript of the month, so it is counted only where it is shown
        let dirs: Vec<(PathBuf, bool)> = self.accounts.iter().map(|u| (u.dir.clone(), u.is_api() || self.account_cost_line(u))).collect();
        self.costs.get_or_insert_with(|| CostWorker::start(self.hwnd, WM_COSTS)).set_accounts(&dirs);
    }

    /// Takes a new report from the cost worker; true when there was one.
    fn take_costs(&mut self) -> bool {
        match self.costs.as_ref().and_then(|c| c.take()) {
            Some(r) => {
                self.cost_report = Some(r);
                self.costs_version += 1;
                true
            }
            None => false,
        }
    }

    /// Costs of an account (None while the first count runs or with show_costs off).
    fn account_costs(&self, u: &Account) -> Option<&costs::AccountCosts> {
        self.cost_report.as_ref().and_then(|r| r.get(&u.dir))
    }

    /// Costs of a session (main transcript and its agents).
    fn session_costs(&self, sess: &Session) -> Option<&Summary> {
        self.accounts.get(sess.account).and_then(|u| self.account_costs(u)).and_then(|c| c.sessions.get(&sess.path))
    }

    /// Height of the right panel header: one more line with the token detail when costs are shown.
    fn right_head_h(&self) -> i32 {
        self.dp(if self.config.show_costs { 102.0 } else { 84.0 })
    }

    /// Largest thumbnail at this scale (360 × 240 logical px).
    fn thumb_frame(&self) -> (u32, u32) {
        (self.dp(thumbnails::MAX_WIDTH).max(1) as u32, self.dp(thumbnails::MAX_HEIGHT).max(1) as u32)
    }

    /// Original image size for the step's current source; until the transcript is read, an estimate from disk (the same image).
    fn image_size(&self, o: &ImageRef) -> Option<(u32, u32)> {
        self.image_sizes.get(&source_key(o)).or_else(|| self.image_sizes.get(&format!("{}|disk", image_id(o)))).copied()
    }

    /// Size of the thumbnail in a row `max_w` px wide: by the known size, otherwise the whole frame (until it is read).
    /// A column narrower than the frame (narrow window) scales the whole image down, nothing is cut off.
    fn thumb_size(&self, o: &ImageRef, max_w: i32) -> (i32, i32) {
        let frame = self.thumb_frame();
        let (w, h) = self.image_size(o).unwrap_or(frame);
        // the thumbnail as it is decoded, then as it is shown
        let (w, h) = thumbnails::thumb_dims(w, h, frame.0, frame.1);
        let (w, h) = thumbnails::thumb_dims(w, h, max_w.max(1) as u32, h.max(1));
        (w as i32, h as i32)
    }

    /// Height of the thumbnail in a row `max_w` px wide; a quiet error text is only one line.
    fn thumb_height(&self, o: &ImageRef, max_w: i32) -> i32 {
        if self.thumb_errors.contains_key(&thumb_key(o, self.thumb_frame())) {
            return self.dp(18.0);
        }
        self.thumb_size(o, max_w).1
    }

    /// Takes finished thumbnails from the worker threads. Returns true if a redraw is needed.
    fn take_thumbnails(&mut self) -> bool {
        let Some(d) = self.decoder.as_ref() else { return false };
        let finished = d.take();
        if finished.is_empty() {
            return false;
        }
        let t = now();
        for v in finished {
            match v.thumb {
                Ok(n) => {
                    // the size belongs to steps with the source it was decoded from (a result from disk does not overwrite a size from the transcript)
                    self.image_sizes.insert(v.source, (n.source_w, n.source_h));
                    self.thumb_errors.remove(&v.key);
                    self.thumb_cache.insert(v.key, Arc::new(n));
                }
                Err(e) => {
                    self.thumb_errors.insert(v.key, (e, t));
                }
            }
            self.changed_images.insert(v.id);
        }
        true
    }

    /// Thumbnail request if it is not in memory yet; an error is retried after a minute (the file may have appeared).
    fn thumb_request(&self, o: &ImageRef) -> Option<Request> {
        let frame = self.thumb_frame();
        let key = thumb_key(o, frame);
        let error_fresh = self.thumb_errors.get(&key).is_some_and(|&(_, when)| now() - when < THUMB_RETRY_S);
        (!self.thumb_cache.contains(&key) && !error_fresh).then(|| Request {
            key,
            id: image_id(o),
            source: source_key(o),
            image: o.clone(),
            max_w: frame.0,
            max_h: frame.1,
        })
    }

    fn dp(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// An icon glyph as the installed icon font draws it (Windows 10 may need another code point).
    fn glyph(&self, c: char) -> String {
        icons::glyph(c, draw::font_families(false).fluent).to_string()
    }

    fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.fonts = Fonts::new(scale);
        self.row_heights.clear();
        // scrollbar sizes are in physical px: computed again at the next drawing
        self.left.metrics = None;
        self.right.metrics = None;
    }

    /// Once per second: accounts, limits, sessions, notifications, timeline. Returns true if a redraw is needed.
    fn tick(&mut self) -> bool {
        let t = now();
        // settings changed on disk: read again and look for accounts at once
        let mut reload = false;
        if let Some(path) = self.config_path.clone() {
            let m = file_mtime(&path);
            if m != self.config_mtime {
                self.config_mtime = m;
                (self.config, self.config_error) = config::load(&path);
                self.apply_language();
                self.scanner.set_title_pattern(self.config.title_pattern.as_deref());
                self.csv_mtime = None;
                reload = true;
            }
        }
        if reload || self.accounts.is_empty() || t - self.accounts_refreshed >= 60 {
            let old_ids: Vec<String> = self.accounts.iter().map(|u| u.id.clone()).collect();
            self.accounts = find_accounts(self.home.as_deref(), self.env_config_dir.as_deref(), &self.config, &mut self.emails);
            self.accounts_refreshed = t;
            if old_ids != self.accounts.iter().map(|u| u.id.clone()).collect::<Vec<_>>() {
                self.csv_mtime = None;
            }
        }
        // limits CSV from the settings (read on change only)
        match &self.config.limits_csv {
            Some(csv) => {
                let m = file_mtime(&csv.path);
                if m != self.csv_mtime {
                    self.csv_mtime = m;
                    let text = limits::read_csv(&csv.path).ok();
                    self.csv_limits = text.as_deref().map(|t| limits::limits_from_csv(t, csv)).unwrap_or_default();
                    self.csv_history = text.as_deref().map(|t| history::history_from_csv(t, csv)).unwrap_or_default();
                }
            }
            None => {
                self.csv_limits.clear();
                self.csv_history.clear();
            }
        }
        // status line files (a directory listing per tick, a file is read only when it changed); a new reading is kept in
        // the own history
        limits::refresh_status_files(self.data_dir.as_deref(), &mut self.status_files);
        if self.own_history.update(self.data_dir.as_deref(), &self.status_files, t) {
            self.own_version += 1;
        }
        limits::assign_limits(&mut self.accounts, &self.csv_limits, &self.status_files);
        self.update_paces(t);
        // hook events (a size check per account and tick, only new lines are read)
        let ids: Vec<String> = self.accounts.iter().map(|u| u.id.clone()).collect();
        self.events.refresh(self.data_dir.as_deref(), &ids);
        self.update_cost_worker();
        let (sessions, last) = self.scanner.sessions(&self.accounts, t);
        self.sessions = sessions;
        self.last_activity = last;
        self.search_sessions_changed();
        self.notifications(t);
        self.update_tray(t);
        if let Some(f) = self.target_session.clone() {
            // test window: session by part of the title (a running one wins)
            let matches = |r: &&Session| r.title.contains(&f);
            if let Some(c) =
                self.sessions.iter().filter(matches).find(|r| r.is_running(t)).or_else(|| self.sessions.iter().find(matches)).map(|r| r.path.clone())
            {
                self.target_session = None;
                self.select(c);
            }
        }
        if self.selected.is_none() {
            self.selected = self.default_session(t);
        }
        if let Some(v) = self.selected.clone() {
            let new = self.timeline.as_ref().is_none_or(|p| p.path != v);
            if new {
                self.timeline = Some(Timeline::new(&v));
                self.row_heights.clear();
            }
            let scanner = &self.scanner;
            let agents = match self.sessions.iter().find(|r| r.path == v) {
                Some(r) => r.agents.clone(),
                // no longer in the list (older than 3 days): its folders are walked only when something may be new there
                None if new || scanner.any_change(&v) => agent_transcripts(&v),
                None => Vec::new(),
            };
            if let Some(p) = self.timeline.as_mut() {
                p.refresh_changed(&agents, &|f| scanner.may_have_changed(f));
                // the step got a result from the transcript: another thumbnail source, recompute the row height
                for o in std::mem::take(&mut p.images_changed) {
                    self.changed_images.insert(image_id(&o));
                }
            }
        }
        let new_sig = self.compute_signature(t);
        if new_sig != self.signature {
            self.signature = new_sig;
            true
        } else {
            false
        }
    }

    fn default_session(&self, t: i64) -> Option<PathBuf> {
        default_session(&self.sessions, &self.accounts, t)
    }

    fn select(&mut self, path: PathBuf) {
        if self.selected.as_ref() != Some(&path) {
            self.selected = Some(path);
            self.timeline = None;
            self.row_heights.clear();
            self.right.offset = 0;
            self.right.metrics = None;
            self.right.wheel.reset();
            self.follow_end = true;
            self.anchor = None;
        }
    }

    /// A new session on an account other than the main one: select it and show a balloon. When such a session ends: a "finished" balloon.
    /// A session that begins to wait (hooks): a "waiting" balloon, and the tray tip counts the waiting sessions.
    fn notifications(&mut self, t: i64) {
        let u = self.watcher.step_with(&self.sessions, &self.accounts, t, self.config.notifications);
        if let Some(v) = u.select {
            self.select(v);
        }
        for s in u.messages {
            self.pending_balloon_session = None;
            self.balloon(&s);
        }
        let mut waiting = Vec::new();
        for s in &self.sessions {
            let (Some((wait, since_ms)), Some(u)) = (self.session_wait(s, t), self.accounts.get(s.account)) else { continue };
            waiting.push(WaitNotice {
                account_id: u.id.clone(),
                session_id: s.path.file_stem().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default(),
                since_ms,
                wait,
                watch: u.watch,
                account: u.name.clone(),
                title: s.title.clone(),
                path: s.path.clone(),
            });
        }
        for (text, path) in waiting_balloons(&waiting, self.started_ms, self.config.notifications.waiting, &mut self.announced) {
            self.balloon(&text);
            self.pending_balloon_session = Some(path);
        }
        // the tray tip counts them (set by update_tray)
        self.tip_waiting = waiting.len();
    }

    /// The pace and forecast of every subscription account from the CSV history, the own history and the limits now;
    /// computed again only when one of them changed or a minute passed.
    fn update_paces(&mut self, t: i64) {
        let mut h = DefaultHasher::new();
        (t / 60).hash(&mut h);
        self.csv_mtime.hash(&mut h);
        self.csv_history.len().hash(&mut h);
        self.own_version.hash(&mut h);
        self.own_history.files.values().map(History::len).sum::<usize>().hash(&mut h);
        for u in &self.accounts {
            (&u.id, &u.limits_key, &u.email, u.is_api()).hash(&mut h);
            for (k, w) in u.limits.windows() {
                (k.name(), w.percent.to_bits(), w.resets_at, w.measured_at).hash(&mut h);
            }
        }
        let key = h.finish();
        if key == self.pace_key {
            return;
        }
        self.pace_key = key;
        let hist = history::assign_history(&self.accounts, &self.csv_history, &self.own_history, &self.status_files);
        self.paces = hist.iter().map(|(id, h)| (id.clone(), pace::account_pace(h, t))).collect();
    }

    /// The week of an account from its pace (None: no reading with a reset time, or an API account).
    fn week_of(&self, u: &Account) -> Option<&WindowPace> {
        self.paces.get(&u.id).and_then(|v| pace::week(v))
    }

    /// The subscription accounts in the order of the window with their week: the tray tip and the usage icon.
    fn usage_weeks(&self, t: i64) -> Vec<(&Account, Option<&WindowPace>)> {
        let (active, inactive) = self.display_indexes(t);
        active.into_iter().chain(inactive).filter_map(|i| self.accounts.get(i)).filter(|u| !u.is_api()).map(|u| (u, self.week_of(u))).collect()
    }

    /// What the usage icon shows (number, colour and size), None with the logo: the week of `tray_usage_account`, or
    /// the highest week.
    fn wanted_usage_icon(&self, t: i64, size: i32) -> Option<(Option<String>, IconColor, i32, Option<f64>)> {
        if self.config.tray_icon != TrayIcon::Usage {
            return None;
        }
        let weeks = self.usage_weeks(t);
        let list: Vec<(&str, &str, Option<f64>)> = weeks.iter().map(|(u, w)| (u.name.as_str(), u.limits_key.as_str(), pace::icon_percent(*w, t))).collect();
        let week = pace::pick_usage_account(&list, self.config.tray_usage_account.as_deref()).and_then(|i| weeks[i].1);
        let percent = pace::icon_percent(week, t);
        Some((crate::tray_icon::icon_text(percent), pace::icon_color(week, t), size, percent))
    }

    /// The tray tip: every subscription account with its week, pace and forecast when any is known (crate::pace::tooltip),
    /// otherwise "TrayHawk"; waiting sessions first ("TrayHawk: 2 waiting"). At most pace::TOOLTIP_MAX characters.
    fn tray_tip(&self, t: i64) -> String {
        let weeks = self.usage_weeks(t);
        let waiting = (self.tip_waiting > 0).then(|| tip_text(self.tip_waiting));
        if weeks.iter().all(|(_, w)| w.is_none()) {
            return tip_text(self.tip_waiting);
        }
        let list: Vec<(&str, Option<&WindowPace>)> = weeks.iter().map(|(u, w)| (u.name.as_str(), *w)).collect();
        let max = tip_room(waiting.as_deref());
        fit_tip(waiting, &pace::tooltip_within(i18n::lang(), &list, t, &local_time, max))
    }

    /// The icon handle the tray shows now: the usage icon or the logo.
    fn tray_hicon(&self) -> HICON {
        if self.usage_hicon != 0 {
            self.usage_hicon
        } else {
            self.icon
        }
    }

    /// Sets the tray tip and the usage icon when they changed (a new HICON only when the number, colour or size
    /// changed; the old one is destroyed). A change of the settings shows here within a second.
    fn update_tray(&mut self, t: i64) {
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 256);
        let want = self.wanted_usage_icon(t, size);
        let key = want.as_ref().map(|(n, c, s, _)| (n.clone(), *c, *s));
        let mut flags = 0;
        let mut old = 0;
        if key != self.usage_icon {
            old = self.usage_hicon;
            self.usage_hicon = match &want {
                Some((_, color, size, percent)) => crate::tray_icon::icon_handle(&crate::tray_icon::icon_pixels(*size, *percent, *color), *size),
                None => 0,
            };
            self.usage_icon = key;
            flags |= NIF_ICON;
        }
        let tip = self.tray_tip(t);
        if tip != self.tip {
            self.tip = tip;
            flags |= NIF_TIP;
        }
        if flags != 0 {
            self.set_tray(flags);
        }
        // the taskbar has the new icon now; the old handle is not used anywhere any more
        if old != 0 {
            unsafe { DestroyIcon(old) };
        }
    }

    /// NIM_MODIFY of the icon and (or) the tip, when the icon is in the tray.
    fn set_tray(&self, flags: u32) {
        if !self.tray {
            return;
        }
        let mut d = self.nid();
        d.uFlags = flags;
        d.hIcon = self.tray_hicon();
        d.szTip = to_wide_array(&self.tip);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &mut d) };
    }

    /// Whether the tray menu offers "Refresh limits now" (never in the demo) and whether it runs.
    fn refresh_state(&self) -> tray_menu::Refresh {
        match (self.config.limits_refresh_command.is_some() && self.demo.is_none(), self.refresh_rx.is_some()) {
            (false, _) => tray_menu::Refresh::Off,
            (true, false) => tray_menu::Refresh::Ready,
            (true, true) => tray_menu::Refresh::Running,
        }
    }

    /// "Refresh limits now" from the tray menu: starts `limits_refresh_command` on its own thread (never a second one
    /// while it runs; never in the demo). False when nothing was started.
    fn start_refresh(&mut self) -> bool {
        if self.refresh_rx.is_some() || self.demo.is_some() {
            return false;
        }
        let Some(cmd) = self.config.limits_refresh_command.clone() else { return false };
        let (tx, rx) = std::sync::mpsc::channel();
        let hwnd = self.hwnd;
        refresh::start(cmd, refresh::TIMEOUT, move |r| {
            let _ = tx.send(r);
            if hwnd != 0 {
                unsafe { PostMessageW(hwnd, WM_REFRESH, 0, 0) };
            }
        });
        self.refresh_rx = Some(rx);
        self.refresh_error = None;
        // the week lines say "refreshing…" at once, not only at the next tick
        if self.hwnd != 0 {
            redraw(self.hwnd);
        }
        true
    }

    /// "Refresh limits now" runs: the week line of every subscription account says "refreshing…" instead of the age.
    fn refreshing(&self) -> bool {
        self.refresh_rx.is_some()
    }

    /// The account under whose full header the unit legend ("pp/h = percentage points per hour") stands: the first
    /// shown subscription account with a live week. Once per window, not under every account.
    fn legend_account(&self, t: i64) -> Option<&str> {
        let (active, _) = self.display_indexes(t);
        active
            .into_iter()
            .map(|i| &self.accounts[i])
            .find(|u| !u.is_api() && u.limits.seven_day.as_ref().is_some_and(|w| !w.is_expired(t)))
            .map(|u| u.id.as_str())
    }

    /// The refresh ended: after success the limits CSV is read again at once, an error shows in a balloon and on top of
    /// the account list. True when it ended.
    fn take_refresh(&mut self) -> bool {
        let Some(rx) = &self.refresh_rx else { return false };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(RefreshError::Spawn("no result".into())),
        };
        self.refresh_rx = None;
        match result {
            Ok(_) => {
                self.refresh_error = None;
                self.csv_mtime = None;
                self.tick();
            }
            Err(e) => {
                let text = i18n::trf(Key::RefreshFailed, &[&e.text_in(i18n::lang())]);
                self.pending_balloon_session = None;
                self.balloon(&text);
                self.refresh_error = Some(text);
            }
        }
        true
    }

    /// A click on a balloon: the session of a waiting balloon is selected.
    fn balloon_clicked(&mut self) {
        if let Some(p) = self.pending_balloon_session.take() {
            self.select(p);
        }
    }

    fn balloon(&self, text: &str) {
        if !self.tray {
            return;
        }
        let mut d = self.nid();
        d.uFlags = NIF_INFO;
        d.szInfo = to_wide_array(text);
        d.szInfoTitle = to_wide_array(APP_NAME);
        d.dwInfoFlags = NIIF_INFO;
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &mut d) };
    }

    fn nid(&self) -> NOTIFYICONDATAW {
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.hwnd;
        d.uID = 1;
        d
    }

    fn add_tray(&mut self) {
        let mut d = self.nid();
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = self.tray_hicon();
        d.szTip = to_wide_array(&self.tip);
        self.tray = unsafe { Shell_NotifyIconW(NIM_ADD, &mut d) } != 0;
    }

    fn remove_tray(&mut self) {
        if self.tray {
            let mut d = self.nid();
            unsafe { Shell_NotifyIconW(NIM_DELETE, &mut d) };
            self.tray = false;
        }
    }

    /// Indexes of the accounts as drawn: active ones (a session within 7 days) on top, idle ones collapsed at the
    /// bottom. API accounts are never collapsed: their budget must be visible even without a run in 7 days.
    /// Automatic order: by the order setting, then by last activity. Manual order (dragged in the settings): by the
    /// order setting only, the idle ones too.
    pub(crate) fn display_indexes(&self, t: i64) -> (Vec<usize>, Vec<usize>) {
        let manual = self.config.account_order == crate::config::AccountOrder::Manual;
        let mut active: Vec<usize> = (0..self.accounts.len())
            .filter(|&i| {
                self.accounts[i].is_api()
                    || self.accounts[i].is_new
                    || self.last_activity.get(i).copied().flatten().is_some_and(|p| t - p <= ACTIVE_DAYS * 86400)
            })
            .collect();
        display_order(&self.accounts, &self.last_activity, &mut active, manual);
        let mut inactive: Vec<usize> = (0..self.accounts.len()).filter(|i| !active.contains(i)).collect();
        if manual {
            display_order(&self.accounts, &self.last_activity, &mut inactive, true);
        }
        (active, inactive)
    }

    fn compute_signature(&self, t: i64) -> u64 {
        let mut h = DefaultHasher::new();
        (t / 60).hash(&mut h);
        self.config_error.hash(&mut h);
        (i18n::lang() == Lang::Sk).hash(&mut h);
        // switches that change what is drawn: a change in config.json shows within a second
        self.config.show_costs.hash(&mut h);
        self.config.show_account_cost.hash(&mut h);
        (self.config.account_order == crate::config::AccountOrder::Manual).hash(&mut h);
        (self.config.limits_detail == LimitsDetail::Full).hash(&mut h);
        self.refresh_error.hash(&mut h);
        self.refreshing().hash(&mut h);
        // pace and forecast: a new reading, a changed pace or outlook redraws the header (the minute above covers the
        // "in 1 d 7 h" and "measured 13 min ago" texts)
        self.pace_key.hash(&mut h);
        for u in &self.accounts {
            if let Some(ws) = self.paces.get(&u.id) {
                format!("{ws:?}").hash(&mut h);
            }
            for (name, w) in &u.limits.models {
                (name, w.percent.to_bits(), w.resets_at).hash(&mut h);
            }
            u.id.hash(&mut h);
            u.name.hash(&mut h);
            u.order.hash(&mut h);
            u.order_set.hash(&mut h);
            u.is_api().hash(&mut h);
            u.monthly_budget_usd.map(|b| (b * 100.0) as i64).hash(&mut h);
            let l = &u.limits;
            for w in [&l.five_hour, &l.seven_day] {
                w.as_ref().map(|w| ((w.percent * 10.0) as i64, w.resets_at, w.measured_at, w.is_expired(t))).hash(&mut h);
            }
            l.status_seen_at.is_some().hash(&mut h);
        }
        for sess in &self.sessions {
            sess.path.hash(&mut h);
            sess.title.hash(&mut h);
            // as they are drawn: a running session writes all the time, but its row only shows the minutes
            let ended = (!sess.is_running(t)).then_some(sess.end);
            (ended, sess.duration(t) / 60, sess.agents.len()).hash(&mut h);
            self.session_wait(sess, t).map(|(w, since_ms)| (w, since_ms, (t - since_ms / 1000) / 60)).hash(&mut h);
        }
        // the activity of the shown accounts is only their order
        let (active, inactive) = self.display_indexes(t);
        active.hash(&mut h);
        inactive.iter().for_each(|&i| (i, self.last_activity.get(i)).hash(&mut h));
        self.selected.hash(&mut h);
        self.timeline.as_ref().map(|p| (p.version, p.rows.len())).hash(&mut h);
        self.costs_version.hash(&mut h);
        h.finish()
    }

    // --- Drawing ---

    fn left_width(&self) -> i32 {
        self.dp(400.0).min(self.width / 2)
    }

    fn draw(&mut self, p: &Canvas) {
        let t = now();
        let th = self.theme;
        p.fill(rect(0, 0, self.width, self.height), th.background);
        self.draw_timeline(p, t);
        // the list height is known only after drawing it: when the offset had to change (the list got shorter, or a
        // snapshot position), the list is drawn once more at the new place
        if self.draw_left(p, t) {
            self.draw_left(p, t);
        }
    }

    /// Thin scrollbar at the right edge `edge` of a panel: the track only under the mouse, the thumb always.
    fn draw_scrollbar(&self, p: &Canvas, s: &ScrollState, edge: i32) {
        let Some(m) = s.metrics else { return };
        let Some((y, h)) = scrollbar::thumb(&m, s.offset) else { return };
        let th = self.theme;
        let w = scrollbar::bar_width(s.state, |v| self.dp(v));
        let x = edge - self.dp(2.0) - w;
        let radius = w as f32 / 2.0;
        let color = match s.state {
            BarState::Rest => th.scroll_thumb,
            BarState::Hover => th.scroll_thumb_hover,
            BarState::Drag => th.scroll_thumb_drag,
        };
        if s.state != BarState::Rest {
            p.round_rect(rect(x, m.track_y, w, m.track_h), radius, th.scroll_track);
        }
        p.round_rect(rect(x, y, w, h), radius, color);
    }

    /// Right edge of a panel (the scrollbar is drawn against it and grabbed up to it).
    fn panel_edge(&self, panel: Panel) -> i32 {
        match panel {
            Panel::Left => self.left_width() - 1,
            Panel::Right => self.width,
        }
    }

    fn scroll_state(&mut self, panel: Panel) -> &mut ScrollState {
        match panel {
            Panel::Left => &mut self.left,
            Panel::Right => &mut self.right,
        }
    }

    fn panel_at(&self, x: i32) -> Panel {
        if x < self.left_width() {
            Panel::Left
        } else {
            Panel::Right
        }
    }

    /// Draws the account list; true when the scroll offset changed after drawing (the caller draws once more).
    fn draw_left(&mut self, p: &Canvas, t: i64) -> bool {
        let th = self.theme;
        let lw = self.left_width();
        let h = self.height;
        p.fill(rect(0, 0, lw, h), th.panel);
        p.fill(rect(lw - 1, 0, 1, h), th.line);
        let pad = self.dp(16.0);
        // the search field (Ctrl+F) sits in the header under the title; closed, nothing changes
        let head_h = self.dp(60.0) + if self.search.open { self.dp(44.0) } else { 0 };
        let searching = self.search.active();
        let width = lw - 2 * pad;
        let today = local_time(t);
        let yesterday = local_time(t - 86400);
        self.hits_left.clear();

        let (active, inactive) = self.display_indexes(t);
        let mut y = head_h + self.dp(4.0) - self.left.offset;
        if let Some(e) = &self.config_error {
            // settings could not be read: defaults apply, the error stays visible on top of the list
            let s = i18n::trf(Key::ConfigError, &[e]);
            p.text(&self.fonts.small, th.error, &s, rect(pad, y + self.dp(6.0), width, self.dp(18.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            y += self.dp(26.0);
        }
        if let Some(e) = &self.refresh_error {
            // "Refresh limits now" failed: the error stays on top until the next refresh (wrapped, it names the cause)
            let lines = wrap_text(e, width, &|s: &str| p.text_width(&self.fonts.small, s));
            for (i, line) in lines.iter().enumerate() {
                let ly = y + self.dp(6.0) + i as i32 * self.dp(17.0);
                p.text(&self.fonts.small, th.error, line, rect(pad, ly, width, self.dp(18.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            y += self.dp(9.0) + lines.len().max(1) as i32 * self.dp(17.0);
        }
        if self.accounts.is_empty() {
            // the right side explains where TrayHawk looks
            let r = rect(pad, y + self.dp(8.0), width, self.dp(18.0));
            p.text(&self.fonts.small, th.muted, i18n::tr(Key::MenuNoAccounts), r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            y += self.dp(30.0);
        }
        for &ui in &active {
            let u = self.accounts[ui].clone();
            // account header
            let ry = y + self.dp(10.0);
            p.text(
                &self.fonts.icons_small,
                th.muted,
                &self.glyph(icons::ACCOUNT),
                rect(pad, ry + self.dp(2.0), self.dp(18.0), self.dp(20.0)),
                DT_LEFT | DT_SINGLELINE,
            );
            y = if u.is_api() { self.draw_api_header(p, &u, ry) } else { self.draw_limits_header(p, &u, ry, t, today) };
            // the whole header answers a right click with the account menu; only the part below the fixed title and
            // search field, which are drawn over the scrolled list
            let top = (ry - self.dp(6.0)).max(head_h);
            if y > top {
                self.hits_left.push((rect(0, top, lw - 1, y - top), Hit::Header(ui)));
            }
            if self.account_cost_line(&u) {
                // subscription: what this month would cost through the API, under the limits
                let lang = i18n::lang();
                let s = match self.account_costs(&u) {
                    Some(c) if c.month_counted => {
                        let text = i18n::tf(lang, Key::ApiEquivalent, &[&i18n::tf(lang, Key::Usd, &[&costs::month_amount_in(lang, &c.month)])]);
                        costs::with_unpriced_in(lang, text, &c.month)
                    }
                    _ => i18n::trf(Key::ApiEquivalent, &[i18n::tr(Key::CostsCounting)]),
                };
                p.text(&self.fonts.small, th.muted, &s, rect(pad, y - self.dp(4.0), width, self.dp(18.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                y += self.dp(18.0);
            }
            // sessions of the account
            let sessions: Vec<Session> = self
                .sessions
                .iter()
                .filter(|r| r.account == ui)
                .filter(|r| {
                    let selected = self.selected.as_ref() == Some(&r.path);
                    search::session_visible(&r.title, &r.path, &self.search.query, &self.search.hits, selected)
                })
                .cloned()
                .collect();
            if sessions.is_empty() && !searching {
                p.text(
                    &self.fonts.small,
                    th.faint,
                    &if u.is_new { i18n::tr(Key::NoSessionsYet).to_string() } else { i18n::trf(Key::NoSessionsDays, &[&SESSION_DAYS.to_string()]) },
                    rect(pad + self.dp(22.0), y, width, self.dp(20.0)),
                    DT_LEFT | DT_SINGLELINE,
                );
                y += self.dp(26.0);
            }
            let count = sessions.len();
            let is_expanded = self.expanded.contains(&u.id);
            for (ri, sess) in sessions.into_iter().enumerate() {
                if ri >= COLLAPSED_SESSIONS && !is_expanded && !searching && self.selected.as_ref() != Some(&sess.path) {
                    continue;
                }
                let rh = self.dp(50.0);
                let o = rect(self.dp(8.0), y, lw - self.dp(16.0), rh - self.dp(2.0));
                let selected = self.selected.as_ref() == Some(&sess.path);
                if selected {
                    p.round_rect(o, self.dp(6.0) as f32, th.hover);
                    p.round_rect(rect(o.x, o.y + self.dp(12.0), self.dp(3.0), rh - self.dp(26.0)), self.dp(1.5) as f32, th.accent);
                }
                let running = sess.is_running(t);
                let wait = self.session_wait(&sess, t);
                let state = row_state(running, wait.map(|w| w.0));
                let (dot, info_color) = match state {
                    RowState::Approval => (th.warn, th.warn),
                    RowState::Reply => (th.accent, th.accent),
                    RowState::Running => (th.ok, th.ok),
                    RowState::Done => (th.faint, th.muted),
                };
                p.circle(pad + self.dp(8.0), y + self.dp(16.0), self.dp(4.0) as f32, dot);
                let x = pad + self.dp(22.0);
                p.text(
                    if state != RowState::Done { &self.fonts.bold } else { &self.fonts.text },
                    th.text,
                    &sess.title,
                    rect(x, y + self.dp(6.0), width - self.dp(22.0), self.dp(20.0)),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                let mut info = if let Some(text) = wait_text(wait, t) {
                    text
                } else if running {
                    i18n::trf(Key::RunningSince, &[&when(local_time(sess.start), today, yesterday), &duration(sess.duration(t))])
                } else {
                    let k = local_time(sess.end);
                    i18n::trf(Key::TimeRange, &[&when(local_time(sess.start), today, yesterday), &format!("{}:{:02}", k.h, k.m), &duration(sess.duration(t))])
                };
                if !sess.agents.is_empty() {
                    info += &format!(" · {}", agent_count(sess.agents.len()));
                }
                // tokens and price on the right of the info line; the info gives way (ellipsis) when both do not fit
                let mut info_w = width - self.dp(22.0);
                if let Some(c) = self.session_costs(&sess).filter(|c| c.requests > 0) {
                    let s = costs::session_caption(c);
                    let cw = p.text_width(&self.fonts.small, &s).min(info_w / 2);
                    p.text(
                        &self.fonts.small,
                        th.muted,
                        &s,
                        rect(x + info_w - cw, y + self.dp(27.0), cw, self.dp(18.0)),
                        DT_RIGHT | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                    info_w -= cw + self.dp(10.0);
                }
                p.text(&self.fonts.small, info_color, &info, rect(x, y + self.dp(27.0), info_w, self.dp(18.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                self.hits_left.push((o, Hit::Session(sess.path.clone())));
                y += rh;
            }
            if count > COLLAPSED_SESSIONS && !searching {
                let s = if is_expanded {
                    i18n::tr(Key::HideOlder).to_string()
                } else {
                    i18n::trf(Key::MoreSessions, &[&SESSION_DAYS.to_string(), &(count - COLLAPSED_SESSIONS).to_string()])
                };
                let o = rect(self.dp(8.0), y, lw - self.dp(16.0), self.dp(26.0));
                let glyph = if is_expanded { icons::COLLAPSE } else { icons::EXPAND };
                p.text(
                    &self.fonts.icons_small,
                    th.accent,
                    &self.glyph(glyph),
                    rect(pad + self.dp(3.0), y + self.dp(5.0), self.dp(18.0), self.dp(18.0)),
                    DT_LEFT | DT_SINGLELINE,
                );
                p.text(&self.fonts.small_bold, th.accent, &s, rect(pad + self.dp(22.0), y + self.dp(4.0), width, self.dp(18.0)), DT_LEFT | DT_SINGLELINE);
                self.hits_left.push((o, Hit::Expand(u.id.clone())));
                y += self.dp(28.0);
            }
            y += self.dp(14.0);
        }
        if !inactive.is_empty() {
            p.fill(rect(pad, y, width, 1), th.line);
            y += self.dp(10.0);
            p.text(
                &self.fonts.small_bold,
                th.muted,
                &i18n::trf(Key::NoSessionForDays, &[&ACTIVE_DAYS.to_string()]),
                rect(pad, y, width, self.dp(18.0)),
                DT_LEFT | DT_SINGLELINE,
            );
            y += self.dp(22.0);
            for ui in inactive {
                let u = &self.accounts[ui];
                let last_seen = self
                    .last_activity
                    .get(ui)
                    .copied()
                    .flatten()
                    .map(|p| i18n::trf(Key::LastSeen, &[&day_and_time(local_time(p))]))
                    .unwrap_or_else(|| i18n::tr(Key::NoSession).into());
                let s = format!("{} ({})", u.name, u.dir_name());
                p.text(&self.fonts.small, th.faint, &s, rect(pad, y, width / 2 + self.dp(40.0), self.dp(18.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                p.text(&self.fonts.small, th.faint, &last_seen, rect(pad, y, width, self.dp(18.0)), DT_RIGHT | DT_SINGLELINE);
                // an idle account has the same right-click menu (Open Claude Code is most useful here)
                let (top, bottom) = ((y - self.dp(2.0)).max(head_h), y + self.dp(20.0));
                if bottom > top {
                    self.hits_left.push((rect(0, top, lw - 1, bottom - top), Hit::Header(ui)));
                }
                y += self.dp(22.0);
            }
        }
        // scrolling of the list: the content below the header with a small gap at the end
        let m = Metrics {
            content: y + self.left.offset - head_h + self.dp(12.0),
            viewport: h - head_h,
            track_y: head_h + self.dp(4.0),
            track_h: h - head_h - self.dp(8.0),
            min_thumb: self.dp(MIN_THUMB),
        };
        let max = m.max();
        self.left.metrics = Some(m);
        let before = self.left.offset;
        if let Some(pct) = self.snapshot_scroll {
            self.left.offset = max * pct / 100;
        }
        self.left.offset = scrollbar::clamp(self.left.offset, max);
        let moved = self.left.offset != before;
        self.draw_scrollbar(p, &self.left, lw - 1);
        // header on top (covers the scrolled list)
        p.fill(rect(0, 0, lw - 1, head_h), th.panel);
        p.text(&self.fonts.icons, th.accent, &self.glyph(icons::EYE), rect(pad, self.dp(18.0), self.dp(24.0), self.dp(24.0)), DT_LEFT | DT_SINGLELINE);
        p.text(&self.fonts.title, th.text, APP_NAME, rect(pad + self.dp(30.0), self.dp(14.0), width, self.dp(30.0)), DT_LEFT | DT_SINGLELINE);
        if self.search.open {
            self.draw_search_field(p, rect(pad, self.dp(58.0), width, self.dp(34.0)));
        }
        if max > 0 {
            p.fill(rect(0, head_h - 1, lw - 1, 1), th.line);
        }
        // last: its tooltip lies over the search field and the dividing line
        self.draw_settings_button(p);
        moved
    }

    /// Right side of the search field: "3 of 12" steps in this session, otherwise the number of matching sessions,
    /// "Searching…" or "No match" (true = nothing found).
    fn search_status(&self) -> (String, bool) {
        let s = &self.search;
        if s.query.is_empty() {
            return (String::new(), false);
        }
        if !s.rows.is_empty() {
            let at = s.current.map(|c| c + 1).unwrap_or(0);
            return (i18n::trf(Key::SearchCount, &[&at.to_string(), &s.rows.len().to_string()]), false);
        }
        let sessions = self.sessions.iter().filter(|r| search::session_visible(&r.title, &r.path, &s.query, &s.hits, false)).count();
        if sessions > 0 {
            (i18n::trf(Key::SearchSessions, &[&sessions.to_string()]), false)
        } else if !s.done {
            (i18n::tr(Key::SearchSearching).into(), false)
        } else {
            (i18n::tr(Key::SearchNone).into(), true)
        }
    }

    /// The search field: magnifier, text or placeholder, caret (no blinking) and the status on the right.
    fn draw_search_field(&self, p: &Canvas, o: Rect) {
        let th = self.theme;
        let radius = self.dp(6.0) as f32;
        p.round_rect(o, radius, th.background);
        p.round_rect_outline(o, radius, self.scale.max(1.0), th.accent);
        let ix = o.x + self.dp(10.0);
        p.text(&self.fonts.icons_small, th.muted, &self.glyph(icons::SEARCH), rect(ix, o.y, self.dp(18.0), o.h), DT_LEFT | DT_SINGLELINE | DT_VCENTER);
        let tx = ix + self.dp(24.0);
        let right = o.x + o.w - self.dp(10.0);
        let (status, none) = self.search_status();
        let sw = if status.is_empty() { 0 } else { p.text_width(&self.fonts.small, &status).min(o.w / 2) };
        if sw > 0 {
            let c = if none { th.error } else { th.muted };
            p.text(&self.fonts.small, c, &status, rect(right - sw, o.y, sw, o.h), DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        }
        let tw = (right - sw - self.dp(8.0) - tx).max(0);
        let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        let e = &self.search.edit;
        if e.text.is_empty() {
            p.text(&self.fonts.text, th.faint, i18n::tr(Key::SearchPlaceholder), rect(tx, o.y, tw, o.h), DT_LEFT | flags | DT_END_ELLIPSIS);
        }
        // a text longer than the field shows its end (where one types)
        let full = p.text_width(&self.fonts.text, &e.text);
        let before = p.text_width(&self.fonts.text, &e.text.chars().take(e.caret).collect::<String>());
        let cx = if full > tw {
            p.text(&self.fonts.text, th.text, &e.text, rect(tx, o.y, tw, o.h), DT_RIGHT | flags);
            tx + tw - (full - before)
        } else {
            p.text(&self.fonts.text, th.text, &e.text, rect(tx, o.y, tw, o.h), DT_LEFT | flags);
            tx + before
        };
        if cx >= tx {
            p.fill(rect(cx, o.y + self.dp(8.0), self.dp(1.0).max(1), o.h - self.dp(16.0)), th.text);
        }
    }

    fn row_height(&self, p: &Canvas, i: usize, text_w: i32) -> i32 {
        let tl = self.timeline.as_ref().unwrap();
        let row = &tl.rows[i];
        let agent_header = row.agent.is_some() && (i == 0 || tl.rows[i - 1].agent != row.agent);
        let indent = if row.agent.is_some() { self.dp(28.0) } else { 0 };
        let font = self.step_font(row.step.kind);
        let mut rc = RECT { left: 0, top: 0, right: (text_w - indent).max(40), bottom: 0 };
        let t: Vec<u16> = row.step.text.encode_utf16().collect();
        let text_h = unsafe {
            SelectObject(p.dc, font.0);
            DrawTextW(p.dc, t.as_ptr(), t.len() as i32, &mut rc, DT_WORDBREAK | DT_EDITCONTROL | DT_EXPANDTABS | DT_NOPREFIX | DT_CALCRECT);
            rc.bottom - rc.top
        };
        let thumb_extra = row.step.image.as_ref().map(|o| self.thumb_height(o, (text_w - indent).max(40)) + self.dp(8.0)).unwrap_or(0);
        text_h.max(self.dp(20.0)) + self.dp(10.0) + if agent_header { self.dp(26.0) } else { 0 } + thumb_extra
    }

    fn step_font(&self, t: StepKind) -> &Font {
        match t {
            StepKind::Prompt => &self.fonts.bold,
            _ => &self.fonts.text,
        }
    }

    /// The settings button on the right of the left header, on the row of the title (DPI scaled).
    fn settings_button(&self) -> Rect {
        let size = self.dp(32.0);
        rect(self.left_width() - self.dp(16.0) - size + self.dp(6.0), self.dp(13.0), size, size)
    }

    /// Whether a point is on the settings button.
    fn settings_hit(&self, x: i32, y: i32) -> bool {
        self.settings_button().contains(x, y)
    }

    /// The gear (E713) in the header: muted at rest, a hover background and the text colour under the mouse; after
    /// TIP_DELAY_MS a tooltip "Settings (Ctrl+,)" right-aligned under it.
    fn draw_settings_button(&self, p: &Canvas) {
        let th = self.theme;
        let b = self.settings_button();
        if self.settings_hover {
            p.round_rect(b, self.dp(6.0) as f32, th.hover);
        }
        let color = if self.settings_hover { th.text } else { th.muted };
        p.text(&self.fonts.icons, color, &self.glyph(icons::SETTINGS), b, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        if self.settings_tip {
            let tip = i18n::tr(Key::SettingsTip);
            let w = p.text_width(&self.fonts.small, tip) + self.dp(16.0);
            let h = self.dp(24.0);
            let o = rect((b.x + b.w - w).max(self.dp(4.0)), b.y + b.h + self.dp(4.0), w, h);
            p.round_rect(o, self.dp(4.0) as f32, th.line);
            p.round_rect(rect(o.x + 1, o.y + 1, o.w - 2, o.h - 2), self.dp(4.0) as f32 - 1.0, th.background);
            p.text(&self.fonts.small, th.text, tip, o, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }

    /// The mouse moved: the hover of the settings button; true when it changed (a redraw is needed). Entering starts
    /// the tooltip timer, leaving hides the tooltip.
    fn settings_hover_at(&mut self, x: i32, y: i32) -> bool {
        if self.snapshot_settings_hover {
            return false;
        }
        let over = self.drag.is_none() && self.settings_hit(x, y);
        if over == self.settings_hover {
            return false;
        }
        self.settings_hover = over;
        self.settings_tip = false;
        if self.hwnd != 0 {
            unsafe {
                if over {
                    SetTimer(self.hwnd, TIMER_TIP, TIP_DELAY_MS, null());
                } else {
                    KillTimer(self.hwnd, TIMER_TIP);
                }
            }
        }
        true
    }

    /// A press on the window: true when it hit the settings button. The click ends the hover and its tooltip, and
    /// stops the tooltip timer, so a late timer cannot show the tooltip over the settings window.
    fn settings_click(&mut self, x: i32, y: i32) -> bool {
        if !self.settings_hit(x, y) {
            return false;
        }
        self.settings_tip = false;
        if !self.snapshot_settings_hover {
            self.settings_hover = false;
        }
        if self.hwnd != 0 {
            unsafe { KillTimer(self.hwnd, TIMER_TIP) };
        }
        true
    }

    /// The tooltip timer fired: the tooltip shows only while the mouse still rests on the button. True when it shows.
    fn on_tip_timer(&mut self) -> bool {
        self.settings_tip = self.settings_hover;
        self.settings_tip
    }

    /// Whether a subscription account shows the line "API-equivalent: … this month" under its limits.
    fn account_cost_line(&self, u: &Account) -> bool {
        !u.is_api() && self.config.show_costs && self.config.show_account_cost
    }

    /// Padding and content width of the left panel.
    fn left_metrics(&self) -> (i32, i32) {
        let pad = self.dp(16.0);
        (pad, self.left_width() - 2 * pad)
    }

    /// Header of an API account from its name row down: this month's sum on the right of the name, the monthly budget bar
    /// and the credit badge. Returns the y where the sessions start.
    fn draw_api_header(&self, p: &Canvas, u: &Account, ry: i32) -> i32 {
        let th = self.theme;
        let (pad, width) = self.left_metrics();
        // this month's spending against the budget, colours as a limit
        let month_sum = if self.config.show_costs { self.account_costs(u).filter(|c| c.month_counted).map(|c| c.month.clone()) } else { None };
        let month = month_sum.as_ref().map(|s| s.usd);
        let share = budget_share(month, u.monthly_budget_usd);
        let lang = i18n::lang();
        let (right, caption) = api_header_texts_in(lang, self.config.show_costs, month_sum.as_ref(), u.monthly_budget_usd);
        let right = right.unwrap_or_default();
        let right_w = p.text_width(&self.fonts.bold, &right);
        p.text(
            &self.fonts.bold,
            th.text,
            &u.name,
            rect(pad + self.dp(22.0), ry, width - self.dp(30.0) - right_w, self.dp(22.0)),
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        p.text(
            &self.fonts.bold,
            budget_color(&th, share.unwrap_or(0.0)),
            &right,
            rect(pad + width - right_w, ry, right_w, self.dp(22.0)),
            DT_LEFT | DT_SINGLELINE,
        );
        let by = ry + self.dp(26.0);
        let bh = self.dp(4.0);
        // the bar only with a budget above 0 and a known sum (an empty track would read as 0 %); the height stays
        if let Some(share) = share {
            p.round_rect(rect(pad, by, width, bh), bh as f32 / 2.0, th.line);
            let w = ((share.clamp(0.0, 100.0) / 100.0) * width as f64).round() as i32;
            if w > 0 {
                p.round_rect(rect(pad, by, w.max(bh), bh), bh as f32 / 2.0, budget_color(&th, share));
            }
        }
        // badge "paid from credit" on the right under the bar
        let badge = i18n::tr(Key::ApiBilling);
        let sw = p.text_width(&self.fonts.small, badge) + self.dp(12.0);
        let o = rect(pad + width - sw, by + self.dp(8.0), sw, self.dp(18.0));
        p.round_rect(o, self.dp(9.0) as f32, th.hover);
        p.text(&self.fonts.small, th.muted, badge, rect(o.x + self.dp(6.0), o.y, sw - self.dp(12.0), o.h), DT_LEFT | DT_SINGLELINE);
        p.text(
            &self.fonts.small,
            th.muted,
            &caption,
            rect(pad, by + self.dp(8.0), width - sw - self.dp(8.0), self.dp(18.0)),
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        by + self.dp(32.0)
    }

    /// Header of a subscription account from its name row down: the 7-day share on the right, bars for 7 days and 5 hours,
    /// then resets and the age of the value. Without any value a hint how to turn limits on (a click opens docs/limits.md).
    /// Returns the y where the sessions start.
    fn draw_limits_header(&mut self, p: &Canvas, u: &Account, ry: i32, t: i64, today: LocalTime) -> i32 {
        let th = self.theme;
        let (pad, width) = self.left_metrics();
        let l = &u.limits;
        let headline = limit_headline_in(i18n::lang(), l, t);
        let share = headline.as_ref().map(|(_, x)| *x);
        let right = headline.as_ref().map(|(s, _)| s.clone()).unwrap_or_default();
        let right_w = p.text_width(&self.fonts.bold, &right);
        // number and bar in the colour of the tray icon (one scale, see header_scale), grey when the reading is old
        let week_live = l.seven_day.as_ref().is_some_and(|w| !w.is_expired(t));
        let scale = share.map(|x| if headline_stale(l, t) { IconColor::Gray } else { header_scale(x, self.week_of(u), week_live, t) });
        let right_color = scale.map(|c| usage_color(&th, c)).unwrap_or(th.muted);
        p.text(
            &self.fonts.bold,
            th.text,
            &u.name,
            rect(pad + self.dp(22.0), ry, width - self.dp(30.0) - right_w, self.dp(22.0)),
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        p.text(&self.fonts.bold, right_color, &right, rect(pad + width - right_w, ry, right_w, self.dp(22.0)), DT_LEFT | DT_SINGLELINE);
        let bar = |y: i32, h: i32, share: Option<f64>| {
            p.round_rect(rect(pad, y, width, h), h as f32 / 2.0, th.line);
            if let Some(x) = share {
                let w = ((x.clamp(0.0, 100.0) / 100.0) * width as f64).round() as i32;
                if w > 0 {
                    p.round_rect(rect(pad, y, w.max(h), h), h as f32 / 2.0, right_color);
                }
            }
        };
        let by = ry + self.dp(26.0);
        let line_h = self.dp(18.0);
        let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
        if l.is_empty() {
            bar(by, self.dp(4.0), None);
            let cy = by + self.dp(8.0);
            let hint = i18n::tr(if l.status_seen_at.is_some() { Key::LimitsWaiting } else { Key::LimitsOff });
            p.text(&self.fonts.small, th.faint, hint, rect(pad, cy, width, line_h), flags);
            if l.status_seen_at.is_none() {
                let tw = p.text_width(&self.fonts.small, hint).min(width);
                self.hits_left.push((rect(pad, cy, tw, line_h), Hit::Link(LIMITS_DOCS_URL.into())));
            }
            return by + self.dp(32.0);
        }
        // one bar: the share shown on the right (the week, or five hours when the week is not known)
        let bh = self.dp(4.0);
        bar(by, bh, share);
        let lang = i18n::lang();
        let (lines, age, stale) = limit_caption_in(lang, l, t, today);
        // "Refresh limits now" runs: the place of the age says so until the result (or the error on top) comes
        let age = caption_age(lang, age, self.refreshing());
        let color = th.muted;
        let age_color = if self.refreshing() { th.accent } else { color };
        let mut cy = by + bh + self.dp(5.0);
        let first = lines.first().map(String::as_str).unwrap_or("");
        let joined = [first, age.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
        let mut rows: Vec<CaptionRow> = Vec::new();
        if first.is_empty() || age.is_empty() {
            rows.push(CaptionRow::new(joined, if first.is_empty() { age_color } else { color }));
        } else if p.text_width(&self.fonts.small, &joined) <= width {
            rows.push(CaptionRow { tail: Some((age, age_color)), ..CaptionRow::new(format!("{first} · "), color) });
        } else {
            // too long for one line: the age goes on its own line
            rows.push(CaptionRow::new(first, color));
            rows.push(CaptionRow::new(age, age_color));
        }
        // under the week: the forecast in bold, then (full) pace, budget and model weeks; long lines wrap
        let measure = |s: &str| p.text_width(&self.fonts.small, s);
        let measure_bold = |s: &str| p.text_width(&self.fonts.small_bold, s);
        let week_shown = l.seven_day.is_some();
        let pace_lines = if week_shown { header_pace_lines(lang, self.config.limits_detail, self.week_of(u), l, t, &local_time) } else { Vec::new() };
        let legend = !pace_lines.is_empty() && self.config.limits_detail == LimitsDetail::Full && self.legend_account(t) == Some(u.id.as_str());
        for (text, tone) in pace_lines {
            let (c, strong) = match tone {
                Tone::Plain => (color, false),
                Tone::Forecast(_) if stale => (color, false),
                Tone::Forecast(IconColor::Orange) => (th.warn, true),
                Tone::Forecast(IconColor::Red) => (th.error, true),
                Tone::Forecast(_) => (th.text, true),
            };
            let lines = if strong { wrap_text(&text, width, &measure_bold) } else { wrap_text(&text, width, &measure) };
            rows.extend(lines.into_iter().map(|s| CaptionRow { strong, ..CaptionRow::new(s, c) }));
        }
        // the unit once, under the first subscription account: "pp/h = percentage points per hour" (Key::PaceLegend)
        if legend {
            rows.extend(wrap_text(i18n::t(lang, Key::PaceLegend), width, &measure).into_iter().map(|s| CaptionRow::new(s, th.faint)));
        }
        // the five-hour line under the week (the last row) in the limit colour from 85 % (the same scale), so a near
        // limit is seen
        let five_color = five_hour_alert(l, t, stale).map(|x| usage_color(&th, pace::share_color(x, None)));
        for (i, row) in lines.iter().enumerate().skip(1) {
            let c = if i == lines.len() - 1 { five_color.unwrap_or(color) } else { color };
            rows.push(CaptionRow::new(row.as_str(), c));
        }
        for (i, row) in rows.iter().enumerate() {
            if i > 0 {
                cy += self.dp(17.0);
            }
            let font = if row.strong { &self.fonts.small_bold } else { &self.fonts.small };
            p.text(font, row.color, &row.text, rect(pad, cy, width, line_h), flags);
            if let Some((tail, c)) = &row.tail {
                let x = p.text_width(font, &row.text);
                p.text(font, *c, tail, rect(pad + x, cy, width - x, line_h), flags);
            }
        }
        cy + self.dp(24.0)
    }

    fn draw_timeline(&mut self, p: &Canvas, t: i64) {
        let th = self.theme;
        let lw = self.left_width();
        let x0 = lw + self.dp(28.0);
        let w = self.width - x0 - self.dp(28.0);
        let head_h = self.right_head_h();
        let time_w = self.dp(70.0);
        let icon_w = self.dp(28.0);
        let tx = x0 + time_w + icon_w;
        let text_w = w - time_w - icon_w - self.dp(12.0);
        let today = local_time(t);
        let yesterday = local_time(t - 86400);

        if self.accounts.is_empty() && self.selected.is_none() {
            // empty state: no account folder, explain where TrayHawk looks
            let bw = w.min(self.dp(520.0));
            let bx = x0 + (w - bw) / 2;
            let y = self.height / 2 - self.dp(110.0);
            p.text(&self.fonts.icons, th.faint, &self.glyph(icons::ACCOUNT), rect(bx, y, bw, self.dp(24.0)), DT_CENTER | DT_SINGLELINE);
            p.text(
                &self.fonts.title,
                th.text,
                i18n::tr(Key::EmptyTitle),
                rect(bx, y + self.dp(32.0), bw, self.dp(30.0)),
                DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            p.text(&self.fonts.text, th.muted, i18n::tr(Key::EmptyHint), rect(bx, y + self.dp(70.0), bw, self.dp(170.0)), DT_CENTER | DT_WORDBREAK);
            return;
        }
        let Some(path) = self.selected.clone() else {
            p.text(
                &self.fonts.text,
                th.muted,
                i18n::tr(Key::PickSession),
                rect(x0, self.height / 2 - self.dp(10.0), w, self.dp(24.0)),
                DT_CENTER | DT_SINGLELINE,
            );
            return;
        };
        // row heights: recomputed on a change of width, scale or reordering, otherwise only the new rows
        let key = (text_w, (self.scale * 100.0) as u32);
        let reordered = self.timeline.as_ref().map(|p| p.reordered).unwrap_or(false);
        if self.row_heights_key != key || reordered {
            self.row_heights.clear();
            self.row_heights_key = key;
            if let Some(tl) = self.timeline.as_mut() {
                tl.reordered = false;
            }
        }
        let n = self.timeline.as_ref().map(|p| p.rows.len()).unwrap_or(0);
        if self.row_heights.len() > n {
            self.row_heights.clear();
        }
        for i in self.row_heights.len()..n {
            let v = self.row_height(p, i, text_w);
            self.row_heights.push(v);
        }
        // thumbnails read later change a row height; a row entirely above the visible part also shifts the scroll offset so the content does not jump
        if !self.changed_images.is_empty() {
            let changed = std::mem::take(&mut self.changed_images);
            let mut above = 0;
            for i in 0..n {
                let old_h = self.row_heights[i];
                let has_image = self.timeline.as_ref().is_some_and(|tl| tl.rows[i].step.image.as_ref().is_some_and(|o| changed.contains(&image_id(o))));
                if has_image {
                    let new_h = self.row_height(p, i, text_w);
                    if new_h != old_h {
                        if !self.follow_end && above + old_h <= self.right.offset {
                            self.right.offset += new_h - old_h;
                        }
                        self.row_heights[i] = new_h;
                    }
                }
                above += self.row_heights[i];
            }
        }
        // scrolled up: the same row stays at the same place even when the heights above it changed
        if self.follow_end {
            self.anchor = None;
        } else if let Some((id, indent)) = self.anchor {
            if let Some(i) = self.timeline.as_ref().and_then(|tl| tl.rows.iter().position(|r| r.seq() == id)) {
                self.right.offset = self.row_heights[..i].iter().sum::<i32>() + indent;
            }
        }
        if let Some(t) = self.target_row.clone() {
            if let Some(i) = self.timeline.as_ref().and_then(|tl| tl.rows.iter().rposition(|r| r.step.text.contains(&t))) {
                self.target_row = None;
                self.follow_end = false;
                self.right.offset = (self.row_heights[..i].iter().sum::<i32>() - self.dp(16.0)).max(0);
            }
        }
        self.update_search_rows();
        let m = self.right_metrics();
        let (view_h, max) = (m.viewport, m.max());
        self.right.metrics = Some(m);
        // F3 or a new query: the matching step a third of the way down
        if let Some(i) = self.search_jump.take().filter(|&i| i < n) {
            self.follow_end = false;
            self.right.offset = (self.row_heights[..i].iter().sum::<i32>() - view_h / 3).max(0);
        }
        let marks: Vec<usize> = if self.search.active() { self.search.rows.clone() } else { Vec::new() };
        let current_mark = self.search.current.and_then(|c| marks.get(c).copied());
        if let Some(pct) = self.snapshot_scroll {
            self.follow_end = false;
            self.right.offset = max * pct / 100;
        }
        // auto-follow: at the end of the timeline (off while the thumb is dragged or the user scrolled up)
        if self.follow_end {
            self.right.offset = max;
        }
        self.right.offset = self.right.offset.clamp(0, max);
        self.save_anchor();

        if n == 0 {
            p.text(&self.fonts.text, th.muted, i18n::tr(Key::NoSteps), rect(x0, head_h + self.dp(24.0), w, self.dp(24.0)), DT_LEFT | DT_SINGLELINE);
        }
        let mut y = head_h + self.dp(8.0) - self.right.offset;
        let frame = self.thumb_frame();
        // thumbnails: visible ones first, then nearby ones (a screen above and below); the others are not decoded
        let mut requests: Vec<Request> = Vec::new();
        let mut nearby: Vec<Request> = Vec::new();
        self.hits_thumbs.clear();
        if let Some(tl) = self.timeline.as_ref() {
            for (i, row) in tl.rows.iter().enumerate() {
                let vh = self.row_heights[i];
                if y + vh < head_h || y > self.height {
                    if y > self.height + view_h {
                        break;
                    }
                    if y + vh >= head_h - view_h {
                        if let Some(z) = row.step.image.as_ref().and_then(|o| self.thumb_request(o)) {
                            nearby.push(z);
                        }
                    }
                    y += vh;
                    continue;
                }
                let mut ry = y;
                if marks.binary_search(&i).is_ok() {
                    // a step that matches the search; the current one stronger, with an accent bar on the left
                    let o = rect(x0 - self.dp(12.0), y + self.dp(1.0), w + self.dp(20.0), vh - self.dp(2.0));
                    let current = current_mark == Some(i);
                    p.round_rect(o, self.dp(6.0) as f32, draw::mix(th.background, th.accent, if current { 0.35 } else { 0.18 }));
                    if current {
                        p.round_rect(rect(o.x, o.y + self.dp(6.0), self.dp(3.0), (o.h - self.dp(12.0)).max(1)), self.dp(1.5) as f32, th.accent);
                    }
                }
                let indent = if row.agent.is_some() { self.dp(28.0) } else { 0 };
                if let Some(a) = &row.agent {
                    let agent_header = i == 0 || tl.rows[i - 1].agent != row.agent;
                    let line_x = tx - icon_w + self.dp(8.0);
                    if agent_header {
                        p.text(
                            &self.fonts.icons_small,
                            th.accent,
                            &self.glyph(icons::ACCOUNT),
                            rect(line_x - self.dp(1.0), ry + self.dp(6.0), self.dp(18.0), self.dp(18.0)),
                            DT_LEFT | DT_SINGLELINE,
                        );
                        p.text(
                            &self.fonts.small_bold,
                            th.accent,
                            &i18n::trf(Key::AgentHeader, &[a]),
                            rect(line_x + self.dp(20.0), ry + self.dp(5.0), w, self.dp(18.0)),
                            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );
                        ry += self.dp(26.0);
                    }
                    p.fill(rect(line_x + self.dp(5.0), ry, self.dp(2.0), y + vh - ry), th.line);
                }
                let k = &row.step;
                let (icon_color, text_color) = match k.kind {
                    StepKind::Prompt => (th.accent, th.text),
                    StepKind::Text => (th.text, th.text),
                    StepKind::Thinking => (th.faint, th.faint),
                    StepKind::Tool => (th.accent, th.muted),
                    StepKind::Error => (th.error, th.error),
                };
                if k.time > 0 {
                    p.text(
                        &self.fonts.small,
                        th.faint,
                        &hhmmss(local_time(k.time)),
                        rect(x0, ry + self.dp(4.0), time_w, self.dp(18.0)),
                        DT_LEFT | DT_SINGLELINE,
                    );
                }
                p.text(
                    &self.fonts.icons_small,
                    icon_color,
                    &self.glyph(k.icon),
                    rect(tx - icon_w + indent, ry + self.dp(3.0), icon_w, self.dp(20.0)),
                    DT_LEFT | DT_SINGLELINE,
                );
                p.text(
                    self.step_font(k.kind),
                    text_color,
                    &k.text,
                    rect(tx + indent, ry + self.dp(1.0), (text_w - indent).max(40), vh),
                    DT_WORDBREAK | DT_EDITCONTROL | DT_EXPANDTABS,
                );
                if let Some(o) = &k.image {
                    // thumbnail under the step text (a read of an image)
                    let max_w = (text_w - indent).max(40);
                    let nh = self.thumb_height(o, max_w);
                    let (nx, ny) = (tx + indent, y + vh - self.dp(8.0) - nh);
                    let key = thumb_key(o, frame);
                    let radius = self.dp(6.0) as f32;
                    if let Some(&(err, _)) = self.thumb_errors.get(&key) {
                        let text = err.text();
                        p.text(&self.fonts.small, th.faint, text, rect(nx, ny, max_w, nh), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
                        // retry after a minute (the file may have appeared)
                        if let Some(z) = self.thumb_request(o) {
                            requests.push(z);
                        }
                    } else if let Some(n) = self.thumb_cache.get(&key) {
                        let (w, h) = self.thumb_size(o, max_w);
                        if (w as u32, h as u32) == (n.w, n.h) {
                            p.image(nx, ny, w, h, max_w, &n.px, radius, th.panel);
                        } else {
                            let small = thumbnails::scale_down(&n.px, n.w, n.h, w as u32, h as u32);
                            p.image(nx, ny, w, h, max_w, &small, radius, th.panel);
                        }
                        p.round_rect_outline(rect(nx, ny, w, h), radius, 1.0, th.line);
                        let above = ny.max(head_h);
                        self.hits_thumbs.push((rect(nx, above, w, ny + h - above), o.clone()));
                    } else {
                        // until it is read: a quiet frame of the future size
                        let w = self.thumb_size(o, max_w).0;
                        p.round_rect(rect(nx, ny, w, nh), radius, th.hover);
                        if let Some(z) = self.thumb_request(o) {
                            requests.push(z);
                        }
                    }
                }
                y += vh;
            }
        }
        requests.append(&mut nearby);
        if let Some(d) = self.decoder.as_ref() {
            if !requests.is_empty() || d.busy() {
                d.want(requests);
            }
        }
        // scrollbar (after the content, under the header)
        self.draw_scrollbar(p, &self.right, self.width);
        // header on top
        p.fill(rect(lw, 0, self.width - lw, head_h), th.background);
        p.fill(rect(lw + self.dp(16.0), head_h - 1, self.width - lw - self.dp(32.0), 1), th.line);
        let found = self.sessions.iter().find(|r| r.path == path).cloned();
        let title = found.as_ref().map(|r| r.title.clone()).unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        p.text(&self.fonts.title, th.text, &title, rect(x0, self.dp(16.0), w, self.dp(30.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        if let Some(sess) = found {
            let u = &self.accounts[sess.account];
            let running = sess.is_running(t);
            let wait = self.session_wait(&sess, t);
            let (dot, wait_color) = match row_state(running, wait.map(|w| w.0)) {
                RowState::Approval => (th.warn, th.warn),
                RowState::Reply => (th.accent, th.accent),
                RowState::Running => (th.ok, th.muted),
                RowState::Done => (th.faint, th.muted),
            };
            p.circle(x0 + self.dp(5.0), self.dp(60.0), self.dp(4.0) as f32, dot);
            let k = local_time(sess.end);
            let state = if running { i18n::tr(Key::Running).to_string() } else { i18n::trf(Key::DoneAt, &[&format!("{}:{:02}", k.h, k.m)]) };
            let rest = format!("{} · {}", i18n::trf(Key::SinceAt, &[&when(local_time(sess.start), today, yesterday)]), duration(sess.duration(t)));
            let mut info = format!("{} · {} · {}", u.name, state, rest);
            let right = x0 + w;
            let mut info_x = x0 + self.dp(16.0);
            if let Some(text) = wait_text(wait, t) {
                // "<account> · " muted, the wait in its colour, then the rest of the line
                let lead = format!("{} · ", u.name);
                let lead_w = p.text_width(&self.fonts.small, &lead);
                p.text(
                    &self.fonts.small,
                    th.muted,
                    &lead,
                    rect(info_x, self.dp(51.0), (right - info_x).max(0), self.dp(18.0)),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                let wx = info_x + lead_w;
                p.text(
                    &self.fonts.small,
                    wait_color,
                    &text,
                    rect(wx, self.dp(51.0), (right - wx).max(0), self.dp(18.0)),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                info_x = wx + p.text_width(&self.fonts.small, &text);
                info = format!(" · {rest}");
            }
            if !sess.agents.is_empty() {
                info += &format!(" · {}", agent_count(sess.agents.len()));
            }
            if !self.follow_end {
                info += &format!(" · {}", i18n::tr(Key::ScrollPaused));
            }
            p.text(
                &self.fonts.small,
                th.muted,
                &info,
                rect(info_x, self.dp(51.0), (right - info_x).max(0), self.dp(18.0)),
                DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if self.config.show_costs {
                // tokens of the session by kind and its price (main transcript and agents)
                let detail = match self.session_costs(&sess) {
                    Some(c) => costs::tokens_detail(c),
                    None if self.cost_report.is_none() => i18n::tr(Key::CostsCounting).into(),
                    None => costs::tokens_detail(&Summary::default()),
                };
                p.text(
                    &self.fonts.small,
                    th.muted,
                    &detail,
                    rect(x0 + self.dp(16.0), self.dp(71.0), w - self.dp(16.0), self.dp(18.0)),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }
        }
    }

    /// Anchor from the current layout: the first row that starts entirely in the visible part (a thumbnail in the partly
    /// visible row above it then does not move the content when it is read); without one, the row that covers the top edge.
    fn save_anchor(&mut self) {
        self.anchor = None;
        if self.follow_end {
            return;
        }
        let Some(tl) = self.timeline.as_ref() else { return };
        let mut above = 0;
        let mut covering = None;
        for (i, &v) in self.row_heights.iter().enumerate().take(tl.rows.len()) {
            if above >= self.right.offset {
                self.anchor = Some((tl.rows[i].seq(), self.right.offset - above));
                return;
            }
            if above + v > self.right.offset && covering.is_none() {
                covering = Some((tl.rows[i].seq(), self.right.offset - above));
            }
            above += v;
        }
        self.anchor = covering;
    }

    /// Mouse wheel or touchpad over a panel: deltas below one notch add up, nothing is lost.
    fn wheel(&mut self, x: i32, delta: i32) {
        let panel = self.panel_at(x);
        self.focus_panel = panel;
        let (lines, line) = (self.wheel_lines, self.dp(WHEEL_LINE));
        let viewport = self.metrics_of(panel).map(|m| m.viewport).unwrap_or(0);
        let page = scrollbar::page(viewport, self.dp(KEY_LINE));
        let up = self.scroll_state(panel).wheel.feed(delta, lines, line, page);
        self.scroll_panel(panel, -up);
    }

    /// Scroll geometry of the timeline from the current row heights: the rows with a gap at the end, the view below the header.
    fn right_metrics(&self) -> Metrics {
        let head_h = self.right_head_h();
        let total: i32 = self.row_heights.iter().sum();
        let view_h = self.height - head_h - self.dp(8.0);
        Metrics { content: total + self.dp(16.0), viewport: view_h, track_y: head_h + self.dp(4.0), track_h: view_h, min_thumb: self.dp(MIN_THUMB) }
    }

    /// At the end of the timeline (within 2 px): auto-follow on again.
    fn check_end(&mut self) {
        if self.right.offset >= self.right_metrics().max() - self.dp(2.0) {
            self.follow_end = true;
        }
    }

    /// Scrolls a panel by `by` px (positive = down) as the user did it: the timeline stops following the end when moved up,
    /// starts again at the end, and keeps its anchor.
    fn scroll_panel(&mut self, panel: Panel, by: i32) {
        if by == 0 {
            return;
        }
        match panel {
            Panel::Left => {
                self.left.scroll_by(by);
            }
            Panel::Right => {
                self.right.metrics = Some(self.right_metrics());
                self.right.scroll_by(by);
                self.follow_end = false;
                self.check_end();
                self.save_anchor();
            }
        }
    }

    /// Moves a panel to the start or the end (Home, End).
    fn scroll_to(&mut self, panel: Panel, end: bool) {
        match panel {
            Panel::Left => {
                let v = if end { self.left.max() } else { 0 };
                self.left.set(v);
            }
            Panel::Right => {
                self.right.metrics = Some(self.right_metrics());
                self.follow_end = end;
                let v = if end { self.right.max() } else { 0 };
                self.right.set(v);
                self.save_anchor();
            }
        }
    }

    /// Arrow, page, Home and End keys for the focused panel; true when handled.
    fn key(&mut self, vk: usize) -> bool {
        let panel = self.focus_panel;
        let line = self.dp(KEY_LINE);
        let viewport = match panel {
            Panel::Left => self.left.metrics.map(|m| m.viewport).unwrap_or(0),
            Panel::Right => self.right_metrics().viewport,
        };
        let page = scrollbar::page(viewport, line);
        match vk {
            VK_UP => self.scroll_panel(panel, -line),
            VK_DOWN => self.scroll_panel(panel, line),
            VK_PRIOR => self.scroll_panel(panel, -page),
            VK_NEXT => self.scroll_panel(panel, page),
            VK_HOME => self.scroll_to(panel, false),
            VK_END => self.scroll_to(panel, true),
            _ => return false,
        }
        true
    }

    /// Scroll geometry of a panel by the last drawing (the timeline by its current rows).
    fn metrics_of(&self, panel: Panel) -> Option<Metrics> {
        match panel {
            Panel::Left => self.left.metrics,
            Panel::Right => self.right.metrics.map(|_| self.right_metrics()),
        }
    }

    /// Which scrollbar part is at (x, y), if any.
    fn scrollbar_hit(&self, x: i32, y: i32) -> Option<(Panel, scrollbar::Hit)> {
        let panel = self.panel_at(x);
        let m = self.metrics_of(panel)?;
        let offset = match panel {
            Panel::Left => self.left.offset,
            Panel::Right => self.right.offset,
        };
        match scrollbar::hit_test(&m, offset, x, y, self.panel_edge(panel), self.dp(SCROLL_HIT_W)) {
            scrollbar::Hit::None => None,
            h => Some((panel, h)),
        }
    }

    /// Left button down (also the second click of a double click): a scrollbar takes the mouse first, otherwise the content.
    fn mouse_down(&mut self, x: i32, y: i32) -> MouseDown {
        self.focus_panel = self.panel_at(x);
        match self.scrollbar_hit(x, y) {
            Some((panel, scrollbar::Hit::Thumb { grab_dy })) => {
                self.drag = Some((panel, grab_dy));
                self.repeat = None;
                self.scroll_state(panel).state = BarState::Drag;
                if panel == Panel::Right {
                    self.follow_end = false;
                    self.save_anchor();
                }
                MouseDown::Drag
            }
            Some((panel, _)) => {
                self.repeat = Some(panel);
                self.scroll_state(panel).state = BarState::Drag;
                self.repeat_step(y);
                MouseDown::Repeat
            }
            None => {
                if self.click(x, y) {
                    MouseDown::Redraw
                } else {
                    MouseDown::Nothing
                }
            }
        }
    }

    /// One page step of a held track click towards the mouse; false when the thumb reached the mouse (the repeat stops).
    fn repeat_step(&mut self, mouse_y: i32) -> bool {
        let Some(panel) = self.repeat else { return false };
        let Some(m) = self.metrics_of(panel) else { return false };
        let offset = self.scroll_state(panel).offset;
        let page = scrollbar::page(m.viewport, self.dp(KEY_LINE));
        match scrollbar::track_step(&m, offset, mouse_y, page) {
            Some(next) => {
                self.scroll_panel(panel, next - offset);
                true
            }
            None => false,
        }
    }

    /// Mouse moved; true when a redraw is needed. Dragging moves the thumb with the mouse; otherwise the bars under the
    /// mouse widen.
    fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        let button = self.settings_hover_at(x, y);
        if let Some((panel, grab_dy)) = self.drag {
            let Some(m) = self.metrics_of(panel) else { return false };
            let offset = scrollbar::offset_from_drag(&m, grab_dy, y);
            if panel == Panel::Right {
                // dragging never follows the end; the anchor keeps the rows under the eyes when heights change
                self.follow_end = false;
                self.right.metrics = Some(m);
                let changed = self.right.set(offset);
                self.save_anchor();
                return changed;
            }
            return self.left.set(offset);
        }
        if self.snapshot_bar.is_some() {
            return button;
        }
        let over = self.scrollbar_hit(x, y).map(|(p, _)| p);
        let mut changed = button;
        for panel in [Panel::Left, Panel::Right] {
            let held = self.repeat == Some(panel);
            let s = self.scroll_state(panel);
            let want = if held {
                BarState::Drag
            } else if over == Some(panel) {
                BarState::Hover
            } else {
                BarState::Rest
            };
            if s.state != want {
                s.state = want;
                changed = true;
            }
        }
        changed
    }

    /// The mouse left the window: both bars thin again (not while one is dragged); true when a redraw is needed.
    fn mouse_leave(&mut self) -> bool {
        self.tracking_mouse = false;
        let button = self.settings_hover_at(-1, -1);
        if self.drag.is_some() || self.repeat.is_some() || self.snapshot_bar.is_some() {
            return button;
        }
        let mut changed = button;
        for s in [&mut self.left, &mut self.right] {
            changed |= s.state != BarState::Rest;
            s.state = BarState::Rest;
        }
        changed
    }

    /// The mouse capture ended (button released, another window took it, or the mode was cancelled): stop dragging and
    /// repeating. Released at the end of the timeline, auto-follow comes back on; elsewhere it stays off and the anchor holds.
    fn end_capture(&mut self, x: i32, y: i32) -> bool {
        let panel = match (self.drag.take(), self.repeat.take()) {
            (Some((p, _)), _) => p,
            (None, Some(p)) => p,
            (None, None) => return false,
        };
        if panel == Panel::Right {
            if self.right.offset >= self.right_metrics().max() - self.dp(2.0) {
                self.follow_end = true;
            } else {
                self.follow_end = false;
                self.save_anchor();
            }
        }
        if self.snapshot_bar.is_none() {
            let over = self.scrollbar_hit(x, y).map(|(p, _)| p);
            for p in [Panel::Left, Panel::Right] {
                self.scroll_state(p).state = if over == Some(p) { BarState::Hover } else { BarState::Rest };
            }
        }
        true
    }

    fn click(&mut self, x: i32, y: i32) -> bool {
        if x >= self.left_width() {
            // thumbnail: the image in full size in the default Windows image viewer
            if let Some(o) = self.hits_thumbs.iter().find(|(r, _)| r.contains(x, y)).map(|(_, o)| o.clone()) {
                thumbnails::open(o);
            }
            return false;
        }
        match self.hits_left.iter().find(|(o, _)| o.contains(x, y)).map(|(_, k)| k.clone()) {
            Some(Hit::Session(c)) => {
                self.select(c);
                self.tick();
                return true;
            }
            Some(Hit::Expand(id)) => {
                if !self.expanded.remove(&id) {
                    self.expanded.insert(id);
                }
                return true;
            }
            Some(Hit::Link(url)) => open_link(&url),
            Some(Hit::Header(_)) | None => {}
        }
        false
    }
}

/// Change time of a file, None when it is missing.
fn file_mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Captions under the limit bar of a subscription account: the week ("week · resets Thu 10 Dec 12:00"), then the five-hour window when it is known ("5 h · 23.5% · resets 22:15").
/// Also returns the age of the newest value ("measured 13 min ago", joined to the first line when it fits) and whether
/// it is older than pace::STALE_AFTER_S. A window past its reset says so instead of an old share.
fn limit_caption_in(lang: Lang, l: &Limits, t: i64, today: LocalTime) -> (Vec<String>, String, bool) {
    let mut lines: Vec<String> = Vec::new();
    // rounded to the whole minute: a reset at 11:59:59 reads "12:00"
    let reset = |r: i64| i18n::tf(lang, Key::LimitResets, &[&i18n::reset_when(lang, local_time(r + 30), today)]);
    let after = i18n::t(lang, Key::LimitAfterReset);
    if let Some(w) = &l.seven_day {
        let week = i18n::t(lang, Key::LimitWeek);
        lines.push(match (w.is_expired(t), w.resets_at) {
            (true, _) => format!("{week} · {after}"),
            // "week · resets Wed 9 Dec 23:00 (in 1 d 7 h)"
            (false, Some(r)) => format!("{week} · {} {}", reset(r), i18n::tf(lang, Key::LimitResetIn, &[&pace::duration(lang, r - t)])),
            (false, None) => week.to_string(),
        });
    }
    if let Some(w) = &l.five_hour {
        let five = i18n::t(lang, Key::LimitFiveHours);
        lines.push(match (w.is_expired(t), w.resets_at) {
            (true, _) => format!("{five} · {after}"),
            (false, Some(r)) => format!("{five} · {} · {}", i18n::percent(lang, w.percent), reset(r)),
            (false, None) => format!("{five} · {}", i18n::percent(lang, w.percent)),
        });
    }
    let (age, stale) = match l.measured_at() {
        Some(m) if t - m < 60 => (i18n::t(lang, Key::LimitMeasuredNow).to_string(), false),
        Some(m) => (i18n::tf(lang, Key::LimitMeasured, &[&i18n::duration(lang, t - m)]), t - m > pace::STALE_AFTER_S),
        None => (String::new(), false),
    };
    (lines, age, stale)
}

/// `limit_caption_in` in the current language.
#[cfg(test)]
fn limit_caption(l: &Limits, t: i64, today: LocalTime) -> (Vec<String>, String, bool) {
    limit_caption_in(i18n::lang(), l, t, today)
}

/// The age in the week line ("measured 13 min ago"), or "refreshing…" while "Refresh limits now" runs.
fn caption_age(lang: Lang, age: String, refreshing: bool) -> String {
    if refreshing {
        i18n::t(lang, Key::LimitRefreshing).to_string()
    } else {
        age
    }
}

/// How a line under the week is coloured: like the rest of the caption, or by the forecast.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tone {
    Plain,
    Forecast(IconColor),
}

/// One row under the bar of a subscription header: the text and its colour, a second text right after it in its own
/// colour ("refreshing…"), and whether it is the forecast (bold).
struct CaptionRow {
    text: String,
    color: u32,
    tail: Option<(String, u32)>,
    strong: bool,
}

impl CaptionRow {
    fn new(text: impl Into<String>, color: u32) -> CaptionRow {
        CaptionRow { text: text.into(), color, tail: None, strong: false }
    }
}

/// The lines under the week line of a subscription header (crate::pace texts).
/// Compact: one forecast sentence ("reaches 100% on Wed 9 Dec 19:48, 3 h 12 min before reset", "lasts until reset (~97%)",
/// "pace not known yet"). Full: the forecast first, it is what the numbers are for ("forecast: at the pace of the last
/// 24 h …"), then "pace: 24 h … · 3 h … · week average …", "budget to reset: …" and every model week that is not past
/// its reset ("week Fable 0%").
/// Nothing about the pace past the reset of the week (its line says "after reset"). The forecast is orange when it
/// reaches 100 % before the reset (red from 95 %) and red when the week is used up, as the usage icon; a forecast that
/// lasts keeps the colour of the text (Green here), so the colour never contradicts the words.
fn header_pace_lines(lang: Lang, detail: LimitsDetail, week: Option<&WindowPace>, l: &Limits, t: i64, local: &dyn Fn(i64) -> LocalTime) -> Vec<(String, Tone)> {
    let mut out = Vec::new();
    let live = l.seven_day.as_ref().is_some_and(|w| !w.is_expired(t));
    match week.filter(|w| !w.is_expired(t) && w.outlook != pace::Outlook::AfterReset) {
        Some(w) => {
            let tone = match (w.outlook, pace::icon_color(Some(w), t)) {
                (pace::Outlook::Reaches { .. } | pace::Outlook::Spent, c) => Tone::Forecast(c),
                (pace::Outlook::Unknown, _) => Tone::Plain,
                _ => Tone::Forecast(IconColor::Green),
            };
            match detail {
                LimitsDetail::Compact => out.push((pace::forecast_text(lang, w, false, local), tone)),
                LimitsDetail::Full => {
                    // "pace: 24 h …", or only "pace not known yet" (not "pace: pace not known yet")
                    let known = w.per_24h.is_some() || w.per_3h.is_some() || w.window_average.is_some();
                    let line = pace::pace_line(lang, w);
                    if w.outlook != pace::Outlook::Unknown {
                        out.push((i18n::tf(lang, Key::ForecastLabel, &[&pace::forecast_text(lang, w, true, local)]), tone));
                    }
                    out.push((if known { i18n::tf(lang, Key::PaceLabel, &[&line]) } else { line }, Tone::Plain));
                    if let Some(b) = pace::budget_text(lang, w) {
                        out.push((b, Tone::Plain));
                    }
                }
            }
        }
        // a week without a history (no reset time in its readings): the pace is not known yet
        None if live && week.is_none() => out.push((i18n::t(lang, Key::PaceUnknown).to_string(), Tone::Plain)),
        None => {}
    }
    if detail == LimitsDetail::Full {
        for (name, m) in l.models.iter().filter(|(_, m)| !m.is_expired(t)) {
            out.push((pace::model_week_text(lang, name, m.percent), Tone::Plain));
        }
    }
    out
}

/// The share on the right of a subscription header: the 7-day window without a prefix ("84.8%"); only when
/// the week is unknown or past its reset the five-hour window with its name ("5 h 23.5%").
fn limit_headline_in(lang: Lang, l: &Limits, t: i64) -> Option<(String, f64)> {
    let live = |w: &Option<LimitWindow>| w.as_ref().filter(|w| !w.is_expired(t)).map(|w| w.percent);
    match (live(&l.seven_day), live(&l.five_hour)) {
        (Some(x), _) => Some((i18n::percent(lang, x), x)),
        (None, Some(x)) => Some((format!("{} {}", i18n::t(lang, Key::LimitFiveHours), i18n::percent(lang, x)), x)),
        (None, None) => None,
    }
}

/// Whether the reading behind the headline (`limit_headline_in`) is older than pace::STALE_AFTER_S: its number and bar
/// are then grey, as the tray icon.
fn headline_stale(l: &Limits, t: i64) -> bool {
    let live = |w: &Option<LimitWindow>| w.as_ref().filter(|w| !w.is_expired(t)).map(|w| w.measured_at);
    live(&l.seven_day).or_else(|| live(&l.five_hour)).flatten().is_some_and(|m| t - m > pace::STALE_AFTER_S)
}

/// Header of an API account: the sum of this month on the right ("124.79 USD", "≥ …" with unpriced requests) and the
/// caption under the bar ("of 190 USD this month"). None for the sum while the first count runs or with show_costs off.
/// A budget of 0 or below counts as no budget.
fn api_header_texts_in(lang: Lang, show_costs: bool, month: Option<&costs::Summary>, budget: Option<f64>) -> (Option<String>, String) {
    let budget = budget.filter(|b| *b > 0.0);
    let right = match (show_costs, month) {
        (true, Some(s)) => Some(i18n::tf(lang, Key::Usd, &[&costs::month_amount_in(lang, s)])),
        _ => None,
    };
    let caption = match (show_costs, month, budget) {
        (true, None, _) => i18n::t(lang, Key::CostsCounting).to_string(),
        (true, Some(s), Some(b)) => costs::with_unpriced_in(lang, i18n::tf(lang, Key::MonthOfBudget, &[&i18n::amount(lang, b)]), s),
        (true, Some(s), None) => costs::with_unpriced_in(lang, i18n::t(lang, Key::ThisMonth).to_string(), s),
        (false, _, Some(b)) => i18n::tf(lang, Key::BudgetPerMonth, &[&i18n::amount(lang, b)]),
        (false, _, None) => i18n::t(lang, Key::NoBudget).to_string(),
    };
    (right, caption)
}

/// The share of the five-hour window when its own line (under the week) is drawn in the limit colour: from
/// pace::THRESHOLD (85 %, the scale of the week and the icon), not past its reset and not stale. Without the week the
/// five hours are the headline on the right instead.
fn five_hour_alert(l: &Limits, t: i64, stale: bool) -> Option<f64> {
    l.seven_day.as_ref()?;
    l.five_hour.as_ref().filter(|w| !stale && !w.is_expired(t) && pace::over_threshold(w.percent)).map(|w| w.percent)
}

/// The budget bar of an API account: this month's share of the budget in percent; None (no bar) without a sum or with a
/// budget of 0 or below.
fn budget_share(month: Option<f64>, budget: Option<f64>) -> Option<f64> {
    match (month, budget) {
        (Some(usd), Some(b)) if b > 0.0 => Some(usd / b * 100.0),
        _ => None,
    }
}

/// Opens a link in the default browser (a user action; the app itself makes no network call).
fn open_link(url: &str) {
    let (op, target) = (ws("open"), ws(url));
    unsafe { ShellExecuteW(0, op.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL) };
}

/// Colour of the monthly budget share of an API account: its own scale, orange from 75 % and red from 90 % of the
/// budget (docs/limits.md); a subscription limit uses `usage_color` instead.
fn budget_color(th: &Theme, p: f64) -> u32 {
    if p >= 90.0 {
        th.error
    } else if p >= 75.0 {
        th.warn
    } else {
        th.accent
    }
}

/// A colour of the one scale of subscription limits (pace::share_color, the tray icon's) in the window: red, orange,
/// grey for an old reading, otherwise the accent of Windows (green in the icon, which has no accent to follow).
fn usage_color(th: &Theme, c: IconColor) -> u32 {
    match c {
        IconColor::Red => th.error,
        IconColor::Orange => th.warn,
        IconColor::Green => th.accent,
        IconColor::Gray => th.muted,
    }
}

/// The scale of the number and bar of a subscription header, the same as the tray icon: the week's share with the
/// forecast of its pace (orange from 85 % or when it runs out before the reset, red from 95 % or used up). When the
/// headline is not the week (`week_live` false: the five hours), or the week has no forecast, the share alone decides.
fn header_scale(share: f64, week: Option<&WindowPace>, week_live: bool, t: i64) -> IconColor {
    let outlook = week.filter(|w| week_live && !w.is_expired(t) && w.outlook != pace::Outlook::AfterReset).map(|w| w.outlook);
    pace::share_color(share, outlook)
}

fn redraw(h: HWND) {
    unsafe { InvalidateRect(h, null(), 0) };
}

fn set_dark_frame(h: HWND, dark: bool) {
    let v: BOOL = dark as BOOL;
    unsafe {
        // attribute 20 exists since Windows 10 20H1, before that the same switch had the number 19
        if DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const BOOL as *const _, 4) != 0 {
            DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1, &v as *const BOOL as *const _, 4);
        }
    }
}

fn paint_into(h: HWND, dc: HDC) {
    with_app(|a| {
        let mut rc = RECT::default();
        unsafe { GetClientRect(h, &mut rc) };
        a.width = rc.right - rc.left;
        a.height = rc.bottom - rc.top;
        // the surface is reused until the size changes (dragging a scrollbar repaints many times a second)
        if a.canvas.as_ref().is_none_or(|p| p.w != a.width.max(1) || p.h != a.height.max(1)) {
            a.canvas = None;
            a.canvas = Canvas::new(a.width, a.height);
        }
        if let Some(p) = a.canvas.take() {
            a.draw(&p);
            unsafe { BitBlt(dc, 0, 0, a.width, a.height, p.dc, 0, 0, SRCCOPY) };
            a.canvas = Some(p);
        }
    });
}

/// Opens the window (or brings an already open one to the front) and returns the exit code.
/// Appends the items to a Win32 menu (submenus are created here and destroyed with the parent).
unsafe fn append_items(menu: HMENU, items: &[MenuItem]) {
    for it in items {
        let text = ws(&it.text);
        if it.separator {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
        } else if !it.children.is_empty() {
            let sub = CreatePopupMenu();
            append_items(sub, &it.children);
            AppendMenuW(menu, MF_POPUP | if it.enabled { 0 } else { MF_GRAYED }, sub as usize, text.as_ptr());
        } else {
            let flags = MF_STRING | if it.enabled { 0 } else { MF_GRAYED } | if it.checked { MF_CHECKED } else { 0 };
            AppendMenuW(menu, flags, it.id as usize, text.as_ptr());
        }
    }
}

/// Right click on the tray icon: the menu at the mouse, then its command.
unsafe fn show_tray_menu(h: HWND) {
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    show_tray_menu_at(h, pt);
}

unsafe fn show_tray_menu_at(h: HWND, pt: POINT) {
    let cli_found = setup::cli_path().is_some_and(|p| p.is_file());
    let Some(items) = with_app(|a| tray_menu::build(&a.menu_accounts(), cli_found, a.demo.is_some(), a.refresh_state())) else { return };
    let menu = CreatePopupMenu();
    if menu == 0 {
        return;
    }
    append_items(menu, &items);
    // without the foreground window the menu would not close on a click elsewhere
    SetForegroundWindow(h);
    let id = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, h, null());
    PostMessageW(h, WM_NULL, 0, 0);
    DestroyMenu(menu);
    if let Some(cmd) = tray_menu::command(id.max(0) as u32) {
        run_menu_command(h, cmd);
    }
}

impl App {
    /// The account whose header is at client (x, y) in the left panel.
    fn header_at(&self, x: i32, y: i32) -> Option<usize> {
        self.hits_left.iter().find_map(|(o, k)| match k {
            Hit::Header(i) if o.contains(x, y) => Some(*i),
            _ => None,
        })
    }

    /// For Shift+F10: the header of the selected session's account, else the first header; with its rectangle.
    fn keyboard_header(&self) -> Option<(usize, Rect)> {
        let want = self.selected.as_ref().and_then(|p| self.sessions.iter().find(|s| &s.path == p)).map(|s| s.account);
        let headers = self.hits_left.iter().filter_map(|(o, k)| if let Hit::Header(i) = k { Some((*i, *o)) } else { None });
        let all: Vec<(usize, Rect)> = headers.collect();
        all.iter().find(|(i, _)| Some(*i) == want).or(all.first()).copied()
    }
}

/// The menu on an account header at screen point `pt`, then its command.
unsafe fn show_header_menu(h: HWND, ui: usize, pt: POINT) {
    let Some((items, dir, home)) = with_app(|a| {
        let u = a.accounts.get(ui)?;
        Some((tray_menu::header_menu_in(i18n::lang(), a.demo.is_some()), u.dir.clone(), a.home.clone()))
    })
    .flatten() else {
        return;
    };
    let menu = CreatePopupMenu();
    if menu == 0 {
        return;
    }
    append_items(menu, &items);
    SetForegroundWindow(h);
    let id = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, h, null());
    PostMessageW(h, WM_NULL, 0, 0);
    DestroyMenu(menu);
    match tray_menu::header_command(id.max(0) as u32) {
        Some(tray_menu::HeaderCmd::OpenClaude) => {
            let Some(home) = home else { return };
            if let Err(e) = crate::launch::open_claude(crate::launch::account_arg(&dir, Some(&home)), &home) {
                message_box(h, &e.message(), "TrayHawk", MB_ICONERROR);
            }
        }
        Some(tray_menu::HeaderCmd::OpenFolder) => open_path(&dir),
        Some(tray_menu::HeaderCmd::Settings) => open_settings(h),
        None => {}
    }
}

/// Test snapshot of the open header menu: the main window and the menu (a separate window) in one picture.
unsafe fn take_menu_snapshot(h: HWND, path: &Path) -> Result<String, String> {
    let class = ws("#32768");
    let menu = FindWindowW(class.as_ptr(), null());
    if menu == 0 {
        return Err("no menu window".into());
    }
    let (mut wr, mut mr) = (RECT::default(), RECT::default());
    GetWindowRect(h, &mut wr);
    GetWindowRect(menu, &mut mr);
    let (ww, wh, mw, mh) = (wr.right - wr.left, wr.bottom - wr.top, mr.right - mr.left, mr.bottom - mr.top);
    let main = Canvas::new(ww, wh).ok_or("canvas")?;
    PrintWindow(h, main.dc, PW_RENDERFULLCONTENT);
    let m = Canvas::new(mw, mh).ok_or("canvas")?;
    PrintWindow(menu, m.dc, 0);
    if m.pixels().iter().all(|c| c & 0x00FF_FFFF == 0) {
        // PrintWindow gave nothing: the menu is on top of everything, take it from the screen
        let screen = GetDC(0);
        BitBlt(m.dc, 0, 0, mw, mh, screen, mr.left, mr.top, SRCCOPY);
        ReleaseDC(0, screen);
    }
    let (l, t) = (wr.left.min(mr.left), wr.top.min(mr.top));
    let (w, hh) = (wr.right.max(mr.right) - l, wr.bottom.max(mr.bottom) - t);
    let all = Canvas::new(w, hh).ok_or("canvas")?;
    all.fill(rect(0, 0, w, hh), 0x00FF_FFFF);
    BitBlt(all.dc, wr.left - l, wr.top - t, ww, wh, main.dc, 0, 0, SRCCOPY);
    BitBlt(all.dc, mr.left - l, mr.top - t, mw, mh, m.dc, 0, 0, SRCCOPY);
    draw::save_bmp(path, &all.snapshot_pixels(), w, hh).map_err(|e| e.to_string())?;
    Ok(format!("{w} x {hh} px, menu at {},{}", mr.left - l, mr.top - t))
}

unsafe fn message_box(h: HWND, text: &str, caption: &str, kind: u32) -> i32 {
    let (t, c) = (ws(text), ws(caption));
    MessageBoxW(h, t.as_ptr(), c.as_ptr(), kind | MB_SETFOREGROUND)
}

unsafe fn open_path(p: &Path) {
    let (op, target) = (ws("open"), ws(&p.to_string_lossy()));
    ShellExecuteW(0, op.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
}

unsafe fn run_menu_command(h: HWND, cmd: MenuCmd) {
    match cmd {
        MenuCmd::Show => show_window_front(h),
        MenuCmd::Quit => {
            DestroyWindow(h);
        }
        MenuCmd::Settings => open_settings(h),
        MenuCmd::OpenConfigFolder => {
            if let Some(dir) = with_app(|a| a.config_folder()).flatten() {
                // created only on this click of the user
                if std::fs::create_dir_all(&dir).is_ok() {
                    open_path(&dir);
                }
            }
        }
        MenuCmd::Toggle(i) => toggle_account(h, i),
        MenuCmd::RefreshLimits => {
            with_app(|a| a.start_refresh());
        }
    }
}

/// "Enable limits and alerts" for one account: off or partly on asks for consent and enables, on asks and undoes.
unsafe fn toggle_account(h: HWND, i: usize) {
    let Some(Some((dir, name, data))) = with_app(|a| {
        let u = a.accounts.get(i).filter(|_| a.demo.is_none())?;
        Some((u.dir.clone(), u.name.clone(), a.data_dir.clone()))
    }) else {
        return;
    };
    toggle_folder(h, &dir, &name, data);
}

/// The theme of the main window (None while it is busy or gone).
pub(crate) fn main_theme() -> Option<Theme> {
    with_app(|a| a.theme)
}

/// Account folders the main window shows and their names.
pub(crate) fn shown_accounts() -> Option<Vec<(PathBuf, String)>> {
    with_app(|a| a.accounts.iter().map(|u| (u.dir.clone(), u.name.clone())).collect())
}

/// The subscription accounts the usage icon can show, in the order of the window: (name, limits key).
pub(crate) fn usage_accounts() -> Option<Vec<(String, String)>> {
    with_app(|a| a.usage_weeks(now()).into_iter().map(|(u, _)| (u.name.clone(), u.limits_key.clone())).collect())
}

/// Account folders in the order the main window draws them (active ones, then idle ones).
pub(crate) fn display_dirs() -> Option<Vec<PathBuf>> {
    with_app(|a| {
        let (active, inactive) = a.display_indexes(now());
        active.into_iter().chain(inactive).filter_map(|i| a.accounts.get(i).map(|u| u.dir.clone())).collect()
    })
}

/// The settings window saved config.json: read it now instead of on the next tick.
pub(crate) fn config_saved() {
    if let Some(h) = with_app(|a| {
        a.tick();
        a.hwnd
    }) {
        redraw(h);
    }
}

pub(crate) fn dark_frame(h: HWND, dark: bool) {
    set_dark_frame(h, dark);
}

/// Opens the settings window with what the main window knows.
fn open_settings(h: HWND) {
    let ctx = with_app(|a| crate::settings_window::Context {
        owner: h,
        path: if a.demo.is_some() { None } else { a.config_path.clone() },
        // in the demo the window runs on the made-up settings
        demo: a.demo.as_ref().map(|_| a.config.clone()),
        data: a.data_dir.clone(),
        shown: a.accounts.iter().map(|u| (u.dir.clone(), u.name.clone())).collect(),
        theme: a.theme,
        scale: a.scale,
        home: a.home.clone(),
    });
    if let Some(ctx) = ctx {
        crate::settings_window::open(ctx);
    }
}

/// Enable (with consent) or undo the limits and alerts of one account folder; `h` owns the questions.
pub(crate) unsafe fn toggle_folder(h: HWND, dir: &Path, name: &str, data: Option<PathBuf>) {
    let (dir, name) = (dir.to_path_buf(), name.to_string());
    let settings = dir.join("settings.json");
    let caption = i18n::tr(Key::ConsentTitle);
    let ask = |text: &str| message_box(h, text, caption, MB_YESNO | MB_ICONQUESTION) == IDYES;
    let result: Result<Option<String>, String> = match data {
        None => Err(setup::SetupError::NoDataFolder.to_string()),
        // On and partly on both offer Undo: a second Enable is not needed to get our entries out
        Some(data) if setup::status(&dir, &data).has_ours() => {
            let body = match setup::status(&dir, &data) {
                setup::SetupStatus::Partial(missing) => i18n::trf(Key::UndoPartialBody, &[&name, &missing.join(", "), &settings.display().to_string()]),
                _ => i18n::trf(Key::UndoBody, &[&name, &settings.display().to_string()]),
            };
            if ask(&body) {
                setup::undo(&dir, &data)
                    .map(|o| Some(i18n::trf(if o == setup::UndoOutcome::NothingToUndo { Key::SetupNothing } else { Key::UndoDone }, &[&name])))
                    .map_err(|e| e.to_string())
            } else {
                Ok(None)
            }
        }
        Some(data) => match setup::cli_path().filter(|p| p.is_file()) {
            None => Err(setup::SetupError::NoCli.to_string()),
            Some(cli) => {
                let shell = setup::ShellKind::detect();
                // only the plan the user saw is written; when settings.json changed while the question was open
                // (Claude Code saved it), the question comes again with the new plan
                let mut result = Err(setup::SetupError::ChangedMeanwhile.to_string());
                for _ in 0..3 {
                    result = match setup::plan_enable(&dir, &cli, shell) {
                        Err(e) => Err(e.to_string()),
                        Ok(plan) if plan.already_on => Ok(Some(i18n::trf(Key::SetupNothing, &[&name]))),
                        Ok(plan) => {
                            if ask(&tray_menu::consent_body(i18n::lang(), &dir, &plan)) {
                                match setup::enable_planned(&dir, &cli, shell, &data, now(), &plan) {
                                    Err(setup::SetupError::ChangedMeanwhile) => continue,
                                    r => r
                                        .map(|o| {
                                            Some(i18n::trf(if o == setup::EnableOutcome::AlreadyOn { Key::SetupNothing } else { Key::SetupDone }, &[&name]))
                                        })
                                        .map_err(|e| e.to_string()),
                                }
                            } else {
                                Ok(None)
                            }
                        }
                    };
                    break;
                }
                result
            }
        },
    };
    match result {
        Ok(Some(text)) => {
            with_app(|a| {
                a.pending_balloon_session = None;
                a.balloon(&text);
            });
        }
        Ok(None) => {}
        Err(e) => {
            message_box(h, &i18n::trf(Key::SetupFailed, &[&settings.display().to_string(), &e]), caption, MB_ICONERROR);
        }
    }
}

pub fn run(v: Options) -> i32 {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let test_mode = v.snapshot.is_some();
        // a test instance exists only with --demo: it must never read the real home next to a tray icon
        let test_instance = v.test_instance && v.demo.is_some();
        let class = ws(if test_mode || test_instance {
            TEST_CLASS_NAME
        } else if v.demo.is_some() {
            DEMO_CLASS_NAME
        } else {
            CLASS_NAME
        });
        WM_TASKBARCREATED.store(RegisterWindowMessageW(ws("TaskbarCreated").as_ptr()), std::sync::atomic::Ordering::Relaxed);
        if !test_mode && !test_instance {
            let running = FindWindowW(class.as_ptr(), null());
            if running != 0 {
                // a second start with --tray (for example another run after Windows start) does not open the window
                if !v.tray_only {
                    show_window_front(running);
                }
                return 0;
            }
        }
        let inst = GetModuleHandleW(null());
        let icon = draw::icon_from_ico(draw::ICON_BYTES, GetSystemMetrics(SM_CXICON).max(16));
        let icon_small = draw::icon_from_ico(draw::ICON_BYTES, GetSystemMetrics(SM_CXSMICON).max(16));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: inst,
            hIcon: icon,
            hCursor: LoadCursorW(0, IDC_ARROW as *const u16),
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: icon_small,
        };
        RegisterClassExW(&wc);
        if let Some(s) = v.snapshot_scale.filter(|_| test_mode) {
            let _ = SNAPSHOT_SCALE.set(s.clamp(1.0, 3.0));
        }
        let scale = SNAPSHOT_SCALE.get().copied().unwrap_or(GetDpiForSystem().max(96) as f32 / 96.0);
        let title = ws(APP_NAME);
        let (x, y) = if snapshot_off_screen() { (-12_000, 0) } else { (CW_USEDEFAULT, CW_USEDEFAULT) };
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            (v.width as f32 * scale) as i32,
            (v.height as f32 * scale) as i32,
            0,
            0,
            inst,
            null_mut(),
        );
        if hwnd == 0 {
            return 1;
        }
        // a snapshot can be drawn at another scale than the screen (--snapshot-scale 2: sharp pictures for the README)
        let scale = scale_of(hwnd);
        let mut app = App::new(hwnd, scale, &v, icon_small);
        app.apply_language();
        if v.demo.is_some() {
            SetWindowTextW(hwnd, ws(i18n::tr(Key::DemoTitle)).as_ptr());
        }
        // two worker threads for thumbnails (decoding off the window thread)
        app.decoder = Some(Decoder::new(2, hwnd, WM_THUMBNAIL));
        set_dark_frame(hwnd, app.theme.dark);
        if !test_mode {
            app.add_tray();
            // with --tray the icon is the only way into the window: when the taskbar has not accepted it yet after sign-in (or
            // Explorer crashed), the timer tries to add it again every second
            TRAY_WANTED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        app.tick();
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(hwnd, TIMER_TICK, 1000, null());
        if test_mode {
            SetTimer(hwnd, TIMER_SNAPSHOT, 2500, null());
        }
        // With --tray ShowWindow is not called at start at all: the first ShowWindow call takes its state from STARTUPINFO
        // (the shortcut), so even SW_HIDE would show the window. The first ShowWindow comes from a click on the icon.
        if !v.tray_only || test_mode {
            ShowWindow(hwnd, if test_mode { SW_SHOWNOACTIVATE } else { SW_SHOW });
            UpdateWindow(hwnd);
        }
        if test_mode && (v.settings || v.settings_drag.is_some()) {
            open_settings(hwnd);
            if let Some((from, slot)) = v.settings_drag {
                crate::settings_window::snapshot_drag(from, slot);
            }
            if let Some(pct) = v.scroll.filter(|_| v.settings) {
                // the settings page scrolled (the usage rows lie below the fold)
                crate::settings_window::snapshot_scroll(pct);
            }
        }
        if test_mode {
            if let Some(text) = &v.add_account {
                open_settings(hwnd);
                crate::settings_window::snapshot_add_account(text);
            }
            with_app(|a| {
                a.snapshot_header_menu = v.header_menu;
                a.snapshot_tray_menu = v.tray_menu;
                if v.refreshing {
                    // a channel whose sender never sends nor closes: the refresh "runs" for the whole snapshot
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::mem::forget(tx);
                    a.refresh_rx = Some(rx);
                }
            });
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if test_mode {
            let ok = APP.with(|a| a.borrow().as_ref().map(|a| a.snapshot.is_none())).unwrap_or(false);
            return if ok { 0 } else { 2 };
        }
        0
    }
}

/// Snapshot of the whole window (with the frame) via PrintWindow into a BMP.
fn take_snapshot(h: HWND, path: &Path) -> Result<String, String> {
    unsafe {
        let mut rc = RECT::default();
        GetWindowRect(h, &mut rc);
        let (w, hh) = (rc.right - rc.left, rc.bottom - rc.top);
        let p = Canvas::new(w, hh).ok_or("canvas")?;
        if PrintWindow(h, p.dc, PW_RENDERFULLCONTENT) == 0 {
            return Err("PrintWindow failed".into());
        }
        draw::save_bmp(path, &p.snapshot_pixels(), w, hh).map_err(|e| e.to_string())?;
        Ok(format!("{w} x {hh} px"))
    }
}

unsafe extern "system" fn window_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Explorer restarted: the icon is gone without any notice, add it again (registered messages are not constants)
    let taskbar_created = WM_TASKBARCREATED.load(std::sync::atomic::Ordering::Relaxed);
    if msg != 0 && msg == taskbar_created {
        if TRAY_WANTED.load(std::sync::atomic::Ordering::Relaxed) {
            with_app(|a| a.on_taskbar_created());
        }
        return 0;
    }
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            paint_into(h, dc);
            EndPaint(h, &ps);
            0
        }
        WM_PRINTCLIENT => {
            paint_into(h, wp as HDC);
            0
        }
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            redraw(h);
            0
        }
        WM_GETMINMAXINFO => {
            let mi = lp as *mut MINMAXINFO;
            let scale = scale_of(h);
            (*mi).ptMinTrackSize = POINT { x: (760.0 * scale) as i32, y: (480.0 * scale) as i32 };
            if SNAPSHOT_SCALE.get().is_some() {
                // a picture at 200 % may be larger than the screen
                (*mi).ptMaxTrackSize = POINT { x: 8000, y: 8000 };
            }
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wp & 0xFFFF) as u32;
            with_app(|a| a.set_scale(new_dpi as f32 / 96.0));
            let rc = lp as *const RECT;
            SetWindowPos(h, 0, (*rc).left, (*rc).top, (*rc).right - (*rc).left, (*rc).bottom - (*rc).top, SWP_NOZORDER | SWP_NOACTIVATE);
            redraw(h);
            0
        }
        WM_SETTINGCHANGE => {
            let theme = Theme::from_windows();
            let lines = wheel_scroll_lines();
            with_app(|a| a.wheel_lines = lines);
            let changed = with_app(|a| {
                let z = a.snapshot.is_none() && (a.theme.dark != theme.dark || a.theme.accent != theme.accent);
                if z {
                    a.theme = theme;
                }
                z
            });
            if changed == Some(true) {
                set_dark_frame(h, theme.dark);
                redraw(h);
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_THUMBNAIL => {
            if with_app(|a| a.take_thumbnails()) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_COSTS => {
            if with_app(|a| a.take_costs()) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_SETCURSOR => {
            if (lp & 0xFFFF) as u32 == HTCLIENT {
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                ScreenToClient(h, &mut pt);
                if with_app(|a| a.settings_hit(pt.x, pt.y) || a.hits_thumbs.iter().any(|(r, _)| r.contains(pt.x, pt.y))) == Some(true) {
                    SetCursor(LoadCursorW(0, IDC_HAND as *const u16));
                    return 1;
                }
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_TIMER => {
            if wp == TIMER_TIP {
                // the mouse rested on the settings button: show its tooltip
                KillTimer(h, TIMER_TIP);
                if with_app(|a| a.on_tip_timer()) == Some(true) {
                    redraw(h);
                }
                return 0;
            }
            if wp == TIMER_SCROLL_REPEAT {
                // a held click on the track: after the first delay a page step every REPEAT_NEXT_MS towards the mouse,
                // until the thumb reaches it; the timer runs until the capture ends, so moving the mouse further along the
                // held track continues the steps (as the Windows scrollbar)
                let mut pt = POINT { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                ScreenToClient(h, &mut pt);
                match with_app(|a| a.repeat.map(|_| a.repeat_step(pt.y))).flatten() {
                    Some(moved) => {
                        SetTimer(h, TIMER_SCROLL_REPEAT, REPEAT_NEXT_MS, null());
                        if moved {
                            redraw(h);
                        }
                    }
                    None => {
                        KillTimer(h, TIMER_SCROLL_REPEAT);
                    }
                }
                return 0;
            }
            if wp == TIMER_MENU_SHOT {
                KillTimer(h, TIMER_MENU_SHOT);
                if let Some(c) = with_app(|a| a.snapshot.clone()).flatten() {
                    match take_menu_snapshot(h, &c) {
                        Ok(t) => {
                            println!("Snapshot {}: {t}", c.display());
                            with_app(|a| a.snapshot = None);
                        }
                        Err(e) => eprintln!("Snapshot failed: {e}"),
                    }
                }
                EndMenu();
                return 0;
            }
            if wp == TIMER_SNAPSHOT {
                // a test snapshot waits until the thumbnails are read and the first cost count is done (at most 15 s, the
                // count of a large real home at most 60 s)
                let keep_waiting = with_app(|a| {
                    a.snapshot_wait += 1;
                    let thumbs = a.decoder.as_ref().is_some_and(|d| d.busy())
                        || a.target_session.is_some()
                        || a.target_row.is_some()
                        || (a.search.active() && !a.search.done);
                    if a.search.active() && a.search_worker.is_none() {
                        a.search_request();
                    }
                    a.take_search();
                    let counting = a.costs.as_ref().is_some_and(|c| !c.ready());
                    (thumbs && a.snapshot_wait <= 30) || (counting && a.snapshot_wait <= 120)
                });
                if keep_waiting == Some(true) {
                    SetTimer(h, TIMER_SNAPSHOT, 500, null());
                    return 0;
                }
                KillTimer(h, TIMER_SNAPSHOT);
                if with_app(|a| a.snapshot_header_menu) == Some(true) {
                    // the menu on the first header; the timer takes the picture inside the menu loop and closes it
                    if let Some(Some((ui, r))) = with_app(|a| a.keyboard_header()) {
                        let mut pt = POINT { x: r.x + r.w / 3, y: r.y + r.h / 2 };
                        ClientToScreen(h, &mut pt);
                        SetTimer(h, TIMER_MENU_SHOT, 600, null());
                        show_header_menu(h, ui, pt);
                    }
                    DestroyWindow(h);
                    return 0;
                }
                if with_app(|a| a.snapshot_tray_menu) == Some(true) {
                    // the tray menu over the top left of the window (Explorer draws the tray tip, so only its text is
                    // written); the timer takes the picture inside the menu loop and closes it
                    if let Some((Some(c), tip)) = with_app(|a| (a.snapshot.clone(), a.tray_tip(now()))) {
                        let _ = std::fs::write(c.with_extension("tip.txt"), tip + "\n");
                    }
                    let mut pt = POINT { x: 40, y: 60 };
                    ClientToScreen(h, &mut pt);
                    SetTimer(h, TIMER_MENU_SHOT, 600, null());
                    show_tray_menu_at(h, pt);
                    DestroyWindow(h);
                    return 0;
                }
                let target = with_app(|a| a.snapshot.clone()).flatten();
                // --snapshot-settings: the settings window instead of the main one
                let shot = crate::settings_window::hwnd().unwrap_or(h);
                if let Some(c) = target {
                    match take_snapshot(shot, &c) {
                        Ok(t) => {
                            println!("Snapshot {}: {t}", c.display());
                            with_app(|a| a.snapshot = None);
                        }
                        Err(e) => eprintln!("Snapshot failed: {e}"),
                    }
                }
                DestroyWindow(h);
                return 0;
            }
            if TRAY_WANTED.load(std::sync::atomic::Ordering::Relaxed) {
                with_app(|a| {
                    if !a.tray {
                        a.add_tray();
                    }
                });
            }
            if with_app(|a| a.tick()) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_TRAY => {
            let event = (lp & 0xFFFF) as u32;
            if event == NIN_BALLOONUSERCLICK {
                with_app(|a| a.balloon_clicked());
                redraw(h);
                show_window_front(h);
            } else if event == WM_LBUTTONDOWN {
                let foreground = GetForegroundWindow() == h;
                TOGGLE.with(|p| p.borrow_mut().press(ms(), foreground));
            } else if event == WM_LBUTTONUP_TRAY {
                let (visible, min, front) = (IsWindowVisible(h) != 0, IsIconic(h) != 0, GetForegroundWindow() == h);
                match TOGGLE.with(|p| p.borrow_mut().click(ms(), visible, min, front)) {
                    TrayAction::Hide => {
                        ShowWindow(h, SW_HIDE);
                    }
                    TrayAction::Show => show_window_front(h),
                }
            } else if event == WM_RBUTTONUP {
                show_tray_menu(h);
            }
            0
        }
        WM_ACTIVATE => {
            TOGGLE.with(|p| {
                let mut p = p.borrow_mut();
                if (wp & 0xFFFF) == WA_INACTIVE {
                    p.deactivated(ms());
                } else {
                    p.activated();
                }
            });
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_CONTEXTMENU => {
            let (sx, sy) = ((lp & 0xFFFF) as u16 as i16 as i32, ((lp >> 16) & 0xFFFF) as u16 as i16 as i32);
            let target = if sx == -1 && sy == -1 {
                // Shift+F10 or the menu key: the header of the selected session's account
                with_app(|a| a.keyboard_header()).flatten().map(|(ui, r)| {
                    let mut pt = POINT { x: r.x + r.w / 3, y: r.y + r.h / 2 };
                    ClientToScreen(h, &mut pt);
                    (ui, pt)
                })
            } else {
                let mut c = POINT { x: sx, y: sy };
                ScreenToClient(h, &mut c);
                with_app(|a| a.header_at(c.x, c.y)).flatten().map(|ui| (ui, POINT { x: sx, y: sy }))
            };
            match target {
                Some((ui, pt)) => {
                    show_header_menu(h, ui, pt);
                    0
                }
                None => DefWindowProcW(h, msg, wp, lp),
            }
        }
        // the class has CS_DBLCLKS: a quick second click comes as a double click and must act like a press too
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let (x, y) = mouse_pos(lp);
            // the gear in the left header opens the same settings window as the tray menu and Ctrl+,
            if with_app(|a| a.settings_click(x, y)) == Some(true) {
                KillTimer(h, TIMER_TIP);
                redraw(h);
                open_settings(h);
                return 0;
            }
            match with_app(|a| a.mouse_down(x, y)) {
                Some(MouseDown::Drag) => {
                    SetCapture(h);
                    redraw(h);
                }
                Some(MouseDown::Repeat) => {
                    SetCapture(h);
                    SetTimer(h, TIMER_SCROLL_REPEAT, REPEAT_FIRST_MS, null());
                    redraw(h);
                }
                Some(MouseDown::Redraw) => redraw(h),
                _ => {}
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = mouse_pos(lp);
            let (changed, track) = with_app(|a| {
                let track = !a.tracking_mouse;
                a.tracking_mouse = true;
                (a.mouse_move(x, y), track)
            })
            .unwrap_or((false, false));
            if track {
                // ask for WM_MOUSELEAVE, so the bars get thin again when the mouse leaves the window
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut t);
            }
            if changed {
                redraw(h);
            }
            0
        }
        WM_MOUSELEAVE => {
            if with_app(|a| a.mouse_leave()) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_LBUTTONUP => {
            // the end of dragging and repeating is handled in WM_CAPTURECHANGED (also when the capture is lost otherwise);
            // ReleaseCapture is called outside the App borrow because it sends that message at once
            if with_app(|a| a.drag.is_some() || a.repeat.is_some()) == Some(true) && GetCapture() == h {
                ReleaseCapture();
            }
            0
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            KillTimer(h, TIMER_SCROLL_REPEAT);
            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            ScreenToClient(h, &mut pt);
            if with_app(|a| a.end_capture(pt.x, pt.y)) == Some(true) {
                redraw(h);
            }
            if msg == WM_CANCELMODE {
                if GetCapture() == h {
                    ReleaseCapture();
                }
                return DefWindowProcW(h, msg, wp, lp);
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
            // the wheel position is in screen coordinates
            let (sx, sy) = mouse_pos(lp);
            let mut pt = POINT { x: sx, y: sy };
            ScreenToClient(h, &mut pt);
            with_app(|a| a.wheel(pt.x, delta));
            redraw(h);
            0
        }
        WM_CHAR => {
            if with_app(|a| a.search_char(wp as u16)) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_SEARCH => {
            if with_app(|a| a.take_search()) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_REFRESH => {
            if with_app(|a| a.take_refresh()) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_KEYDOWN => {
            let (ctrl, shift) = (key_down(VK_CONTROL), key_down(VK_SHIFT));
            // Ctrl+, opens the settings (VK_OEM_COMMA)
            if ctrl && wp == 0xBC {
                open_settings(h);
            } else if with_app(|a| a.search_key(wp, ctrl, shift)) == Some(true) {
                redraw(h);
            } else if wp == VK_F5 {
                // the anchor stays from the last drawing (heights after the tick are not recomputed yet)
                with_app(|a| a.tick());
                redraw(h);
            } else if with_app(|a| a.key(wp)) == Some(true) {
                redraw(h);
            }
            0
        }
        WM_CLOSE => {
            // the X and Alt+F4 hide the window: whoever closes it still wants the alerts; Quit is in the tray menu
            match tray_toggle::on_close(with_app(|a| a.tray) == Some(true)) {
                OnClose::Hide => {
                    ShowWindow(h, SW_HIDE);
                }
                OnClose::Quit => {
                    DestroyWindow(h);
                }
            }
            0
        }
        WM_DESTROY => {
            KillTimer(h, TIMER_TICK);
            with_app(|a| a.remove_tray());
            // stop the thumbnail worker threads and wait for them (outside the App borrow)
            let decoder = with_app(|a| a.decoder.take()).flatten();
            drop(decoder);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number and bar of a subscription header never contradict the icon or the forecast: 92 % that lasts is
    /// orange (not red over "lasts until reset"), as the icon.
    #[test]
    fn header_colour_is_the_icon_colour() {
        let t = 1_796_670_000;
        let cases = [
            (41.2, Outlook::Lasts { at_reset: 75.0 }, IconColor::Green),
            (80.0, Outlook::Reaches { at: t + 3600, before_reset: 7200 }, IconColor::Orange),
            (92.0, Outlook::Lasts { at_reset: 97.0 }, IconColor::Orange),
            (94.9, Outlook::Lasts { at_reset: 99.0 }, IconColor::Orange),
            (95.0, Outlook::Lasts { at_reset: 99.0 }, IconColor::Red),
            (100.0, Outlook::Spent, IconColor::Red),
        ];
        for (percent, outlook, want) in cases {
            let w = week_pace(percent, t, 30 * 3600, outlook);
            assert_eq!(header_scale(percent, Some(&w), true, t), want, "{percent}");
            assert_eq!(pace::icon_color(Some(&w), t), want, "{percent}: the icon");
        }
        // the five hours as the headline (no week): the share alone on the same scale
        let w = week_pace(40.0, t, 30 * 3600, Outlook::Reaches { at: t + 3600, before_reset: 7200 });
        assert_eq!(header_scale(80.0, Some(&w), false, t), IconColor::Green);
        assert_eq!(header_scale(90.0, None, false, t), IconColor::Orange);
    }

    #[test]
    fn percent_and_color() {
        assert_eq!(i18n::percent(Lang::En, 82.34), "82.3%");
        assert!(i18n::percent(Lang::Sk, 82.34).starts_with("82,3"));
        let th = Theme::new(false, None);
        // API budget: its own scale 75 / 90
        assert_eq!(budget_color(&th, 91.0), th.error);
        assert_eq!(budget_color(&th, 80.0), th.warn);
        assert_eq!(budget_color(&th, 10.0), th.accent);
        // subscription: the scale of the icon, 85 / 95 and the forecast
        assert_eq!(usage_color(&th, pace::share_color(96.0, None)), th.error);
        assert_eq!(usage_color(&th, pace::share_color(90.0, None)), th.warn);
        assert_eq!(usage_color(&th, pace::share_color(80.0, None)), th.accent);
        assert_eq!(usage_color(&th, IconColor::Gray), th.muted);
        // the colour belongs to the number as it is written ("95.0%" is red)
        assert_eq!((i18n::percent(Lang::En, 94.96).as_str(), usage_color(&th, pace::share_color(94.96, None))), ("95.0%", th.error));
        // Shell_NotifyIconW rejects a structure of another size (64-bit Windows: 976 bytes)
        assert_eq!(std::mem::size_of::<NOTIFYICONDATAW>(), 976);
    }

    #[test]
    fn row_state_priority() {
        assert_eq!(row_state(true, Some(Wait::Approval)), RowState::Approval);
        assert_eq!(row_state(false, Some(Wait::Approval)), RowState::Approval);
        assert_eq!(row_state(true, Some(Wait::Reply)), RowState::Reply);
        assert_eq!(row_state(false, Some(Wait::Reply)), RowState::Reply);
        assert_eq!(row_state(true, None), RowState::Running);
        assert_eq!(row_state(false, None), RowState::Done);
        assert_eq!(wait_text(None, 100), None);
        assert!(wait_text(Some((Wait::Approval, 40_000)), 100).is_some_and(|s| s.contains(" · ")));
        assert_eq!(tip_text(0), "TrayHawk");
    }

    #[test]
    fn balloon_once_per_wait() {
        let notice = |since_ms: i64, watch: bool| WaitNotice {
            account_id: "a1".into(),
            session_id: "s1".into(),
            since_ms,
            wait: Wait::Approval,
            watch,
            account: "work".into(),
            title: "Fix the build".into(),
            path: PathBuf::from(r"C:\x\s1.jsonl"),
        };
        let mut seen = HashSet::new();
        let started = 1_000_000;
        let first = waiting_balloons(&[notice(1_005_000, true)], started, true, &mut seen);
        assert_eq!(first.len(), 1);
        assert!(first[0].0.contains("work") && first[0].0.contains("Fix the build"));
        assert_eq!(first[0].1, PathBuf::from(r"C:\x\s1.jsonl"));
        // the next tick: nothing again
        assert!(waiting_balloons(&[notice(1_005_000, true)], started, true, &mut seen).is_empty());
        // a new wait of the same session later: once more
        assert_eq!(waiting_balloons(&[notice(1_009_000, true)], started, true, &mut seen).len(), 1);
        // older than the window start, not watched, or switched off: nothing
        let mut fresh = HashSet::new();
        assert!(waiting_balloons(&[notice(999_000, true)], started, true, &mut fresh).is_empty());
        assert!(waiting_balloons(&[notice(1_005_000, false)], started, true, &mut fresh).is_empty());
        assert!(waiting_balloons(&[notice(1_005_000, true)], started, false, &mut fresh).is_empty());
        assert!(fresh.is_empty());
    }

    #[test]
    fn limit_captions() {
        let t = 1_796_670_000;
        let today = local_time(t);
        let w = |percent: f64, resets_at: Option<i64>, measured_at: i64| Some(LimitWindow { percent, resets_at, measured_at: Some(measured_at) });
        let five_reset = t + 2 * 3600;
        let week_reset = t + 3 * 86400;
        let l = Limits { five_hour: w(23.5, Some(five_reset), t - 240), seven_day: w(41.2, Some(week_reset), t - 780), ..Default::default() };
        let (lines, age, stale) = limit_caption_in(Lang::En, &l, t, today);
        assert_eq!(
            lines,
            vec![
                format!("week · resets {} (in 3 d 0 h)", i18n::reset_when(Lang::En, local_time(week_reset), today)),
                format!("5 h · 23.5% · resets {}", i18n::reset_when(Lang::En, local_time(five_reset), today)),
            ]
        );
        assert_eq!((age.as_str(), stale), ("measured 4 min ago", false));
        // the same header in Slovak (the words themselves are checked in i18n::tests::header_words)
        let sk = |k: Key| i18n::t(Lang::Sk, k);
        let sk_reset = |r: i64| i18n::tf(Lang::Sk, Key::LimitResets, &[&i18n::reset_when(Lang::Sk, local_time(r), today)]);
        let (lines, age, _) = limit_caption_in(Lang::Sk, &l, t, today);
        assert_eq!(
            lines,
            vec![
                format!("{} · {} {}", sk(Key::LimitWeek), sk_reset(week_reset), i18n::tf(Lang::Sk, Key::LimitResetIn, &["3 d 0 h"])),
                format!("{} · 23,5 % · {}", sk(Key::LimitFiveHours), sk_reset(five_reset)),
            ]
        );
        assert_eq!(age, i18n::tf(Lang::Sk, Key::LimitMeasured, &["4 min"]));
        // past the reset: no old share; older than 2 hours: stale
        let old = Limits { five_hour: w(90.0, Some(t - 10), t - 7 * 3600), seven_day: w(41.2, None, t - 7 * 3600), ..Default::default() };
        let (lines, age, stale) = limit_caption_in(Lang::En, &old, t, today);
        assert_eq!(lines, vec!["week".to_string(), "5 h · after reset".to_string()]);
        assert_eq!((age.as_str(), stale), ("measured 7 h 00 min ago", true));
        let (lines, age, _) = limit_caption_in(Lang::Sk, &old, t, today);
        assert_eq!(lines, vec![sk(Key::LimitWeek).to_string(), format!("{} · {}", sk(Key::LimitFiveHours), sk(Key::LimitAfterReset))]);
        assert_eq!(age, i18n::tf(Lang::Sk, Key::LimitMeasured, &["7 h 00 min"]));
        // the week only (a CSV with weekly rows): one line, no five-hour line
        let fresh = Limits { seven_day: w(5.0, None, t - 20), ..Default::default() };
        assert_eq!(limit_caption_in(Lang::En, &fresh, t, today), (vec!["week".to_string()], "measured just now".to_string(), false));
        assert_eq!(limit_caption_in(Lang::Sk, &fresh, t, today).1, sk(Key::LimitMeasuredNow));
        assert_eq!(limit_caption(&Limits::default(), t, today), (Vec::new(), String::new(), false));
        // one limit of 2 hours for the caption, the number with its bar and the tray icon
        for (age, old) in [(pace::STALE_AFTER_S, false), (pace::STALE_AFTER_S + 1, true)] {
            let l = Limits { seven_day: w(41.2, Some(week_reset), t - age), ..Default::default() };
            assert_eq!((limit_caption_in(Lang::En, &l, t, today).2, headline_stale(&l, t)), (old, old), "{age}");
            let mut week = week_pace(41.2, t, 3 * 86400, Outlook::Lasts { at_reset: 75.0 });
            week.measured_at = t - age;
            assert_eq!(pace::icon_color(Some(&week), t) == IconColor::Gray, old, "{age}");
        }
        // the week was read long ago, the five hours just now: the number on the right is the week, so it is grey
        let mixed = Limits { five_hour: w(23.5, Some(five_reset), t - 60), seven_day: w(41.2, Some(week_reset), t - 3 * 3600), ..Default::default() };
        assert!(headline_stale(&mixed, t));
        assert!(!headline_stale(&Limits::default(), t));
    }

    #[test]
    fn limit_headline_is_the_week_without_prefix() {
        let t = 1_796_670_000;
        let w = |percent: f64, resets_at: Option<i64>| Some(LimitWindow { percent, resets_at, measured_at: Some(t - 60) });
        let both = Limits { five_hour: w(23.0, Some(t + 600)), seven_day: w(84.8, Some(t + 86400)), ..Default::default() };
        assert_eq!(limit_headline_in(Lang::Sk, &both, t), Some(("84,8 %".to_string(), 84.8)));
        assert_eq!(limit_headline_in(Lang::En, &both, t), Some(("84.8%".to_string(), 84.8)));
        // the week past its reset or unknown: the five-hour window, named
        let five_only = Limits { five_hour: w(23.0, Some(t + 600)), seven_day: w(84.8, Some(t - 10)), ..Default::default() };
        assert_eq!(limit_headline_in(Lang::Sk, &five_only, t), Some(("5 h 23,0 %".to_string(), 23.0)));
        assert_eq!(limit_headline_in(Lang::En, &Limits::default(), t), None);
    }

    #[test]
    fn api_header_texts_both_languages() {
        let month = Summary { usd: 124.79, ..Default::default() };
        let sk190 = i18n::tf(Lang::Sk, Key::MonthOfBudget, &["190"]);
        assert_eq!(api_header_texts_in(Lang::Sk, true, Some(&month), Some(190.0)), (Some("124,79 USD".to_string()), sk190));
        assert_eq!(api_header_texts_in(Lang::En, true, Some(&month), Some(190.0)), (Some("124.79 USD".to_string()), "of 190 USD this month".to_string()));
        assert_eq!(api_header_texts_in(Lang::En, true, Some(&month), None), (Some("124.79 USD".to_string()), "this month".to_string()));
        // a budget of 0 or below is no budget: no "of 0 USD", no bar
        for b in [0.0, -5.0] {
            assert_eq!(api_header_texts_in(Lang::En, true, Some(&month), Some(b)), (Some("124.79 USD".to_string()), "this month".to_string()));
            assert_eq!(api_header_texts_in(Lang::Sk, true, Some(&month), Some(b)).1, i18n::t(Lang::Sk, Key::ThisMonth));
            assert_eq!(api_header_texts_in(Lang::En, false, Some(&month), Some(b)).1, "no budget");
            assert_eq!(budget_share(Some(124.79), Some(b)), None);
        }
        assert_eq!(budget_share(Some(50.0), Some(200.0)), Some(25.0));
        assert_eq!(budget_share(None, Some(200.0)), None);
        // unpriced requests: the sum is a lower bound and the caption names the models
        let partial = Summary { usd: 3.5, unpriced: vec!["claude-new".to_string()], ..Default::default() };
        let (right, caption) = api_header_texts_in(Lang::En, true, Some(&partial), Some(50.0));
        assert_eq!(right.as_deref(), Some("≥ 3.50 USD"));
        assert_eq!(caption, "of 50 USD this month · no price: claude-new");
        // first count still running, or costs off: no sum on the right
        assert_eq!(api_header_texts_in(Lang::Sk, true, None, Some(190.0)), (None, i18n::t(Lang::Sk, Key::CostsCounting).to_string()));
        assert_eq!(api_header_texts_in(Lang::En, false, Some(&month), Some(190.0)), (None, "budget 190 USD per month".to_string()));
        assert_eq!(api_header_texts_in(Lang::Sk, false, None, None), (None, i18n::t(Lang::Sk, Key::NoBudget).to_string()));
    }

    #[test]
    fn reset_times_in_both_languages() {
        // literal strings, not the function's own format
        let at = |weekday: u16, day: u16, h: u16, m: u16| LocalTime { year: 2026, month: 12, day, weekday, h, m, s: 0 };
        let monday = at(1, 7, 9, 0);
        assert_eq!(i18n::reset_when(Lang::En, at(4, 10, 12, 0), monday), "Thu 10 Dec 12:00");
        // Slovak literally in i18n.rs (day_and_time_one_english_format): Slovak text stays there
        assert_eq!(i18n::reset_when(Lang::Sk, at(4, 10, 12, 0), monday), format!("{} 10. 12. 12:00", i18n::weekday_short(Lang::Sk, 4)));
        // today: the time only
        assert_eq!(i18n::reset_when(Lang::Sk, at(1, 7, 22, 15), monday), "22:15");
        assert_eq!(i18n::reset_when(Lang::En, at(1, 7, 8, 5), monday), "8:05");
        // a reset at hh:mm:59 (Claude Code reports 11:59:59) reads as the next whole minute
        let t = 1_796_670_000;
        let base = t + 2 * 86400;
        let r = base - local_time(base).s as i64 + 59;
        assert_eq!(local_time(r).s, 59);
        let next = local_time(r + 1);
        let l = Limits { seven_day: Some(LimitWindow { percent: 10.0, resets_at: Some(r), measured_at: Some(t - 60) }), ..Default::default() };
        let (lines, _, _) = limit_caption_in(Lang::En, &l, t, local_time(t));
        assert!(lines[0].contains(&format!(" {}:{:02} (in ", next.h, next.m)), "{lines:?} should say {}:{:02}", next.h, next.m);
    }

    #[test]
    fn limits_hint_is_a_link_and_header_grows() {
        // an App without a window: one subscription account without limits, one with both windows, one API account
        let v = Options {
            snapshot: None,
            width: 1240,
            height: 820,
            snapshot_scale: None,
            dark: Some(false),
            session: None,
            row: None,
            tray_only: false,
            config: None,
            lang: None,
            scrollbar: None,
            scroll: None,
            demo: None,
            test_instance: false,
            search: None,
            settings: false,
            settings_hover: false,
            settings_drag: None,
            add_account: None,
            header_menu: false,
            tray_menu: false,
            refreshing: false,
        };
        let mut a = App::new(0, 1.0, &v, 0);
        a.width = 1240;
        a.height = 820;
        let t = 1_796_670_000;
        let off = Account::sample(r"C:\Users\Alice\.claude-off", "off");
        let mut on = Account::sample(r"C:\Users\Alice\.claude", "on");
        on.limits = Limits {
            five_hour: Some(LimitWindow { percent: 23.5, resets_at: Some(t + 600), measured_at: Some(t - 60) }),
            seven_day: Some(LimitWindow { percent: 41.2, resets_at: Some(t + 86400), measured_at: Some(t - 60) }),
            ..Default::default()
        };
        let mut api = Account::sample(r"C:\Users\Alice\.claude-billing", "api");
        api.kind = crate::config::AccountKind::Api;
        let canvas = Canvas::new(a.width, a.height).unwrap();
        let today = local_time(t);
        let y_off = a.draw_limits_header(&canvas, &off, 0, t, today);
        assert!(matches!(a.hits_left.last(), Some((_, Hit::Link(url))) if url == LIMITS_DOCS_URL));
        let links = a.hits_left.len();
        let y_on = a.draw_limits_header(&canvas, &on, 0, t, today);
        assert_eq!(a.hits_left.len(), links, "no link when limits are known");
        assert!(y_on > y_off, "the week and five-hour lines need more room: {y_on} vs {y_off}");
        assert_eq!(a.draw_api_header(&canvas, &api, 0), y_off, "an API header keeps its old height");
        // an account whose status line runs without limits gets no link
        let mut waiting = off.clone();
        waiting.limits.status_seen_at = Some(t);
        a.draw_limits_header(&canvas, &waiting, 0, t, today);
        assert_eq!(a.hits_left.len(), links);
        // the "API-equivalent … this month" line: subscriptions only, off with show_account_cost or show_costs
        assert!(a.account_cost_line(&on) && !a.account_cost_line(&api));
        a.config.show_account_cost = false;
        assert!(!a.account_cost_line(&on));
        a.config.show_account_cost = true;
        a.config.show_costs = false;
        assert!(!a.account_cost_line(&on));
    }

    #[test]
    fn settings_button_hit_and_hover() {
        for scale in [1.0f32, 1.5, 2.0] {
            let mut a = App::new(0, scale, &options(None), 0);
            a.width = (1240.0 * scale) as i32;
            a.height = (820.0 * scale) as i32;
            let b = a.settings_button();
            let lw = a.left_width();
            // DPI scaled, on the title row of the left header, right-aligned clear of the left scrollbar
            assert_eq!((b.w, b.h), (a.dp(32.0), a.dp(32.0)), "scale {scale}");
            assert!(b.x > lw / 2 && b.x + b.w <= lw - a.dp(8.0), "scale {scale}: {b:?} in {lw}");
            assert!(b.y >= 0 && b.y + b.h <= a.dp(60.0), "scale {scale}: inside the header");
            let (cx, cy) = (b.x + b.w / 2, b.y + b.h / 2);
            assert!(a.settings_hit(cx, cy) && a.settings_hit(b.x, b.y) && a.settings_hit(b.x + b.w - 1, b.y + b.h - 1));
            assert!(!a.settings_hit(b.x - 1, cy) && !a.settings_hit(cx, b.y + b.h) && !a.settings_hit(b.x + b.w, cy));
            // the title and a session row are not the button
            assert!(!a.settings_hit(a.dp(60.0), cy) && !a.settings_hit(cx, a.dp(120.0)));
            // hover: entering redraws, the tooltip waits for its timer, staying does not redraw, leaving clears both
            assert!(a.mouse_move(cx, cy));
            assert!(a.settings_hover && !a.settings_tip);
            assert!(!a.mouse_move(cx + 1, cy));
            a.settings_tip = true;
            assert!(a.mouse_move(cx, a.dp(200.0)));
            assert!(!a.settings_hover && !a.settings_tip);
            assert!(a.mouse_move(cx, cy) && a.mouse_leave());
            assert!(!a.settings_hover);
        }
        // the snapshot switch keeps the hover and the tooltip on
        let mut v = options(None);
        v.settings_hover = true;
        let mut a = App::new(0, 1.0, &v, 0);
        a.width = 1240;
        a.height = 820;
        assert!(a.settings_hover && a.settings_tip);
        assert!(!a.mouse_leave() && a.settings_hover);
        // the tooltip text in both languages
        assert_eq!(i18n::t(Lang::En, Key::SettingsTip), "Settings (Ctrl+,)");
        assert_eq!(i18n::t(Lang::Sk, Key::SettingsTip), "Nastavenia (Ctrl+,)");
    }

    #[test]
    fn five_hour_line_coloured_from_75() {
        let t = 1_796_670_000;
        let w = |percent: f64, resets_at: i64| Some(LimitWindow { percent, resets_at: Some(resets_at), measured_at: Some(t - 60) });
        let l = |five: f64| Limits { five_hour: w(five, t + 600), seven_day: w(40.0, t + 86400), ..Default::default() };
        // from 85 %, the scale of the week and the icon
        assert_eq!(five_hour_alert(&l(84.9), t, false), None);
        assert_eq!(five_hour_alert(&l(86.0), t, false), Some(86.0));
        // stale, past its reset, or without the week line: muted as the rest
        assert_eq!(five_hour_alert(&l(86.0), t, true), None);
        assert_eq!(five_hour_alert(&Limits { five_hour: w(86.0, t - 10), seven_day: w(40.0, t + 86400), ..Default::default() }, t, false), None);
        assert_eq!(five_hour_alert(&Limits { five_hour: w(86.0, t + 600), ..Default::default() }, t, false), None);
    }

    #[test]
    fn signature_changes_with_show_account_cost() {
        // a change of these switches in config.json must redraw at once, not within a minute
        let mut a = App::new(0, 1.0, &options(None), 0);
        let t = 1_796_670_000;
        let before = a.compute_signature(t);
        a.config.show_account_cost = !a.config.show_account_cost;
        let cost_switched = a.compute_signature(t);
        assert_ne!(before, cost_switched);
        a.config.show_costs = !a.config.show_costs;
        assert_ne!(cost_switched, a.compute_signature(t));
    }

    #[test]
    fn tip_timer_after_click_shows_nothing() {
        let mut a = App::new(0, 1.0, &options(None), 0);
        a.width = 1240;
        a.height = 820;
        let b = a.settings_button();
        let (cx, cy) = (b.x + b.w / 2, b.y + b.h / 2);
        // resting without a click: the timer shows the tooltip
        assert!(a.mouse_move(cx, cy));
        assert!(a.on_tip_timer() && a.settings_tip);
        // a click on the gear, then a late timer: no tooltip over the settings window
        assert!(a.mouse_move(cx, a.dp(200.0)) && a.mouse_move(cx, cy));
        assert!(a.settings_click(cx, cy));
        assert!(!a.on_tip_timer());
        assert!(!a.settings_tip && !a.settings_hover);
        // a press elsewhere is not the gear
        assert!(!a.settings_click(cx, a.dp(200.0)));
        // moving on the gear again hovers again
        assert!(a.mouse_move(cx + 1, cy) && a.settings_hover);
    }

    #[test]
    fn manual_order_taken_on_tick() {
        let root = std::env::temp_dir().join("trayhawk").join(format!("test-window-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let dirs: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| home.join(format!(".claude-{n}"))).collect();
        for d in &dirs {
            std::fs::create_dir_all(d.join("projects")).unwrap();
        }
        // API accounts are always among the active ones
        let list: Vec<String> =
            dirs.iter().map(|d| format!("{{\"path\":{},\"kind\":\"api\"}}", crate::json::write(&crate::json::J::Str(d.to_string_lossy().into())))).collect();
        let path = root.join("TrayHawk").join("config.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{{\"accounts\":[{}]}}", list.join(","))).unwrap();
        let mut o = options(None);
        o.config = Some(path.clone());
        let mut a = App::new(0, 1.0, &o, 0);
        (a.home, a.env_config_dir, a.data_dir) = (Some(home.clone()), None, None);
        a.tick();
        let t = now();
        let names = |a: &App, idx: &[usize]| idx.iter().map(|&i| a.accounts[i].folder.clone()).collect::<Vec<_>>();
        assert_eq!(names(&a, &a.display_indexes(t).0), vec!["a", "b", "c"]);
        let before = a.compute_signature(t);
        // the settings window saves a dragged order; the next tick takes it
        crate::config_write::apply(&path, &crate::config_write::ConfigEdit::SetOrder(vec![dirs[2].clone(), dirs[0].clone(), dirs[1].clone()])).unwrap();
        a.config_mtime = None;
        a.tick();
        assert_eq!(a.config.account_order, crate::config::AccountOrder::Manual);
        assert_eq!(names(&a, &a.display_indexes(t).0), vec!["c", "a", "b"]);
        assert_ne!(before, a.compute_signature(t));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn options(demo: Option<crate::demo::DemoEnv>) -> Options {
        Options {
            snapshot: None,
            width: 1240,
            height: 820,
            snapshot_scale: None,
            dark: Some(false),
            session: None,
            row: None,
            tray_only: false,
            config: Some(PathBuf::from("C:\\does-not-exist\\config.json")),
            lang: None,
            scrollbar: None,
            scroll: None,
            demo,
            test_instance: false,
            search: None,
            settings: false,
            settings_hover: false,
            settings_drag: None,
            add_account: None,
            header_menu: false,
            tray_menu: false,
            refreshing: false,
        }
    }

    #[test]
    fn taskbar_created_adds_icon_again() {
        // no window (hwnd 0): adding fails, but the attempt is made and counted
        let mut a = App::new(0, 1.0, &options(None), 0);
        a.tray = true;
        a.on_taskbar_created();
        assert_eq!(a.tray_adds, 1);
        assert!(!a.tray);
        a.on_taskbar_created();
        assert_eq!(a.tray_adds, 2);
    }

    #[test]
    fn demo_reads_only_the_demo_folders() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-window-demo-{}", std::process::id()));
        let env = crate::demo::prepare(&d, 1, crate::demo::DEMO_NOW, None).unwrap();
        let mut a = App::new(0, 1.0, &options(Some(env.clone())), 0);
        // never the real home, CLAUDE_CONFIG_DIR, --config or %LOCALAPPDATA%\TrayHawk
        assert_eq!(a.home.as_deref(), Some(env.home.as_path()));
        assert_eq!(a.env_config_dir, None);
        assert_eq!(a.config_path, None);
        assert_eq!(a.data_dir.as_deref(), Some(env.data.as_path()));
        assert_eq!(a.config, env.config);
        assert_eq!(a.config_folder(), Some(env.root.clone()));
        a.tick();
        assert_eq!(a.accounts.len(), 3);
        assert!(a.accounts.iter().all(|u| u.dir.starts_with(&env.root)));
        // the demo shows a pace and a forecast in compact (README pictures): work lasts, personal reaches 100 % before
        // its reset (an orange sentence); the own history was written only into the demo data folder
        let t = env.now;
        // (at the demo time, not at the time the test runs: the history is read again from the demo folder)
        a.own_history = OwnHistory::default();
        a.own_history.update(Some(&env.data), &a.status_files, t);
        a.pace_key = 0;
        a.update_paces(t);
        let compact = |u: &Account| header_pace_lines(Lang::En, LimitsDetail::Compact, a.week_of(u), &u.limits, t, &local_time);
        let work = compact(&a.accounts[0]);
        assert!(work.len() == 1 && work[0].0.starts_with("lasts until reset (~") && work[0].1 == Tone::Forecast(IconColor::Green), "{work:?}");
        let personal = compact(&a.accounts[1]);
        assert!(personal[0].0.starts_with("reaches 100% on ") && personal[0].0.ends_with(" before reset"), "{personal:?}");
        assert_eq!(personal[0].1, Tone::Forecast(IconColor::Orange));
        assert!(a.week_of(&a.accounts[2]).is_none(), "an API account has no week");
        assert!(a.sessions.iter().all(|s| s.path.starts_with(&env.root)));
        // the menu never reads settings.json in the demo, and its submenu is grayed
        assert!(a.menu_accounts().iter().all(|m| !m.on));
        let m = tray_menu::build_in(Lang::En, &a.menu_accounts(), true, a.demo.is_some());
        assert!(!m[2].children[0].enabled);
        // without the demo: the given settings path and the real environment
        let b = App::new(0, 1.0, &options(None), 0);
        assert_eq!(b.config_path, Some(PathBuf::from("C:\\does-not-exist\\config.json")));
        assert!(b.demo.is_none());
        crate::demo::cleanup(&env);
    }

    /// An App without a Win32 window: a timeline with a step that reads an image, followed by 120 text steps.
    fn app_with_image(d: &Path, scale: f32) -> (App, Canvas) {
        std::fs::create_dir_all(d).unwrap();
        let jsonl = d.join("rel.jsonl");
        let mut t = String::from("{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T21:00:00.000Z\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_A\",\"name\":\"Read\",\"input\":{\"file_path\":\"C:\\\\missing\\\\a.png\"}}]}}\n");
        for i in 0..120 {
            t += &format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T21:00:{:02}.000Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"step {i}\"}}]}}}}\n", 1 + i % 50);
        }
        std::fs::write(&jsonl, t).unwrap();
        let v = Options {
            snapshot: None,
            width: 1240,
            height: 820,
            snapshot_scale: None,
            dark: Some(false),
            session: None,
            row: None,
            tray_only: false,
            config: None,
            lang: None,
            scrollbar: None,
            scroll: None,
            demo: None,
            test_instance: false,
            search: None,
            settings: false,
            settings_hover: false,
            settings_drag: None,
            add_account: None,
            header_menu: false,
            tray_menu: false,
            refreshing: false,
        };
        let mut a = App::new(0, scale, &v, 0);
        a.width = (1240.0 * scale) as i32;
        a.height = (820.0 * scale) as i32;
        a.selected = Some(jsonl.clone());
        let mut p = Timeline::new(&jsonl);
        p.refresh(&[]);
        a.timeline = Some(p);
        let canvas = Canvas::new(a.width, a.height).unwrap();
        (a, canvas)
    }

    #[test]
    fn row_heights_with_thumbnail() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-row-heights-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        a.draw_timeline(&canvas, now());
        let i = a.timeline.as_ref().unwrap().rows.iter().position(|r| r.step.image.is_some()).unwrap();
        let plain = a.row_heights[i + 1];
        // until the thumbnail is read: the whole frame 240 px + gap 8
        assert_eq!(a.row_heights[i], plain + 240 + 8);
        assert!(a.follow_end && a.right.offset > 0, "auto-follow to the end");
        // the thumbnail is read (1920 × 1080 → 360 × 203): the row gets lower and a scroll at the end stays at the end
        let o = a.timeline.as_ref().unwrap().rows[i].step.image.clone().unwrap();
        a.image_sizes.insert(source_key(&o), (1920, 1080));
        a.changed_images.insert(image_id(&o));
        a.draw_timeline(&canvas, now());
        assert_eq!(a.row_heights[i], plain + 203 + 8);
        let total: i32 = a.row_heights.iter().sum();
        let max = (total - (a.height - a.right_head_h() - a.dp(8.0)) + a.dp(16.0)).max(0);
        assert_eq!(a.right.offset, max, "at the end, also after a height change");
        // the user scrolled to the middle (like the wheel); a thumbnail above the visible part changes height: the content does not jump
        a.follow_end = false;
        a.right.offset = 400;
        a.save_anchor();
        let first_visible = |a: &App| {
            let mut above = 0;
            let tl = a.timeline.as_ref().unwrap();
            for (i, &v) in a.row_heights.iter().enumerate() {
                if above + v > a.right.offset {
                    return (tl.rows[i].step.text.clone(), a.right.offset - above);
                }
                above += v;
            }
            unreachable!()
        };
        let before = first_visible(&a);
        a.image_sizes.insert(source_key(&o), (1080, 1920));
        a.changed_images.insert(image_id(&o));
        a.draw_timeline(&canvas, now());
        assert_eq!(a.row_heights[i], plain + 240 + 8);
        assert_eq!(a.right.offset, 400 + 37, "the offset moves by the height change of the row above");
        assert_eq!(first_visible(&a), before, "the same row at the same place");
        // an agent appends older steps (reordering, all heights anew) while a thumbnail is read: the content under the eyes stays
        let jsonl = d.join("rel.jsonl");
        let mut t = std::fs::read_to_string(&jsonl).unwrap();
        for k in 0..3 {
            t += &format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T20:59:0{k}.000Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"older {k}\"}}]}}}}\n");
        }
        std::fs::write(&jsonl, t).unwrap();
        a.timeline.as_mut().unwrap().refresh(&[]);
        assert!(a.timeline.as_ref().unwrap().reordered);
        a.image_sizes.insert(source_key(&o), (1920, 1080));
        a.changed_images.insert(image_id(&o));
        a.draw_timeline(&canvas, now());
        assert_eq!(first_visible(&a), before, "after reordering and a thumbnail change the same row stays in place");
        assert_eq!(a.right.offset, 400 + 3 * plain);
        // image missing: a quiet text, the row is only one line higher
        let i = a.timeline.as_ref().unwrap().rows.iter().position(|r| r.step.image.is_some()).unwrap();
        a.thumb_errors.insert(thumb_key(&o, a.thumb_frame()), (thumbnails::ThumbError::Missing, now()));
        assert!(a.thumb_request(&o).is_none(), "a fresh error is not retried at once");
        a.changed_images.insert(image_id(&o));
        a.draw_timeline(&canvas, now());
        assert_eq!(a.row_heights[i], plain + 18 + 8);
        assert_eq!(first_visible(&a), before);
        // End: back to the end
        a.follow_end = true;
        a.draw_timeline(&canvas, now());
        assert!(a.anchor.is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn anchor_below_partially_visible_thumbnail() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-anchor-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        a.draw_timeline(&canvas, now());
        // at the top only the bottom 16 px of the row with a thumbnail are visible (still a 240 px frame), below it the first whole row
        a.follow_end = false;
        a.right.offset = a.row_heights[0] - 16;
        a.save_anchor();
        let below = a.row_heights[0] - a.right.offset;
        let o = a.timeline.as_ref().unwrap().rows[0].step.image.clone().unwrap();
        a.image_sizes.insert(source_key(&o), (1920, 1080));
        a.changed_images.insert(image_id(&o));
        a.draw_timeline(&canvas, now());
        assert_eq!(a.row_heights[0] - a.right.offset, below, "the row below the thumbnail stayed in place");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn thumbnail_by_dpi_and_requests() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-dpi-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.5);
        assert_eq!(a.thumb_frame(), (540, 360), "360 × 240 scaled by DPI");
        a.draw_timeline(&canvas, now());
        let i = a.timeline.as_ref().unwrap().rows.iter().position(|r| r.step.image.is_some()).unwrap();
        assert_eq!(a.row_heights[i] - a.row_heights[i + 1], 360 + 12);
        // a thumbnail in memory is not requested again; a missing one is
        let o = a.timeline.as_ref().unwrap().rows[i].step.image.clone().unwrap();
        assert!(a.thumb_request(&o).is_some());
        a.thumb_cache.insert(thumb_key(&o, a.thumb_frame()), Arc::new(thumbnails::Thumbnail { w: 1, h: 1, px: vec![0], source_w: 1, source_h: 1 }));
        assert!(a.thumb_request(&o).is_none());
        // a result from the transcript has another key than one from disk (the source changed = a new thumbnail)
        let mut o2 = o.clone();
        o2.transcript = Some((d.join("rel.jsonl"), 10));
        assert_ne!(thumb_key(&o, (360, 240)), thumb_key(&o2, (360, 240)));
        assert_eq!(image_id(&o), image_id(&o2), "the height is recomputed for the same step");
        // a size from the transcript applies to a step with a transcript even if the result from disk comes later; without it an estimate from disk
        let frame = a.thumb_frame();
        a.image_sizes.insert(source_key(&o), (1080, 1920));
        assert_eq!(a.thumb_height(&o2, 540), 360, "until the transcript is read: an estimate from disk");
        a.image_sizes.insert(source_key(&o2), (1920, 1080));
        a.image_sizes.insert(source_key(&o), (1080, 1920));
        assert_eq!(a.thumb_height(&o2, 540), thumbnails::thumb_dims(1920, 1080, frame.0, frame.1).1 as i32);
        // an old error (over a minute) is retried
        a.thumb_errors.insert(thumb_key(&o2, frame), (thumbnails::ThumbError::Missing, now() - THUMB_RETRY_S - 1));
        assert!(a.thumb_request(&o2).is_some());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Where the right thumb is now and a point on it inside the wider grab area.
    fn right_thumb(a: &App) -> (i32, i32, i32) {
        let m = a.right_metrics();
        let (y, h) = scrollbar::thumb(&m, a.right.offset).expect("the timeline overflows");
        (a.width - a.dp(10.0), y, h)
    }

    #[test]
    fn drag_sequence() {
        // the mouse down on the thumb, moves, release in the middle keeps auto-follow off, release at the end turns it on
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-drag-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        a.draw_timeline(&canvas, now());
        assert!(a.follow_end);
        let max = a.right_metrics().max();
        assert_eq!(a.right.offset, max);
        let (x, y, h) = right_thumb(&a);
        // a press a little left of the drawn bar still grabs it (wider area)
        assert_eq!(a.mouse_down(x - a.dp(4.0), y + h / 2), MouseDown::Drag);
        assert_eq!(a.drag.map(|d| d.0), Some(Panel::Right));
        assert_eq!(a.right.state, BarState::Drag);
        assert!(!a.follow_end, "dragging switches auto-follow off");
        // up by 200 px: the offset follows the mouse, a repaint keeps it (no jump to the end while dragging)
        assert!(a.mouse_move(x, y + h / 2 - 200));
        let mid = a.right.offset;
        assert!(mid > 0 && mid < max, "{mid} of {max}");
        a.draw_timeline(&canvas, now());
        assert_eq!(a.right.offset, mid, "a repaint during dragging keeps the position");
        assert!(a.anchor.is_some(), "the anchor follows the drag");
        // above the track: the start
        a.mouse_move(x, -500);
        assert_eq!(a.right.offset, 0);
        // released in the middle: auto-follow stays off, the bar is under the mouse
        a.mouse_move(x, y + h / 2 - 200);
        let (tx, ty, th) = right_thumb(&a);
        assert!(a.end_capture(tx, ty + th / 2));
        assert!(a.drag.is_none() && !a.follow_end);
        assert_eq!(a.right.state, BarState::Hover);
        // grab again, drag far below the track and release there: back at the end and auto-follow on
        let (x, y, _) = right_thumb(&a);
        assert_eq!(a.mouse_down(x, y + 1), MouseDown::Drag);
        a.mouse_move(x, a.height + 300);
        assert_eq!(a.right.offset, max);
        assert!(a.end_capture(a.width / 2, a.height / 2));
        assert!(a.follow_end, "released at the end: auto-follow on again");
        assert_eq!(a.right.state, BarState::Rest, "the mouse is not over the bar");
        // no capture: nothing to end
        assert!(!a.end_capture(0, 0));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn track_click_wheel_and_keys() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-track-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        a.draw_timeline(&canvas, now());
        let max = a.right_metrics().max();
        let page = scrollbar::page(a.right_metrics().viewport, a.dp(KEY_LINE));
        // a click on the track above the thumb: one page up, the repeat goes on while the thumb is below the mouse
        let (x, y, _) = right_thumb(&a);
        let top = a.right_metrics().track_y + 1;
        assert!(y > top + 10);
        assert_eq!(a.mouse_down(x, top), MouseDown::Repeat);
        assert_eq!(a.right.offset, max - page);
        assert!(!a.follow_end);
        let mut steps = 0;
        while a.repeat_step(top) {
            steps += 1;
            assert!(steps < 1000);
        }
        let (ty, _) = scrollbar::thumb(&a.right_metrics(), a.right.offset).unwrap();
        assert!(ty <= top, "repeated until the thumb reached the mouse");
        assert!(a.right.offset < page);
        assert!(a.end_capture(0, 0));
        assert!(!a.follow_end);
        a.key(VK_HOME);
        // the wheel: fine touchpad deltas add up to whole notches (3 lines of 20 px per 120)
        for _ in 0..40 {
            a.wheel(x, -3);
        }
        assert_eq!(a.right.offset, 60);
        a.wheel(x, 120);
        assert_eq!(a.right.offset, 0);
        a.wheel(x, 120);
        assert_eq!(a.right.offset, 0, "not above the start");
        // keys: down a line, a page, End turns auto-follow on, Home goes to the start
        assert!(a.key(VK_DOWN));
        assert_eq!(a.right.offset, a.dp(KEY_LINE));
        assert!(a.key(VK_NEXT));
        assert_eq!(a.right.offset, a.dp(KEY_LINE) + page);
        assert!(a.key(VK_END));
        assert!(a.follow_end && a.right.offset == max);
        assert!(a.key(VK_UP));
        assert!(!a.follow_end && a.right.offset == max - a.dp(KEY_LINE));
        assert!(a.key(VK_PRIOR));
        assert_eq!(a.right.offset, max - a.dp(KEY_LINE) - page);
        assert!(a.key(VK_HOME));
        assert_eq!(a.right.offset, 0);
        assert!(!a.key(VK_LEFT));
        // a wheel down to the very end turns auto-follow on again
        for _ in 0..1000 {
            a.wheel(x, -120);
        }
        assert!(a.follow_end && a.right.offset == max);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn hover_and_leave() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-hover-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.5);
        a.draw_timeline(&canvas, now());
        let (x, y, h) = right_thumb(&a);
        assert!(a.mouse_move(x, y + h / 2), "the bar widens under the mouse");
        assert_eq!(a.right.state, BarState::Hover);
        assert!(!a.mouse_move(x, y + h / 2), "no repaint without a change");
        // 16 logical px area at 150 %: 24 physical px from the edge
        assert!(a.mouse_move(a.width - 25, y + h / 2), "just outside the area: thin again");
        assert_eq!(a.right.state, BarState::Rest);
        assert!(a.mouse_move(a.width - 24, y + h / 2));
        assert!(a.mouse_leave());
        assert_eq!(a.right.state, BarState::Rest);
        // the left list without overflow has no thumb and no hit area
        assert!(a.scrollbar_hit(a.left_width() - 3, 200).is_none());
        // drawn widths by DPI
        assert_eq!(scrollbar::bar_width(BarState::Hover, |v| a.dp(v)), 12);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn window_ctrl_f_type_esc() {
        let mut a = App::new(0, 1.0, &options(None), 0);
        let sess = |p: &str, title: &str| Session { path: PathBuf::from(p), account: 0, title: title.into(), start: 0, end: 0, agents: Vec::new() };
        a.sessions = vec![sess("a.jsonl", "Add a dark mode toggle"), sess("b.jsonl", "Fix the exporter")];
        let visible = |a: &App| a.sessions.iter().filter(|s| search::session_visible(&s.title, &s.path, &a.search.query, &a.search.hits, false)).count();
        // closed: the keys stay with scrolling, typing does nothing
        assert!(!a.search_key(0x46, false, false), "F without Ctrl");
        assert!(!a.search_key(VK_LEFT, false, false) && !a.search_key(VK_ESCAPE, false, false));
        assert!(!a.search_char('x' as u16));
        assert!(a.search_key(0x46, true, false), "Ctrl+F");
        assert!(a.search.open && a.search.query.is_empty());
        for u in "D\u{e1}rk".encode_utf16() {
            assert!(a.search_char(u));
        }
        assert!(!a.search_char(0x06), "the control character of Ctrl+F is not typed");
        assert_eq!((a.search.edit.text.as_str(), a.search.query.as_str()), ("D\u{e1}rk", "dark"));
        assert_eq!(visible(&a), 1);
        assert_eq!(a.search_status().0, i18n::trf(Key::SearchSessions, &["1"]));
        // a surrogate pair typed in two WM_CHAR messages, then Backspace removes the whole character
        assert!(!a.search_char(0xD83D));
        assert!(a.search_char(0xDE00));
        assert_eq!(a.search.edit.text, "D\u{e1}rk\u{1f600}");
        assert!(a.search_key(VK_BACK, false, false));
        assert!(a.search_key(VK_LEFT, false, false), "arrows belong to the field");
        assert_eq!(a.search.edit.caret, 3);
        assert!(a.search_key(VK_ESCAPE, false, false));
        assert!(!a.search.open && a.search.query.is_empty());
        assert_eq!(visible(&a), 2, "Esc shows the whole list again");
        // F3 opens the field again with the last query
        assert!(a.search_key(VK_F3, false, false));
        assert!(a.search.open && a.search.query == "dark");
    }

    #[test]
    fn search_marks_rows_and_jumps() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-search-rows-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        a.draw(&canvas);
        assert!(a.follow_end);
        assert!(a.search_key(0x46, true, false));
        for u in "step 1".encode_utf16() {
            a.search_char(u);
        }
        a.draw(&canvas);
        // "step 1", "step 10" to "step 19", "step 100" to "step 119": 31 rows, the first one is current and in view
        assert_eq!(a.search.rows.len(), 31);
        assert_eq!(a.search.current, Some(0));
        assert!(!a.follow_end);
        let first = a.search.rows[0];
        let top: i32 = a.row_heights[..first].iter().sum();
        assert!(a.right.offset <= top, "the first match is visible");
        assert_eq!(a.search_status().0, i18n::trf(Key::SearchCount, &["1", "31"]));
        a.search_key(VK_F3, false, true);
        assert_eq!(a.search.current, Some(30), "Shift+F3 wraps to the last");
        a.draw(&canvas);
        let last = a.search.rows[30];
        let top: i32 = a.row_heights[..last].iter().sum();
        assert!(a.right.offset <= top && top < a.right.offset + a.right_metrics().viewport);
        a.search_key(VK_RETURN, false, false);
        assert_eq!(a.search.current, Some(0), "Enter goes forward");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn header_hit_and_new_account_shown() {
        let mut a = App::new(0, 1.0, &options(None), 0);
        (a.width, a.height) = (1240, 820);
        let t = 1_796_670_000;
        let mut new = Account::sample("C:\\Users\\J\u{e1}n\\.claude-work", "work");
        new.is_new = true;
        let idle = Account::sample("C:\\Users\\J\u{e1}n\\.claude-old", "old");
        a.accounts = vec![idle, new];
        a.last_activity = vec![None, None];
        // a new account (in config.json, no projects yet) is among the active ones at once, an idle one is not
        let (active, inactive) = a.display_indexes(t);
        assert_eq!((active, inactive), (vec![1], vec![0]));
        let canvas = Canvas::new(a.width, a.height).unwrap();
        a.draw_left(&canvas, t);
        let headers: Vec<(Rect, usize)> = a.hits_left.iter().filter_map(|(o, k)| if let Hit::Header(i) = k { Some((*o, *i)) } else { None }).collect();
        // the idle account in the collapsed list has a header too (the same right-click menu)
        assert_eq!(headers.iter().map(|h| h.1).collect::<Vec<_>>(), [1, 0]);
        let idle_r = headers[1].0;
        assert_eq!(a.header_at(idle_r.x + idle_r.w / 2, idle_r.y + idle_r.h / 2), Some(0));
        let (r, ui) = headers[0];
        assert_eq!(ui, 1);
        assert_eq!(a.header_at(r.x + r.w / 2, r.y + r.h / 2), Some(1));
        assert_eq!(a.header_at(r.x + r.w / 2, a.height - 2), None);
        assert_eq!(a.keyboard_header().map(|(i, _)| i), Some(1));
        // a left click on the header does nothing
        assert!(!a.click(r.x + r.w / 2, r.y + r.h / 2));
        // scrolled so that the first header is partly under the fixed title: the title does not open its menu
        a.height = 200;
        a.left.offset = a.dp(40.0);
        let canvas = Canvas::new(a.width, a.height).unwrap();
        a.draw_left(&canvas, t);
        assert_eq!(a.left.offset, a.dp(40.0), "the list can scroll that far");
        assert_eq!(a.header_at(a.dp(40.0), a.dp(30.0)), None);
        let head_h = a.dp(60.0);
        assert!(a.keyboard_header().is_some_and(|(_, r)| r.y >= head_h));
        assert_eq!(i18n::t(Lang::En, Key::NoSessionsYet), "No sessions yet. Open Claude Code and type /login.");
    }

    use crate::limits::WindowKey;
    use crate::pace::{Outlook, PaceBasis};

    /// A week at `percent`, measured 10 min before `t`, resetting `resets_in` s after it, at 0.75 pp/h in 24 h.
    fn week_pace(percent: f64, t: i64, resets_in: i64, outlook: Outlook) -> WindowPace {
        WindowPace {
            key: WindowKey::SevenDay,
            percent,
            measured_at: t - 600,
            resets_at: t + resets_in,
            per_3h: Some(0.4),
            per_24h: Some(0.75),
            window_average: Some(0.6),
            pace: Some((0.75, PaceBasis::Day)),
            outlook,
            budget: Some((100.0 - percent) / (resets_in as f64 / 3600.0)),
        }
    }

    fn limits_with_week(percent: f64, t: i64, resets_in: i64) -> Limits {
        Limits {
            five_hour: Some(LimitWindow { percent: 23.5, resets_at: Some(t + 600), measured_at: Some(t - 600) }),
            seven_day: Some(LimitWindow { percent, resets_at: Some(t + resets_in), measured_at: Some(t - 600) }),
            models: vec![("Fable".into(), LimitWindow { percent: 0.0, resets_at: Some(t + resets_in), measured_at: Some(t - 600) })],
            ..Default::default()
        }
    }

    #[test]
    fn header_week_line_says_when_the_reset_comes() {
        let t = 1_796_670_000;
        let today = local_time(t);
        let l =
            Limits { seven_day: Some(LimitWindow { percent: 91.7, resets_at: Some(t + 86400 + 7 * 3600), measured_at: Some(t - 780) }), ..Default::default() };
        let (lines, age, _) = limit_caption_in(Lang::En, &l, t, today);
        let reset = i18n::reset_when(Lang::En, local_time(t + 86400 + 7 * 3600 + 30), today);
        assert_eq!(lines, vec![format!("week · resets {reset} (in 1 d 7 h)")]);
        assert_eq!(age, "measured 13 min ago");
        let (sk, sk_age, _) = limit_caption_in(Lang::Sk, &l, t, today);
        let sk_reset = i18n::tf(Lang::Sk, Key::LimitResets, &[&i18n::reset_when(Lang::Sk, local_time(t + 86400 + 7 * 3600 + 30), today)]);
        let sk_in = i18n::tf(Lang::Sk, Key::LimitResetIn, &[&pace::duration(Lang::Sk, 86400 + 7 * 3600)]);
        assert_eq!(sk, vec![format!("{} · {sk_reset} {sk_in}", i18n::t(Lang::Sk, Key::LimitWeek))]);
        assert_eq!(sk_age, i18n::tf(Lang::Sk, Key::LimitMeasured, &["13 min"]));
    }

    #[test]
    fn header_pace_lines_compact_and_full() {
        let t = 1_796_670_000;
        let resets_in = 30 * 3600;
        let reaches = week_pace(88.0, t, resets_in, Outlook::Reaches { at: t + 16 * 3600, before_reset: 14 * 3600 });
        let l = limits_with_week(88.0, t, resets_in);
        // compact: one forecast sentence, orange because it runs out before the reset (the words say so too)
        let c = header_pace_lines(Lang::En, LimitsDetail::Compact, Some(&reaches), &l, t, &local_time);
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(c[0].0.starts_with("reaches 100% on ") && c[0].0.ends_with(", 14 h 00 min before reset"), "{c:?}");
        assert_eq!(c[0].1, Tone::Forecast(IconColor::Orange));
        // full: the forecast with its basis first, then pace, budget and the model week; only the forecast is coloured
        let f = header_pace_lines(Lang::En, LimitsDetail::Full, Some(&reaches), &l, t, &local_time);
        let texts: Vec<&str> = f.iter().map(|(s, _)| s.as_str()).collect();
        // the basis without its number: the pace line right below gives it
        assert!(texts[0].starts_with("forecast: at the pace of the last 24 h reaches 100% on "), "{}", texts[0]);
        assert_eq!(texts[1], "pace: 24 h 0.8 pp/h · 3 h 0.4 pp/h · week average 0.6 pp/h");
        assert_eq!(texts[2], "budget to reset: 0.4 pp/h to use exactly 100%");
        assert_eq!(texts[3], "week Fable 0%");
        assert_eq!(f.iter().map(|(_, k)| *k).collect::<Vec<_>>(), [Tone::Forecast(IconColor::Orange), Tone::Plain, Tone::Plain, Tone::Plain]);
        // Slovak: the same lines from the Slovak texts
        let sk = header_pace_lines(Lang::Sk, LimitsDetail::Full, Some(&reaches), &l, t, &local_time);
        assert_eq!(sk[1].0, i18n::tf(Lang::Sk, Key::PaceLabel, &[&pace::pace_line(Lang::Sk, &reaches)]));
        assert_eq!(sk[0].0, i18n::tf(Lang::Sk, Key::ForecastLabel, &[&pace::forecast_text(Lang::Sk, &reaches, true, &local_time)]));
        assert_eq!(sk[3].0, i18n::tf(Lang::Sk, Key::ModelWeek, &["Fable", "0 %"]));
        assert_eq!(
            header_pace_lines(Lang::Sk, LimitsDetail::Compact, Some(&reaches), &l, t, &local_time)[0].0,
            pace::forecast_text(Lang::Sk, &reaches, false, &local_time)
        );
        // a forecast that lasts keeps the text colour even above 85 % (the colour never contradicts the words); red from 95 %
        let lasts = week_pace(88.0, t, resets_in, Outlook::Lasts { at_reset: 97.0 });
        let c = header_pace_lines(Lang::En, LimitsDetail::Compact, Some(&lasts), &l, t, &local_time);
        assert_eq!(c, vec![("lasts until reset (~97%)".to_string(), Tone::Forecast(IconColor::Green))]);
        let red = week_pace(96.0, t, resets_in, Outlook::Reaches { at: t + 3600, before_reset: 29 * 3600 });
        assert_eq!(header_pace_lines(Lang::En, LimitsDetail::Compact, Some(&red), &l, t, &local_time)[0].1, Tone::Forecast(IconColor::Red));
        // too little data: compact says so, full has the pace line and no forecast line
        let unknown = WindowPace { per_3h: None, per_24h: None, window_average: None, pace: None, ..week_pace(20.0, t, resets_in, Outlook::Unknown) };
        assert_eq!(header_pace_lines(Lang::En, LimitsDetail::Compact, Some(&unknown), &l, t, &local_time)[0].0, "pace not known yet");
        let f = header_pace_lines(Lang::En, LimitsDetail::Full, Some(&unknown), &l, t, &local_time);
        assert_eq!(f.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>()[..2], ["pace not known yet", "budget to reset: 2.7 pp/h to use exactly 100%"]);
        // a week without any history: pace not known; past the reset of the week: nothing about the pace
        assert_eq!(header_pace_lines(Lang::En, LimitsDetail::Compact, None, &l, t, &local_time), vec![("pace not known yet".to_string(), Tone::Plain)]);
        let past = Limits { seven_day: Some(LimitWindow { percent: 88.0, resets_at: Some(t - 10), measured_at: Some(t - 600) }), ..Default::default() };
        let old = week_pace(88.0, t, -10, Outlook::AfterReset);
        assert!(header_pace_lines(Lang::En, LimitsDetail::Compact, Some(&old), &past, t, &local_time).is_empty());
        assert!(header_pace_lines(Lang::En, LimitsDetail::Full, None, &past, t, &local_time).is_empty());
        // a model week past its reset is left out
        let mut gone = l.clone();
        gone.models[0].1.resets_at = Some(t - 1);
        assert!(!header_pace_lines(Lang::En, LimitsDetail::Full, Some(&reaches), &gone, t, &local_time).iter().any(|(s, _)| s.contains("Fable")));
    }

    #[test]
    fn wrap_keeps_units_with_numbers() {
        // 7 px per character
        let m = |s: &str| s.chars().count() as i32 * 7;
        let text = "forecast: at the pace of the last 24 h (0.3 pp/h) reaches 100% on Wed 9 Dec 22:48, 12 min before reset";
        for width in [140, 210, 280, 420] {
            let lines = wrap_text(text, width, &m);
            assert_eq!(lines.join(" "), text, "nothing lost at {width}");
            for l in &lines {
                assert!(m(l) <= width || !l.contains(' '), "{l:?} fits {width}");
                assert!(!l.starts_with("h ") && !l.starts_with("pp/h") && !l.starts_with("min ") && !l.starts_with("% "), "{l:?}");
            }
        }
        let sk = wrap_text("dosiahne 100 % v st", 77, &m);
        assert!(sk.iter().all(|l| !l.starts_with('%')), "{sk:?}");
        // a Slovak date is never split ("9." at the end of a line and "12." on the next)
        for width in [70, 98, 126, 154] {
            let date = wrap_text("v st 9. 12. 19:57, 16 h 03 min", width, &m);
            assert!(date.iter().any(|l| l.contains("9. 12.")), "{width}: {date:?}");
        }
        // day, date and time stay on one line at every width, in both languages (the time never ends up alone)
        let full_sk = "odhad: pri tempe posledn\u{fd}ch 24 h dosiahne 100 % v st 9. 12. 19:57, 16 h 03 min pred resetom";
        let full_en = "forecast: at the pace of the last 24 h reaches 100% on Wed 9 Dec 19:57, 16 h 3 min before reset";
        for (text, group) in [(full_sk, "v st 9. 12. 19:57,"), (full_en, "Wed 9 Dec 19:57,")] {
            for width in (16..=110).map(|c| c * 7) {
                let lines = wrap_text(text, width, &m);
                assert_eq!(lines.join(" "), text, "nothing lost at {width}");
                assert!(lines.iter().any(|l| l.contains(group)), "{width}: {lines:?}");
                assert!(lines.iter().all(|l| !l.starts_with("19:57")), "{width}: {lines:?}");
            }
        }
        // a duration is never split ("17 h" at the end of a line and "19 min" on the next, seen at 1240 px)
        let reaches = "odhad: pri tempe posledn\u{fd}ch 24 h dosiahne 100 % v st 9. 12. 18:41, 17 h 19 min pred resetom";
        for width in (20..=110).map(|c| c * 7) {
            let lines = wrap_text(reaches, width, &m);
            assert_eq!(lines.join(" "), reaches, "nothing lost at {width}");
            assert!(lines.iter().any(|l| l.contains("17 h 19 min")), "{width}: {lines:?}");
        }
        // the estimate in brackets never stands alone on a line ("(~97 %)" under the Slovak "lasts until reset", seen
        // at 760 px)
        let lasts_sk = "odhad: pri tempe posledn\u{fd}ch 24 h vydr\u{17e}\u{ed} do resetu (~97 %)";
        let lasts_en = "forecast: at the pace of the last 24 h lasts until reset (~97%)";
        for text in [lasts_sk, lasts_en] {
            for width in (8..=80).map(|c| c * 7) {
                let lines = wrap_text(text, width, &m);
                assert_eq!(lines.join(" "), text, "nothing lost at {width}");
                assert!(lines.iter().all(|l| !l.starts_with("(~")), "{width}: {lines:?}");
            }
        }
        // the reset in the week line, and a weekday-like word that is not followed by a date wraps as before
        let reset = wrap_text("week · resets Thu 10 Dec 12:00 (in 1 d 18 h)", 140, &m);
        assert!(reset.iter().any(|l| l.contains("Thu 10 Dec 12:00")), "{reset:?}");
        assert_eq!(wrap_text("po resete", 42, &m), vec!["po".to_string(), "resete".to_string()]);
        assert_eq!(wrap_text("", 100, &m), Vec::<String>::new());
        assert_eq!(wrap_text("averyveryverylongword", 20, &m), vec!["averyveryverylongword".to_string()]);
    }

    #[test]
    fn header_grows_with_pace_lines_and_hits_follow_all_scales() {
        let t = 1_796_670_000;
        let resets_in = 30 * 3600;
        for scale in [1.0f32, 1.5, 2.0] {
            let mut heights = Vec::new();
            for detail in [LimitsDetail::Compact, LimitsDetail::Full] {
                let mut a = App::new(0, scale, &options(None), 0);
                (a.width, a.height) = ((1240.0 * scale) as i32, (820.0 * scale) as i32);
                a.config.limits_detail = detail;
                a.config.show_costs = false;
                let mut first = Account::sample(r"C:\Users\J\.claude-work", "work");
                first.is_new = true;
                first.limits = limits_with_week(88.0, t, resets_in);
                let mut second = Account::sample(r"C:\Users\J\.claude-home", "home");
                second.is_new = true;
                a.accounts = vec![first.clone(), second];
                a.last_activity = vec![None, None];
                a.paces.insert(first.id.clone(), vec![week_pace(88.0, t, resets_in, Outlook::Reaches { at: t + 16 * 3600, before_reset: 14 * 3600 })]);
                let canvas = Canvas::new(a.width, a.height).unwrap();
                a.draw_left(&canvas, t);
                let headers: Vec<(Rect, usize)> = a.hits_left.iter().filter_map(|(o, k)| if let Hit::Header(i) = k { Some((*o, *i)) } else { None }).collect();
                assert_eq!(headers.iter().map(|h| h.1).collect::<Vec<_>>(), [0, 1], "scale {scale}");
                let (r0, r1) = (headers[0].0, headers[1].0);
                // the header of the first account reaches down to its last line, the second one starts below it
                let y_end = a.draw_limits_header(&canvas, &first, r0.y + a.dp(6.0), t, local_time(t));
                assert_eq!(r0.y + r0.h, y_end, "scale {scale} {detail:?}: the hit ends where the header ends");
                assert!(r1.y > r0.y + r0.h, "scale {scale}");
                // a right click on the last line (the five-hour line) still opens the menu of this account
                let last_line = y_end - a.dp(24.0) + a.dp(9.0);
                assert_eq!(a.header_at(r0.x + r0.w / 2, last_line), Some(0), "scale {scale} {detail:?}");
                assert_eq!(a.header_at(r0.x + r0.w / 2, r0.y + r0.h + 1), None);
                heights.push(r0.h);
            }
            // full: a forecast over two lines or more, pace, budget and the model week; at least four lines more
            assert!(heights[1] - heights[0] >= 3 * (17.0 * scale).round() as i32, "scale {scale}: {heights:?}");
        }
    }

    #[test]
    fn usage_icon_and_tip_follow_the_settings() {
        let t = now();
        let mut a = App::new(0, 1.0, &options(None), 0);
        (a.home, a.env_config_dir, a.data_dir) = (None, None, None);
        let mut work = Account::sample(r"C:\Users\J\.claude-work", "work");
        work.is_new = true;
        work.limits_key = "work".into();
        let mut home = Account::sample(r"C:\Users\J\.claude-home", "home");
        home.is_new = true;
        let mut api = Account::sample(r"C:\Users\J\.claude-billing", "api");
        api.kind = crate::config::AccountKind::Api;
        a.accounts = vec![work.clone(), home.clone(), api];
        a.last_activity = vec![None, None, None];
        // nothing known: the old tip, the logo
        a.update_tray(t);
        assert_eq!((a.tip.as_str(), a.usage_hicon, a.usage_icon.clone()), ("TrayHawk", 0, None));
        a.paces.insert(work.id.clone(), vec![week_pace(41.2, t, 76 * 3600, Outlook::Lasts { at_reset: 75.0 })]);
        a.paces.insert(home.id.clone(), vec![week_pace(88.0, t, 30 * 3600, Outlook::Reaches { at: t + 16 * 3600, before_reset: 14 * 3600 })]);
        // the logo with the accounts in the tip (one line each, API accounts left out)
        a.update_tray(t);
        assert_eq!(a.usage_hicon, 0);
        let lines: Vec<&str> = a.tip.lines().collect();
        assert_eq!(lines.len(), 2, "{}", a.tip);
        // in the order of the window (equal order: as found); other tests switch the global language, so either one
        let en_or_sk = |line: &str, en: &str, sk: &str| line.starts_with(en) || line.starts_with(sk);
        assert!(en_or_sk(lines[0], "work 41.2% · ", "work 41,2 % · ") && en_or_sk(lines[1], "home 88% · ", "home 88 % · "), "{}", a.tip);
        assert!(lines[1].contains(i18n::t(Lang::En, Key::TipOver85)) || lines[1].contains(i18n::t(Lang::Sk, Key::TipOver85)), "{}", a.tip);
        assert!(a.tip.encode_utf16().count() <= pace::TOOLTIP_MAX);
        // the number: the highest week by default, orange (over 85 % and runs out before the reset)
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 256);
        a.config.tray_icon = TrayIcon::Usage;
        a.update_tray(t);
        assert_eq!(a.usage_icon, Some((Some("88".into()), IconColor::Orange, size)));
        let first = a.usage_hicon;
        assert_ne!(first, 0);
        // nothing changed: the same handle (no new icon every second)
        a.update_tray(t);
        assert_eq!(a.usage_hicon, first);
        // the account from the settings, by its limits key or name in any case
        a.config.tray_usage_account = Some("WORK".into());
        a.update_tray(t);
        assert_eq!(a.usage_icon, Some((Some("41".into()), IconColor::Green, size)));
        assert_ne!(a.usage_hicon, first);
        a.config.tray_usage_account = Some("home".into());
        a.update_tray(t);
        assert_eq!(a.usage_icon.as_ref().map(|k| k.1), Some(IconColor::Orange));
        // a reading just under 2 hours old keeps its colour, older than 2 hours: grey with its number
        a.paces.get_mut(&home.id).unwrap()[0].measured_at = t - 2 * 3600 + 60;
        a.update_tray(t);
        assert_eq!(a.usage_icon.as_ref().map(|k| k.1), Some(IconColor::Orange));
        a.paces.get_mut(&home.id).unwrap()[0].measured_at = t - 2 * 3600 - 60;
        a.update_tray(t);
        assert_eq!(a.usage_icon, Some((Some("88".into()), IconColor::Gray, size)));
        // waiting sessions come first in the tip
        a.tip_waiting = 2;
        a.update_tray(t);
        assert!(a.tip.starts_with("TrayHawk: 2 waiting\n") || a.tip.starts_with(&format!("{}\n", i18n::tf(Lang::Sk, Key::TipWaiting, &["2"]))), "{}", a.tip);
        assert!(a.tip.encode_utf16().count() <= pace::TOOLTIP_MAX);
        // back to the logo: no own icon any more
        a.config.tray_icon = TrayIcon::Logo;
        a.update_tray(t);
        assert_eq!((a.usage_hicon, a.usage_icon.clone()), (0, None));
        assert_eq!(a.tray_hicon(), a.icon);
    }

    #[test]
    fn tip_is_cut_to_what_the_tray_holds() {
        assert_eq!(fit_tip(None, "a\nb"), "a\nb");
        assert_eq!(tip_room(None), pace::TOOLTIP_MAX);
        assert_eq!(tip_room(Some("TrayHawk: 1 waiting")), pace::TOOLTIP_MAX - 20);
        // a third account is left out whole, "…" says more follows
        let (a1, a2) = ("a".repeat(60), "b".repeat(60));
        let t = fit_tip(None, &format!("{a1}\n{a2}\n{}", "c".repeat(40)));
        assert_eq!(t, format!("{a1}\n{a2}\n\u{2026}"));
        // a surrogate pair is never cut in half
        let emoji = "\u{1F600}".repeat(100);
        assert!(!fit_tip(None, &emoji).contains('\u{fffd}'));
    }

    /// The tip of the demo accounts (and longer ones) under "TrayHawk: N waiting": the first line counts before the
    /// cut, so every account line is whole and never ends in the middle of a word.
    #[test]
    fn tip_with_waiting_line_keeps_whole_account_lines() {
        let t = 1_796_670_000;
        let lasts = week_pace(41.2, t, 76 * 3600, Outlook::Lasts { at_reset: 75.0 });
        let reaches = week_pace(88.0, t, 30 * 3600, Outlook::Reaches { at: t + 16 * 3600, before_reset: 14 * 3600 });
        let spent = week_pace(100.0, t, 20 * 3600, Outlook::Spent);
        let names = ["work", "personal", "alice \u{b7} personal (Claude app)", "bob.second-account", "A rather long account name for the tip"];
        let weeks = [&lasts, &reaches, &spent, &reaches, &lasts];
        for lang in [Lang::En, Lang::Sk] {
            for n in 2..=5 {
                for waiting in [None, Some(1usize), Some(12)] {
                    let first = waiting.map(|w| i18n::tf(lang, Key::TipWaiting, &[&w.to_string()]));
                    let list: Vec<(&str, Option<&WindowPace>)> = (0..n).map(|i| (names[i], Some(weeks[i]))).collect();
                    let accounts = pace::tooltip_within(lang, &list, t, &local_time, tip_room(first.as_deref()));
                    let tip = fit_tip(first.clone(), &accounts);
                    assert!(tip.encode_utf16().count() <= pace::TOOLTIP_MAX, "{tip}");
                    let mut lines: Vec<&str> = tip.lines().collect();
                    if let Some(f) = &first {
                        assert_eq!(lines.remove(0), f.as_str());
                    }
                    let last = lines.len() - 1;
                    for (i, line) in lines.iter().enumerate() {
                        let whole = (0..n).any(|k| (0..=2).any(|lv| pace::tooltip_line_at_level(lang, names[k], Some(weeks[k]), t, &local_time, lv) == *line));
                        assert!(whole || (i == last && *line == "\u{2026}"), "{lang:?} {n} {waiting:?}: {line:?} in\n{tip}");
                    }
                }
            }
        }
    }

    #[test]
    fn refresh_runs_once_and_reports() {
        let mut a = App::new(0, 1.0, &options(None), 0);
        (a.home, a.env_config_dir, a.data_dir) = (None, None, None);
        assert_eq!(a.refresh_state(), tray_menu::Refresh::Off);
        assert!(!a.start_refresh(), "nothing set: nothing runs");
        let wait = |a: &mut App| {
            for _ in 0..200 {
                if a.take_refresh() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            false
        };
        // a program that ends at once with 0: the CSV is read again, no error
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        a.config.limits_refresh_command = Some(vec![format!("{system}\\System32\\hostname.exe")]);
        a.csv_mtime = Some(std::time::SystemTime::UNIX_EPOCH);
        assert_eq!(a.refresh_state(), tray_menu::Refresh::Ready);
        let idle = a.compute_signature(1_796_670_000);
        assert!(a.start_refresh());
        assert_eq!(a.refresh_state(), tray_menu::Refresh::Running);
        // the window says that it runs (and redraws for it)
        assert!(a.refreshing());
        assert_ne!(idle, a.compute_signature(1_796_670_000));
        assert_eq!(caption_age(Lang::Sk, "meranie pred 4 min".into(), a.refreshing()), "obnovujem\u{2026}");
        assert_eq!(caption_age(Lang::En, "measured 4 min ago".into(), a.refreshing()), "refreshing\u{2026}");
        assert_eq!(caption_age(Lang::En, "measured 4 min ago".into(), false), "measured 4 min ago");
        assert!(!a.start_refresh(), "a second click while it runs starts nothing");
        assert!(wait(&mut a));
        assert!(!a.refreshing());
        assert_eq!((a.refresh_error.as_deref(), a.refresh_state()), (None, tray_menu::Refresh::Ready));
        assert_eq!(a.csv_mtime, None, "the limits CSV is read again");
        assert!(!a.take_refresh());
        // a program that is not there: the error is kept for the window and named
        a.config.limits_refresh_command = Some(vec!["trayhawk-no-such-program-xyz".into()]);
        assert!(a.start_refresh());
        assert!(wait(&mut a));
        let e = a.refresh_error.clone().unwrap();
        // (other tests switch the global language: the text is one of the two)
        // the cause in the language of the interface, never English inside a Slovak sentence
        let cause = RefreshError::NotFound("trayhawk-no-such-program-xyz".into());
        assert!(
            e == i18n::tf(Lang::En, Key::RefreshFailed, &[&cause.text_in(Lang::En)])
                || e == i18n::tf(Lang::Sk, Key::RefreshFailed, &[&cause.text_in(Lang::Sk)]),
            "{e}"
        );
        // the error line redraws the window
        let with_error = a.compute_signature(1_796_670_000);
        let kept = a.refresh_error.take();
        assert_ne!(with_error, a.compute_signature(1_796_670_000));
        a.refresh_error = kept;
        // the next start clears the old error
        assert!(a.start_refresh() && a.refresh_error.is_none());
        assert!(wait(&mut a));
        // never in the demo
        a.demo = Some(PathBuf::from("C:\\demo"));
        assert_eq!(a.refresh_state(), tray_menu::Refresh::Off);
        assert!(!a.start_refresh());
    }

    #[test]
    fn a_running_session_is_drawn_again_once_a_minute() {
        let mut a = App::new(0, 1.0, &options(None), 0);
        let t = 1_796_670_000;
        a.accounts = vec![Account::sample(r"C:\claude\a", "a"), Account::sample(r"C:\claude\b", "b")];
        let session = |account: usize, start: i64, end: i64| Session {
            path: PathBuf::from(format!(r"C:\claude\{account}\projects\p\s.jsonl")),
            account,
            title: "s".into(),
            start,
            end,
            agents: vec![],
        };
        let mut look = |sessions: Vec<Session>, t: i64| {
            a.last_activity = (0..2).map(|i| sessions.iter().filter(|s| s.account == i).map(|s| s.end).max()).collect();
            a.sessions = sessions;
            a.compute_signature(t)
        };
        let first = look(vec![session(0, t - 120, t), session(1, t - 9000, t - 5000)], t);
        assert_eq!(first, look(vec![session(0, t - 120, t + 7), session(1, t - 9000, t - 5000)], t + 7), "it only wrote something");
        assert_ne!(first, look(vec![session(0, t - 90, t), session(1, t - 9000, t - 5000)], t), "another length in minutes");
        assert_ne!(first, look(vec![session(0, t - 120, t), session(1, t - 9000, t - 4900)], t), "the end of a finished session is shown");
        assert_ne!(first, look(vec![session(0, t - 120, t - 91), session(1, t - 9000, t - 5000)], t), "it finished");
        assert_ne!(first, look(vec![session(0, t - 120, t), session(1, t - 5000, t + 1)], t + 1), "the other account goes on and moves up");
    }

    #[test]
    fn signature_follows_detail_and_pace() {
        let t = 1_796_670_000;
        let mut a = App::new(0, 1.0, &options(None), 0);
        let mut u = Account::sample(r"C:\Users\J\.claude-work", "work");
        u.is_new = true;
        a.accounts = vec![u.clone()];
        let before = a.compute_signature(t);
        a.config.limits_detail = LimitsDetail::Full;
        let full = a.compute_signature(t);
        assert_ne!(before, full);
        a.paces.insert(u.id.clone(), vec![week_pace(41.2, t, 76 * 3600, Outlook::Lasts { at_reset: 75.0 })]);
        let with_pace = a.compute_signature(t);
        assert_ne!(full, with_pace);
        a.paces.get_mut(&u.id).unwrap()[0].outlook = Outlook::Lasts { at_reset: 76.0 };
        assert_ne!(with_pace, a.compute_signature(t));
    }
}
