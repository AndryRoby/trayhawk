// The TrayHawk window (Win32 without crates).
// Left: accounts with their usage limits (5 hours and 7 days) and their sessions of the last 3 days. Right: the live timeline of the selected session.
// Files are checked once per second, drawing happens only on change. The only file written is the own history of the
// limits (<data>\limits\history-<fingerprint>.csv, crate::history), so the pace and forecast survive a restart.
use crate::accounts::{display_order, find_accounts, find_usage_choice, group_accounts, same_account, EmailCache, UsageChoice};
use crate::config::{self, Config, LimitsDetail, Look, ThemeSetting, TrayIcon};
use crate::costs::{self, CostReport, CostWorker, Summary};
use crate::data::*;
use crate::draw::{self, *};
use crate::ffi::*;
use crate::hawk::{self, Art};
use crate::history::{self, OwnHistory};
use crate::hooks::{self, EventLog, Wait};
use crate::i18n::{self, Key, Lang};
use crate::limits::{self, LimitWindow, Limits, StatusFile};
use crate::lists::{self, Level, Run};
use crate::menu_paint::{self, Menu};
use crate::notes::{self, Host, Life, Note, Way};
use crate::pace::{self, History, IconColor, WindowPace};
use crate::reader::{Ask, News, Out, Reader, Visit};
use crate::refresh::{self, RefreshError};
use crate::scrollbar::{self, BarState, Metrics, ScrollState};
use crate::search::{self, EditKey, NameJob, NameReader, Search, SearchWorker};
use crate::setup::{self, messages::Takes};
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
/// The window grows with a list that was just opened (or goes back).
const TIMER_GROW: usize = 6;
const GROW_FRAME_MS: u32 = 15;
const GROW_MS: f32 = 180.0;
/// Registered message that ends TrayHawk as "Quit" in the tray menu does (WM_CLOSE only hides the window): for a tool that
/// installs a new version.
const QUIT_MESSAGE: &str = "TrayHawk.Quit";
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
/// The names of the sessions of the last days were read.
const WM_NAMES: u32 = WM_APP + 6;
/// Steps of the open session came from the reading thread.
const WM_STEPS: u32 = WM_APP + 7;
/// The state of a message to a session changed.
const WM_NOTES: u32 = WM_APP + 8;
/// The quiet line for writing to the selected session.
const NOTE_DP: f32 = 44.0;
/// Opening a session waits this long for its first steps, so the window rarely shows an empty timeline in between.
const FIRST_STEPS_MS: u64 = 30;
/// Memory of all sessions kept for going back to them, with the open one.
const MAX_KEPT_BYTES: usize = 150 * 1024 * 1024;
/// A timeline up to this many rows is measured whole; of a longer one only what is visible, the rest is estimated.
const MEASURE_ALL: usize = 150;
/// Time a drawing spends on searching the steps of the open session; the rest follows with the next drawings.
const SEARCH_SLICE_MS: u128 = 6;
/// So long after a new query or session the first match may still move the timeline.
const SEARCH_JUMP_MS: u128 = 500;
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
static WM_QUIT_TRAYHAWK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Monotonic time in ms for the tray toggle.
fn ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Shows the window (even minimized or hidden) and brings it to the front.
unsafe fn show_window_front(h: HWND) {
    if !crate::ffi::may_show("the window") {
        return;
    }
    ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
    SetForegroundWindow(h);
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f)))
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

/// The large number of an account header and its unit, as tall as the look asks for.
struct Number {
    value: Font,
    unit: Font,
    /// Logical height of the value.
    size: f32,
}

struct Fonts {
    title: Font,
    /// "TrayHawk" on the band of the Classic look and in the Bold one.
    brand: Font,
    text: Font,
    bold: Font,
    small: Font,
    small_bold: Font,
    /// The share on the right of a header in the Calm look.
    share: Font,
    classic: Number,
    big: Number,
    /// For an amount too long for the other two.
    medium: Number,
    icons: Font,
    icons_small: Font,
}

impl Fonts {
    fn new(scale: f32) -> Fonts {
        let p = |v: f32| (v * scale).round() as i32;
        let number = |size: f32| Number { value: Font::display(p(size), FW_BOLD), unit: Font::display(p(size / 2.0), FW_BOLD), size };
        Fonts {
            title: Font::new(p(20.0), FW_SEMIBOLD),
            brand: Font::new(p(20.0), FW_BOLD),
            text: Font::new(p(14.0), FW_NORMAL),
            bold: Font::new(p(14.0), FW_SEMIBOLD),
            small: Font::new(p(12.0), FW_NORMAL),
            small_bold: Font::new(p(12.0), FW_SEMIBOLD),
            share: Font::display(p(24.0), FW_SEMIBOLD),
            classic: number(38.0),
            big: number(46.0),
            medium: number(28.0),
            icons: draw::icon_font(p(16.0), false),
            icons_small: draw::icon_font(p(13.0), false),
        }
    }
}

#[derive(Clone)]
enum Hit {
    Session(PathBuf),
    List(ListButton),
    /// A link opened in the default browser.
    Link(String),
    /// The header of account i (right click or Shift+F10: Open Claude Code, Open folder, Settings…).
    Header(usize),
}

/// A button of a long list in the left panel (mouse, or Tab and Enter).
#[derive(Clone, Debug, PartialEq)]
enum ListButton {
    /// Shows that much of the list: the id of the account section or IDLE_LIST.
    Show(String, Level),
    /// Opens or closes the row "Accounts without sessions".
    Idle,
}

impl ListButton {
    fn list(&self) -> &str {
        match self {
            ListButton::Show(id, _) => id,
            ListButton::Idle => IDLE_LIST,
        }
    }
}

/// A button under a waiting message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoteButton {
    /// Interrupts the session and goes on with the message.
    Now,
    Cancel,
    /// Asks whether the sessions of the account shall take messages while they work.
    TurnOn,
}

impl NoteButton {
    /// The text on it and its key.
    fn texts(self) -> (&'static str, &'static str) {
        match self {
            NoteButton::Now => (i18n::tr(Key::NoteSendNow), "Ctrl+Enter"),
            NoteButton::Cancel => (i18n::tr(Key::NoteCancel), ""),
            NoteButton::TurnOn => (i18n::tr(Key::NoteTurnOn), ""),
        }
    }
}

/// The two buttons in the left header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeadButton {
    Search,
    Settings,
}

/// Height of a session row (logical px).
const ROW_DP: f32 = 50.0;
/// The hawk in the header of the Bold look needs this width of the window (logical px); from there its beak is left of
/// this distance from the right edge, so nothing is written further.
const HAWK_MIN_W: f32 = 1040.0;
const HAWK_ROOM: f32 = 229.0;

/// Key of the list of accounts without sessions (account ids are hexadecimal).
const IDLE_LIST: &str = "idle";

/// The window height on its way to `to`.
struct Grow {
    from: i32,
    to: i32,
    start: std::time::Instant,
}

pub struct Options {
    pub snapshot: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
    /// Test window: drawn at this scale instead of the scale of the screen.
    pub snapshot_scale: Option<f32>,
    pub dark: Option<bool>,
    /// --look: the look instead of the one in the settings.
    pub look: Option<Look>,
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
    /// --dark, --light and --look win over the settings; what Windows itself uses is read at start and when it says that
    /// something changed.
    dark_override: Option<bool>,
    look_override: Option<Look>,
    windows_dark: bool,
    light_taskbar: bool,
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
    usage_icon: Option<IconKey>,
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
    /// The line under the steps: its text (kept per session while another one is open) and whether it has the keyboard.
    note: search::LineEdit,
    note_on: bool,
    drafts: HashMap<PathBuf, search::LineEdit>,
    /// The messages of the selected session, whether a process holds it, and when both were looked up (ms).
    notes: Vec<Note>,
    note_life: Life,
    /// Whether the selected session takes messages while it works (looked up while one waits).
    note_takes: Takes,
    /// Agents of it that work right now, looked up while a message waits, and what is known of their transcripts.
    note_agents: usize,
    note_agents_seen: HashMap<PathBuf, (i64, u64, bool)>,
    notes_at: u64,
    /// The buttons under the waiting messages in the visible part, and the one with the keyboard focus.
    hits_notes: Vec<(Rect, i64, NoteButton)>,
    note_focus: Option<(i64, NoteButton)>,
    /// Where messages are kept (None: nowhere, there is no line), whether some may wait, and the sessions being woken.
    notes_root: Option<PathBuf>,
    notes_wait: bool,
    /// One entry for every thread that follows a session: one that is interrupted has two for a moment.
    waking: Arc<std::sync::Mutex<Vec<PathBuf>>>,
    /// The reading thread of the open session, and what the threads found.
    visit: Option<Visit>,
    steps_out: Out,
    steps_in: std::sync::mpsc::Receiver<(u64, News)>,
    timeline_id: u64,
    /// Sessions left lately with the steps read so far, the last one at the end.
    kept: Vec<Timeline>,
    row_heights: Vec<i32>,
    /// Which heights are measured; the others are estimated from the length of the text.
    row_exact: Vec<bool>,
    /// Average width of a character and height of a line of the step font (0: nothing was drawn yet).
    row_letter: (f32, i32),
    /// Rows whose text matches the search, from `searched` on; whether the first match is still to be shown.
    row_matches: Vec<usize>,
    searched: std::ops::Range<usize>,
    search_first: bool,
    search_since: std::time::Instant,
    /// The number of the current matching row.
    search_seq: Option<u64>,
    /// Where the anchor row was last.
    anchor_index: usize,
    row_heights_key: (i32, u32),
    /// Equal steps in a row drawn as one (lists::merge_runs), for this transcript, version and number of rows.
    row_runs: Vec<Run>,
    row_runs_key: Option<(PathBuf, u64, usize)>,
    /// Rows whose height must be computed again because they joined or left a run.
    row_runs_changed: Vec<usize>,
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
    /// The button in the left header under the mouse; its tooltip shows after TIP_DELAY_MS.
    head_hover: Option<HeadButton>,
    head_tip: bool,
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
    /// How much of each long list shows (by account section id or IDLE_LIST), as long as TrayHawk runs.
    levels: HashMap<String, Level>,
    /// The row "Accounts without sessions" is open.
    idle_open: bool,
    /// Buttons of the lists in drawing order, also those scrolled out of view (for Tab).
    list_buttons: Vec<(Rect, ListButton)>,
    /// The button with the keyboard focus.
    list_focus: Option<ListButton>,
    /// A list was just opened (true) or closed: the window changes its height after the next paint.
    grow_wanted: Option<bool>,
    grow: Option<Grow>,
    /// Window height before it first grew, and the height it grew to (another height: the user changed it since).
    grown: Option<(i32, i32)>,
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
    /// What the sessions of the last ACTIVE_DAYS can be found by (read ahead by a thread), which of them it was asked for,
    /// and those too old for the list.
    names: HashMap<PathBuf, Opening>,
    name_reader: Option<NameReader>,
    names_asked: u64,
    older: Vec<Session>,
    /// Folded titles by session, so typing does not fold them all again.
    title_folds: HashMap<PathBuf, (String, String)>,
    /// What the search shows now.
    found: Found,
    /// Scroll position of the list before the search.
    list_offset: Option<i32>,
    /// The found session a key has chosen: the next drawing scrolls it into view.
    found_shown: Option<usize>,
    redraw_left: bool,
}

/// The sessions a search found: by name first (with the other name that matched), then by their steps, so results that
/// come later never move the ones above them.
#[derive(Default)]
struct Found {
    names: Vec<(Session, Option<String>)>,
    steps: Vec<Session>,
}

impl Found {
    fn len(&self) -> usize {
        self.names.len() + self.steps.len()
    }

    fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.names.iter().map(|(s, _)| &s.path).chain(self.steps.iter().map(|s| &s.path))
    }
}

/// What a drawn usage icon depends on: number, colour, size, look, light taskbar.
type IconKey = (Option<String>, IconColor, i32, Look, bool);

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
        let env_dir = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut scanner = Scanner::default();
        scanner.set_title_pattern(config.title_pattern.as_deref());
        let mut search = Search::default();
        if let Some(q) = &v.search {
            search.open();
            search.edit.insert(q);
            search.set_query();
        }
        let steps = std::sync::mpsc::sync_channel(8);
        let mut app = App {
            hwnd,
            scale,
            theme: Theme::new(false, Look::Calm),
            dark_override: v.dark,
            look_override: v.look,
            windows_dark: !light_theme(),
            light_taskbar: light_taskbar(),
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
            note: search::LineEdit { cap: notes::MAX_NOTE, ..Default::default() },
            note_on: false,
            drafts: HashMap::new(),
            notes: Vec::new(),
            note_life: Life::Unknown,
            note_takes: Takes::default(),
            note_agents: 0,
            note_agents_seen: HashMap::new(),
            notes_at: 0,
            hits_notes: Vec::new(),
            note_focus: None,
            notes_root: match &v.demo {
                Some(d) => Some(d.data.join("messages")),
                None => notes::root(),
            },
            notes_wait: true,
            waking: Arc::default(),
            visit: None,
            steps_out: steps.0,
            steps_in: steps.1,
            timeline_id: 0,
            kept: Vec::new(),
            row_heights: Vec::new(),
            row_exact: Vec::new(),
            row_letter: (0.0, 0),
            row_matches: Vec::new(),
            searched: 0..0,
            search_first: false,
            search_since: std::time::Instant::now(),
            search_seq: None,
            anchor_index: 0,
            row_heights_key: (0, 0),
            row_runs: Vec::new(),
            row_runs_key: None,
            row_runs_changed: Vec::new(),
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
            head_hover: v.settings_hover.then_some(HeadButton::Settings),
            head_tip: v.settings_hover,
            snapshot_settings_hover: v.settings_hover,
            snapshot_header_menu: false,
            snapshot_tray_menu: false,
            snapshot_bar: v.scrollbar,
            snapshot_scroll: v.scroll.map(|p| p.clamp(0, 100)),
            canvas: None,
            hits_left: Vec::new(),
            levels: HashMap::new(),
            idle_open: false,
            list_buttons: Vec::new(),
            list_focus: None,
            grow_wanted: None,
            grow: None,
            grown: None,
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
            names: HashMap::new(),
            name_reader: None,
            names_asked: 0,
            older: Vec::new(),
            title_folds: HashMap::new(),
            found: Found::default(),
            list_offset: None,
            found_shown: None,
            redraw_left: false,
        };
        app.theme = app.wanted_theme();
        app
    }

    // --- Look, light and dark ---

    fn wanted_theme(&self) -> Theme {
        let dark = self.dark_override.unwrap_or(match self.config.theme {
            ThemeSetting::Light => false,
            ThemeSetting::Dark => true,
            ThemeSetting::Auto => self.windows_dark,
        });
        Theme::new(dark, self.look_override.unwrap_or(self.config.look))
    }

    /// Takes over the look and the light or dark mode of the settings; true when something changed. Only colours and
    /// places change, so the next drawing shows it whole: nothing is created again and nothing flickers.
    fn apply_theme(&mut self) -> bool {
        let new = self.wanted_theme();
        if new == self.theme {
            return false;
        }
        self.theme = new;
        if self.hwnd != 0 {
            window_frame(self.hwnd, &new);
        }
        true
    }

    /// Windows says that a setting changed: its light or dark mode, of the apps or of the taskbar.
    fn windows_changed(&mut self) -> bool {
        self.windows_dark = !light_theme();
        self.light_taskbar = light_taskbar();
        self.wheel_lines = wheel_scroll_lines();
        self.apply_theme()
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
        self.update_found();
        // the list comes back where it was once the text is gone
        match (self.search.active(), self.list_offset) {
            (true, None) => {
                self.list_offset = Some(self.left.offset);
                self.left.offset = 0;
            }
            (true, Some(_)) => self.left.offset = 0,
            (false, Some(y)) => {
                self.left.offset = y;
                self.list_offset = None;
            }
            (false, None) => {}
        }
    }

    fn search_open(&mut self) {
        self.list_focus = None;
        self.search.open();
        self.search_changed();
        // sessions that run may have got another name since
        self.ask_names(true);
    }

    fn search_close(&mut self) {
        self.search.close();
        self.search_changed();
    }

    /// The list of sessions changed while searching: search the new list.
    fn search_sessions_changed(&mut self) {
        if self.search.active() && self.sessions.iter().map(|s| &s.path).ne(self.search_paths.iter()) {
            self.search.renew();
            self.search_request();
        }
    }

    /// Results of the worker (WM_SEARCH); true when something changed.
    fn take_search(&mut self) -> bool {
        let changed = match self.search_worker.as_ref().map(|w| w.take()) {
            Some((v, found, done)) if !found.is_empty() || (done && !self.search.done) => self.search.accept(v, found, done),
            _ => false,
        };
        if changed {
            self.update_found();
        }
        changed
    }

    /// Asks for the names of the sessions of the last ACTIVE_DAYS when others are there than the last time (`again`: also
    /// for those that only got longer). Without a window (tests) nothing is read in the background.
    fn ask_names(&mut self, again: bool) {
        let mut h = DefaultHasher::new();
        for r in self.scanner.recent() {
            r.path.hash(&mut h);
        }
        self.scanner.title_pattern().hash(&mut h);
        let key = h.finish();
        if self.hwnd == 0 || (key == self.names_asked && !again) {
            return;
        }
        self.names_asked = key;
        let jobs = self.scanner.recent().iter().map(|r| NameJob { path: r.path.clone(), len: r.len }).collect();
        let hwnd = self.hwnd;
        self.name_reader.get_or_insert_with(|| NameReader::start(hwnd, WM_NAMES)).request(jobs, self.scanner.title_pattern());
    }

    /// Names read by the thread (WM_NAMES); true when the search shows something else now.
    fn take_names(&mut self) -> bool {
        let new = self.name_reader.as_ref().map(|r| r.take()).unwrap_or_default();
        if new.is_empty() {
            return false;
        }
        self.names.extend(new);
        let recent = self.scanner.recent();
        self.names.retain(|p, _| recent.iter().any(|r| &r.path == p));
        self.update_older();
        self.update_found();
        self.search.active()
    }

    /// The sessions between SESSION_DAYS and ACTIVE_DAYS old whose names are known.
    fn update_older(&mut self) {
        self.older = self
            .scanner
            .recent()
            .iter()
            .filter(|r| !r.listed)
            .filter_map(|r| {
                let o = self.names.get(&r.path)?;
                let title = o.title.clone()?;
                Some(Session { path: r.path.clone(), account: r.account, title, start: o.start.unwrap_or(r.end).min(r.end), end: r.end, agents: Vec::new() })
            })
            .collect();
        self.older.sort_by_key(|s| std::cmp::Reverse(s.end));
    }

    /// A session of the list, or an older one the search can show.
    fn session(&self, path: &Path) -> Option<&Session> {
        self.sessions.iter().chain(self.scanner.asides()).chain(&self.older).find(|s| s.path == path)
    }

    /// What the search shows for the words typed now: accounts in the order of the list, in each the sessions at work,
    /// then the newest.
    fn update_found(&mut self) {
        if !self.search.active() {
            self.found = Found::default();
            return;
        }
        let t = now();
        let (active, inactive) = self.sections(t);
        let place: HashMap<usize, usize> = active.iter().chain(&inactive).enumerate().flat_map(|(k, g)| g.iter().map(move |&i| (i, k))).collect();
        let words = &self.search.words;
        let folds = &mut self.title_folds;
        let mut found = Found::default();
        for s in self.sessions.iter().chain(self.scanner.asides()).chain(&self.older) {
            let fold = match folds.get_mut(&s.path) {
                Some(f) if f.0 == s.title => &*f,
                _ => {
                    folds.insert(s.path.clone(), (s.title.clone(), search::fold(&s.title)));
                    &folds[&s.path]
                }
            };
            if search::has_words(&fold.1, words) {
                found.names.push((s.clone(), None));
            } else if let Some(o) = self.names.get(&s.path).and_then(|n| n.others.iter().find(|o| search::has_words(&search::fold(o), words))) {
                found.names.push((s.clone(), Some(search::snippet(o, words))));
            } else if self.search.hits.contains(&s.path) {
                found.steps.push(s.clone());
            }
        }
        let key = |s: &Session| {
            (place.get(&s.account).copied().unwrap_or(usize::MAX), !lists::stays(s.end, t), if lists::stays(s.end, t) { -s.start } else { -s.end })
        };
        found.names.sort_by_key(|(s, _)| key(s));
        found.steps.sort_by_key(key);
        self.found = found;
    }

    /// Opens the session just selected (a test without a window has no files behind its sessions).
    fn load_selected(&mut self) {
        if self.hwnd != 0 {
            self.open_selected();
        }
    }

    /// The session that was open stays in memory with what was read of it; its reading stops.
    fn leave(&mut self) {
        self.visit = None;
        let draft = std::mem::replace(&mut self.note, search::LineEdit { cap: notes::MAX_NOTE, ..Default::default() });
        if let Some(path) = self.selected.clone().filter(|_| !draft.text.is_empty()) {
            self.drafts.insert(path, draft);
        }
        self.note_on = false;
        self.note_focus = None;
        self.notes.clear();
        self.note_life = Life::Unknown;
        (self.note_agents, self.note_agents_seen) = (0, HashMap::new());
        if let Some(tl) = self.timeline.take().filter(|tl| tl.reader.is_some() && !tl.rows.is_empty()) {
            self.kept.push(tl);
            self.drop_kept();
        }
        self.row_heights.clear();
        self.row_exact.clear();
        self.row_runs.clear();
        self.row_runs_key = None;
        self.row_matches.clear();
        self.searched = 0..0;
    }

    // --- Messages to a session ---

    fn note_h(&self) -> i32 {
        if self.notes_root.is_some() && self.selected.is_some() {
            self.dp(NOTE_DP)
        } else {
            0
        }
    }

    fn note_rect(&self) -> Rect {
        let h = self.note_h();
        rect(self.left_width(), self.height - h, self.width - self.left_width(), h)
    }

    /// The messages and the process of the selected session, at most every two seconds (`now`: at once). True on change.
    fn look_up_notes(&mut self, now: bool) -> bool {
        let (Some(root), Some(path)) = (self.notes_root.clone(), self.selected.clone()) else { return false };
        if !now && ms().saturating_sub(self.notes_at) < 2000 {
            return self.put_notes();
        }
        self.notes_at = ms();
        let list = notes::list(&root, &path);
        let waits = list.iter().any(|n| n.state == notes::State::Waiting);
        let (life, takes) = self.reach(&path, waits);
        let agents = if waits { self.agents_at_work(&path) } else { 0 };
        let changed = (&self.notes, self.note_life, self.note_takes, self.note_agents) != (&list, life, takes, agents);
        (self.notes, self.note_life, self.note_takes, self.note_agents) = (list, life, takes, agents);
        let kept: HashSet<i64> = self.notes.iter().map(|n| n.ms).collect();
        let gone = self.timeline.as_mut().is_some_and(|tl| tl.drop_notes(&kept));
        if gone {
            self.align_rows();
        }
        if changed {
            // the lines under the messages are others now
            if let Some(tl) = &self.timeline {
                let rows = tl.rows.iter().zip(&mut self.row_exact);
                rows.filter(|(r, _)| matches!(r.step.kind, StepKind::Note(_))).for_each(|(_, exact)| *exact = false);
            }
        }
        self.put_notes() || changed || gone
    }

    /// How many agents "Send now" would end.
    fn agents_at_work(&mut self, path: &Path) -> usize {
        let Some(s) = self.session(path) else { return 0 };
        if self.demo.is_some() {
            return if s.is_running(now()) { s.agents.len() } else { 0 };
        }
        let Some(u) = self.accounts.get(s.account) else { return 0 };
        match notes::holder(&u.dir, path) {
            notes::Found::Held(h) if h.host == Host::Print => {
                crate::steps::working_agents(path, crate::steps::unix(h.start), now(), &mut self.note_agents_seen)
            }
            _ => 0,
        }
    }

    /// Whether a session runs: it wrote something a moment ago, or, for the open one, its process is at a step that takes
    /// longer.
    fn runs(&self, s: &Session, t: i64) -> bool {
        let at_it = matches!(self.note_life, Life::Runs { host: Host::Print | Host::Fixed, .. } | Life::Runs { busy: true, .. });
        s.is_running(t) || at_it && self.demo.is_none() && self.selected.as_ref() == Some(&s.path)
    }

    /// Who holds a session and, when a message waits for it, whether it takes messages while it works.
    fn reach(&self, path: &Path, waits: bool) -> (Life, Takes) {
        let Some(s) = self.session(path) else { return (Life::Unknown, Takes::No) };
        let Some(u) = self.accounts.get(s.account) else { return (Life::Unknown, Takes::No) };
        if self.demo.is_some() {
            return self.demo_reach(s, u);
        }
        let found = notes::holder(&u.dir, path);
        let takes = match &found {
            notes::Found::Held(h) if waits && h.account_hooks => setup::messages::takes(&u.dir, h.cwd.as_deref()),
            // started so that the hooks of the account do not count: turning them on would not help
            notes::Found::Held(h) if waits => match setup::messages::takes(Path::new(""), h.cwd.as_deref()) {
                Takes::Yes => Takes::Yes,
                _ => Takes::Off,
            },
            _ => Takes::No,
        };
        (found.life(), takes)
    }

    /// The made-up sessions: one is held by a script and takes messages, one is open in a terminal, and the account with the
    /// API key does not take messages yet.
    fn demo_reach(&self, s: &Session, u: &Account) -> (Life, Takes) {
        if !s.is_running(now()) && self.session_wait(s, now()).is_none() {
            return (Life::Gone, Takes::No);
        }
        let (host, takes) = match u.dir.file_name().and_then(|n| n.to_str()) {
            Some("personal") => (Host::Terminal, Takes::Yes),
            Some("api-key") => (Host::Print, Takes::No),
            _ => (Host::Print, Takes::Yes),
        };
        (Life::Runs { host, busy: true, account_hooks: true }, takes)
    }

    /// The demo is alive: its working session reads a message after a while.
    fn demo_notes(&mut self, t: i64) {
        let (Some(root), Some(path)) = (self.notes_root.clone(), self.selected.clone()) else { return };
        let reads = matches!((self.note_life, self.note_takes), (Life::Runs { host: Host::Print, .. }, Takes::Yes) | (Life::Gone, _));
        if self.demo.is_some() && reads && self.notes.iter().any(|n| n.state == notes::State::Waiting && t * 1000 - n.ms > 20_000) {
            notes::read_all(&root, &path, t * 1000);
            self.look_up_notes(true);
        }
    }

    /// Messages take their place among the steps once these are read that far back.
    fn put_notes(&mut self) -> bool {
        let Some(tl) = self.timeline.as_mut() else { return false };
        let oldest = tl.rows.first().map(|r| r.step.time);
        if tl.loading && oldest.is_none() {
            return false;
        }
        let mut rows = Vec::new();
        for n in &self.notes {
            let time = n.ms / 1000;
            if !tl.notes.contains(&n.ms) && (!tl.loading || oldest.is_some_and(|t| t <= time)) {
                rows.push(crate::data::Row::new(Step { time, kind: StepKind::Note(n.ms), icon: icons::PROMPT, text: n.text.clone(), image: None }, None));
            }
        }
        if rows.is_empty() {
            return false;
        }
        for r in rows {
            if let StepKind::Note(ms) = r.step.kind {
                tl.notes.insert(ms);
            }
            tl.merge(crate::reader::Batch { rows: vec![r], ..Default::default() });
        }
        self.align_rows();
        true
    }

    /// The small line under a message, and whether it is a failure.
    fn note_state(&self, number: i64) -> (String, bool) {
        let Some(n) = self.notes.iter().find(|n| n.ms == number) else { return (String::new(), false) };
        let at = |ms: i64| {
            let c = local_time(ms / 1000);
            format!("{}:{:02}", c.h, c.m)
        };
        let file = || self.config.app_messages_file.as_deref().and_then(Path::file_name).map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        match notes::shown_state(n, notes::now_ms()) {
            notes::State::Waiting => match &n.trouble {
                Some(why) => (i18n::trf(Key::NoteTrouble, &[why, self.note_waits()]), true),
                None => (self.note_waits().into(), false),
            },
            notes::State::Taken => {
                let key = match n.way {
                    Way::Hook => Key::NoteWaiting,
                    Way::Wake => Key::NoteWaking,
                    Way::Now => Key::NoteInterrupting,
                };
                (i18n::tr(key).into(), false)
            }
            notes::State::Read(ms) => (i18n::trf(Key::NoteRead, &[&at(ms)]), false),
            notes::State::Filed(ms) => (i18n::trf(Key::NoteFiled, &[&file(), &at(ms)]), false),
            notes::State::Failed(why) if why.is_empty() => (i18n::tr(Key::NoteUnsure).into(), true),
            notes::State::Failed(why) => (i18n::trf(Key::NoteFailed, &[&why]), true),
        }
    }

    /// When a waiting message comes, and why it cannot come at once where that is so.
    fn note_waits(&self) -> &'static str {
        i18n::tr(match (self.note_life, self.note_takes) {
            (Life::Gone, _) => Key::NoteWaking,
            (Life::Unknown, _) => Key::NoteUnknown,
            (Life::Runs { host: Host::App, .. }, _) if self.config.app_messages_file.is_some() => Key::NoteWaiting,
            (Life::Runs { host: Host::Print | Host::Fixed, .. }, Takes::No | Takes::Off) => Key::NoteNoHook,
            (Life::Runs { .. }, Takes::No | Takes::Off) => Key::NoteNoHookOpen,
            (Life::Runs { busy: false, .. }, _) => Key::NoteWaitingIdle,
            (Life::Runs { host, .. }, _) => match host {
                Host::Print => Key::NoteWaiting,
                Host::App => Key::NoteWaitingApp,
                Host::Terminal => Key::NoteWaitingTerminal,
                Host::Other => Key::NoteWaitingOther,
                Host::Fixed => Key::NoteWaitingFixed,
            },
        })
    }

    /// The buttons under a message: only what really works for its session.
    fn note_buttons(&self, number: i64) -> Vec<NoteButton> {
        let waits = self.notes.iter().any(|n| n.ms == number && n.state == notes::State::Waiting);
        let Life::Runs { host, .. } = self.note_life else {
            return if waits && self.note_life == Life::Unknown { vec![NoteButton::Cancel] } else { Vec::new() };
        };
        if !waits {
            return Vec::new();
        }
        let mut v = Vec::new();
        if host == Host::Print {
            v.push(NoteButton::Now);
        }
        v.push(NoteButton::Cancel);
        if self.note_takes == Takes::No && !(host == Host::App && self.config.app_messages_file.is_some()) {
            v.push(NoteButton::TurnOn);
        }
        v
    }

    /// The lines under a message and the height of all of it, buttons too. Without a canvas the width of a text is
    /// estimated.
    fn note_lines(&self, number: i64, width: i32, p: Option<&Canvas>) -> (Vec<String>, bool, i32) {
        let (state, failed) = self.note_state(number);
        let measure = |s: &str| match p {
            Some(p) => p.text_width(&self.fonts.small, s),
            None => (s.chars().count() as f32 * self.row_letter.0 * 0.86) as i32,
        };
        let mut lines = wrap_text(&state, width, &measure);
        if self.note_buttons(number).contains(&NoteButton::Now) {
            let n = self.note_agents;
            let stops = if n == 0 { i18n::tr(Key::NoteNowStops).to_string() } else { i18n::trf(Key::NoteNowStopsMany, &[&n.to_string()]) };
            lines.extend(wrap_text(&stops, width, &measure));
        }
        let buttons = self.note_places(number, width, p).last().map_or(0, |(_, r)| r.y + self.dp(32.0));
        let h = lines.len().max(1) as i32 * self.dp(18.0) + self.dp(2.0) + buttons;
        (lines, failed, h)
    }

    /// The buttons under a message and their places below its lines, in as many rows as they need.
    fn note_places(&self, number: i64, width: i32, p: Option<&Canvas>) -> Vec<(NoteButton, Rect)> {
        let wide = |font: &Font, s: &str| match p {
            Some(p) => p.text_width(font, s),
            None => (s.chars().count() as f32 * self.row_letter.0) as i32,
        };
        let (mut x, mut y) = (0, 0);
        let mut out = Vec::new();
        for b in self.note_buttons(number) {
            let (text, key) = b.texts();
            let w = 2 * self.dp(10.0) + wide(&self.fonts.small_bold, text) + if key.is_empty() { 0 } else { self.dp(8.0) + wide(&self.fonts.small, key) };
            if x > 0 && x + w > width {
                (x, y) = (0, y + self.dp(32.0));
            }
            out.push((b, rect(x, y, w, self.dp(26.0))));
            x += w + self.dp(8.0);
        }
        out
    }

    /// Presses a button under a message.
    fn press_note(&mut self, number: i64, b: NoteButton) {
        match b {
            NoteButton::Now => {
                self.send_now();
            }
            NoteButton::Cancel => {
                if let (Some(root), Some(path)) = (self.notes_root.clone(), self.selected.clone()) {
                    notes::cancel(&root, &path, number);
                    self.look_up_notes(true);
                }
            }
            // asks in a box of its own, outside of this borrow
            NoteButton::TurnOn if self.hwnd != 0 => {
                unsafe { PostMessageW(self.hwnd, WM_NOTES, 1, 0) };
            }
            NoteButton::TurnOn => {}
        }
        self.note_focus = None;
    }

    /// Interrupts the session and goes on with its waiting messages. False: there is none, or the session is not one that
    /// can be interrupted.
    fn send_now(&mut self) -> bool {
        let Some(root) = self.notes_root.clone() else { return false };
        let Some(first) = self.notes.iter().find(|n| n.state == notes::State::Waiting).cloned() else { return false };
        if !matches!(self.note_life, Life::Runs { host: Host::Print, .. }) {
            return false;
        }
        if self.demo.is_some() {
            notes::read_all(&root, &first.transcript, now() * 1000);
            self.look_up_notes(true);
        } else if self.hwnd != 0 {
            self.follow(first.transcript.clone(), move |tell| crate::interrupt::send_now(&root, &first, tell));
        }
        true
    }

    /// Runs what ends or starts a session on a thread of its own; until it is through, nothing else starts that session.
    fn follow(&mut self, transcript: PathBuf, what: impl FnOnce(&dyn Fn()) + Send + 'static) {
        let list = |w: &std::sync::Mutex<Vec<PathBuf>>, f: &dyn Fn(&mut Vec<PathBuf>)| f(&mut w.lock().unwrap_or_else(|e| e.into_inner()));
        list(&self.waking, &|w| w.push(transcript.clone()));
        self.notes_wait = true;
        let (waking, hwnd) = (self.waking.clone(), self.hwnd);
        std::thread::spawn(move || {
            let tell = || {
                unsafe { PostMessageW(hwnd, WM_NOTES, 0, 0) };
            };
            what(&tell);
            list(&waking, &|w| {
                if let Some(i) = w.iter().position(|t| *t == transcript) {
                    w.remove(i);
                }
            });
            tell();
        });
    }

    /// Tab, Enter, Space and Esc while a button under a message has the focus.
    fn note_focus_key(&mut self, vk: usize, shift: bool) -> bool {
        let Some(focus) = self.note_focus else { return false };
        let all = self.all_note_buttons();
        let Some(at) = all.iter().position(|b| *b == focus) else {
            self.note_focus = None;
            return false;
        };
        match vk {
            VK_TAB if shift && at == 0 => (self.note_focus, self.note_on) = (None, true),
            VK_TAB if !shift && at + 1 == all.len() => {
                // on to the buttons of the lists
                self.note_focus = None;
                return self.list_key(vk, shift);
            }
            VK_TAB => self.focus_note(all[if shift { at - 1 } else { at + 1 }]),
            VK_RETURN | VK_SPACE => self.press_note(focus.0, focus.1),
            VK_ESCAPE => self.note_focus = None,
            _ => return false,
        }
        true
    }

    fn all_note_buttons(&self) -> Vec<(i64, NoteButton)> {
        self.notes.iter().flat_map(|n| self.note_buttons(n.ms).into_iter().map(|b| (n.ms, b))).collect()
    }

    /// Gives a button the focus and brings its message into view.
    fn focus_note(&mut self, b: (i64, NoteButton)) {
        self.note_focus = Some(b);
        self.focus_panel = Panel::Right;
        if !self.hits_notes.iter().any(|(_, ms, x)| (*ms, *x) == b) {
            let row = self.timeline.as_ref().and_then(|tl| tl.rows.iter().position(|r| r.step.kind == StepKind::Note(b.0)));
            if let Some(i) = row {
                self.go_to_row(i, self.right_metrics().viewport / 3);
            }
        }
    }

    /// Enter in the line: the message is kept and goes its way; the line stays where it is.
    fn send_note(&mut self) {
        let text = self.note.text.trim().to_string();
        let (Some(root), Some(path)) = (self.notes_root.clone(), self.selected.clone()) else { return };
        let Some(dir) = self.session(&path).and_then(|s| self.accounts.get(s.account)).map(|u| u.dir.clone()) else { return };
        if text.is_empty() {
            return;
        }
        // when it cannot be kept, the text stays in the line
        if notes::send(&root, &dir, &path, &text).is_ok() {
            self.note.clear();
            self.notes_wait = true;
            self.follow_end = true;
            self.look_up_notes(true);
            self.deliver_notes();
            self.look_up_notes(true);
        }
    }

    /// Hands over what no hook will: a finished session is woken, one of the Claude app has its file. Running sessions
    /// take their messages themselves.
    fn deliver_notes(&mut self) {
        let Some(root) = self.notes_root.clone().filter(|_| self.notes_wait && self.demo.is_none() && self.hwnd != 0) else { return };
        let waking = self.waking.clone();
        let open = notes::recover(&root, &|t| waking.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|w| w == t));
        let list = notes::waiting(&root);
        self.notes_wait = open || !list.is_empty();
        for n in list {
            if self.waking.lock().unwrap_or_else(|e| e.into_inner()).contains(&n.transcript) {
                continue;
            }
            if notes::now_ms() - n.ms > notes::TOO_OLD_MS {
                notes::give_up(&root, &n, i18n::tr(Key::NoteTooOld));
                continue;
            }
            match notes::life(&n.config_dir, &n.transcript) {
                Life::Runs { host: Host::App, .. } => {
                    if let Some(file) = &self.config.app_messages_file {
                        let title = self.session(&n.transcript).map(|s| s.title.clone()).unwrap_or_default();
                        notes::to_file(&root, &n, &title, file);
                    }
                }
                Life::Gone => {
                    let (root, home) = (root.clone(), self.home.clone());
                    self.follow(n.transcript.clone(), move |tell| {
                        let path = std::env::var_os("PATH").unwrap_or_default();
                        let exe = notes::find_claude(&path, home.as_deref(), &|p: &Path| p.is_file());
                        notes::wake(&root, &n, home.as_deref(), exe, tell);
                    });
                }
                Life::Runs { .. } | Life::Unknown => {}
            }
        }
    }

    /// Keys while the line has the keyboard.
    fn note_key(&mut self, vk: usize, ctrl: bool) -> bool {
        const VK_A: usize = 0x41;
        const VK_V: usize = 0x56;
        // Ctrl+Enter: what is typed goes at once, or what already waits; where a session cannot be interrupted it is Enter
        if vk == VK_RETURN && ctrl && !self.search.open && self.note_h() > 0 {
            if self.note_on {
                self.send_note();
            }
            return self.send_now() || self.note_on;
        }
        if !self.note_on {
            // Enter goes to the line when nothing else wants it
            if vk == VK_RETURN && !ctrl && !self.search.open && self.list_focus.is_none() && self.note_h() > 0 {
                self.note_on = true;
                return true;
            }
            return false;
        }
        let key = match vk {
            VK_ESCAPE => {
                self.note_on = false;
                return true;
            }
            VK_RETURN => {
                self.send_note();
                return true;
            }
            VK_A if ctrl => {
                self.note.select_all();
                return true;
            }
            VK_V if ctrl => {
                if let Some(s) = clipboard_text(self.hwnd) {
                    self.note.insert(&s.split_whitespace().collect::<Vec<_>>().join(" "));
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
            VK_TAB => {
                self.note_on = false;
                let first = self.all_note_buttons().first().copied();
                first.into_iter().for_each(|b| self.focus_note(b));
                return first.is_some();
            }
            _ => return false,
        };
        self.note.key(key);
        true
    }

    fn draw_note(&self, p: &Canvas) {
        let o = self.note_rect();
        if o.h == 0 {
            return;
        }
        let th = self.theme;
        p.fill(o, th.background);
        let x = o.x + self.dp(28.0);
        let w = o.w - self.dp(56.0);
        p.fill(rect(o.x + self.dp(16.0), o.y, o.w - self.dp(32.0), 1), th.line);
        let line = rect(x, o.y + self.dp(6.0), w, o.h - self.dp(12.0));
        let file = self.config.app_messages_file.as_deref().filter(|_| matches!(self.note_life, Life::Runs { host: Host::App, .. }));
        let hint = match file.and_then(Path::file_name) {
            Some(f) => i18n::trf(Key::NoteHintFile, &[&f.to_string_lossy()]),
            None => i18n::tr(Key::NoteHint).to_string(),
        };
        if self.note_on {
            let radius = self.dp(6.0) as f32;
            p.round_rect(line, radius, th.field);
            p.round_rect_outline(line, radius, self.scale.max(1.0), th.outline);
        }
        self.draw_edit(p, &th, &self.note, self.note_on, &hint, rect(x + self.dp(10.0), line.y, w - self.dp(20.0), line.h));
    }

    /// Lets go of the sessions left longest ago when all together take too much memory.
    fn drop_kept(&mut self) {
        let open = self.timeline.as_ref().map_or(0, |tl| tl.bytes);
        while !self.kept.is_empty() && open + self.kept.iter().map(|tl| tl.bytes).sum::<usize>() > MAX_KEPT_BYTES {
            self.kept.remove(0);
        }
    }

    /// Shows the selected session: what is known of it at once, its newest steps as soon as they are read. The older ones
    /// follow as long as it is open.
    fn open_selected(&mut self) {
        let Some(v) = self.selected.clone() else { return };
        if self.timeline.as_ref().is_some_and(|tl| tl.path == v) {
            return;
        }
        self.leave();
        if let Some(d) = self.drafts.remove(&v) {
            self.note = d;
        }
        let mut tl = match self.kept.iter().position(|tl| tl.path == v) {
            Some(i) => self.kept.remove(i),
            None => {
                self.timeline_id += 1;
                Timeline::with_reader(self.timeline_id, Reader::new(&v), &v)
            }
        };
        (tl.loading, tl.reordered) = (true, true);
        let first = Ask { agents: self.scanner.agent_times(&v), changed: None };
        self.visit = tl.reader.clone().map(|r| Visit::start(tl.id, r, first, self.steps_out.clone(), self.hwnd, WM_STEPS));
        let empty = tl.rows.is_empty();
        self.timeline = Some(tl);
        if empty {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(FIRST_STEPS_MS);
            while self.timeline.as_ref().is_some_and(|tl| tl.rows.is_empty() && tl.loading) {
                let left = until.saturating_duration_since(std::time::Instant::now());
                let Ok((id, news)) = self.steps_in.recv_timeout(left) else { break };
                self.take_news(id, news);
            }
        }
        self.settle();
        self.look_up_notes(true);
    }

    /// Without a window nobody is told about new steps: waits until everything is read.
    fn settle(&mut self) {
        while self.hwnd == 0 && self.visit.is_some() && self.timeline.as_ref().is_some_and(|tl| tl.loading) {
            let Ok((id, news)) = self.steps_in.recv_timeout(std::time::Duration::from_secs(30)) else { break };
            self.take_news(id, news);
        }
    }

    /// Steps from the reading thread (WM_STEPS); true when the open session shows something new. While the thumb of the
    /// timeline is dragged they wait, so the thumb stays under the mouse.
    fn take_steps(&mut self) -> bool {
        if matches!(self.drag, Some((Panel::Right, _))) {
            return false;
        }
        let mut changed = false;
        while let Ok((id, news)) = self.steps_in.try_recv() {
            changed |= self.take_news(id, news);
        }
        changed
    }

    fn take_news(&mut self, id: u64, news: News) -> bool {
        let open = self.timeline.as_ref().is_some_and(|tl| tl.id == id && tl.reader.is_some());
        let Some(tl) = (if open { self.timeline.as_mut() } else { self.kept.iter_mut().find(|tl| tl.id == id) }) else { return false };
        let changed = match news {
            News::Steps(b) => tl.merge(b),
            News::Idle(cut) => {
                tl.cut = cut;
                std::mem::take(&mut tl.loading)
            }
        };
        if !open {
            return false;
        }
        let images = std::mem::take(&mut tl.images_changed);
        self.changed_images.extend(images.iter().map(image_id));
        if changed {
            self.align_rows();
            self.drop_kept();
            self.put_notes();
        }
        changed
    }

    /// Heights, runs and matches follow the rows after the timeline changed: rows added above move them along, new rows are
    /// estimated until they are drawn, and what is read stays in its place.
    fn align_rows(&mut self) {
        let Some(tl) = self.timeline.as_mut() else { return };
        let k = std::mem::take(&mut tl.prepended);
        let reordered = std::mem::take(&mut tl.reordered);
        let n = tl.rows.len();
        if reordered || self.row_heights.len() + k > n {
            self.row_heights.clear();
            self.row_exact.clear();
            self.row_matches.clear();
            self.searched = 0..0;
        } else if k > 0 {
            if !self.row_runs.is_empty() {
                self.row_runs.iter_mut().for_each(|r| r.last += k as u32);
                self.row_runs.splice(0..0, std::iter::repeat_n(Run { count: 1, last: 0 }, k));
            }
            if !self.row_heights.is_empty() {
                self.row_heights.splice(0..0, std::iter::repeat_n(0, k));
                self.row_exact.splice(0..0, std::iter::repeat_n(false, k));
                self.row_exact[k] = false;
            }
            self.row_matches.iter_mut().chain(&mut self.search.rows).for_each(|i| *i += k);
            self.searched = self.searched.start + k..self.searched.end + k;
            self.anchor_index += k;
        }
        self.update_runs();
        if self.row_letter.1 == 0 {
            return;
        }
        for i in std::mem::take(&mut self.row_runs_changed) {
            if i < self.row_heights.len() {
                self.row_heights[i] = self.estimated_height(i);
                self.row_exact[i] = false;
            }
        }
        if k > 0 && k < self.row_heights.len() {
            for i in 0..=k {
                self.row_heights[i] = self.estimated_height(i);
            }
        }
        for i in self.row_heights.len()..n {
            let h = self.estimated_height(i);
            self.row_heights.push(h);
            self.row_exact.push(false);
        }
        self.place();
    }

    /// The scroll position from the anchor row, or the end of the timeline.
    fn place(&mut self) {
        let max = self.right_metrics().max();
        if self.follow_end {
            self.anchor = None;
            self.right.offset = max;
        } else if let Some((id, indent)) = self.anchor {
            let Some(tl) = self.timeline.as_ref() else { return };
            let at = self.anchor_index;
            let found = if tl.rows.get(at).is_some_and(|r| r.seq() == id) { Some(at) } else { tl.rows.iter().position(|r| r.seq() == id) };
            if let Some(i) = found.filter(|&i| i <= self.row_heights.len()) {
                self.anchor_index = i;
                self.right.offset = self.row_heights[..i].iter().sum::<i32>() + indent;
            }
        }
        self.right.offset = self.right.offset.clamp(0, max);
    }

    /// Row i at this distance below the top edge.
    fn go_to_row(&mut self, i: usize, below: i32) {
        self.follow_end = false;
        self.anchor = self.timeline.as_ref().and_then(|tl| tl.rows.get(i)).map(|r| (r.seq(), -below));
        self.anchor_index = i;
    }

    /// Measures the rows in the visible part (all rows of a short timeline). What is measured moves the others, so
    /// until nothing changes.
    fn measure_rows(&mut self, p: &Canvas, text_w: i32) {
        let n = self.row_heights.len();
        // the first drawing of a session measures only what it shows
        let loading = self.timeline.as_ref().is_some_and(|tl| tl.loading);
        let all = (n <= MEASURE_ALL && !loading) || self.snapshot_scroll.is_some();
        for _ in 0..100 {
            self.place();
            let view = self.right_metrics().viewport.max(1);
            let (top, bottom) = (self.right.offset, self.right.offset + view);
            let mut y = 0;
            let mut changed = false;
            for i in 0..n {
                let h = self.row_heights[i];
                if !self.row_exact[i] && (all || y + h >= top) {
                    let new = self.row_height(p, i, text_w);
                    self.row_exact[i] = true;
                    self.row_heights[i] = new;
                    changed |= new != h;
                }
                y += h;
                if y > bottom && !all {
                    break;
                }
            }
            if !changed {
                break;
            }
        }
        self.place();
    }

    /// A row height without drawing: from the length of the text.
    fn estimated_height(&self, i: usize) -> i32 {
        if self.row_runs.get(i).is_some_and(|r| r.count == 0) {
            return 0;
        }
        let row = &self.timeline.as_ref().unwrap().rows[i];
        let (letter, line) = self.row_letter;
        let width = (self.row_heights_key.0 - if row.agent.is_some() { self.dp(28.0) } else { 0 }).max(40);
        let text = &row.step.text;
        let lines = 1 + row.breaks() + (text.len() as f32 * letter) as i32 / width;
        lines * line.max(1).max(if lines == 1 { self.dp(20.0) } else { 0 }) + self.row_extra(i, width, None)
    }

    /// What a row has besides its text: the gap, the heading of an agent and a thumbnail.
    fn row_extra(&self, i: usize, width: i32, p: Option<&Canvas>) -> i32 {
        let tl = self.timeline.as_ref().unwrap();
        let row = &tl.rows[i];
        let agent_header = row.agent.is_some() && (i == 0 || tl.rows[i - 1].agent != row.agent);
        let thumb_extra = row.step.image.as_ref().map(|o| self.thumb_height(o, width) + self.dp(8.0)).unwrap_or(0);
        let state = if let StepKind::Note(number) = row.step.kind { self.note_lines(number, width, p).2 } else { 0 };
        self.dp(10.0) + if agent_header { self.dp(26.0) } else { 0 } + thumb_extra + state
    }

    /// Up and Down while searching: the previous or next found session, scrolled into view.
    fn found_step(&mut self, down: bool) {
        let paths: Vec<PathBuf> = self.found.paths().cloned().collect();
        let Some(last) = paths.len().checked_sub(1) else { return };
        let next = match self.selected.as_ref().and_then(|s| paths.iter().position(|p| p == s)) {
            Some(i) if down => (i + 1).min(last),
            Some(i) => i.saturating_sub(1),
            None if down => 0,
            None => last,
        };
        self.select(paths[next].clone());
        self.load_selected();
        self.found_shown = Some(next);
    }

    /// The found sessions: the name of the account over each group, those found by their steps under a heading of their
    /// own. Returns the y below them.
    fn draw_found(&mut self, p: &Canvas, t: i64, mut y: i32) -> i32 {
        let th = self.theme.side();
        let (pad, width) = self.left_metrics();
        let found = std::mem::take(&mut self.found);
        let words = self.search.words.clone();
        let show = self.found_shown.take();
        let mut at = None;
        let mut n = 0;
        let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
        let mut group = None;
        let label = |app: &App, y: &mut i32, account: usize| {
            if *y > -app.dp(40.0) && *y < app.height {
                let name = app.section_name(account, t).to_string();
                p.text(&app.fonts.small_bold, th.muted, &name, rect(pad, *y + app.dp(6.0), width, app.dp(18.0)), flags);
            }
            *y += app.dp(26.0);
        };
        for (s, other) in &found.names {
            let g = self.section_key(s.account);
            if group != Some(g) {
                group = Some(g);
                label(self, &mut y, s.account);
            }
            if show == Some(n) {
                at = Some(y);
            }
            self.draw_session(p, s, y, t, Some((&words, other.as_deref())));
            y += self.dp(ROW_DP);
            n += 1;
        }
        if !found.steps.is_empty() || !self.search.done {
            y += self.dp(6.0);
            p.fill(rect(pad, y, width, 1), th.line);
            let status = if self.search.done { String::new() } else { i18n::tr(Key::SearchSearching).to_string() };
            let r = rect(pad, y + self.dp(8.0), width, self.dp(18.0));
            p.text(&self.fonts.small_bold, th.accent, i18n::tr(Key::SearchInSteps), r, flags);
            p.text(&self.fonts.small, th.muted, &status, r, DT_RIGHT | DT_SINGLELINE);
            y += self.dp(30.0);
        }
        group = None;
        for s in &found.steps {
            let g = self.section_key(s.account);
            if group != Some(g) {
                group = Some(g);
                label(self, &mut y, s.account);
            }
            if show == Some(n) {
                at = Some(y);
            }
            self.draw_session(p, s, y, t, Some((&[], None)));
            y += self.dp(ROW_DP);
            n += 1;
        }
        if found.len() == 0 && self.search.done {
            let text = i18n::trf(Key::SearchNothing, &[self.search.edit.text.trim(), &ACTIVE_DAYS.to_string(), &SESSION_DAYS.to_string()]);
            y += self.dp(8.0);
            for line in wrap_text(&text, width, &|s: &str| p.text_width(&self.fonts.text, s)) {
                p.text(&self.fonts.text, th.text, &line, rect(pad, y, width, self.dp(20.0)), flags);
                y += self.dp(20.0);
            }
        }
        self.found = found;
        // the session chosen by a key comes into view (the list is then drawn once more at its new place)
        if let Some(top) = at {
            let (head, bottom) = (self.left_head_h() + self.dp(30.0), self.height - self.dp(8.0));
            let by = if top < head { top - head } else { (top + self.dp(ROW_DP) - bottom).max(0) };
            self.left.offset = (self.left.offset + by).max(0);
            self.redraw_left |= by != 0;
        }
        y
    }

    /// The section an account stands in, as one number for its folders.
    fn section_key(&self, account: usize) -> usize {
        let Some(own) = self.accounts.get(account) else { return account };
        self.accounts.iter().position(|u| same_account(u, own)).unwrap_or(account)
    }

    /// Matching rows of the selected timeline: the newest first, a slice of time with every drawing, so a long timeline does
    /// not hold the typing; new and older rows are added as they come. A new query or session jumps to its first match (the
    /// last one after Shift+F3).
    fn update_search_rows(&mut self) {
        if !self.search.active() {
            return;
        }
        self.update_runs();
        let begin = std::time::Instant::now();
        let Some(tl) = self.timeline.as_ref() else { return };
        let n = tl.rows.len();
        let key = (tl.path.clone(), self.search.version);
        if self.search.rows_key.as_ref() != Some(&key) || self.searched.end > n {
            let old = self.search.rows_key.replace(key);
            let key = self.search.rows_key.as_ref();
            if old.as_ref().map(|k| &k.0) != key.map(|k| &k.0) {
                (self.search.current, self.search_seq) = (None, None);
            }
            self.search_first = old.as_ref() != key && self.search.current.is_none();
            self.search_since = begin;
            self.searched = n..n;
            self.row_matches.clear();
        }
        if self.searched.is_empty() {
            self.searched = n..n;
        }
        let matches = |i: usize| search::fold(&tl.rows[i].step.text).contains(&self.search.query);
        self.row_matches.extend((self.searched.end..n).filter(|&i| matches(i)));
        self.searched.end = n;
        let mut older = Vec::new();
        while self.searched.start > 0 && (self.hwnd == 0 || begin.elapsed().as_millis() < SEARCH_SLICE_MS) {
            let from = self.searched.start.saturating_sub(64);
            older.extend((from..self.searched.start).rev().filter(|&i| matches(i)));
            self.searched.start = from;
        }
        self.row_matches.splice(0..0, older.into_iter().rev());
        // rows drawn as part of another one do not count
        let rows = self.row_matches.iter().copied().filter(|&i| self.row_runs.get(i).is_none_or(|r| r.count > 0)).collect();
        self.search.set_rows(rows);
        if self.search.current.is_none() {
            // the rows were put in another order: the current one is found again by its number
            self.search.current = self.search_seq.and_then(|seq| self.search.rows.iter().position(|&i| tl.rows[i].seq() == seq));
        }
        if self.search_first && !self.search.rows.is_empty() {
            self.search_first = false;
            self.search_jump = self.search.step(!self.search_backward);
        } else if self.hwnd != 0 && begin.duration_since(self.search_since).as_millis() > SEARCH_JUMP_MS {
            // a match in a step read later must not take away what is being read by now; F3 goes there
            self.search_first = false;
        }
        if !self.search_first {
            self.search_backward = false;
        }
    }

    /// The search has not seen all loaded steps yet: draw again soon.
    fn search_goes_on(&self) -> bool {
        self.search.active() && self.searched.start > 0 && self.timeline.is_some()
    }

    /// F3 and Shift+F3: the next or previous matching step; without one in this session the next matching session.
    fn search_step(&mut self, forward: bool) {
        self.update_search_rows();
        if !self.search.rows.is_empty() {
            self.search_jump = self.search.step(forward);
            return;
        }
        let found: Vec<PathBuf> = self.found.paths().cloned().collect();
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
            self.found_shown = Some(next);
            self.select(found[next].clone());
            self.load_selected();
            self.update_search_rows();
        }
    }

    /// Keys of the search; true when the key belongs to it (the window redraws).
    fn search_key(&mut self, vk: usize, ctrl: bool, shift: bool) -> bool {
        const VK_A: usize = 0x41;
        const VK_F: usize = 0x46;
        const VK_V: usize = 0x56;
        if ctrl && vk == VK_F {
            // in an open field the text is selected, so typing starts a new search
            if self.search.open {
                self.search.edit.select_all();
                self.list_focus = None;
            } else {
                self.search_open();
            }
            return true;
        }
        if vk == VK_F3 {
            if !self.search.open {
                self.search_open();
            }
            self.search_step(!shift);
            return true;
        }
        if !self.search.open {
            return false;
        }
        let edit = match vk {
            VK_ESCAPE => {
                self.search_close();
                return true;
            }
            VK_UP | VK_DOWN if self.search.active() => {
                self.found_step(vk == VK_DOWN);
                return true;
            }
            VK_A if ctrl => {
                self.search.edit.select_all();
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

    /// A typed character (WM_CHAR, UTF-16 with surrogate pairs); control characters are ignored. Typing opens the field
    /// by itself (a space does not: it presses a button of the list when one has the focus).
    fn search_char(&mut self, unit: u16) -> bool {
        if unit == 0x20 && !self.note_on && (self.list_focus.is_some() || !self.search.open) {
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
        let s: String = char::decode_utf16(units).filter_map(Result::ok).filter(|c| !c.is_control()).collect();
        if s.is_empty() {
            return false;
        }
        if self.note_on {
            return self.note.insert(&s);
        }
        if !self.search.open {
            self.search_open();
        }
        self.list_focus = None;
        if self.search.edit.insert(&s) {
            self.search_changed();
        }
        true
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
                let messages = self.demo.is_none() && setup::messages::has_ours(&u.dir);
                tray_menu::MenuAccount {
                    name: u.name.clone(),
                    dir: u.dir.clone(),
                    on: st.as_ref().is_some_and(setup::SetupStatus::has_ours),
                    partial: matches!(st, Some(setup::SetupStatus::Partial(_))),
                    messages,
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
        // the made-up data of the demo is counted anew each time
        let saved = self.data_dir.as_ref().filter(|d| self.demo.is_none() && d.is_dir()).map(|d| d.join("sums.bin"));
        self.costs.get_or_insert_with(|| CostWorker::start(self.hwnd, WM_COSTS, saved)).set_accounts(&dirs);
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
        self.row_exact.clear();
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
                self.apply_theme();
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
        // sessions know their account by its place in the list: whenever that list was read again, the older ones and
        // what the search shows are made anew in the same step, so none points at another account or at none
        if self.accounts_refreshed == t {
            self.update_older();
            self.update_found();
        }
        self.search_sessions_changed();
        self.ask_names(false);
        if self.search.active() {
            self.update_older();
            self.update_found();
        }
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
            if self.timeline.as_ref().is_none_or(|p| p.path != v) {
                self.open_selected();
            } else if let Some(visit) = &self.visit {
                // the thread reads only what may have changed
                let all = self.scanner.any_change(&v);
                let changed = self.scanner.changed_in(&v);
                if all || !changed.is_empty() {
                    // a session that is no longer in the list: its folders are walked when something may be new there
                    let agents = self.scanner.agent_times(&v).or_else(|| (!all).then(Vec::new));
                    visit.ask(Ask { agents, changed: (!all).then_some(changed) });
                    if self.hwnd == 0 {
                        self.timeline.as_mut().unwrap().loading = true;
                        self.settle();
                    }
                }
            }
            self.take_steps();
            self.look_up_notes(false);
            self.demo_notes(t);
        }
        self.deliver_notes();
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
            self.leave();
            self.selected = Some(path);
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
        // while the user writes to a session, a new one does not take its place
        if let Some(v) = u.select.filter(|_| !self.note_on && self.note.text.is_empty()) {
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

    /// One choice for each subscription (crate::accounts::usage_choices): the tray tip, the usage icon and the settings.
    fn usage_choices(&self) -> Vec<UsageChoice> {
        crate::accounts::usage_choices(&self.accounts, &|u| self.week_of(u).is_some(), self.config.account_order == config::AccountOrder::Manual)
    }

    /// The newest reading of the week among the folders of a subscription.
    fn week_of_choice(&self, c: &UsageChoice) -> Option<&WindowPace> {
        c.members.iter().filter_map(|&i| self.week_of(&self.accounts[i])).reduce(|a, b| if b.measured_at > a.measured_at { b } else { a })
    }

    /// What the usage icon shows (number, colour and size), None with the logo: the week of `tray_usage_account`, or
    /// the highest week.
    fn wanted_usage_icon(&self, t: i64, size: i32) -> Option<(Option<String>, IconColor, i32, Option<f64>)> {
        if self.config.tray_icon != TrayIcon::Usage {
            return None;
        }
        let choices = self.usage_choices();
        let chosen = self.config.tray_usage_account.as_deref().and_then(|s| find_usage_choice(&choices, s));
        let week = chosen
            .or_else(|| pace::highest_week(choices.iter().map(|c| pace::icon_percent(self.week_of_choice(c), t))))
            .and_then(|i| self.week_of_choice(&choices[i]));
        let percent = pace::icon_percent(week, t);
        Some((crate::tray_icon::icon_text(percent), pace::icon_color(week, t), size, percent))
    }

    /// The tray tip: every subscription account with its week, pace and forecast when any is known (crate::pace::tooltip),
    /// otherwise "TrayHawk"; waiting sessions first ("TrayHawk: 2 waiting"). At most pace::TOOLTIP_MAX characters.
    fn tray_tip(&self, t: i64) -> String {
        let choices = self.usage_choices();
        let weeks: Vec<(&str, Option<&WindowPace>)> = choices.iter().map(|c| (c.label.as_str(), self.week_of_choice(c))).collect();
        let waiting = (self.tip_waiting > 0).then(|| tip_text(self.tip_waiting));
        if weeks.iter().all(|(_, w)| w.is_none()) {
            return tip_text(self.tip_waiting);
        }
        let max = tip_room(waiting.as_deref());
        fit_tip(waiting, &pace::tooltip_within(i18n::lang(), &weeks, t, &local_time, max))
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
        let (look, light) = (self.theme.look, self.light_taskbar);
        let key = want.as_ref().map(|(n, c, s, _)| (n.clone(), *c, *s, look, light));
        let mut flags = 0;
        let mut old = 0;
        if key != self.usage_icon {
            old = self.usage_hicon;
            self.usage_hicon = match &want {
                Some((_, color, size, percent)) => {
                    let paint = crate::tray_icon::paint(*color, look, light);
                    crate::tray_icon::icon_handle(&crate::tray_icon::icon_pixels(*size, *percent, paint), *size)
                }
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
    fn legend_account(&self, t: i64) -> Option<String> {
        let (active, _) = self.sections(t);
        active.iter().map(|g| self.section_account(g)).find(|u| !u.is_api() && u.limits.seven_day.as_ref().is_some_and(|w| !w.is_expired(t))).map(|u| u.id)
    }

    /// The account sections as drawn: folders of the same subscription are one section. A section is on top when one of
    /// its folders is active; the others stand behind the row "Accounts without sessions".
    fn sections(&self, t: i64) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
        let (active, inactive) = self.display_indexes(t);
        let on_top: HashSet<usize> = active.iter().copied().collect();
        group_accounts(&self.accounts, active.into_iter().chain(inactive)).into_iter().partition(|g| g.iter().any(|i| on_top.contains(i)))
    }

    /// The account a section shows: name and folder of its first folder, limits of the one with the newest reading.
    fn section_account(&self, g: &[usize]) -> Account {
        let mut u = self.accounts[g[0]].clone();
        let read = |i: usize| self.accounts[i].limits.measured_at();
        let newest = g.iter().copied().reduce(|a, b| if read(b) > read(a) { b } else { a }).unwrap_or(g[0]);
        if newest != g[0] {
            u.id = self.accounts[newest].id.clone();
            u.limits = self.accounts[newest].limits.clone();
        }
        u
    }

    /// The name of the section a session stands in.
    fn section_name(&self, account: usize, t: i64) -> &str {
        let (active, inactive) = self.sections(t);
        let first = active.iter().chain(&inactive).find(|g| g.contains(&account)).map(|g| g[0]).unwrap_or(account);
        self.accounts.get(first).map_or("", |u| &u.name)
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

    /// Indexes of the accounts: active ones on top (a session in the list, or a signed-in subscription with one within 7
    /// days, so that its limits stay in view), the idle ones behind one row at the bottom.
    /// Automatic order: by the order setting, then by last activity. Manual order (dragged in the settings): by the
    /// order setting only, the idle ones too.
    pub(crate) fn display_indexes(&self, t: i64) -> (Vec<usize>, Vec<usize>) {
        let manual = self.config.account_order == crate::config::AccountOrder::Manual;
        let mut active: Vec<usize> = (0..self.accounts.len())
            .filter(|&i| {
                let u = &self.accounts[i];
                let days = if !u.is_api() && (u.signed_in || !u.limits.is_empty()) { ACTIVE_DAYS } else { SESSION_DAYS };
                u.is_new
                    || self.last_activity.get(i).copied().flatten().is_some_and(|p| t - p <= days * 86400)
                    // a session without a prompt that runs right now is in the list too
                    || self.sessions.iter().any(|s| s.account == i)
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
        (self.theme.look, self.theme.dark).hash(&mut h);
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
            let running = self.runs(sess, t);
            let lasts = if running { t - sess.start } else { sess.duration(t) };
            ((!running).then_some(sess.end), lasts / 60, sess.agents.len()).hash(&mut h);
            self.session_wait(sess, t).map(|(w, since_ms)| (w, since_ms, (t - since_ms / 1000) / 60)).hash(&mut h);
        }
        // the activity of the shown accounts is only their order
        let (active, inactive) = self.display_indexes(t);
        active.hash(&mut h);
        inactive.iter().for_each(|&i| (i, self.last_activity.get(i)).hash(&mut h));
        self.selected.hash(&mut h);
        self.timeline.as_ref().map(|p| (p.version, p.rows.len(), p.loading)).hash(&mut h);
        self.costs_version.hash(&mut h);
        self.notes.iter().for_each(|n| (n.ms, notes::shown_state(n, notes::now_ms()), n.way, &n.trouble).hash(&mut h));
        (self.note_life, self.note_takes, self.note_agents).hash(&mut h);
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
        let th = if edge < self.width { self.theme.side() } else { self.theme };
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
        let th = self.theme.side();
        let lw = self.left_width();
        let h = self.height;
        p.fill(rect(0, 0, lw, h), th.panel);
        let pad = self.dp(16.0);
        let head_h = self.left_head_h();
        let searching = self.search.active();
        let width = lw - 2 * pad;
        let today = local_time(t);
        self.hits_left.clear();
        self.list_buttons.clear();

        let mut y = head_h + self.dp(4.0) - self.left.offset;
        if let Some(e) = &self.config_error {
            // settings could not be read: defaults apply, the error stays visible on top of the list
            y = self.draw_problem(p, &i18n::trf(Key::ConfigError, &[e]), y);
        }
        if let Some(e) = &self.refresh_error {
            // "Refresh limits now" failed: the error stays on top until the next refresh
            y = self.draw_problem(p, e, y);
        }
        if self.accounts.is_empty() {
            // the right side explains where TrayHawk looks
            let r = rect(pad, y + self.dp(8.0), width, self.dp(18.0));
            p.text(&self.fonts.small, th.muted, i18n::tr(Key::MenuNoAccounts), r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            y += self.dp(30.0);
        }
        y = if searching { self.draw_found(p, t, y) } else { self.draw_sections(p, t, today, y) };
        // the focused button changed its meaning or went away: the first one of the same list takes over
        if let Some(f) = self.list_focus.clone().filter(|f| !self.list_buttons.iter().any(|(_, b)| b == f)) {
            self.list_focus = self.list_buttons.iter().map(|(_, b)| b).find(|b| b.list() == f.list()).cloned();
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
        let moved = self.left.offset != before || std::mem::take(&mut self.redraw_left);
        self.draw_scrollbar(p, &self.left, lw - 1);
        self.draw_left_head(p, head_h, max > 0);
        // between the two yellow parts of the light Bold look a darker yellow
        p.fill(rect(lw - 1, 0, 1, h), self.theme.line);
        if self.theme.bold() {
            p.fill(rect(lw - 1, 0, 1, self.right_head_h()), if self.theme.dark { th.line } else { th.hover });
        }
        moved
    }

    /// Height of the left header; the search field, when it is open, stands under the title.
    fn left_head_h(&self) -> i32 {
        self.dp(60.0) + if self.search.open { self.dp(44.0) } else { 0 }
    }

    /// An error on top of the list: a sign and the whole text (wrapped, it names the cause). Returns the y below it.
    fn draw_problem(&self, p: &Canvas, text: &str, y: i32) -> i32 {
        let c = self.theme.side().error;
        let (pad, width) = self.left_metrics();
        let x = pad + self.dp(20.0);
        let lines = wrap_text(text, width - self.dp(20.0), &|s: &str| p.text_width(&self.fonts.small_bold, s));
        p.text(&self.fonts.icons_small, c, &self.glyph(icons::ERROR), rect(pad, y + self.dp(7.0), self.dp(18.0), self.dp(18.0)), DT_LEFT | DT_SINGLELINE);
        for (i, line) in lines.iter().enumerate() {
            let r = rect(x, y + self.dp(6.0) + i as i32 * self.dp(17.0), width - self.dp(20.0), self.dp(18.0));
            p.text(&self.fonts.small_bold, c, line, r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
        y + self.dp(9.0) + lines.len().max(1) as i32 * self.dp(17.0)
    }

    /// The header over the scrolled list: the name, the hawk of the look, the search field and the two buttons.
    fn draw_left_head(&self, p: &Canvas, head_h: i32, scrolls: bool) {
        let th = self.theme.side();
        let lw = self.left_width();
        let title_h = self.dp(60.0);
        p.fill(rect(0, 0, lw - 1, head_h), th.panel);
        match self.theme.look {
            Look::Calm => {
                let sign = rect(self.dp(14.0), self.dp(15.0), self.dp(30.0), self.dp(30.0));
                p.round_rect(sign, self.dp(8.0) as f32, YELLOW);
                if let Some(m) = hawk::mask(Art::Sign, self.scale) {
                    p.mask(&m, sign.x, sign.y, INK, sign);
                }
                p.text_mid(&self.fonts.title, th.text, APP_NAME, self.dp(54.0), self.dp(30.0), false);
            }
            Look::Classic => {
                let band = rect(0, 0, lw, title_h);
                p.fill(band, YELLOW);
                if let Some(m) = hawk::mask(Art::Classic, self.scale) {
                    p.mask(&m, lw - m.w, 0, INK, band);
                }
                p.text_mid(&self.fonts.brand, INK, APP_NAME, self.dp(16.0), self.dp(30.0), false);
            }
            Look::Bold => {
                p.text_mid(&self.fonts.brand, th.number, APP_NAME, self.dp(16.0), self.dp(30.0), false);
            }
        }
        if self.search.open {
            let (pad, width) = self.left_metrics();
            self.draw_search_field(p, rect(pad, self.dp(64.0), width, self.dp(32.0)));
        }
        // the yellow band ends by itself; elsewhere a line says that the list goes on under the header
        if scrolls && (self.theme.look == Look::Calm || self.left.offset > 0) && (self.search.open || self.theme.look != Look::Classic) {
            p.fill(rect(0, head_h - 1, lw - 1, 1), th.line);
        }
        // last: the tooltip lies over the search field and the dividing line
        self.draw_head_buttons(p);
    }

    /// The accounts with their limits and sessions, then the accounts without sessions. Returns the y below them.
    fn draw_sections(&mut self, p: &Canvas, t: i64, today: LocalTime, mut y: i32) -> i32 {
        let th = self.theme.side();
        let (pad, width) = self.left_metrics();
        let (lw, head_h) = (self.left_width(), self.left_head_h());
        let (active, inactive) = self.sections(t);
        // between two accounts: the large number of the other looks brings its own space
        let gap = if self.theme.look == Look::Calm { self.dp(14.0) } else { self.dp(3.0) };
        for g in &active {
            let ui = g[0];
            let list = self.accounts[ui].id.clone();
            let u = self.section_account(g);
            // account header
            let ry = y + self.dp(10.0);
            // subscription: what this month would cost through the API, under the limits
            let cost = self.account_cost_line(&u).then(|| {
                let lang = i18n::lang();
                match self.section_month(g) {
                    Some(month) => {
                        let text = i18n::tf(lang, Key::ApiEquivalent, &[&i18n::tf(lang, Key::Usd, &[&costs::month_amount_in(lang, &month)])]);
                        costs::with_unpriced_in(lang, text, &month)
                    }
                    _ => i18n::trf(Key::ApiEquivalent, &[i18n::tr(Key::CostsCounting)]),
                }
            });
            y = if u.is_api() { self.draw_api_header(p, &u, ry) } else { self.draw_limits_header(p, &u, ry, t, today, cost) };
            // the whole header answers a right click with the account menu; only the part below the fixed title and
            // search field, which are drawn over the scrolled list
            let top = (ry - self.dp(6.0)).max(head_h);
            if y > top {
                self.hits_left.push((rect(0, top, lw - 1, y - top), Hit::Header(ui)));
            }
            // sessions of the account
            let mut sessions: Vec<Session> = self.sessions.iter().filter(|r| g.contains(&r.account)).cloned().collect();
            if sessions.is_empty() {
                p.text(
                    &self.fonts.small,
                    th.faint,
                    &if u.is_new { i18n::tr(Key::NoSessionsYet).to_string() } else { i18n::trf(Key::NoSessionsDays, &[&SESSION_DAYS.to_string()]) },
                    rect(pad + self.dp(22.0), y, width, self.dp(20.0)),
                    DT_LEFT | DT_SINGLELINE,
                );
                y += self.dp(26.0);
            }
            // the ones at work first and always all of them (newest start first, so they do not change places while they
            // write), then the others: 5, 10 or all
            sessions.sort_by_key(|s| {
                let on = lists::stays(s.end, t);
                (!on, if on { -s.start } else { 0 })
            });
            let on = sessions.iter().filter(|s| lists::stays(s.end, t)).count();
            let count = sessions.len() - on;
            let level = self.levels.get(&list).copied().unwrap_or_default();
            let visible = on + lists::shown(count, level);
            for (ri, sess) in sessions.iter().enumerate() {
                if ri >= visible && self.selected.as_ref() != Some(&sess.path) {
                    continue;
                }
                self.draw_session(p, sess, y, t, None);
                y += self.dp(ROW_DP);
            }
            y = self.draw_list_buttons(p, &list, count, level, y, head_h);
            y += gap;
        }
        if !inactive.is_empty() {
            if self.theme.look != Look::Calm {
                y += self.dp(8.0);
            }
            p.fill(rect(pad, y, width, 1), th.line);
            y += self.dp(10.0);
            // one row for all of them; a click (or Tab and Enter) opens the list
            let text = i18n::trf(Key::IdleAccounts, &[&inactive.len().to_string()]);
            let glyph = if self.idle_open { icons::COLLAPSE } else { icons::EXPAND };
            self.list_button(p, ListButton::Idle, glyph, &text, pad, y, head_h);
            y += self.dp(30.0);
            let level = self.levels.get(IDLE_LIST).copied().unwrap_or_default();
            let count = if self.idle_open { inactive.len() } else { 0 };
            for g in inactive.iter().take(lists::shown(count, level)) {
                let ui = g[0];
                let u = &self.accounts[ui];
                let last_seen = g
                    .iter()
                    .filter_map(|&i| self.last_activity.get(i).copied().flatten())
                    .max()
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
            y = self.draw_list_buttons(p, IDLE_LIST, count, level, y, head_h);
        }
        y
    }

    /// The sign in front of a session: a dot. In the Bold look, where yellow and ink take the colour away, the shape
    /// tells the state: a square waits (hollow: for your reply), a dot runs, a ring is done.
    fn state_dot(&self, p: &Canvas, th: &Theme, state: RowState, cx: i32, cy: i32) {
        let c = match state {
            RowState::Approval => th.warn,
            RowState::Reply => th.reply,
            RowState::Running => th.ok,
            RowState::Done => th.dot,
        };
        let k = self.dp(10.0);
        let o = rect(cx - k / 2, cy - k / 2, k, k);
        let stroke = 1.5 * self.scale;
        match state {
            RowState::Approval if th.bold() => p.round_rect(o, self.dp(2.0) as f32, c),
            RowState::Reply if th.bold() => p.round_rect_outline(o, self.dp(2.0) as f32, stroke, c),
            RowState::Done if th.bold() && !th.dark => p.round_rect_outline(o, k as f32 / 2.0, stroke, c),
            _ => p.round_rect(o, k as f32 / 2.0, c),
        }
    }

    /// One session row at y; `found`: the words of a search to mark, and the other name of the session they were found in.
    fn draw_session(&mut self, p: &Canvas, sess: &Session, y: i32, t: i64, found: Option<(&[String], Option<&str>)>) {
        let rh = self.dp(ROW_DP);
        let head_h = self.left_head_h();
        // rows scrolled away cost nothing (a search can list hundreds)
        if y + rh <= head_h || y >= self.height {
            return;
        }
        let th = self.theme.side();
        let lw = self.left_width();
        let (pad, width) = self.left_metrics();
        let (today, yesterday) = (local_time(t), local_time(t - 86400));
        let o = rect(self.dp(8.0), y, lw - self.dp(16.0), rh - self.dp(2.0));
        if self.selected.as_ref() == Some(&sess.path) {
            p.round_rect(o, self.dp(6.0) as f32, th.hover);
            let mark_w = self.dp(if self.theme.look == Look::Calm { 3.0 } else { 4.0 });
            p.round_rect(rect(o.x, o.y + self.dp(12.0), mark_w, self.dp(24.0)), self.dp(1.5) as f32, th.mark);
        }
        let running = self.runs(sess, t);
        let lasts = if running { t - sess.start } else { sess.duration(t) };
        let wait = self.session_wait(sess, t);
        let state = row_state(running, wait.map(|w| w.0));
        self.state_dot(p, &th, state, pad + self.dp(8.5), y + self.dp(16.0));
        let x = pad + self.dp(22.0);
        let title_w = width - self.dp(22.0);
        let font = if state != RowState::Done { &self.fonts.bold } else { &self.fonts.text };
        if let Some((words, _)) = found {
            self.mark_words(p, font, &sess.title, words, rect(x, y + self.dp(6.0), title_w, self.dp(20.0)));
        }
        p.text(font, th.text, &sess.title, rect(x, y + self.dp(6.0), title_w, self.dp(20.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        let waits = wait_text(wait, t);
        let mut info = if let Some(text) = &waits {
            text.clone()
        } else if running {
            i18n::trf(Key::RunningSince, &[&when(local_time(sess.start), today, yesterday), &duration(lasts)])
        } else {
            let k = local_time(sess.end);
            i18n::trf(Key::TimeRange, &[&when(local_time(sess.start), today, yesterday), &format!("{}:{:02}", k.h, k.m), &duration(lasts)])
        };
        if !sess.agents.is_empty() {
            info += &format!(" · {}", agent_count(sess.agents.len()));
        }
        // tokens and price on the right of the info line; the info gives way (ellipsis) when both do not fit
        let mut info_w = title_w;
        if let Some(c) = self.session_costs(sess).filter(|c| c.requests > 0) {
            let s = costs::session_caption(c);
            let cw = p.text_width(&self.fonts.small, &s).min(info_w / 2);
            p.text(&self.fonts.small, th.muted, &s, rect(x + info_w - cw, y + self.dp(27.0), cw, self.dp(18.0)), DT_RIGHT | DT_SINGLELINE | DT_END_ELLIPSIS);
            info_w -= cw + self.dp(10.0);
        }
        let line = rect(x, y + self.dp(27.0), info_w, self.dp(18.0));
        let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
        if let (Some((words, Some(other))), true) = (found, waits.is_none()) {
            // found in the other name of the session: that name instead of the times
            self.mark_words(p, &self.fonts.small, other, words, line);
            p.text(&self.fonts.small, th.muted, other, line, flags);
        } else if waits.is_some() && self.theme.look != Look::Calm {
            // nobody may overlook a session that waits: a filled label (hollow in the Bold look when it waits for a reply)
            let w = (p.text_width(&self.fonts.small_bold, &info) + self.dp(14.0)).min(info_w);
            let label = rect(x, y + self.dp(26.5), w, self.dp(19.0));
            let (reply, radius) = (state == RowState::Reply, self.dp(5.0) as f32);
            let on = match (th.bold(), th.dark) {
                (false, false) => 0xFF_FF_FF,
                (true, false) => YELLOW,
                (_, true) => INK,
            };
            let ink = if reply && th.bold() {
                p.round_rect_outline(label, radius, 1.5 * self.scale, th.reply);
                th.reply
            } else {
                p.round_rect(label, radius, if reply { th.reply } else { th.warn });
                on
            };
            p.text(&self.fonts.small_bold, ink, &info, rect(x + self.dp(7.0), line.y, w - self.dp(12.0), line.h), flags);
        } else {
            let c = match state {
                RowState::Approval => th.warn,
                RowState::Reply => th.reply,
                RowState::Running => th.ok,
                RowState::Done => th.muted,
            };
            let bold = th.bold() && state != RowState::Done && p.text_width(&self.fonts.small_bold, &info) <= info_w;
            p.text(if bold { &self.fonts.small_bold } else { &self.fonts.small }, c, &info, line, flags);
        }
        // a click only on the part below the fixed header
        let top = o.y.max(head_h);
        if o.y + o.h > top {
            self.hits_left.push((rect(o.x, top, o.w, o.y + o.h - top), Hit::Session(sess.path.clone())));
        }
    }

    /// A light background behind the parts of `text` that a search found (the part cut off by the ellipsis stays plain).
    fn mark_words(&self, p: &Canvas, font: &Font, text: &str, words: &[String], r: Rect) {
        let c = self.theme.side().found;
        let end = r.x + r.w - if p.text_width(font, text) > r.w { self.dp(12.0) } else { 0 };
        for (a, b) in search::found_ranges(text, words) {
            let x0 = r.x + p.text_width(font, &text[..a]);
            let x1 = (r.x + p.text_width(font, &text[..b])).min(end);
            if x1 > x0 {
                p.round_rect(rect(x0 - 1, r.y, x1 - x0 + 2, r.h), self.dp(3.0) as f32, c);
            }
        }
    }

    /// This month's costs of all folders of a section; None while they are counted.
    fn section_month(&self, g: &[usize]) -> Option<Summary> {
        let mut sum = Summary::default();
        for &i in g {
            sum.plus(&self.account_costs(&self.accounts[i]).filter(|c| c.month_counted)?.month);
        }
        Some(sum)
    }

    /// The buttons under a list of `n` rows ("Show 10", "Show all (23)", "Less") with "5 of 23" on the right; returns the y
    /// below them.
    fn draw_list_buttons(&mut self, p: &Canvas, list: &str, n: usize, level: Level, y: i32, head_h: i32) -> i32 {
        let buttons = lists::buttons(n, level);
        if buttons.is_empty() {
            return y;
        }
        let (pad, width) = self.left_metrics();
        let mut x = pad;
        for &to in buttons {
            let text = match to {
                Level::Five => i18n::tr(Key::ShowLess).to_string(),
                Level::Ten => i18n::tr(Key::ShowTen).to_string(),
                Level::All => i18n::trf(Key::ShowAll, &[&n.to_string()]),
            };
            let glyph = if to == Level::Five { icons::COLLAPSE } else { icons::EXPAND };
            x += self.list_button(p, ListButton::Show(list.into(), to), glyph, &text, x, y, head_h) + self.dp(8.0);
        }
        let shown = i18n::trf(Key::SearchCount, &[&lists::shown(n, level).to_string(), &n.to_string()]);
        let right = rect(x, y + self.dp(4.0), (pad + width - x).max(0), self.dp(18.0));
        p.text(&self.fonts.small, self.theme.side().faint, &shown, right, DT_RIGHT | DT_SINGLELINE | DT_END_ELLIPSIS);
        y + self.dp(30.0)
    }

    /// One text button with an arrow at (x, y), an outline when it has the keyboard focus; returns its width.
    #[allow(clippy::too_many_arguments)]
    fn list_button(&mut self, p: &Canvas, b: ListButton, glyph: char, text: &str, x: i32, y: i32, head_h: i32) -> i32 {
        let th = self.theme.side();
        let tw = p.text_width(&self.fonts.small_bold, text);
        // the arrow under the dots of the sessions, the text under their titles
        let o = rect(x - self.dp(4.0), y, tw + self.dp(34.0), self.dp(26.0));
        p.text(
            &self.fonts.icons_small,
            th.accent,
            &self.glyph(glyph),
            rect(x + self.dp(3.0), y + self.dp(5.0), self.dp(18.0), self.dp(18.0)),
            DT_LEFT | DT_SINGLELINE,
        );
        p.text(&self.fonts.small_bold, th.accent, text, rect(x + self.dp(22.0), y + self.dp(4.0), tw + self.dp(2.0), self.dp(18.0)), DT_LEFT | DT_SINGLELINE);
        if self.list_focus.as_ref() == Some(&b) {
            p.round_rect_outline(o, self.dp(5.0) as f32, (1.5 * self.scale).max(1.0), th.outline);
        }
        // a click only on the part below the fixed title
        let top = o.y.max(head_h);
        if o.y + o.h > top {
            self.hits_left.push((rect(o.x, top, o.w, o.y + o.h - top), Hit::List(b.clone())));
        }
        self.list_buttons.push((o, b));
        o.w
    }

    /// One button under a message: the first thing one wants filled, the others with an outline, the keyboard focus as a
    /// stronger one.
    fn note_button(&self, p: &Canvas, th: &Theme, b: (i64, NoteButton), o: Rect) {
        let (text, key) = b.1.texts();
        let radius = self.dp(5.0) as f32;
        if b.1 == NoteButton::Now {
            p.round_rect(o, radius, th.field);
        }
        let focus = self.note_focus == Some(b);
        p.round_rect_outline(o, radius, if focus { (2.0 * self.scale).max(1.0) } else { self.scale.max(1.0) }, if focus { th.outline } else { th.line });
        let inside = rect(o.x + self.dp(10.0), o.y, o.w - self.dp(20.0) + 2, o.h);
        let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        p.text(&self.fonts.small_bold, th.text, text, inside, DT_LEFT | flags);
        p.text(&self.fonts.small, th.muted, key, inside, DT_RIGHT | flags);
    }

    /// Presses a list button; the window then grows with an opened list, or goes back.
    fn press_list(&mut self, b: &ListButton) {
        let opens = match b {
            ListButton::Show(id, level) => {
                self.levels.insert(id.clone(), *level);
                *level != Level::Five
            }
            ListButton::Idle => {
                self.idle_open = !self.idle_open;
                self.idle_open
            }
        };
        self.grow_wanted = Some(opens);
    }

    /// Enter, Space and Esc belong to the list button with the focus, before the search field.
    fn focused_key(&mut self, vk: usize, shift: bool) -> bool {
        self.list_focus.is_some() && matches!(vk, VK_RETURN | VK_SPACE | VK_ESCAPE) && self.list_key(vk, shift)
    }

    /// Tab and Shift+Tab walk through the list buttons (scrolled into view), Enter and Space press, Esc lets go.
    fn list_key(&mut self, vk: usize, shift: bool) -> bool {
        match vk {
            VK_TAB => {
                let n = self.list_buttons.len();
                if n == 0 {
                    return false;
                }
                let at = self.list_focus.as_ref().and_then(|f| self.list_buttons.iter().position(|(_, b)| b == f));
                let next = match at {
                    Some(i) if shift => (i + n - 1) % n,
                    Some(i) => (i + 1) % n,
                    None if shift => n - 1,
                    None => 0,
                };
                let (r, b) = self.list_buttons[next].clone();
                self.list_focus = Some(b);
                self.focus_panel = Panel::Left;
                if let Some(m) = self.left.metrics {
                    let (top, bottom) = (m.track_y, m.track_y + m.track_h);
                    let by = if r.y < top { r.y - top } else { (r.y + r.h - bottom).max(0) };
                    self.scroll_panel(Panel::Left, by);
                }
                true
            }
            VK_RETURN | VK_SPACE => match self.list_focus.clone() {
                Some(b) => {
                    self.press_list(&b);
                    true
                }
                None => false,
            },
            VK_ESCAPE => self.list_focus.take().is_some(),
            _ => false,
        }
    }

    /// After a list opened or closed and was drawn: the way of the window height, None when it stays. `now` is the window
    /// height, `room` the free space below it on its screen.
    fn grow_plan(&mut self, opened: bool, now: i32, room: i32) -> Option<Grow> {
        let m = self.left.metrics?;
        // the user changed the height since: that is the new starting point
        let base = self.grown.filter(|&(_, h)| h == now).map(|(b, _)| b).unwrap_or(now);
        let to = lists::grown_height(now, m.content - m.viewport, room, base, opened);
        self.grown = (to != base).then_some((base, to));
        (to != now).then(|| Grow { from: now, to, start: std::time::Instant::now() })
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
        let sessions = self.found.len();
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
        let th = self.theme.side();
        let radius = self.dp(6.0) as f32;
        p.round_rect(o, radius, th.field);
        p.round_rect_outline(o, radius, self.scale.max(1.0), th.outline);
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
        self.draw_edit(p, &th, &self.search.edit, true, i18n::tr(Key::SearchPlaceholder), rect(tx, o.y, tw, o.h));
    }

    /// The text of a field with its caret, or `hint` while it is empty.
    fn draw_edit(&self, p: &Canvas, th: &Theme, e: &search::LineEdit, caret: bool, hint: &str, o: Rect) {
        let (tx, tw) = (o.x, o.w);
        let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        if e.text.is_empty() {
            p.text(&self.fonts.text, th.faint, hint, o, DT_LEFT | flags | DT_END_ELLIPSIS);
        }
        // a text longer than the field shows its end (where one types)
        let full = p.text_width(&self.fonts.text, &e.text);
        if e.all {
            p.fill(rect(tx - 1, o.y + self.dp(7.0), full.min(tw) + 2, o.h - self.dp(14.0)), th.found);
        }
        let before = p.text_width(&self.fonts.text, &e.text.chars().take(e.caret).collect::<String>());
        let cx = if full > tw {
            p.text(&self.fonts.text, th.text, &e.text, o, DT_RIGHT | flags);
            tx + tw - (full - before)
        } else {
            p.text(&self.fonts.text, th.text, &e.text, o, DT_LEFT | flags);
            tx + before
        };
        if caret && cx >= tx {
            p.fill(rect(cx, o.y + self.dp(8.0), self.dp(1.0).max(1), o.h - self.dp(16.0)), th.text);
        }
    }

    /// Finds equal steps in a row again when the timeline changed; the rows whose look changed wait in row_runs_changed
    /// for the next drawing (the search may ask first).
    fn update_runs(&mut self) {
        let Some(tl) = self.timeline.as_ref() else { return };
        let key = (tl.path.clone(), tl.version, tl.rows.len());
        if self.row_runs_key.as_ref() == Some(&key) {
            return;
        }
        let new = lists::merge_runs(&tl.rows);
        self.row_runs_changed.extend((0..new.len()).filter(|&i| self.row_runs.get(i) != Some(&new[i])));
        self.row_runs = new;
        self.row_runs_key = Some(key);
    }

    /// The text of row i: "Waits for the build, 14x, since 17:30" for equal steps in a row.
    fn row_text(&self, i: usize) -> std::borrow::Cow<'_, str> {
        let step = &self.timeline.as_ref().unwrap().rows[i].step;
        match self.row_runs.get(i) {
            Some(run) if run.count > 1 && step.time > 0 => {
                let t = now();
                let since = when(local_time(step.time), local_time(t), local_time(t - 86400));
                i18n::trf(Key::Repeated, &[&step.text, &run.count.to_string(), &since]).into()
            }
            _ => step.text.as_str().into(),
        }
    }

    fn row_height(&self, p: &Canvas, i: usize, text_w: i32) -> i32 {
        if self.row_runs.get(i).is_some_and(|r| r.count == 0) {
            return 0;
        }
        let row = &self.timeline.as_ref().unwrap().rows[i];
        let width = (text_w - if row.agent.is_some() { self.dp(28.0) } else { 0 }).max(40);
        let font = self.step_font(row.step.kind);
        let mut rc = RECT { left: 0, top: 0, right: width, bottom: 0 };
        let t: Vec<u16> = self.row_text(i).encode_utf16().collect();
        let text_h = unsafe {
            SelectObject(p.dc, font.0);
            DrawTextW(p.dc, t.as_ptr(), t.len() as i32, &mut rc, DT_WORDBREAK | DT_EDITCONTROL | DT_EXPANDTABS | DT_NOPREFIX | DT_CALCRECT);
            rc.bottom - rc.top
        };
        text_h.max(self.dp(20.0)) + self.row_extra(i, width, Some(p))
    }

    fn step_font(&self, t: StepKind) -> &Font {
        match t {
            StepKind::Prompt | StepKind::Note(_) => &self.fonts.bold,
            _ => &self.fonts.text,
        }
    }

    /// The settings button on the right of the left header, on the row of the title (DPI scaled).
    fn settings_button(&self) -> Rect {
        let size = self.dp(32.0);
        rect(self.left_width() - self.dp(16.0) - size + self.dp(6.0), self.dp(13.0), size, size)
    }

    /// The magnifier left of the gear: opens the search field and closes it again.
    fn search_button(&self) -> Rect {
        let b = self.settings_button();
        rect(b.x - self.dp(36.0), b.y, b.w, b.h)
    }

    /// The magnifier and the gear in the header: muted at rest, a hover background and the text colour under the mouse;
    /// on the yellow band of the Classic look an ink plate each, so the hawk behind them stays whole. After TIP_DELAY_MS
    /// a tooltip under the one under the mouse.
    fn draw_head_buttons(&self, p: &Canvas) {
        let th = self.theme.side();
        for (button, b, glyph) in [(HeadButton::Search, self.search_button(), icons::SEARCH), (HeadButton::Settings, self.settings_button(), icons::SETTINGS)] {
            let hover = self.head_hover == Some(button);
            let on = button == HeadButton::Search && self.search.open;
            let radius = self.dp(6.0) as f32;
            let color = if self.theme.look == Look::Classic {
                p.round_rect(b, self.dp(8.0) as f32, if hover || on { 0x4A_3D_22 } else { INK });
                YELLOW
            } else {
                if hover || on {
                    p.round_rect(b, radius, th.hover);
                }
                if hover || on || th.bold() {
                    th.text
                } else {
                    th.muted
                }
            };
            p.text(&self.fonts.icons, color, &self.glyph(glyph), b, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        let Some(button) = self.head_hover.filter(|_| self.head_tip) else { return };
        let (b, key) = match button {
            HeadButton::Search => (self.search_button(), Key::SearchTip),
            HeadButton::Settings => (self.settings_button(), Key::SettingsTip),
        };
        let tip = i18n::tr(key);
        let w = p.text_width(&self.fonts.small, tip) + self.dp(16.0);
        let o = rect((b.x + b.w - w).max(self.dp(4.0)), b.y + b.h + self.dp(4.0), w, self.dp(24.0));
        p.round_rect(o, self.dp(4.0) as f32, self.theme.faint);
        p.round_rect(rect(o.x + 1, o.y + 1, o.w - 2, o.h - 2), self.dp(4.0) as f32 - 1.0, self.theme.background);
        p.text(&self.fonts.small, self.theme.text, tip, o, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    fn head_button_at(&self, x: i32, y: i32) -> Option<HeadButton> {
        if self.settings_button().contains(x, y) {
            Some(HeadButton::Settings)
        } else if self.search_button().contains(x, y) {
            Some(HeadButton::Search)
        } else {
            None
        }
    }

    /// The mouse moved: the hover of the two header buttons; true when it changed (a redraw is needed). Entering starts
    /// the tooltip timer, leaving hides the tooltip.
    fn head_hover_at(&mut self, x: i32, y: i32) -> bool {
        if self.snapshot_settings_hover {
            return false;
        }
        let over = self.head_button_at(x, y).filter(|_| self.drag.is_none());
        if over == self.head_hover {
            return false;
        }
        self.head_hover = over;
        self.head_tip = false;
        if self.hwnd != 0 {
            unsafe {
                if over.is_some() {
                    SetTimer(self.hwnd, TIMER_TIP, TIP_DELAY_MS, null());
                } else {
                    KillTimer(self.hwnd, TIMER_TIP);
                }
            }
        }
        true
    }

    /// A press on the window: the header button it hit. The click ends the hover and its tooltip, and stops the tooltip
    /// timer, so a late timer cannot show the tooltip over the settings window.
    fn head_click(&mut self, x: i32, y: i32) -> Option<HeadButton> {
        let hit = self.head_button_at(x, y)?;
        self.head_tip = false;
        if !self.snapshot_settings_hover {
            self.head_hover = None;
        }
        if self.hwnd != 0 {
            unsafe { KillTimer(self.hwnd, TIMER_TIP) };
        }
        if hit == HeadButton::Search {
            if self.search.open {
                self.search_close();
            } else {
                self.search_open();
            }
        }
        Some(hit)
    }

    /// The tooltip timer fired: the tooltip shows only while the mouse still rests on the button. True when it shows.
    fn on_tip_timer(&mut self) -> bool {
        self.head_tip = self.head_hover.is_some();
        self.head_tip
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

    /// Header of an API account from its name row down: this month's sum, the monthly budget bar and the credit badge.
    /// Returns the y where the sessions start.
    fn draw_api_header(&self, p: &Canvas, u: &Account, ry: i32) -> i32 {
        let th = self.theme.side();
        // this month's spending against the budget, colours as a limit
        let month_sum = if self.config.show_costs { self.account_costs(u).filter(|c| c.month_counted).map(|c| c.month.clone()) } else { None };
        let share = budget_share(month_sum.as_ref().map(|s| s.usd), u.monthly_budget_usd);
        let (sum, caption) = api_header_texts_in(i18n::lang(), self.config.show_costs, month_sum.as_ref(), u.monthly_budget_usd);
        let level = budget_level(share.unwrap_or(0.0));
        let head = Head {
            name: &u.name,
            number: sum,
            level: Some(level),
            // the bar only with a budget above 0 and a known sum (an empty track would read as 0 %); the height stays
            share,
            track: false,
            aside: None,
            forecast: None,
            rows: vec![CaptionRow::new(caption, th.muted)],
            cost: None,
            badge: Some(i18n::tr(Key::ApiBilling)),
        };
        self.draw_head(p, &head, ry)
    }

    /// Header of a subscription account from its name row down: the 7-day share, its bar, then resets, the forecast and
    /// the age of the value. Without any value a hint how to turn limits on (a click opens docs/limits.md).
    /// Returns the y where the sessions start.
    fn draw_limits_header(&mut self, p: &Canvas, u: &Account, ry: i32, t: i64, today: LocalTime, cost: Option<String>) -> i32 {
        let th = self.theme.side();
        let (pad, width) = self.left_metrics();
        let l = &u.limits;
        let lang = i18n::lang();
        if l.is_empty() {
            let hint = i18n::tr(if l.status_seen_at.is_some() { Key::LimitsWaiting } else { Key::LimitsOff });
            let rows = vec![CaptionRow::new(hint, th.faint)];
            let head = Head { name: &u.name, number: None, level: None, share: None, track: true, aside: None, forecast: None, rows, cost, badge: None };
            let end = self.draw_head(p, &head, ry);
            if l.status_seen_at.is_none() {
                let tw = p.text_width(&self.fonts.small, hint).min(width);
                self.hits_left.push((rect(pad, ry + self.dp(35.0), tw, self.dp(18.0)), Hit::Link(LIMITS_DOCS_URL.into())));
            }
            return end;
        }
        let share = limit_share(l, t);
        // number and bar in the colour of the tray icon (one scale, see header_scale), grey when the reading is old
        let week_live = l.seven_day.as_ref().is_some_and(|w| !w.is_expired(t));
        let level = share.map(|x| if headline_stale(l, t) { IconColor::Gray } else { header_scale(x, self.week_of(u), week_live, t) });
        let (lines, age, stale) = limit_caption_in(lang, l, t, today);
        // "Refresh limits now" runs: the place of the age says so until the result (or the error on top) comes
        let age = caption_age(lang, age, self.refreshing());
        let color = th.muted;
        let age_color = if self.refreshing() { th.accent } else { color };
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
            rows.push(CaptionRow { age: true, ..CaptionRow::new(age, age_color) });
        }
        // under the week: the forecast in bold, then (full) pace, budget and model weeks; long lines wrap
        let measure = |s: &str| p.text_width(&self.fonts.small, s);
        let week_shown = l.seven_day.is_some();
        let pace_lines = if week_shown { header_pace_lines(lang, self.config.limits_detail, self.week_of(u), l, t, &local_time) } else { Vec::new() };
        let legend = !pace_lines.is_empty() && self.config.limits_detail == LimitsDetail::Full && self.legend_account(t).as_deref() == Some(u.id.as_str());
        let mut forecast = None;
        for (text, tone) in pace_lines {
            let strong = match tone {
                Tone::Forecast(_) if stale => None,
                Tone::Forecast(IconColor::Orange) => Some(th.warn),
                Tone::Forecast(IconColor::Red) => Some(th.error),
                Tone::Forecast(_) => Some(th.text),
                Tone::Plain => None,
            };
            match strong {
                Some(c) => forecast = Some((text, c)),
                None => rows.extend(wrap_text(&text, width, &measure).into_iter().map(|s| CaptionRow::new(s, color))),
            }
        }
        // the unit once, under the first subscription account: "pp/h = percentage points per hour" (Key::PaceLegend)
        if legend {
            rows.extend(wrap_text(i18n::t(lang, Key::PaceLegend), width, &measure).into_iter().map(|s| CaptionRow::new(s, th.faint)));
        }
        // the five-hour line under the week (the last row) bold and in the limit colour from 85 % (the same scale), so a
        // near limit is seen
        let five_color = five_hour_alert(l, t, stale).map(|x| level_color(&th, pace::share_color(x, None)));
        for (i, row) in lines.iter().enumerate().skip(1) {
            let near = five_color.filter(|_| i == lines.len() - 1);
            rows.push(CaptionRow { strong: near.is_some(), ..CaptionRow::new(row.as_str(), near.unwrap_or(color)) });
        }
        let number = share.map(|x| i18n::percent(lang, x));
        // the week is unknown or past its reset: the number is the five hours and says so
        let aside = (share.is_some() && !week_live).then(|| i18n::t(lang, Key::LimitFiveHours).to_string());
        self.draw_head(p, &Head { name: &u.name, number, level, share, track: true, aside, forecast, rows, cost, badge: None }, ry)
    }

    /// Draws a header as the look has it: Calm on the lines of a list, the other two around a large number.
    fn draw_head(&self, p: &Canvas, head: &Head, ry: i32) -> i32 {
        let numbers: &[&Number] = match self.theme.look {
            Look::Calm => &[],
            Look::Classic => &[&self.fonts.classic, &self.fonts.medium],
            Look::Bold => &[&self.fonts.big, &self.fonts.medium],
        };
        if let Some(number) = &head.number {
            // the value and its unit apart: "41.2" "%", "17.98" "USD"
            let split = number.rfind(|c: char| c.is_ascii_digit()).map_or(number.len(), |i| i + 1);
            let (value, unit) = (&number[..split], number[split..].trim());
            let space = if number[split..].starts_with([' ', '\u{a0}']) { self.dp(5.0) } else { self.dp(1.0) };
            let (pad, width) = self.left_metrics();
            for n in numbers {
                let w = p.text_width(&n.value, value) + space + p.text_width(&n.unit, unit);
                // the name and the forecast need room next to the number
                if width - w - self.dp(14.0) >= self.dp(120.0) {
                    return self.draw_large_head(p, head, ry, n, (value, unit, space), pad + w + self.dp(14.0));
                }
            }
        }
        self.draw_line_head(p, head, ry)
    }

    /// A sign in front of the name for the two states a colour alone would tell: nearly used up, and an old reading.
    fn level_glyph(level: Option<IconColor>) -> Option<char> {
        match level? {
            IconColor::Red => Some(icons::ERROR),
            IconColor::Gray => Some(icons::CLOCK),
            _ => None,
        }
    }

    /// The Calm header (and that of an account without a number in every look): name and share on one line, a thin bar,
    /// the captions under it.
    fn draw_line_head(&self, p: &Canvas, head: &Head, ry: i32) -> i32 {
        let th = self.theme.side();
        let (pad, width) = self.left_metrics();
        let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
        let mid = ry + self.dp(10.0);
        let color = head.level.map(|c| level_color(&th, c)).unwrap_or(th.muted);
        let number = match (&head.aside, &head.number) {
            (Some(a), Some(n)) => format!("{a} {n}"),
            (_, n) => n.clone().unwrap_or_default(),
        };
        let number_w = if number.is_empty() { 0 } else { p.text_mid(&self.fonts.share, color, &number, pad + width, mid - self.dp(3.0), true) };
        let glyph = Self::level_glyph(head.level);
        p.text(
            &self.fonts.icons_small,
            if glyph.is_some() { color } else { th.muted },
            &self.glyph(glyph.unwrap_or(icons::ACCOUNT)),
            rect(pad, ry + self.dp(2.0), self.dp(18.0), self.dp(20.0)),
            DT_LEFT | DT_SINGLELINE,
        );
        p.text(&self.fonts.bold, th.text, head.name, rect(pad + self.dp(22.0), ry, width - self.dp(32.0) - number_w, self.dp(22.0)), flags);
        let bar = rect(pad, mid + self.dp(16.5), width, self.dp(5.0));
        self.draw_bar(p, bar, head, th.track, head.level.map(|c| bar_color(&th, c)).unwrap_or(th.bar), Some(th.tick));
        let mut rows: Vec<CaptionRow> = head.rows.clone();
        // the forecast right under the week
        for (i, r) in self.forecast_rows(p, head, width).into_iter().enumerate() {
            let at = rows.len().min(head.week_rows() + i);
            rows.insert(at, r);
        }
        let mut cy = mid + self.dp(34.0);
        let badge_w = head.badge.map(|b| self.draw_badge(p, b, &th, None, cy)).unwrap_or(0);
        for (i, row) in rows.iter().enumerate() {
            cy += if i > 0 { self.dp(17.0) } else { 0 };
            self.draw_caption(p, row, None, rect(pad, cy - self.dp(9.0), width - badge_w, self.dp(18.0)));
        }
        if let Some(c) = &head.cost {
            cy += self.dp(20.0);
            self.draw_caption(p, &CaptionRow::new(c.as_str(), th.muted), None, rect(pad, cy - self.dp(9.0), width, self.dp(18.0)));
            return cy + self.dp(13.0);
        }
        cy + self.dp(if head.badge.is_some() || head.number.is_none() { 14.0 } else { 15.0 })
    }

    /// The header of the Classic and Bold looks: the number on the left, the name and the forecast next to it, a thick bar
    /// and the captions. In the Bold look an account that runs out is an inverted card.
    fn draw_large_head(&self, p: &Canvas, head: &Head, ry: i32, n: &Number, (value, unit, space): (&str, &str, i32), x: i32) -> i32 {
        let th = self.theme.side();
        let (pad, width) = self.left_metrics();
        let mid = ry + self.dp(10.0);
        let room = pad + width - x;
        // the forecast next to the number while it fits on two lines, a longer one across the whole width under the bar
        let mut beside = self.forecast_rows(p, head, room);
        let mut rows: Vec<CaptionRow> = Vec::new();
        if beside.len() > 2 {
            beside.clear();
            rows.extend(self.forecast_rows(p, head, width));
        }
        rows.extend(head.rows.iter().cloned());
        rows.extend(head.cost.iter().map(|c| CaptionRow::new(c.as_str(), th.muted)));
        let step = self.dp(16.0);
        let first = mid + self.dp(54.0);
        let last = first + (rows.len() as i32 - 1).max(0) * step;
        let level = head.level.unwrap_or(IconColor::Green);
        let card = (th.bold() && matches!(level, IconColor::Orange | IconColor::Red)).then(|| self.theme.card(level == IconColor::Red));
        if let Some(c) = &card {
            let top = mid - self.dp(21.0);
            p.round_rect(rect(self.dp(6.0), top, self.left_width() - self.dp(12.0), last + self.dp(14.0) - top), self.dp(10.0) as f32, c.background);
        }
        let ink = card.map(|c| c.text);
        let color = ink.unwrap_or_else(|| if level == IconColor::Green { th.number } else { level_color(&th, level) });
        let nx = pad - self.dp(1.0);
        let vw = p.text_mid(&n.value, color, value, nx, mid + self.dp(5.0), false);
        p.text_mid(&n.unit, color, unit, nx + vw + space, mid + self.dp(5.0 + n.size * 0.175), false);
        let name_color = ink.unwrap_or(th.text);
        let mut name_x = x;
        if let Some(g) = Self::level_glyph(head.level) {
            let r = rect(x, mid - self.dp(19.5), self.dp(18.0), self.dp(18.0));
            p.text(&self.fonts.icons_small, ink.unwrap_or(color), &self.glyph(g), r, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            name_x += self.dp(19.0);
        }
        let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
        p.text(&self.fonts.bold, name_color, head.name, rect(name_x, mid - self.dp(20.5), pad + width - name_x, self.dp(20.0)), flags);
        if let Some(a) = &head.aside {
            p.text(&self.fonts.small_bold, ink.unwrap_or(th.text), a, rect(x, mid - self.dp(3.0), room, self.dp(18.0)), flags);
        }
        for (i, row) in beside.iter().enumerate() {
            self.draw_caption(p, row, ink, rect(x, mid - self.dp(3.0) + i as i32 * self.dp(14.0), room, self.dp(18.0)));
        }
        let bar = rect(pad, mid + self.dp(33.0), width, self.dp(8.0));
        let (track, fill) = match &card {
            Some(c) => (c.track, c.text),
            None => (th.track, bar_color(&th, level)),
        };
        self.draw_bar(p, bar, head, track, fill, (!th.bold()).then_some(th.tick));
        let badge_w = head.badge.map(|b| self.draw_badge(p, b, &th, ink, first)).unwrap_or(0);
        for (i, row) in rows.iter().enumerate() {
            let w = width - if i == 0 { badge_w } else { 0 };
            self.draw_caption(p, row, ink, rect(pad, first + i as i32 * step - self.dp(9.0), w, self.dp(18.0)));
        }
        last + self.dp(15.0)
    }

    /// The forecast of a header in bold, wrapped to `width`.
    fn forecast_rows(&self, p: &Canvas, head: &Head, width: i32) -> Vec<CaptionRow> {
        let Some((text, c)) = &head.forecast else { return Vec::new() };
        let lines = wrap_text(text, width, &|s: &str| p.text_width(&self.fonts.small_bold, s));
        lines.into_iter().map(|s| CaptionRow { strong: true, ..CaptionRow::new(s, *c) }).collect()
    }

    /// One line of a header; `ink`: the one colour of an inverted card.
    fn draw_caption(&self, p: &Canvas, row: &CaptionRow, ink: Option<u32>, r: Rect) {
        let flags = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
        let font = if row.strong { &self.fonts.small_bold } else { &self.fonts.small };
        p.text(font, ink.unwrap_or(row.color), &row.text, r, flags);
        if let Some((tail, c)) = &row.tail {
            let x = p.text_width(font, &row.text);
            p.text(font, ink.unwrap_or(*c), tail, rect(r.x + x, r.y, r.w - x, r.h), flags);
        }
    }

    /// A limit bar: the track, the used part and (not in the Bold look) a tick at its end.
    fn draw_bar(&self, p: &Canvas, r: Rect, head: &Head, track: u32, fill: u32, tick: Option<u32>) {
        let radius = r.h as f32 / 2.0;
        if head.track || head.share.is_some() {
            p.round_rect(r, radius, track);
        }
        let Some(share) = head.share else { return };
        let w = ((share.clamp(0.0, 100.0) / 100.0) * r.w as f64).round() as i32;
        if w > 0 {
            p.round_rect(rect(r.x, r.y, w.max(r.h), r.h), radius, fill);
        }
        if let Some(c) = tick {
            let (tw, over) = (self.dp(3.0), self.dp(2.5));
            let x = (r.x + w - tw).clamp(r.x, r.x + r.w - tw);
            p.round_rect(rect(x, r.y - over, tw, r.h + 2 * over), tw as f32 / 2.0, c);
        }
    }

    /// The badge "paid from credit" on the right of the line at `cy`; returns the width it takes.
    fn draw_badge(&self, p: &Canvas, text: &str, th: &Theme, ink: Option<u32>, cy: i32) -> i32 {
        let (pad, width) = self.left_metrics();
        let w = p.text_width(&self.fonts.small, text) + self.dp(12.0);
        let o = rect(pad + width - w, cy - self.dp(9.0), w, self.dp(18.0));
        match ink {
            Some(c) => p.round_rect_outline(o, self.dp(9.0) as f32, self.scale.max(1.0), c),
            None => p.round_rect(o, self.dp(9.0) as f32, th.hover),
        }
        p.text(&self.fonts.small, ink.unwrap_or(th.muted), text, rect(o.x + self.dp(6.0), o.y, w, o.h), DT_LEFT | DT_SINGLELINE);
        w + self.dp(8.0)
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
        // row heights: measured in the visible part, estimated elsewhere; everything again on a change of width or scale
        let key = (text_w, (self.scale * 100.0) as u32);
        if self.row_heights_key != key || self.row_letter.1 == 0 || self.row_exact.len() != self.row_heights.len() {
            self.row_heights.clear();
            self.row_heights_key = key;
            const SAMPLE: &str = "The quick brown fox jumps over the lazy dog, 0123456789 times.";
            let width = p.text_width(&self.fonts.text, SAMPLE) as f32 / SAMPLE.len() as f32;
            let mut rc = RECT { left: 0, top: 0, right: 1000, bottom: 0 };
            let line = unsafe { DrawTextW(p.dc, ['X' as u16].as_ptr(), 1, &mut rc, DT_CALCRECT) };
            self.row_letter = (width, line.max(1));
            self.row_exact.clear();
        }
        self.align_rows();
        let n = self.row_heights.len();
        // thumbnails read later change a row height (a row not measured yet gets it anyway)
        if !self.changed_images.is_empty() {
            let changed = std::mem::take(&mut self.changed_images);
            if let Some(tl) = self.timeline.as_ref() {
                for i in 0..n {
                    if self.row_exact[i] && tl.rows[i].step.image.as_ref().is_some_and(|o| changed.contains(&image_id(o))) {
                        self.row_exact[i] = false;
                    }
                }
            }
        }
        self.measure_rows(p, text_w);
        if let Some(t) = self.target_row.clone() {
            if let Some(i) =
                self.timeline.as_ref().and_then(|tl| (0..tl.rows.len()).rev().find(|&i| self.row_heights[i] > 0 && tl.rows[i].step.text.contains(&t)))
            {
                self.target_row = None;
                self.go_to_row(i, self.dp(16.0));
                self.measure_rows(p, text_w);
            }
        }
        self.update_search_rows();
        // F3 or a new query: the matching step a third of the way down
        if let Some(i) = self.search_jump.take().filter(|&i| i < n) {
            self.go_to_row(i, self.right_metrics().viewport / 3);
            self.search_seq = self.anchor.map(|a| a.0);
            self.measure_rows(p, text_w);
        }
        let m = self.right_metrics();
        let (view_h, max) = (m.viewport, m.max());
        self.right.metrics = Some(m);
        if let Some(pct) = self.snapshot_scroll {
            self.follow_end = false;
            self.right.offset = max * pct / 100;
        }
        self.save_anchor();

        let loading = self.timeline.as_ref().is_some_and(|tl| tl.loading);
        if n == 0 {
            let text = i18n::tr(if loading { Key::StepsFirst } else { Key::NoSteps });
            p.text(&self.fonts.text, th.muted, text, rect(x0, head_h + self.dp(24.0), w, self.dp(24.0)), DT_LEFT | DT_SINGLELINE);
        }
        let marks: Vec<usize> = if self.search.active() { self.search.rows.clone() } else { Vec::new() };
        let current_mark = self.search.current.and_then(|c| marks.get(c).copied());
        let mut y = head_h + self.dp(8.0) - self.right.offset;
        let frame = self.thumb_frame();
        // thumbnails: visible ones first, then nearby ones (a screen above and below); the others are not decoded
        let mut requests: Vec<Request> = Vec::new();
        let mut nearby: Vec<Request> = Vec::new();
        self.hits_thumbs.clear();
        self.hits_notes.clear();
        if let Some(tl) = self.timeline.as_ref() {
            for (i, row) in tl.rows.iter().enumerate() {
                let vh = self.row_heights[i];
                if vh == 0 {
                    continue;
                }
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
                            &i18n::trf(Key::AgentHeader, &[&**a]),
                            rect(line_x + self.dp(20.0), ry + self.dp(5.0), w, self.dp(18.0)),
                            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );
                        ry += self.dp(26.0);
                    }
                    p.fill(rect(line_x + self.dp(5.0), ry, self.dp(2.0), y + vh - ry), th.line);
                }
                let k = &row.step;
                let (icon_color, text_color) = match k.kind {
                    StepKind::Prompt | StepKind::Note(_) => (th.accent, th.text),
                    StepKind::Text => (th.text, th.text),
                    StepKind::Thinking => (th.faint, th.faint),
                    StepKind::Tool => (th.accent, th.muted),
                    StepKind::Error => (th.error, th.error),
                };
                if k.time > 0 {
                    // of equal steps the time of the newest one (the text says since when)
                    let newest = self.row_runs.get(i).and_then(|r| tl.rows.get(r.last as usize)).map(|r| r.step.time).unwrap_or(k.time);
                    p.text(
                        &self.fonts.small,
                        th.faint,
                        &hhmmss(local_time(newest)),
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
                    &self.row_text(i),
                    rect(tx + indent, ry + self.dp(1.0), (text_w - indent).max(40), vh),
                    DT_WORDBREAK | DT_EDITCONTROL | DT_EXPANDTABS,
                );
                if let StepKind::Note(number) = k.kind {
                    let (lines, failed, h) = self.note_lines(number, text_w, Some(p));
                    let mut ly = y + vh - self.dp(10.0) - h + self.dp(2.0);
                    for line in lines {
                        let r = rect(tx, ly, text_w, self.dp(18.0));
                        p.text(&self.fonts.small, if failed { th.error } else { th.muted }, &line, r, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                        ly += self.dp(18.0);
                    }
                    for (b, r) in self.note_places(number, text_w, Some(p)) {
                        let o = rect(tx + r.x, ly + self.dp(4.0) + r.y, r.w, r.h);
                        self.note_button(p, &th, (number, b), o);
                        // a click only on the part between the header and the line
                        let (top, bottom) = (o.y.max(head_h), (o.y + o.h).min(self.height - self.note_h()));
                        if bottom > top {
                            self.hits_notes.push((rect(o.x, top, o.w, bottom - top), number, b));
                        }
                    }
                }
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
        self.draw_note(p);
        // scrollbar (after the content, under the header)
        self.draw_scrollbar(p, &self.right, self.width);
        // header on top
        let th = self.theme.side();
        let head = rect(lw, 0, self.width - lw, head_h);
        p.fill(head, if th.bold() { th.panel } else { th.background });
        let mut w = w;
        if th.bold() {
            // the hawk only where the texts leave it room; nothing is written behind its beak
            if self.width >= self.dp(HAWK_MIN_W) {
                if let Some(m) = hawk::mask(Art::Bold, self.scale) {
                    p.mask(&m, self.width - m.w, 0, if th.dark { YELLOW } else { INK }, head);
                    w = self.width - self.dp(HAWK_ROOM) - x0;
                }
            }
        } else {
            p.fill(rect(lw + self.dp(16.0), head_h - 1, self.width - lw - self.dp(32.0), 1), th.line);
        }
        let found = self.session(&path).cloned();
        let title = found.as_ref().map(|r| r.title.clone()).unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        p.text(&self.fonts.title, th.text, &title, rect(x0, self.dp(16.0), w, self.dp(30.0)), DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
        if let Some(sess) = found {
            let name = self.section_name(sess.account, t).to_string();
            let running = self.runs(&sess, t);
            let lasts = if running { t - sess.start } else { sess.duration(t) };
            let wait = self.session_wait(&sess, t);
            let state = row_state(running, wait.map(|w| w.0));
            let wait_color = if state == RowState::Reply { th.reply } else { th.warn };
            self.state_dot(p, &th, state, x0 + self.dp(4.5), self.dp(60.0));
            let k = local_time(sess.end);
            let state = if running { i18n::tr(Key::Running).to_string() } else { i18n::trf(Key::DoneAt, &[&format!("{}:{:02}", k.h, k.m)]) };
            let rest = format!("{} · {}", i18n::trf(Key::SinceAt, &[&when(local_time(sess.start), today, yesterday)]), duration(lasts));
            let mut info = format!("{name} · {state} · {rest}");
            let right = x0 + w;
            let mut info_x = x0 + self.dp(16.0);
            if let Some(text) = wait_text(wait, t) {
                // "<account> · " muted, the wait in its colour, then the rest of the line
                let lead = format!("{name} · ");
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
                    &self.fonts.small_bold,
                    wait_color,
                    &text,
                    rect(wx, self.dp(51.0), (right - wx).max(0), self.dp(18.0)),
                    DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                info_x = wx + p.text_width(&self.fonts.small_bold, &text);
                info = format!(" · {rest}");
            }
            if !sess.agents.is_empty() {
                info += &format!(" · {}", agent_count(sess.agents.len()));
            }
            if !self.follow_end {
                info += &format!(" · {}", i18n::tr(Key::ScrollPaused));
                // up there it matters whether the first row is the beginning
                match self.timeline.as_ref() {
                    Some(tl) if tl.loading => info += &format!(" · {}", i18n::tr(Key::StepsLoading)),
                    Some(tl) if tl.cut => info += &format!(" · {}", i18n::tr(Key::StepsCut)),
                    _ => {}
                }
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
                covering = Some(i).zip(Some(self.right.offset - above));
                break;
            }
            if above + v > self.right.offset && covering.is_none() {
                covering = Some((i, self.right.offset - above));
            }
            above += v;
        }
        if let Some((i, indent)) = covering {
            self.anchor = Some((tl.rows[i].seq(), indent));
            self.anchor_index = i;
        }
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
        let view_h = self.height - self.note_h() - head_h - self.dp(8.0);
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
                self.search_first = false;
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
        let button = self.head_hover_at(x, y);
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
        let button = self.head_hover_at(-1, -1);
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
        // steps that waited for the end of the drag
        self.take_steps();
        if self.snapshot_bar.is_none() {
            let over = self.scrollbar_hit(x, y).map(|(p, _)| p);
            for p in [Panel::Left, Panel::Right] {
                self.scroll_state(p).state = if over == Some(p) { BarState::Hover } else { BarState::Rest };
            }
        }
        true
    }

    fn click(&mut self, x: i32, y: i32) -> bool {
        self.note_focus = None;
        if let Some((_, number, b)) = self.hits_notes.iter().find(|(r, ..)| r.contains(x, y)).copied() {
            self.press_note(number, b);
            return true;
        }
        let note = self.note_rect().contains(x, y);
        if note || self.note_on {
            self.note_on = note;
            self.list_focus = None;
            return true;
        }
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
                self.open_selected();
                return true;
            }
            Some(Hit::List(b)) => {
                self.list_focus = None;
                self.press_list(&b);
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

/// Everything an account header shows, whatever the look.
struct Head<'a> {
    name: &'a str,
    /// "41.2%", "17.98 USD"; None: nothing measured.
    number: Option<String>,
    level: Option<IconColor>,
    share: Option<f64>,
    /// The bar is drawn even without a share.
    track: bool,
    /// What the number measures when it is not the week ("5 h").
    aside: Option<String>,
    /// The forecast and its colour.
    forecast: Option<(String, u32)>,
    rows: Vec<CaptionRow>,
    cost: Option<String>,
    badge: Option<&'a str>,
}

impl Head<'_> {
    /// How many of the rows belong to the week (one, or two when the age has its own line).
    fn week_rows(&self) -> usize {
        1 + self.rows.first().is_some_and(|r| r.tail.is_none() && self.rows.len() > 1 && self.rows[1].age) as usize
    }
}

/// One row under the bar of a subscription header: the text and its colour, a second text right after it in its own
/// colour ("refreshing…"), and whether it is the forecast (bold).
#[derive(Clone)]
struct CaptionRow {
    text: String,
    color: u32,
    tail: Option<(String, u32)>,
    strong: bool,
    /// The age of the reading on a line of its own.
    age: bool,
}

impl CaptionRow {
    fn new(text: impl Into<String>, color: u32) -> CaptionRow {
        CaptionRow { text: text.into(), color, tail: None, strong: false, age: false }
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

/// The share of a subscription header: the 7-day window; only when the week is unknown or past its reset the five hours.
fn limit_share(l: &Limits, t: i64) -> Option<f64> {
    let live = |w: &Option<LimitWindow>| w.as_ref().filter(|w| !w.is_expired(t)).map(|w| w.percent);
    live(&l.seven_day).or_else(|| live(&l.five_hour))
}

/// Whether the reading behind the headline (`limit_share`) is older than pace::STALE_AFTER_S: its number and bar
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
    if crate::ffi::may_show(url) {
        unsafe { ShellExecuteW(0, op.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    }
}

/// Level of the monthly budget share of an API account: its own scale, orange from 75 % and red from 90 % of the budget
/// (docs/limits.md); a subscription limit uses `header_scale` instead.
fn budget_level(p: f64) -> IconColor {
    if p >= 90.0 {
        IconColor::Red
    } else if p >= 75.0 {
        IconColor::Orange
    } else {
        IconColor::Green
    }
}

/// The colour of a number at a level: red, orange, grey for an old reading, otherwise as the text.
fn level_color(th: &Theme, c: IconColor) -> u32 {
    match c {
        IconColor::Red => th.error,
        IconColor::Orange => th.warn,
        IconColor::Green => th.text,
        IconColor::Gray => th.muted,
    }
}

/// The colour of the used part of a bar.
fn bar_color(th: &Theme, c: IconColor) -> u32 {
    if c == IconColor::Green {
        th.bar
    } else {
        level_color(th, c)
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

/// The title bar of a window: light or dark, in the Bold look in the colour of the panel under it (Windows 11).
pub(crate) fn window_frame(h: HWND, th: &Theme) {
    set_dark_frame(h, th.dark);
    let side = th.side();
    // Windows 10 does not know these two and keeps its own title bar
    let (bar, text) = if th.bold() { (cref(side.panel), cref(side.text)) } else { (DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT) };
    unsafe {
        DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &bar as *const u32 as *const _, 4);
        DwmSetWindowAttribute(h, DWMWA_TEXT_COLOR, &text as *const u32 as *const _, 4);
    }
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
        if a.search_goes_on() {
            unsafe { PostMessageW(h, WM_STEPS, 1, 0) };
        }
    });
}

thread_local! {
    /// The open menu: Windows asks for its items to be drawn from here.
    static MENU: RefCell<Option<Menu>> = const { RefCell::new(None) };
}

/// Shows a menu in the colours of the look at a screen point and returns the chosen id (0: closed without a choice).
unsafe fn show_menu(h: HWND, items: &[MenuItem], pt: POINT) -> u32 {
    // a click on the tray icon can come while a menu is open: the open one stays, its items are still being drawn from here
    if MENU.with(|m| m.borrow().is_some()) {
        return 0;
    }
    let Some(menu) = with_app(|a| Menu::new(items, &a.theme)).flatten().filter(|_| crate::ffi::may_show("a menu")) else { return 0 };
    let handle = menu.handle();
    MENU.with(|m| *m.borrow_mut() = Some(menu));
    // without the foreground window the menu would not close on a click elsewhere
    SetForegroundWindow(h);
    let id = TrackPopupMenu(handle, TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, h, null());
    PostMessageW(h, WM_NULL, 0, 0);
    // destroyed only now, when nothing asks for its items any more
    drop(MENU.with(|m| m.borrow_mut().take()));
    id.max(0) as u32
}

/// WM_MEASUREITEM of a menu.
unsafe fn measure_menu_item(m: &mut MEASUREITEMSTRUCT) -> bool {
    let Some(it) = menu_paint::item_of(m.itemData).filter(|_| m.CtlType == ODT_MENU) else { return false };
    let size = with_app(|a| {
        let p = Canvas::new(1, 1)?;
        Some(menu_paint::measure(&p, &menu_paint::Fonts { text: &a.fonts.text, icons: &a.fonts.icons_small }, it, a.scale))
    });
    let Some((w, h)) = size.flatten() else { return false };
    (m.itemWidth, m.itemHeight) = (w.max(1) as u32, h.max(1) as u32);
    true
}

/// WM_DRAWITEM of a menu: drawn off the screen first, so nothing flickers.
unsafe fn draw_menu_item(d: &DRAWITEMSTRUCT) -> bool {
    let Some(it) = menu_paint::item_of(d.itemData).filter(|_| d.CtlType == ODT_MENU) else { return false };
    let r = &d.rcItem;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    with_app(|a| {
        let Some(p) = Canvas::new(w, h) else { return };
        let fonts = menu_paint::Fonts { text: &a.fonts.text, icons: &a.fonts.icons_small };
        menu_paint::draw(&p, &fonts, it, d.itemState & ODS_SELECTED != 0, &a.theme, a.scale, rect(0, 0, w, h));
        BitBlt(d.hDC, r.left, r.top, w, h, p.dc, 0, 0, SRCCOPY);
        // Windows would draw its own black arrow of a submenu over ours
        ExcludeClipRect(d.hDC, r.left, r.top, r.right, r.bottom);
    });
    true
}

/// WM_MENUCHAR: a letter picks an item (Windows cannot read the texts of drawn items).
unsafe fn menu_letter(menu: HMENU, unit: u16) -> isize {
    const MF_BYPOSITION: u32 = 0x400;
    const MF_HILITE: u32 = 0x80;
    let Some(c) = char::from_u32(unit as u32) else { return 0 };
    let chosen = (0..GetMenuItemCount(menu).max(0)).find(|&i| GetMenuState(menu, i as u32, MF_BYPOSITION) & MF_HILITE != 0);
    let hit = MENU.with(|m| m.borrow().as_ref().and_then(|m| m.letter(menu, c, chosen.map(|i| i as usize))));
    hit.map_or(0, |(i, only)| i as isize | (if only { MNC_EXECUTE } else { MNC_SELECT }) << 16)
}

/// Right click on the tray icon: the menu at the mouse, then its command.
unsafe fn show_tray_menu(h: HWND) {
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    show_tray_menu_at(h, pt);
}

unsafe fn show_tray_menu_at(h: HWND, pt: POINT) {
    let cli_found = setup::cli_path().is_some_and(|p| p.is_file());
    let Some(items) = with_app(|a| tray_menu::build(&a.menu_accounts(), cli_found, a.demo.is_some(), a.refresh_state(), a.theme.look)) else { return };
    // the accounts can change places while the menu is open: the chosen one is found again by its folder
    let dirs: Vec<PathBuf> = with_app(|a| a.accounts.iter().map(|u| u.dir.clone()).collect()).unwrap_or_default();
    if let Some(cmd) = tray_menu::command(show_menu(h, &items, pt)) {
        let cmd = match cmd {
            MenuCmd::Toggle(i) => match with_app(|a| a.accounts.iter().position(|u| Some(&u.dir) == dirs.get(i))).flatten() {
                Some(k) => MenuCmd::Toggle(k),
                None => return,
            },
            c => c,
        };
        run_menu_command(h, cmd);
    }
}

/// A list was opened or closed and is drawn now: start the change of the window height (at once when Windows has
/// animations off). A maximized or minimized window and a test snapshot keep their size.
unsafe fn start_growing(h: HWND) {
    let Some(opened) = with_app(|a| a.grow_wanted.take().filter(|_| a.snapshot.is_none())).flatten() else { return };
    let mut r = RECT::default();
    if IsZoomed(h) != 0 || IsIconic(h) != 0 || GetWindowRect(h, &mut r) == 0 {
        return;
    }
    let Some(work) = work_area(h) else { return };
    if with_app(|a| {
        a.grow = a.grow_plan(opened, r.bottom - r.top, work.bottom - r.bottom);
        a.grow.is_some()
    }) == Some(true)
    {
        SetTimer(h, TIMER_GROW, GROW_FRAME_MS, null());
    }
}

/// One frame of the growing window.
unsafe fn grow_step(h: HWND) {
    let next = with_app(|a| {
        let g = a.grow.as_ref()?;
        let part = if client_animations() { g.start.elapsed().as_secs_f32() * 1000.0 / GROW_MS } else { 1.0 };
        let height = lists::eased(g.from, g.to, part);
        if part >= 1.0 {
            a.grow = None;
        }
        Some((height, part >= 1.0))
    })
    .flatten();
    if next.is_none_or(|(_, last)| last) {
        KillTimer(h, TIMER_GROW);
    }
    let mut r = RECT::default();
    if let Some((height, _)) = next.filter(|_| GetWindowRect(h, &mut r) != 0) {
        SetWindowPos(h, 0, 0, 0, r.right - r.left, height, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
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
        let want = self.selected.as_ref().and_then(|p| self.session(p)).map(|s| s.account);
        let same = |w: usize, i: usize| self.accounts.get(w).zip(self.accounts.get(i)).is_some_and(|(a, b)| same_account(a, b));
        let wanted = |i: usize| want.is_some_and(|w| w == i || same(w, i));
        let headers = self.hits_left.iter().filter_map(|(o, k)| if let Hit::Header(i) = k { Some((*i, *o)) } else { None });
        let all: Vec<(usize, Rect)> = headers.collect();
        all.iter().find(|(i, _)| wanted(*i)).or(all.first()).copied()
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
    match tray_menu::header_command(show_menu(h, &items, pt)) {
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
    if !crate::ffi::may_show(text) {
        return 0;
    }
    MessageBoxW(h, t.as_ptr(), c.as_ptr(), kind | MB_SETFOREGROUND)
}

unsafe fn open_path(p: &Path) {
    let (op, target) = (ws("open"), ws(&p.to_string_lossy()));
    if crate::ffi::may_show(&p.to_string_lossy()) {
        ShellExecuteW(0, op.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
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
        MenuCmd::Messages(i) => toggle_messages(h, i),
        MenuCmd::RefreshLimits => {
            with_app(|a| a.start_refresh());
        }
        MenuCmd::Look(look) => choose_look(h, look),
    }
}

/// The look chosen in the tray menu: written into config.json (in the demo only kept in memory), then both windows are
/// drawn in it.
unsafe fn choose_look(h: HWND, look: Look) {
    let Some(path) = with_app(|a| if a.demo.is_some() { None } else { a.config_path.clone() }) else {
        return;
    };
    let demo = match path {
        Some(p) => {
            if let Err(e) = crate::config_write::apply(&p, &crate::config_write::ConfigEdit::Look(look)) {
                message_box(h, &e.to_string(), APP_NAME, MB_ICONERROR);
                return;
            }
            None
        }
        None => with_app(|a| Config { look, ..a.config.clone() }),
    };
    config_saved(demo, true);
    crate::settings_window::look_chosen(look);
}

/// A look for the first start of a new installation: Classic, written down at once, so that it stays (a missing "look"
/// means Calm, the look of everybody who had TrayHawk before the looks). None: TrayHawk ran here before.
fn first_look(path: &Path, traces: impl FnOnce() -> bool) -> Option<Look> {
    // the traces are looked for only without a settings file (they are outside of it)
    if path.exists() || path.parent().is_some_and(Path::exists) || traces() {
        return None;
    }
    // when it cannot be written this run has it anyway
    let _ = crate::config_write::apply(path, &crate::config_write::ConfigEdit::Look(Look::Classic));
    Some(Look::Classic)
}

/// Whether an earlier TrayHawk left something outside its settings: the data folder, opened images, the shortcut in
/// Startup, or its tray icon in the memory of Windows 11.
fn ran_before() -> bool {
    limits::data_dir().is_some_and(|d| d.exists())
        || std::env::temp_dir().join("TrayHawk").join("images").exists()
        || crate::startup::startup_dir().is_some_and(|d| crate::startup::is_enabled_in(&d))
        || reg_texts_below(r"Control Panel\NotifyIconSettings", "ExecutablePath").iter().any(|p| p.to_lowercase().ends_with(r"\trayhawk.exe"))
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

/// "Messages to working sessions" for one account, from the tray menu or from the button under a waiting message: off asks
/// for consent and turns them on, on asks and undoes.
unsafe fn toggle_messages(h: HWND, i: usize) {
    let Some(Some((dir, name, data))) = with_app(|a| {
        let u = a.accounts.get(i).filter(|_| a.demo.is_none())?;
        Some((u.dir.clone(), u.name.clone(), a.data_dir.clone()))
    }) else {
        return;
    };
    use setup::{messages, SetupError};
    let settings = dir.join("settings.json").display().to_string();
    let caption = i18n::tr(Key::MsgTitle);
    let ask = |text: &str| message_box(h, text, caption, MB_YESNO | MB_ICONQUESTION) == IDYES;
    // an entry that does not work (its program is gone, an event is missing) is mended, not taken out
    let on = messages::has_ours(&dir) && messages::takes(&dir, None) != Takes::No;
    let result: Result<Option<Key>, SetupError> = (|| {
        let data = data.ok_or(SetupError::NoDataFolder)?;
        if on {
            if !ask(&i18n::trf(Key::MsgUndoBody, &[&name, &settings])) {
                return Ok(None);
            }
            return messages::undo(&dir, &data).map(|o| Some(if o == setup::UndoOutcome::NothingToUndo { Key::SetupNothing } else { Key::MsgUndone }));
        }
        let cli = setup::cli_path().filter(|p| p.is_file()).ok_or(SetupError::NoCli)?;
        // only the plan the user saw is written; when the file changed while the question was open, it comes again
        for _ in 0..3 {
            let plan = messages::plan(&dir, &cli)?;
            if plan.already_on {
                return Ok(Some(Key::SetupNothing));
            }
            if !ask(&tray_menu::messages_body(i18n::lang(), &dir, &name, &plan)) {
                return Ok(None);
            }
            match messages::enable_planned(&dir, &cli, &data, now(), &plan) {
                Err(SetupError::ChangedMeanwhile) => continue,
                r => return r.map(|_| Some(Key::MsgDone)),
            }
        }
        Err(SetupError::ChangedMeanwhile)
    })();
    match result {
        Ok(None) => {}
        Ok(Some(key)) => {
            with_app(|a| {
                a.pending_balloon_session = None;
                a.balloon(&i18n::trf(key, &[&name]));
                a.look_up_notes(true);
            });
            redraw(h);
        }
        Err(e) => {
            message_box(h, &i18n::trf(Key::SetupFailed, &[&settings, &e.to_string()]), caption, MB_ICONERROR);
        }
    }
}

/// The theme of the main window (None while it is busy or gone).
pub(crate) fn main_theme() -> Option<Theme> {
    with_app(|a| a.theme)
}

/// Account folders the main window shows and their names.
pub(crate) fn shown_accounts() -> Option<Vec<(PathBuf, String)>> {
    with_app(|a| a.accounts.iter().map(|u| (u.dir.clone(), u.name.clone())).collect())
}

/// The subscriptions the usage icon can show.
pub(crate) fn usage_choices() -> Option<Vec<UsageChoice>> {
    with_app(|a| a.usage_choices())
}

/// Account folders in the order the main window draws them (active ones, then idle ones).
pub(crate) fn display_dirs() -> Option<Vec<PathBuf>> {
    with_app(|a| {
        let (active, inactive) = a.display_indexes(now());
        active.into_iter().chain(inactive).filter_map(|i| a.accounts.get(i).map(|u| u.dir.clone())).collect()
    })
}

/// The settings window saved config.json: read it now instead of on the next tick. `demo`: the settings of the demo, which
/// has no file; the look and the light or dark mode show at once there too. `chosen`: a look was just picked.
pub(crate) fn config_saved(demo: Option<Config>, chosen: bool) {
    let done = with_app(|a| {
        let (before, look) = (a.theme, a.config.look);
        if let Some(c) = demo {
            (a.config.look, a.config.theme) = (c.look, c.theme);
            a.apply_theme();
        }
        a.tick();
        if chosen || a.config.look != look {
            // a look chosen now wins over --look, also when it is the one in the file
            a.look_override = None;
            a.apply_theme();
        }
        (a.hwnd, a.theme != before)
    });
    let Some((h, theme)) = done else { return };
    redraw(h);
    if theme {
        crate::settings_window::theme_changed();
        // both windows in one go, so the change is one picture
        unsafe { UpdateWindow(h) };
    }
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
        WM_QUIT_TRAYHAWK.store(RegisterWindowMessageW(ws(QUIT_MESSAGE).as_ptr()), std::sync::atomic::Ordering::Relaxed);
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
        let mut v = v;
        if !test_mode && v.demo.is_none() && v.look.is_none() && v.config == config::default_path() {
            if let Some(look) = v.config.as_deref().and_then(|p| first_look(p, ran_before)) {
                // read back from the settings; only when they could not be written this run needs it told
                v.look = (!v.config.as_deref().is_some_and(Path::exists)).then_some(look);
            }
        }
        let mut app = App::new(hwnd, scale, &v, icon_small);
        app.apply_language();
        if v.demo.is_some() {
            SetWindowTextW(hwnd, ws(i18n::tr(Key::DemoTitle)).as_ptr());
        }
        // two worker threads for thumbnails (decoding off the window thread)
        app.decoder = Some(Decoder::new(2, hwnd, WM_THUMBNAIL));
        window_frame(hwnd, &app.theme);
        if !test_mode {
            app.add_tray();
            // with --tray the icon is the only way into the window: when the taskbar has not accepted it yet after sign-in (or
            // Explorer crashed), the timer tries to add it again every second
            TRAY_WANTED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        app.tick();
        APP.with(|a| *a.borrow_mut() = Some(app));
        // a click is answered also when other programs keep every core busy; the thread rests between messages
        crate::reader::hurry(true);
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
        // on a busy computer the desktop manager can be behind: draw now and wait until it has the picture
        InvalidateRect(h, null(), 0);
        UpdateWindow(h);
        for _ in 0..3 {
            DwmFlush();
        }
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
    if msg != 0 && msg == WM_QUIT_TRAYHAWK.load(std::sync::atomic::Ordering::Relaxed) {
        DestroyWindow(h);
        return 0;
    }
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            paint_into(h, dc);
            EndPaint(h, &ps);
            start_growing(h);
            0
        }
        WM_ENTERSIZEMOVE => {
            // the user takes over
            KillTimer(h, TIMER_GROW);
            with_app(|a| a.grow = None);
            DefWindowProcW(h, msg, wp, lp)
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
            if with_app(|a| a.windows_changed() && a.snapshot.is_none()) == Some(true) {
                redraw(h);
                crate::settings_window::theme_changed();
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
                if with_app(|a| {
                    a.head_button_at(pt.x, pt.y).is_some()
                        || a.hits_thumbs.iter().any(|(r, _)| r.contains(pt.x, pt.y))
                        || a.hits_notes.iter().any(|(r, ..)| r.contains(pt.x, pt.y))
                        || (a.scrollbar_hit(pt.x, pt.y).is_none() && a.hits_left.iter().any(|(r, k)| matches!(k, Hit::List(_)) && r.contains(pt.x, pt.y)))
                }) == Some(true)
                {
                    SetCursor(LoadCursorW(0, IDC_HAND as *const u16));
                    return 1;
                }
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_TIMER => {
            if wp == TIMER_GROW {
                grow_step(h);
                return 0;
            }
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
            let before = main_theme();
            if with_app(|a| a.tick()) == Some(true) {
                redraw(h);
            }
            if main_theme() != before {
                // the look was changed in config.json by hand
                crate::settings_window::theme_changed();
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
        WM_MEASUREITEM if lp != 0 && measure_menu_item(&mut *(lp as *mut MEASUREITEMSTRUCT)) => 1,
        WM_DRAWITEM if lp != 0 && draw_menu_item(&*(lp as *const DRAWITEMSTRUCT)) => 1,
        WM_MENUCHAR => match menu_letter(lp, (wp & 0xFFFF) as u16) {
            0 => DefWindowProcW(h, msg, wp, lp),
            answer => answer,
        },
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
            if let Some(button) = with_app(|a| a.head_click(x, y)).flatten() {
                redraw(h);
                if button == HeadButton::Settings {
                    open_settings(h);
                }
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
        WM_STEPS => {
            // wp 1: the search of the open session goes on
            if with_app(|a| a.take_steps()) == Some(true) || wp == 1 {
                redraw(h);
            }
            0
        }
        WM_NOTES => {
            if wp == 1 {
                // the button under a message of the open session
                match with_app(|a| (a.demo.is_some(), a.selected.as_ref().and_then(|p| a.session(p)).map(|s| s.account))) {
                    Some((true, _)) => {
                        message_box(h, i18n::tr(Key::MenuDemo), i18n::tr(Key::MsgTitle), 0);
                    }
                    Some((false, Some(i))) => toggle_messages(h, i),
                    _ => {}
                }
            }
            with_app(|a| a.look_up_notes(true));
            redraw(h);
            0
        }
        WM_NAMES => {
            if with_app(|a| a.take_names()) == Some(true) {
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
            } else if with_app(|a| {
                a.note_focus_key(wp, shift) || a.focused_key(wp, shift) || a.note_key(wp, ctrl) || a.search_key(wp, ctrl, shift) || a.list_key(wp, shift)
            }) == Some(true)
            {
                redraw(h);
            } else if wp == VK_ESCAPE {
                // nothing left to close inside: the window goes to the tray, as the X does it (without a tray icon it stays)
                if tray_toggle::on_close(with_app(|a| a.tray) == Some(true)) == OnClose::Hide {
                    ShowWindow(h, SW_HIDE);
                }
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
        let th = Theme::new(false, Look::Calm);
        // API budget: its own scale 75 / 90
        assert_eq!(
            [91.0, 90.0, 80.0, 75.0, 74.9, 10.0].map(budget_level).map(|c| level_color(&th, c)),
            [th.error, th.error, th.warn, th.warn, th.text, th.text]
        );
        // subscription: the scale of the icon, 85 / 95 and the forecast
        assert_eq!(level_color(&th, pace::share_color(96.0, None)), th.error);
        assert_eq!(level_color(&th, pace::share_color(90.0, None)), th.warn);
        assert_eq!(level_color(&th, pace::share_color(80.0, None)), th.text);
        assert_eq!(level_color(&th, IconColor::Gray), th.muted);
        // the colour belongs to the number as it is written ("95.0%" is red)
        assert_eq!((i18n::percent(Lang::En, 94.96).as_str(), level_color(&th, pace::share_color(94.96, None))), ("95.0%", th.error));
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
    fn the_share_is_the_week_then_the_five_hours() {
        let t = 1_796_670_000;
        let w = |percent: f64, resets_at: Option<i64>| Some(LimitWindow { percent, resets_at, measured_at: Some(t - 60) });
        let both = Limits { five_hour: w(23.0, Some(t + 600)), seven_day: w(84.8, Some(t + 86400)), ..Default::default() };
        assert_eq!(limit_share(&both, t), Some(84.8));
        // the week past its reset or unknown: the five-hour window, named
        let five_only = Limits { five_hour: w(23.0, Some(t + 600)), seven_day: w(84.8, Some(t - 10)), ..Default::default() };
        assert_eq!(limit_share(&five_only, t), Some(23.0));
        assert_eq!(limit_share(&Limits::default(), t), None);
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
            look: None,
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
        let y_off = a.draw_limits_header(&canvas, &off, 0, t, today, None);
        assert!(matches!(a.hits_left.last(), Some((_, Hit::Link(url))) if url == LIMITS_DOCS_URL));
        let links = a.hits_left.len();
        let y_on = a.draw_limits_header(&canvas, &on, 0, t, today, None);
        assert_eq!(a.hits_left.len(), links, "no link when limits are known");
        assert!(y_on > y_off, "the week and five-hour lines need more room: {y_on} vs {y_off}");
        assert_eq!(a.draw_api_header(&canvas, &api, 0), y_off, "an API header keeps its old height");
        // an account whose status line runs without limits gets no link
        let mut waiting = off.clone();
        waiting.limits.status_seen_at = Some(t);
        a.draw_limits_header(&canvas, &waiting, 0, t, today, None);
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
            assert!(
                (a.head_button_at(cx, cy) == Some(HeadButton::Settings))
                    && (a.head_button_at(b.x, b.y) == Some(HeadButton::Settings))
                    && (a.head_button_at(b.x + b.w - 1, b.y + b.h - 1) == Some(HeadButton::Settings))
            );
            assert!(
                !(a.head_button_at(b.x - 1, cy) == Some(HeadButton::Settings))
                    && !(a.head_button_at(cx, b.y + b.h) == Some(HeadButton::Settings))
                    && !(a.head_button_at(b.x + b.w, cy) == Some(HeadButton::Settings))
            );
            // the title and a session row are not the button
            assert!(!(a.head_button_at(a.dp(60.0), cy) == Some(HeadButton::Settings)) && !(a.head_button_at(cx, a.dp(120.0)) == Some(HeadButton::Settings)));
            // hover: entering redraws, the tooltip waits for its timer, staying does not redraw, leaving clears both
            assert!(a.mouse_move(cx, cy));
            assert!(a.head_hover == Some(HeadButton::Settings) && !a.head_tip);
            assert!(!a.mouse_move(cx + 1, cy));
            a.head_tip = true;
            assert!(a.mouse_move(cx, a.dp(200.0)));
            assert!(a.head_hover.is_none() && !a.head_tip);
            assert!(a.mouse_move(cx, cy) && a.mouse_leave());
            assert!(a.head_hover.is_none());
        }
        // the snapshot switch keeps the hover and the tooltip on
        let mut v = options(None);
        v.settings_hover = true;
        let mut a = App::new(0, 1.0, &v, 0);
        a.width = 1240;
        a.height = 820;
        assert!(a.head_hover == Some(HeadButton::Settings) && a.head_tip);
        assert!(!a.mouse_leave() && a.head_hover == Some(HeadButton::Settings));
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
        assert!(a.on_tip_timer() && a.head_tip);
        // a click on the gear, then a late timer: no tooltip over the settings window
        assert!(a.mouse_move(cx, a.dp(200.0)) && a.mouse_move(cx, cy));
        assert_eq!(a.head_click(cx, cy), Some(HeadButton::Settings));
        assert!(!a.on_tip_timer());
        assert!(!a.head_tip && a.head_hover.is_none());
        // a press elsewhere is not the gear
        assert_eq!(a.head_click(cx, a.dp(200.0)), None);
        // moving on the gear again hovers again
        assert!(a.mouse_move(cx + 1, cy) && a.head_hover == Some(HeadButton::Settings));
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
        // without a session all of them are idle ones; the manual order holds there too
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
        assert_eq!(names(&a, &a.display_indexes(t).1), vec!["a", "b", "c"]);
        let before = a.compute_signature(t);
        // the settings window saves a dragged order; the next tick takes it
        crate::config_write::apply(&path, &crate::config_write::ConfigEdit::SetOrder(vec![dirs[2].clone(), dirs[0].clone(), dirs[1].clone()])).unwrap();
        a.config_mtime = None;
        a.tick();
        assert_eq!(a.config.account_order, crate::config::AccountOrder::Manual);
        assert_eq!(names(&a, &a.display_indexes(t).1), vec!["c", "a", "b"]);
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
            look: None,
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
            look: None,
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
        // the thumbnail is read (1920 × 1080 \u{2192} 360 × 203): the row gets lower and a scroll at the end stays at the end
        let o = a.timeline.as_ref().unwrap().rows[i].step.image.clone().unwrap();
        a.image_sizes.insert(source_key(&o), (1920, 1080));
        a.changed_images.insert(image_id(&o));
        a.draw_timeline(&canvas, now());
        assert_eq!(a.row_heights[i], plain + 203 + 8);
        let total: i32 = a.row_heights.iter().sum();
        let max = (total - (a.height - a.note_h() - a.right_head_h() - a.dp(8.0)) + a.dp(16.0)).max(0);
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
        a.accounts = vec![Account::sample(r"C:\Users\J\.claude", "work")];
        a.last_activity = vec![None];
        // closed: the keys stay with scrolling
        assert!(!a.search_key(0x46, false, false), "F without Ctrl");
        assert!(!a.search_key(VK_LEFT, false, false) && !a.search_key(VK_ESCAPE, false, false));
        assert!(!a.search_char(' ' as u16) && !a.search_char(0x0D) && !a.search.open, "a space, Enter: no search");
        assert!(a.search_key(0x46, true, false), "Ctrl+F");
        assert!(a.search.open && a.search.query.is_empty());
        for u in "D\u{e1}rk".encode_utf16() {
            assert!(a.search_char(u));
        }
        assert!(!a.search_char(0x06), "the control character of Ctrl+F is not typed");
        assert_eq!((a.search.edit.text.as_str(), a.search.query.as_str()), ("D\u{e1}rk", "dark"));
        assert_eq!(a.found.len(), 1);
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
        assert_eq!(a.found.len(), 0);
        // F3 opens the field again with the last query
        assert!(a.search_key(VK_F3, false, false));
        assert!(a.search.open && a.search.query == "dark");
        // typing opens the field by itself; the last query is replaced, not continued
        assert!(a.search_key(VK_ESCAPE, false, false));
        assert!(a.search_char('f' as u16));
        assert!(a.search.open && a.search.query == "f" && a.found.len() == 1);
        // Ctrl+F in the open field selects the text
        assert!(a.search_key(0x46, true, false) && a.search.edit.all);
        assert!(a.search_char('d' as u16));
        assert_eq!(a.search.edit.text, "d");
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
        assert_eq!(a.hits_left.iter().filter(|(_, k)| matches!(k, Hit::Header(_))).count(), 1, "idle accounts stand behind one row");
        a.press_list(&ListButton::Idle);
        a.draw_left(&canvas, t);
        let headers: Vec<(Rect, usize)> = a.hits_left.iter().filter_map(|(o, k)| if let Hit::Header(i) = k { Some((*o, *i)) } else { None }).collect();
        // opened, the idle account has a header too (the same right-click menu)
        assert_eq!(headers.iter().map(|h| h.1).collect::<Vec<_>>(), [1, 0]);
        let idle_r = headers[1].0;
        assert_eq!(a.header_at(idle_r.x + idle_r.w / 2, idle_r.y + idle_r.h / 2), Some(0));
        let (r, ui) = headers[0];
        assert_eq!(ui, 1);
        assert_eq!(a.header_at(r.x + r.w / 2, r.y + r.h / 2), Some(1));
        assert_eq!(a.header_at(r.x + r.w / 2, a.height - 2), None);
        assert_eq!(a.keyboard_header().map(|(i, _)| i), Some(1));
        // a left click on the header does nothing; in its middle stands the link to the help while there are no limits
        assert!(!a.click(r.x + 1, r.y + 1));
        let opened = crate::ffi::shown(|| assert!(!a.click(r.x + r.w / 2, r.y + r.h / 2)));
        assert!(opened.len() == 1 && opened[0].ends_with("docs/limits.md"), "{opened:?}");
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
                let y_end = a.draw_limits_header(&canvas, &first, r0.y + a.dp(6.0), t, local_time(t), None);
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
        assert_eq!(a.usage_icon, Some((Some("88".into()), IconColor::Orange, size, Look::Calm, a.light_taskbar)));
        let first = a.usage_hicon;
        assert_ne!(first, 0);
        // nothing changed: the same handle (no new icon every second)
        a.update_tray(t);
        assert_eq!(a.usage_hicon, first);
        // the account from the settings, by its limits key or name in any case
        a.config.tray_usage_account = Some("WORK".into());
        a.update_tray(t);
        assert_eq!(a.usage_icon, Some((Some("41".into()), IconColor::Green, size, Look::Calm, a.light_taskbar)));
        assert_ne!(a.usage_hicon, first);
        a.config.tray_usage_account = Some("home".into());
        a.update_tray(t);
        assert_eq!(a.usage_icon.as_ref().map(|k| k.1), Some(IconColor::Orange));
        // another folder of the same subscription (one limits key) with a newer reading: one line in the tip, that reading
        let mut twin = Account::sample(r"C:\Users\J\.claude-home2", "home2");
        twin.limits_key = "HOME".into();
        let mut newer = week_pace(90.0, t, 30 * 3600, Outlook::Reaches { at: t + 16 * 3600, before_reset: 14 * 3600 });
        newer.measured_at = t + 60;
        a.paces.insert(twin.id.clone(), vec![newer]);
        // and a folder that never signed in and has no reading: no line at all
        a.accounts.extend([twin, Account::sample(r"C:\Users\J\.claude-job", "job")]);
        a.last_activity.extend([None, None]);
        a.update_tray(t);
        assert_eq!(a.usage_icon.as_ref().and_then(|k| k.0.clone()).as_deref(), Some("90"));
        assert_eq!(a.tip.lines().count(), 2, "{}", a.tip);
        assert!(!a.tip.contains("home2") && !a.tip.contains("job"), "{}", a.tip);
        a.accounts.truncate(3);
        a.last_activity.truncate(3);
        // a reading just under 2 hours old keeps its colour, older than 2 hours: grey with its number
        a.paces.get_mut(&home.id).unwrap()[0].measured_at = t - 2 * 3600 + 60;
        a.update_tray(t);
        assert_eq!(a.usage_icon.as_ref().map(|k| k.1), Some(IconColor::Orange));
        a.paces.get_mut(&home.id).unwrap()[0].measured_at = t - 2 * 3600 - 60;
        a.update_tray(t);
        assert_eq!(a.usage_icon, Some((Some("88".into()), IconColor::Gray, size, Look::Calm, a.light_taskbar)));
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
            // as long as the program itself waits for it: another program can take long to start on a busy computer
            for _ in 0..=refresh::TIMEOUT.as_millis() / 50 {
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

    /// An App with the accounts and one session for each (account, minutes since it wrote, minutes since it started).
    fn app_with_sessions(accounts: Vec<Account>, sessions: &[(usize, i64, i64)], t: i64) -> (App, Canvas) {
        let mut a = App::new(0, 1.0, &options(None), 0);
        (a.home, a.env_config_dir, a.data_dir) = (None, None, None);
        (a.width, a.height) = (1240, 4000);
        a.sessions = sessions
            .iter()
            .enumerate()
            .map(|(k, &(account, wrote, started))| Session {
                path: PathBuf::from(format!(r"C:\claude\s{k}.jsonl")),
                account,
                title: format!("s{k}"),
                start: t - started * 60,
                end: t - wrote * 60,
                agents: vec![],
            })
            .collect();
        a.last_activity = (0..accounts.len()).map(|i| a.sessions.iter().filter(|s| s.account == i).map(|s| s.end).max()).collect();
        a.accounts = accounts;
        let canvas = Canvas::new(a.width, a.height).unwrap();
        (a, canvas)
    }

    /// Titles of the sessions in the left panel, from top to bottom.
    fn drawn(a: &mut App, canvas: &Canvas, t: i64) -> Vec<String> {
        a.draw_left(canvas, t);
        let titles =
            a.hits_left.iter().filter_map(|(_, k)| if let Hit::Session(p) = k { Some(p.file_stem().unwrap().to_string_lossy().into_owned()) } else { None });
        titles.collect()
    }

    fn labels(a: &App) -> Vec<ListButton> {
        a.list_buttons.iter().map(|(_, b)| b.clone()).collect()
    }

    #[test]
    fn every_running_session_shows_the_others_by_5_10_all() {
        let t = 1_796_670_000;
        // 18 at work (one of them silent for 9 minutes: a long tool call), 23 others
        let mut list: Vec<(usize, i64, i64)> = (0..18).map(|k| (0, if k == 7 { 9 } else { 0 }, 100 + k)).collect();
        list.extend((0..23).map(|k| (0, 20 + k, 300 + k)));
        let one = Account::sample(r"C:\Users\J\.claude", "main");
        let id = one.id.clone();
        let (mut a, canvas) = app_with_sessions(vec![one], &list, t);
        let show = |l: Level| ListButton::Show(id.clone(), l);
        let first = drawn(&mut a, &canvas, t);
        assert_eq!(first.len(), 18 + 5);
        assert_eq!(first[..18], (0..18).map(|k| format!("s{k}")).collect::<Vec<_>>(), "all at work on top, newest start first");
        assert_eq!(labels(&a), [show(Level::Ten)]);
        // a click on the button (scrolled into view)
        a.scroll_to(Panel::Left, true);
        a.draw_left(&canvas, t);
        let r = a.hits_left.iter().find(|(_, k)| matches!(k, Hit::List(_))).unwrap().0;
        assert!(a.click(r.x + 5, r.y + 5));
        assert_eq!(a.grow_wanted, Some(true));
        assert_eq!(drawn(&mut a, &canvas, t).len(), 18 + 10);
        assert_eq!(labels(&a), [show(Level::All), show(Level::Five)]);
        a.press_list(&show(Level::All));
        assert_eq!(drawn(&mut a, &canvas, t).len(), 18 + 23);
        assert_eq!(labels(&a), [show(Level::Five)]);
        // the choice holds when sessions change
        a.sessions.pop();
        assert_eq!(drawn(&mut a, &canvas, t).len(), 18 + 22);
        a.press_list(&show(Level::Five));
        assert_eq!(a.grow_wanted, Some(false));
        assert_eq!(drawn(&mut a, &canvas, t).len(), 18 + 5);
        // five others: no button; the selected session shows even when it is hidden behind the number
        a.sessions.truncate(18 + 5);
        assert_eq!((drawn(&mut a, &canvas, t).len(), labels(&a).len()), (18 + 5, 0));
        let (mut a, canvas) = app_with_sessions(vec![Account::sample(r"C:\Users\J\.claude", "main")], &list, t);
        a.selected = Some(a.sessions[40].path.clone());
        assert_eq!(drawn(&mut a, &canvas, t).len(), 18 + 6);
    }

    #[test]
    fn list_buttons_by_keyboard() {
        let t = 1_796_670_000;
        let list: Vec<(usize, i64, i64)> = (0..46).map(|k| (k % 2, 20 + k as i64, 300 + k as i64)).collect();
        let accounts = vec![Account::sample(r"C:\a", "a"), Account::sample(r"C:\b", "b"), Account::sample(r"C:\c", "c")];
        let ids: Vec<String> = accounts.iter().map(|u| u.id.clone()).collect();
        let (mut a, canvas) = app_with_sessions(accounts, &list, t);
        a.draw_left(&canvas, t);
        let show = |k: usize, l: Level| ListButton::Show(ids[k].clone(), l);
        assert_eq!(labels(&a), [show(0, Level::Ten), show(1, Level::Ten), ListButton::Idle]);
        assert!(!a.list_key(VK_RETURN, false), "nothing has the focus yet");
        assert!(a.list_key(VK_TAB, false) && a.list_focus == Some(show(0, Level::Ten)));
        // Enter: ten; the focus goes on to the first button of the same list, Space: all
        assert!(a.list_key(VK_RETURN, false));
        a.draw_left(&canvas, t);
        assert_eq!(a.list_focus, Some(show(0, Level::All)));
        assert!(a.list_key(VK_SPACE, false));
        assert_eq!(drawn(&mut a, &canvas, t).len(), 23 + 5);
        assert_eq!(a.list_focus, Some(show(0, Level::Five)));
        // Tab scrolls the next button into view, Shift+Tab goes back, round at the ends
        a.height = 820;
        a.draw_left(&canvas, t);
        a.list_key(VK_TAB, false);
        a.draw_left(&canvas, t);
        let m = a.left.metrics.unwrap();
        let r = a.list_buttons.iter().find(|(_, b)| Some(b) == a.list_focus.as_ref()).unwrap().0;
        assert!(a.left.offset > 0 && r.y >= m.track_y && r.y + r.h <= m.track_y + m.track_h);
        a.list_key(VK_TAB, true);
        assert_eq!(a.list_focus, Some(show(0, Level::Five)));
        a.list_key(VK_TAB, true);
        assert_eq!(a.list_focus, Some(ListButton::Idle));
        assert!(a.list_key(VK_RETURN, false) && a.idle_open);
        assert!(a.list_key(VK_ESCAPE, false) && a.list_focus.is_none());
        assert!(!a.list_key(VK_ESCAPE, false), "Esc is free again");
    }

    #[test]
    fn folders_of_one_account_are_one_section_and_idle_ones_one_row() {
        let t = 1_796_670_000;
        let mut accounts: Vec<Account> = [("main", "main"), ("alice", "alice"), ("key", "key"), ("leftover", "leftover"), ("bob", "bob")]
            .iter()
            .map(|(d, n)| Account::sample(&format!(r"C:\Users\J\.claude-{d}"), n))
            .collect();
        for i in [0, 1] {
            accounts[i].email = Some("alice@example.com".into());
            accounts[i].signed_in = true;
        }
        accounts[2].kind = crate::config::AccountKind::Api;
        (accounts[4].email, accounts[4].signed_in) = (Some("bob@example.com".into()), true);
        // the newest reading of the limits is in the second folder
        accounts[1].limits = limits_with_week(90.0, t, 3600);
        // sessions: two folders of one account; the API key and the leftover 4 days ago (not in the list any more); bob 5
        // days ago, but signed in
        let (mut a, canvas) = app_with_sessions(accounts, &[(0, 0, 50), (1, 0, 40), (1, 30, 200)], t);
        a.last_activity[2] = Some(t - 4 * 86400);
        a.last_activity[3] = Some(t - 4 * 86400);
        a.last_activity[4] = Some(t - 5 * 86400);
        assert_eq!(a.sections(t), (vec![vec![0, 1], vec![4]], vec![vec![2], vec![3]]));
        assert_eq!(drawn(&mut a, &canvas, t), ["s1", "s0", "s2"], "sessions of both folders together");
        let u = a.section_account(&[0, 1]);
        assert_eq!((u.name.as_str(), u.limits.seven_day.as_ref().map(|w| w.percent)), ("main", Some(90.0)));
        assert_eq!(a.section_name(1, t), "main");
        let headers = |a: &App| a.hits_left.iter().filter(|(_, k)| matches!(k, Hit::Header(_))).count();
        assert_eq!((headers(&a), labels(&a)), (2, vec![ListButton::Idle]));
        a.press_list(&ListButton::Idle);
        a.draw_left(&canvas, t);
        assert_eq!(headers(&a), 4);
        // costs of both folders together, none while one of them is still counted
        let costs = |usd: f64, counted: bool| costs::AccountCosts {
            month: Summary { usd, requests: 1, ..Summary::default() },
            month_counted: counted,
            sessions: HashMap::new(),
        };
        a.cost_report = Some(HashMap::from([(a.accounts[0].dir.clone(), costs(2.0, true)), (a.accounts[1].dir.clone(), costs(0.5, true))]));
        assert_eq!(a.section_month(&[0, 1]).map(|s| (s.usd, s.requests)), Some((2.5, 2)));
        a.cost_report.as_mut().unwrap().insert(a.accounts[1].dir.clone(), costs(0.5, false));
        assert!(a.section_month(&[0, 1]).is_none());
    }

    #[test]
    fn window_follows_the_opened_list() {
        let t = 1_796_670_000;
        let list: Vec<(usize, i64, i64)> = (0..23).map(|k| (0, 20 + k, 300 + k)).collect();
        let (mut a, _) = app_with_sessions(vec![Account::sample(r"C:\a", "a")], &list, t);
        let id = a.accounts[0].id.clone();
        let at = |a: &mut App, level: Level, height: i32| {
            a.height = height;
            a.press_list(&ListButton::Show(id.clone(), level));
            let opened = a.grow_wanted.take().unwrap();
            let canvas = Canvas::new(a.width, a.height).unwrap();
            a.draw_left(&canvas, t);
            a.grow_plan(opened, height, 400).map(|g| g.to)
        };
        let ten = at(&mut a, Level::Ten, 500).unwrap();
        assert!(ten > 500 && ten < 900, "{ten}");
        let all = at(&mut a, Level::All, ten).unwrap();
        assert_eq!(all, ten + 400, "to the edge of the screen, the rest scrolls");
        assert_eq!(at(&mut a, Level::Five, all), Some(500), "back to the height before");
        assert!(a.grown.is_none());
        assert_eq!(at(&mut a, Level::Five, 500), None);
    }

    #[test]
    fn equal_steps_draw_as_one_row() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-equal-steps-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        let path = a.selected.clone().unwrap();
        let line = |s: u32, text: &str| {
            format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T21:01:{s:02}.000Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n")
        };
        let add = |a: &mut App, lines: &str| {
            use std::io::Write;
            std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(lines.as_bytes()).unwrap();
            a.timeline.as_mut().unwrap().refresh(&[]);
        };
        a.draw_timeline(&canvas, now());
        let n = a.row_heights.len();
        let before: i32 = a.row_heights.iter().sum();
        // one step, then thirteen more of the same: one row, its text counts them
        add(&mut a, &line(1, "Wait for the build"));
        a.draw_timeline(&canvas, now());
        let one: i32 = a.row_heights.iter().sum();
        assert!(one > before);
        for s in 2..=14 {
            add(&mut a, &line(s, "Wait for the build"));
            // the search asks for the rows before they are drawn: the heights still follow
            a.update_runs();
        }
        a.draw_timeline(&canvas, now());
        assert_eq!(a.row_heights.len(), n + 14);
        assert_eq!(a.row_heights.iter().sum::<i32>(), one);
        assert!(a.row_heights[n + 1..].iter().all(|&h| h == 0));
        let text = a.row_text(n).to_string();
        assert!(text.starts_with("Wait for the build, 14\u{d7}, "), "{text}");
        assert_eq!(a.row_runs[n].last as usize, n + 13);
        // the search finds it once, another step starts a new row
        a.search.open();
        for u in "wait for".encode_utf16() {
            a.search_char(u);
        }
        a.draw(&canvas);
        assert_eq!(a.search.rows, [n]);
        add(&mut a, &(line(20, "Done") + &line(21, "Wait for the build")));
        a.draw(&canvas);
        assert_eq!(a.search.rows, [n, n + 15]);
        assert_eq!(a.row_text(n + 15), "Wait for the build");
        std::fs::remove_dir_all(&d).unwrap();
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

    // --- Looks ---

    const SIX: [(Look, bool); 6] =
        [(Look::Calm, false), (Look::Calm, true), (Look::Classic, false), (Look::Classic, true), (Look::Bold, false), (Look::Bold, true)];

    /// A window with an account and a session in every state, and a timeline.
    fn app_with_states(d: &Path, scale: f32) -> App {
        let t = now();
        let (mut a, _) = app_with_image(d, scale);
        let timeline_session = Session { path: a.selected.clone().unwrap(), account: 0, title: String::new(), start: 0, end: 0, agents: vec![] };
        (a.home, a.env_config_dir) = (None, None);
        a.data_dir = Some(d.to_path_buf());
        let mut accounts = Vec::new();
        let mut paces = HashMap::new();
        let mut add = |name: &str, percent: f64, outlook: Outlook, age: i64| {
            let mut u = Account::sample(&format!(r"C:\Users\J\.claude-{name}"), name);
            u.signed_in = true;
            u.limits = limits_with_week(percent, t, 30 * 3600);
            if let Some(w) = &mut u.limits.seven_day {
                w.measured_at = Some(t - age);
            }
            if let Some(w) = &mut u.limits.five_hour {
                w.measured_at = Some(t - age);
            }
            let mut p = week_pace(percent, t, 30 * 3600, outlook);
            p.measured_at = t - age;
            paces.insert(u.id.clone(), vec![p]);
            accounts.push(u);
        };
        add("good", 41.2, Outlook::Lasts { at_reset: 75.0 }, 60);
        add("orange", 88.0, Outlook::Reaches { at: t + 16 * 3600, before_reset: 14 * 3600 }, 60);
        add("red", 97.4, Outlook::Reaches { at: t + 3600, before_reset: 29 * 3600 }, 60);
        add("spent", 100.0, Outlook::Spent, 60);
        add("old reading", 63.0, Outlook::Lasts { at_reset: 80.0 }, 5 * 3600);
        let mut five = Account::sample(r"C:\Users\J\.claude-five", "after the reset");
        five.signed_in = true;
        five.limits = limits_with_week(50.0, t, -60);
        five.limits.five_hour = Some(LimitWindow { percent: 33.0, resets_at: Some(t + 600), measured_at: Some(t - 60) });
        accounts.push(five);
        accounts.push(Account { is_new: true, ..Account::sample(r"C:\Users\J\.claude-off", "limits off") });
        let mut api = Account::sample(r"C:\Users\J\.claude-billing", "API key with a rather long name for its place");
        (api.kind, api.monthly_budget_usd, api.is_new) = (crate::config::AccountKind::Api, Some(50.0), true);
        accounts.push(api);
        a.accounts = accounts;
        a.paces = paces;
        // it writes an hour from now: still running however long a busy computer takes for the test
        // running (the one with the timeline), waiting for approval, for a reply, done; the other accounts have none
        let mut sessions =
            vec![Session { title: "Add a dark mode toggle to the settings page of the web app".into(), start: t - 400, end: t + 3600, ..timeline_session }];
        let ids = ["5f0c1e2a-0000-4000-8000-000000000001", "5f0c1e2a-0000-4000-8000-000000000002", "5f0c1e2a-0000-4000-8000-000000000003"];
        let titles = ["Migrate the photo library", "Which colours do you want for the header", "Fix the flaky login test on CI"];
        for (k, (id, title)) in ids.iter().zip(titles).enumerate() {
            sessions.push(Session {
                path: d.join(format!("{id}.jsonl")),
                account: k.min(1),
                title: title.into(),
                start: t - 900,
                end: t - 200 - k as i64 * 3000,
                agents: vec![],
            });
        }
        let mut by_account: HashMap<usize, String> = HashMap::new();
        for (k, event, kind) in [(0usize, "PermissionRequest", None), (1, "Notification", Some("idle_prompt"))] {
            let e = hooks::HookEvent {
                time_ms: (t - 100) * 1000,
                session_id: ids[k].into(),
                event: event.into(),
                notification_type: kind.map(str::to_string),
                agent_id: None,
            };
            by_account.entry(sessions[k + 1].account).or_default().push_str(&(hooks::event_line(&e) + "\n"));
        }
        for (i, text) in by_account {
            let p = hooks::events_path(d, &a.accounts[i].dir);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let ids: Vec<String> = a.accounts.iter().map(|u| u.id.clone()).collect();
        a.events.refresh(Some(d), &ids);
        a.last_activity = (0..a.accounts.len()).map(|i| Some(t - 100 - i as i64)).collect();
        a.sessions = sessions;
        a.selected = Some(a.sessions[0].path.clone());
        a
    }

    fn set_look(a: &mut App, look: Look, dark: bool) {
        (a.config.look, a.dark_override) = (look, Some(dark));
        a.apply_theme();
    }

    fn resize(a: &mut App, w: f32, h: f32) -> Canvas {
        (a.width, a.height) = (a.dp(w), a.dp(h));
        Canvas::new(a.width, a.height).unwrap()
    }

    /// With TRAYHAWK_PICTURES=<folder> the drawing is saved there, to be judged by eye.
    fn picture(name: &str, p: &Canvas) {
        if let Some(d) = std::env::var_os("TRAYHAWK_PICTURES") {
            std::fs::create_dir_all(&d).unwrap();
            draw::save_bmp(&Path::new(&d).join(format!("{name}.bmp")), &p.snapshot_pixels(), p.w, p.h).unwrap();
        }
    }

    #[test]
    fn every_state_is_drawn_in_all_six() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-states-{}", std::process::id()));
        let mut a = app_with_states(&d, 1.5);
        let t = now();
        let waits: Vec<RowState> = a.sessions.iter().map(|s| row_state(s.is_running(t), a.session_wait(s, t).map(|w| w.0))).collect();
        assert_eq!(waits, [RowState::Running, RowState::Approval, RowState::Reply, RowState::Done]);
        for (look, dark) in SIX {
            set_look(&mut a, look, dark);
            let name = format!("states-{}-{}", look.name(), if dark { "dark" } else { "light" });
            let p = resize(&mut a, 1087.0, 1500.0);
            a.draw(&p);
            picture(&name, &p);
            // the narrowest window, an error on top, an open search
            a.config_error = Some("invalid JSON in line 14: expected a comma or a closing bracket".into());
            let p = resize(&mut a, 760.0, 700.0);
            a.draw(&p);
            picture(&format!("{name}-760"), &p);
            for u in "colours page".encode_utf16().take(7) {
                a.search_char(u);
            }
            a.draw(&p);
            assert_eq!(a.found.names.len(), 1);
            picture(&format!("{name}-search"), &p);
            for u in " nowhere".encode_utf16() {
                a.search_char(u);
            }
            a.search.done = true;
            a.draw(&p);
            assert_eq!(a.found.len(), 0);
            picture(&format!("{name}-nothing"), &p);
            a.search_key(VK_ESCAPE, false, false);
            a.config_error = None;
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The header of the Bold look: whatever the width, scale and texts, no letter lies on the hawk.
    #[test]
    fn the_hawk_never_lies_under_a_text() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-hawk-{}", std::process::id()));
        for scale in [1.0f32, 1.25, 1.5, 2.0, 2.5] {
            let mut a = app_with_states(&d, scale);
            a.sessions[0].title = "A very long title that would run on under the hawk to the very edge of the window and further ".repeat(3);
            for (look, dark) in [(Look::Bold, true), (Look::Bold, false), (Look::Classic, false)] {
                set_look(&mut a, look, dark);
                for w in [760.0, 1000.0, 1039.0, 1040.0, 1100.0, 1600.0] {
                    let p = resize(&mut a, w, 500.0);
                    a.draw(&p);
                    // the hawk alone, on the same background: where it has ink, the window must show exactly that ink
                    let (art, c, bg, x, h) = match look {
                        Look::Bold if w < 1040.0 => continue,
                        Look::Bold => (Art::Bold, if dark { YELLOW } else { INK }, a.theme.side().panel, a.width, a.right_head_h()),
                        _ => (Art::Classic, INK, YELLOW, a.left_width() - 1, a.dp(60.0)),
                    };
                    let m = hawk::mask(art, scale).unwrap();
                    let alone = Canvas::new(p.w, p.h).unwrap();
                    alone.fill(rect(0, 0, p.w, p.h), bg);
                    let left = if look == Look::Bold { x - m.w } else { a.left_width() - m.w };
                    alone.mask(&m, left, 0, c, rect(0, 0, x, h));
                    // on the yellow band the two buttons stand on plates of their own
                    let plates = [a.search_button(), a.settings_button()];
                    let (got, want) = (p.pixels(), alone.pixels());
                    let differ = (0..h).flat_map(|y| (left.max(0)..x).map(move |x| (x, y))).filter(|&(_, y)| y < m.h).filter(|&(x, y)| {
                        let i = (y * p.w + x) as usize;
                        let ink = m.px[((y * m.w) + x - left) as usize] > 0;
                        ink && !plates.iter().any(|r| r.contains(x, y)) && got[i] & 0xFF_FFFF != want[i] & 0xFF_FFFF
                    });
                    assert_eq!(differ.count(), 0, "{look:?} dark {dark} at {scale}, {w} wide");
                }
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_look_changes_at_once_and_only_the_look() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("config.json");
        // settings of an older version: no "look", so Calm, whatever else is new
        std::fs::write(&path, "{\"theme\": \"dark\"}").unwrap();
        let mut v = options(None);
        (v.config, v.dark) = (Some(path.clone()), None);
        let mut a = App::new(0, 1.0, &v, 0);
        (a.home, a.env_config_dir, a.data_dir) = (None, None, None);
        assert_eq!((a.theme.look, a.theme.dark), (Look::Calm, true));
        a.tick();
        let mut signatures = HashSet::from([a.signature]);
        for (text, look) in [("classic", Look::Classic), ("BOLD ", Look::Bold), ("neon", Look::Calm)] {
            std::fs::write(&path, format!("{{\"theme\": \"dark\", \"look\": \"{text}\"}}")).unwrap();
            a.config_mtime = None;
            let redraw = a.tick();
            assert_eq!((a.theme.look, a.theme.dark), (look, true), "{text}");
            assert!(a.config_error.is_none(), "an unknown look keeps the other settings");
            assert!(redraw, "{text}: the window is drawn again");
            signatures.insert(a.signature);
        }
        assert!(signatures.len() >= 3);
        // a number instead of a name, or null
        for text in ["{\"look\": 5, \"show_costs\": false}", "{\"look\": null, \"show_costs\": false}"] {
            let c = config::parse(text).unwrap();
            assert_eq!((c.look, c.show_costs), (Look::Calm, false), "{text}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_a_new_installation_starts_with_classic() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let new = d.join("TrayHawk").join("config.json");
        assert_eq!(first_look(&new, || true), None, "TrayHawk ran here before: Calm stays");
        assert!(!new.exists());
        assert_eq!(first_look(&new, || false), Some(Look::Classic));
        assert_eq!(config::load(&new).0.look, Look::Classic);
        // the second start, and a file without a look: the traces are not even looked for
        assert_eq!(first_look(&new, || panic!("a settings file is there")), None);
        std::fs::write(&new, "{\"language\": \"sk\"}").unwrap();
        assert_eq!(first_look(&new, || false), None);
        assert_eq!(config::load(&new).0.look, Look::Calm);
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "{\"language\": \"sk\"}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    // --- Search by name ---

    #[test]
    fn search_finds_hidden_and_older_sessions_names_before_steps() {
        let t = now();
        let sessions: Vec<(usize, i64, i64)> = (0..40).map(|k| (k % 2, 60 + k as i64, 90 + k as i64)).collect();
        let accounts = vec![Account::sample(r"C:\Users\J\.claude-a", "first"), Account::sample(r"C:\Users\J\.claude-b", "second")];
        let (mut a, _) = app_with_sessions(accounts, &sessions, t);
        let canvas = resize(&mut a, 1240.0, 2600.0);
        a.sessions[31].title = "Edit the t\u{e9}mplate of the inv\u{f3}ice".into();
        a.sessions[7].title = "Invoices for December".into();
        // a name given by hand and an old session the list does not show
        let named = a.sessions[20].path.clone();
        a.names.insert(named.clone(), Opening { others: vec!["Inv\u{f3}ice for Ren\u{e9}e".into()], ..Default::default() });
        a.older = vec![Session {
            path: PathBuf::from("old.jsonl"),
            account: 0,
            title: "\u{d3}ld inv\u{f3}ice".into(),
            start: t - 6 * 86400,
            end: t - 5 * 86400,
            agents: vec![],
        }];
        assert_eq!(drawn(&mut a, &canvas, t).len(), 10, "five of each account are shown");
        a.left.offset = 120;
        for u in "INVOIC".encode_utf16() {
            assert!(a.search_char(u));
        }
        assert_eq!(a.left.offset, 0);
        // the first account: s20 (its given name) before the old one, the second account: s7 before s31
        assert_eq!(drawn(&mut a, &canvas, t), ["s20", "old", "s7", "s31"]);
        // results from the steps come below and move nothing above them
        a.search.accept(a.search.version, vec![a.sessions[0].path.clone(), a.sessions[7].path.clone()], false);
        a.update_found();
        assert_eq!(drawn(&mut a, &canvas, t), ["s20", "old", "s7", "s31", "s0"]);
        // the words in any order; Down and Up walk through what is found
        a.search_key(0x46, true, false);
        for u in "invoiced templat".encode_utf16() {
            a.search_char(u);
        }
        assert_eq!(drawn(&mut a, &canvas, t), Vec::<String>::new(), "invoiced is not in the text");
        a.search_key(0x46, true, false);
        for u in "invoic templat".encode_utf16() {
            a.search_char(u);
        }
        assert_eq!(drawn(&mut a, &canvas, t), ["s31"]);
        a.search_key(0x46, true, false);
        for u in "inv".encode_utf16() {
            a.search_char(u);
        }
        a.selected = None;
        let first = a.found.names[0].0.path.clone();
        let second = a.found.names[1].0.path.clone();
        a.found_step(true);
        assert_eq!(a.selected, Some(first.clone()));
        a.found_step(true);
        assert_eq!(a.selected, Some(second));
        a.found_step(false);
        assert_eq!(a.selected, Some(first));
        // Esc: the list is back where it was
        assert!(a.search_key(VK_ESCAPE, false, false));
        assert_eq!(a.left.offset, 120);
        assert!(a.found.len() == 0 && !a.search.open);
    }

    #[test]
    fn enter_space_and_esc_belong_to_the_focused_button_first() {
        let t = now();
        let sessions: Vec<(usize, i64, i64)> = (0..12).map(|k| (0, 60 + k, 90 + k)).collect();
        let (mut a, canvas) = app_with_sessions(vec![Account::sample(r"C:\Users\J\.claude-a", "first")], &sessions, t);
        a.search_open();
        drawn(&mut a, &canvas, t);
        assert!(a.list_key(VK_TAB, false) && a.list_focus.is_some());
        // a space on the button is not typed into the field
        assert!(a.focused_key(VK_SPACE, false));
        assert!(!a.search_char(' ' as u16) && a.search.edit.text.is_empty());
        assert!(a.focused_key(VK_ESCAPE, false) && a.list_focus.is_none() && a.search.open);
        assert!(!a.focused_key(VK_ESCAPE, false));
        assert!(a.search_key(VK_ESCAPE, false, false) && !a.search.open);
        // now nothing is left for Esc inside: the window goes to the tray
        assert!(!a.focused_key(VK_ESCAPE, false) && !a.search_key(VK_ESCAPE, false, false) && !a.list_key(VK_ESCAPE, false));
        // the magnifier opens and closes the field
        let b = a.search_button();
        assert_eq!(a.head_click(b.x + 3, b.y + 3), Some(HeadButton::Search));
        assert!(a.search.open);
        assert_eq!(a.head_click(b.x + 3, b.y + 3), Some(HeadButton::Search));
        assert!(!a.search.open);
    }

    /// 500 sessions in 12 accounts, half of them only found by name. Prints what a frame takes; the limit is one frame of
    /// 60 Hz of processor time and is only checked in a release build.
    #[test]
    fn five_hundred_sessions_stay_within_a_frame() {
        let t = now();
        let sessions: Vec<(usize, i64, i64)> = (0..500).map(|k| (k % 12, 2 + k as i64 * 8, 30 + k as i64 * 8)).collect();
        let accounts = (0..12)
            .map(|i| Account {
                signed_in: true,
                limits: limits_with_week(20.0 + i as f64 * 7.0, t, 30 * 3600),
                ..Account::sample(&format!(r"C:\Users\J\.claude-{i}"), &format!("account {i}"))
            })
            .collect();
        let (mut a, _) = app_with_sessions(accounts, &sessions, t);
        let words = ["Repair", "na\u{ef}ve caf\u{e9}", "the settings page", "photo library", "login", "\u{17d}abc", "report"];
        for (k, s) in a.sessions.iter_mut().enumerate() {
            s.title = format!("{} {} {k}", words[k % 7], words[(k / 7) % 7]);
        }
        for s in &a.sessions {
            a.names.insert(
                s.path.clone(),
                Opening { others: vec!["Please look at the whole project first and then follow the notes about the report. ".repeat(3)], ..Default::default() },
            );
        }
        for id in a.accounts.iter().map(|u| u.id.clone()).collect::<Vec<_>>() {
            a.levels.insert(id, Level::All);
        }
        let p = resize(&mut a, 1240.0, 820.0);
        let ms = |s: std::time::Instant| s.elapsed().as_secs_f64() * 1000.0;
        let (mut switch, mut typing) = (Vec::new(), Vec::new());
        a.draw(&p);
        for round in 0..8 {
            for (look, dark) in SIX {
                let s = std::time::Instant::now();
                set_look(&mut a, look, dark);
                a.draw(&p);
                switch.push(ms(s));
            }
            for u in "report z".encode_utf16() {
                let s = std::time::Instant::now();
                a.search_char(u);
                a.draw(&p);
                typing.push(ms(s));
            }
            let s = std::time::Instant::now();
            a.search_key(VK_ESCAPE, false, false);
            a.draw(&p);
            typing.push(ms(s));
            a.left.offset = round * 900;
        }
        // the wall clock on a busy computer says little: the limit is for the processor time of the drawing itself
        let show = |name: &str, v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            println!(
                "measured {name}: median {:.1} ms, 95 % within {:.1} ms, longest {:.1} ms ({} steps)",
                v[v.len() / 2],
                v[v.len() * 95 / 100],
                v[v.len() - 1],
                v.len()
            );
        };
        show("switching the look", &mut switch);
        show("typing into the search", &mut typing);
        let cpu = || {
            let mut t = [0u64; 4];
            unsafe { GetThreadTimes(GetCurrentThread(), &mut t[0], &mut t[1], &mut t[2], &mut t[3]) };
            (t[2] + t[3]) as f64 / 10_000.0
        };
        let mut mean = |f: &mut dyn FnMut(&mut App, usize)| {
            let s = cpu();
            for k in 0..120 {
                f(&mut a, k);
                a.draw(&p);
            }
            (cpu() - s) / 120.0
        };
        let s = mean(&mut |a, k| {
            let (look, dark) = SIX[k % 6];
            set_look(a, look, dark);
        });
        let y = mean(&mut |a, k| {
            if k % 9 == 8 {
                a.search_key(VK_ESCAPE, false, false);
            } else {
                a.search_char("report z".as_bytes()[k % 9] as u16);
            }
        });
        println!("measured processor time of a frame: look {s:.1} ms, search {y:.1} ms");
        if !cfg!(debug_assertions) {
            assert!(s < 16.0 && y < 16.0, "{s:.1} and {y:.1} ms");
        }
    }

    /// Thousands of random steps through everything a hand can do with the looks, the size, the scale and the search:
    /// nothing panics, every drawing stays inside its rules, and no window object is left behind.
    #[test]
    fn random_steps_through_looks_scales_widths_and_search() {
        let steps: usize = std::env::var("TRAYHAWK_STEPS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500);
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-random-{}", std::process::id()));
        let mut a = app_with_states(&d, 1.0);
        let t = now();
        for k in 0..60i64 {
            a.sessions.push(Session {
                path: d.join(format!("r{k}.jsonl")),
                account: (k % 7) as usize,
                title: format!("S\u{e9}ance \u{10d}. {k}: \u{17d}abc \u{4e2d} \u{1f600} {}", "word ".repeat((k % 9) as usize)),
                start: t - 9000 - k * 700,
                end: t - 4000 - k * 600,
                agents: vec![],
            });
        }
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        let scales = [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 1.1, 3.0];
        let mut size = (1087.0f32, 676.0f32);
        // no larger than a big screen in pixels, whatever the scale
        let fit = |a: &mut App, (w, h): (f32, f32)| {
            let (w, h) = (w.min(3000.0 / a.scale).max(760.0), h.min(1800.0 / a.scale).max(480.0));
            resize(a, w, h)
        };
        let mut p = fit(&mut a, size);
        let handles = || unsafe { GetGuiResources(GetCurrentProcess(), 0) };
        a.draw(&p);
        let mut before = 0;
        for step in 0..steps {
            let what = rnd(20);
            match what {
                0..=3 => {
                    let (look, dark) = SIX[rnd(6)];
                    set_look(&mut a, look, dark);
                }
                4 => {
                    a.set_scale(scales[rnd(scales.len())]);
                    p = fit(&mut a, size);
                }
                5 | 6 => {
                    size = (760.0 + rnd(1100) as f32, 480.0 + rnd(700) as f32);
                    p = fit(&mut a, size);
                }
                7..=9 => {
                    a.search_char(*['a', '\u{17e}', '\u{4e2d}', ' ', 'r', 'e', '1', '\u{10c}', '.'].map(|c| c as u16).get(rnd(9)).unwrap());
                }
                10 => {
                    a.search_key([VK_BACK, VK_DELETE, VK_LEFT, VK_RIGHT, VK_HOME, VK_END, VK_UP, VK_DOWN, VK_RETURN, VK_F3][rnd(10)], rnd(3) == 0, rnd(2) == 0);
                }
                11 => {
                    a.search_key(if rnd(2) == 0 { 0x46 } else { VK_ESCAPE }, true, false);
                }
                12 => {
                    let v = a.search.version;
                    let hit = a.sessions[rnd(a.sessions.len())].path.clone();
                    a.search.accept(v - rnd(2) as u64, vec![hit], rnd(3) == 0);
                    a.update_found();
                }
                13 => a.wheel(if rnd(2) == 0 { 5 } else { a.width - 5 }, rnd(2400) as i32 - 1200),
                14 => {
                    a.list_key(VK_TAB, rnd(2) == 0);
                    a.focused_key([VK_RETURN, VK_SPACE, VK_ESCAPE][rnd(3)], false);
                }
                15 => {
                    a.mouse_move(rnd(a.width as usize) as i32, rnd(a.height as usize) as i32);
                }
                16 => {
                    let (x, y) = (rnd(a.left_width() as usize) as i32, rnd(a.dp(100.0) as usize) as i32);
                    a.head_click(x, y);
                }
                17 => a.selected = Some(a.sessions[rnd(a.sessions.len())].path.clone()),
                18 => a.config_error = (rnd(2) == 0).then(|| "expected a number somewhere in a long line ".repeat(rnd(4) + 1)),
                _ => {
                    a.config.limits_detail = if rnd(2) == 0 { LimitsDetail::Full } else { LimitsDetail::Compact };
                    a.config.show_costs = rnd(2) == 0;
                    i18n::set_lang(if rnd(2) == 0 { Lang::En } else { Lang::Sk });
                }
            }
            a.draw(&p);
            let at = format!("step {step} ({what}): {:?} dark {}, scale {}, {size:?}, search \"{}\"", a.theme.look, a.theme.dark, a.scale, a.search.edit.text);
            // the scroll position fits, the clickable places are inside the panel, below the header, and do not overlap
            let m = a.left.metrics.unwrap();
            assert!(a.left.offset >= 0 && a.left.offset <= m.max(), "{at}: offset {}", a.left.offset);
            let rows: Vec<Rect> = a.hits_left.iter().filter(|(_, h)| matches!(h, Hit::Session(_))).map(|(r, _)| *r).collect();
            for r in &rows {
                assert!(r.x >= 0 && r.x + r.w < a.left_width() && r.y >= a.left_head_h() && r.h > 0, "{at}: {r:?}");
            }
            assert!(rows.windows(2).all(|w| w[1].y >= w[0].y + w[0].h), "{at}: two rows on one place");
            for b in [a.search_button(), a.settings_button()] {
                assert!(b.x > a.dp(110.0) && b.x + b.w < a.left_width(), "{at}: {b:?}");
            }
            if a.search.active() {
                assert!(a.found.names.iter().all(|(s, _)| !a.found.steps.iter().any(|x| x.path == s.path)), "{at}: found twice");
            } else {
                assert_eq!(a.found.len(), 0, "{at}");
            }
            // every drawing objects of the fonts is given back
            if step == steps / 4 {
                before = handles();
            }
        }
        let after = handles();
        i18n::set_lang(Lang::En);
        assert!(after <= before + 40, "GDI objects grew from {before} to {after}");
        println!("measured random steps: {steps}, GDI objects {before} and {after}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Real folders of three accounts, one of them with a session five days old.
    fn app_with_folders(d: &Path) -> App {
        let _ = std::fs::remove_dir_all(d);
        let t = now();
        let mut accounts = Vec::new();
        for (k, name) in ["one", "two", "three"].into_iter().enumerate() {
            let project = d.join(name).join("projects").join("C--work");
            std::fs::create_dir_all(&project).unwrap();
            for (n, age) in [(0u64, 3600), (1, 5 * 86400)] {
                let p = project.join(format!("5f0c1e2a-0000-4000-8000-0000000000{k}{n}.jsonl"));
                let line = format!(r#"{{"type":"user","timestamp":"2026-12-07T18:24:32.909Z","message":{{"role":"user","content":"Plan {n} of {name}"}}}}"#);
                std::fs::write(&p, line + "\n").unwrap();
                let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
                f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs((t - age) as u64)).unwrap();
            }
            accounts.push(config::AccountConfig { name: Some(name.into()), ..config::AccountConfig::new(d.join(name)) });
        }
        let mut v = options(None);
        v.config = None;
        let mut a = App::new(0, 1.0, &v, 0);
        (a.home, a.env_config_dir, a.data_dir) = (None, None, None);
        (a.config.accounts, a.config.show_costs) = (accounts, false);
        a.tick();
        for r in a.scanner.recent().to_vec() {
            a.names.insert(r.path.clone(), crate::data::read_opening(&r.path, None));
        }
        a.update_older();
        a
    }

    /// An account goes away while one of its older sessions is selected: the list, the header on the right and a new
    /// search never ask for an account that is not there any more, nor show the session under another one.
    #[test]
    fn an_account_goes_away_while_its_older_session_is_open() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-gone-{}", std::process::id()));
        let mut a = app_with_folders(&d);
        let p = resize(&mut a, 1240.0, 900.0);
        assert_eq!((a.accounts.len(), a.sessions.len(), a.older.len()), (3, 3, 3));
        for u in "plan 1".encode_utf16() {
            a.search_char(u);
        }
        a.draw(&p);
        assert_eq!(a.found.names.len(), 3);
        let third = a.older.iter().find(|s| s.account == 2).unwrap().path.clone();
        a.select(third.clone());
        a.search_key(VK_ESCAPE, false, false);
        a.draw(&p);
        a.config.accounts[2].hidden = true;
        a.accounts_refreshed = 0;
        a.tick();
        assert_eq!((a.accounts.len(), a.older.len()), (2, 2));
        a.draw(&p);
        assert!(a.session(&third).is_none() && a.keyboard_header().is_some());
        // the first one goes too: the places of the others move
        a.config.accounts[0].hidden = true;
        a.accounts_refreshed = 0;
        for u in "plan 1".encode_utf16() {
            a.search_char(u);
        }
        a.tick();
        a.draw(&p);
        assert_eq!(a.found.names.iter().map(|(s, _)| (s.account, s.title.as_str())).collect::<Vec<_>>(), [(0, "Plan 1 of two")]);
        assert_eq!(a.section_name(0, now()), "two");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Accounts come, go and change places between random keys, rounds and drawings.
    #[test]
    fn random_accounts_with_older_sessions() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-random-accounts-{}", std::process::id()));
        let mut a = app_with_folders(&d);
        let p = resize(&mut a, 1000.0, 700.0);
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        for step in 0..600 {
            match rnd(8) {
                0 => {
                    let k = rnd(3);
                    a.config.accounts[k].hidden ^= true;
                    a.accounts_refreshed = 0;
                }
                1 => {
                    let (i, j) = (rnd(3), rnd(3));
                    a.config.accounts.swap(i, j);
                    a.accounts_refreshed = 0;
                }
                2 | 3 => {
                    a.search_char(b"plan 01"[rnd(7)] as u16);
                }
                4 => {
                    a.search_key([VK_ESCAPE, VK_DOWN, VK_UP, VK_BACK][rnd(4)], false, false);
                }
                5 => {
                    let all: Vec<PathBuf> = a.sessions.iter().chain(&a.older).map(|s| s.path.clone()).collect();
                    if !all.is_empty() {
                        a.select(all[rnd(all.len())].clone());
                    }
                }
                _ => {
                    a.tick();
                }
            }
            a.draw(&p);
            for s in a.sessions.iter().chain(&a.older).chain(a.found.names.iter().map(|(s, _)| s)) {
                let u = a.accounts.get(s.account).unwrap_or_else(|| panic!("step {step}: no account {}", s.account));
                assert!(s.path.starts_with(&u.dir), "step {step}: {} under {}", s.path.display(), u.name);
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_second_menu_does_not_replace_the_open_one() {
        let items = [MenuItem { id: 1, text: "Show".into(), enabled: true, ..Default::default() }];
        let first = Menu::new(&items, &Theme::new(true, Look::Bold)).unwrap();
        let handle = first.handle();
        MENU.with(|m| *m.borrow_mut() = Some(first));
        assert_eq!(unsafe { show_menu(0, &items, POINT { x: 0, y: 0 }) }, 0);
        assert_eq!(MENU.with(|m| m.borrow_mut().take()).map(|m| m.handle()), Some(handle));
    }

    /// The line under the steps: a message is kept only on Enter, stands among the steps with its state, belongs to its
    /// session, and typing elsewhere still searches.
    #[test]
    fn a_message_is_written_in_the_line() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-note-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        let root = d.join("messages");
        a.notes_root = Some(root.clone());
        a.accounts = vec![Account::sample(&d.to_string_lossy(), "one")];
        let path = a.selected.clone().unwrap();
        let other = d.join("other.jsonl");
        std::fs::write(&other, "").unwrap();
        for p in [&path, &other] {
            a.sessions.push(Session { path: p.clone(), account: 0, title: "t".into(), start: 0, end: now(), agents: vec![] });
        }
        let typed = |a: &mut App, s: &str| {
            for u in s.encode_utf16() {
                a.search_char(u);
            }
        };
        let text = "Try \u{201e}it\u{201c} \"diff\u{e9}rently\" \u{1F600}";
        a.draw(&canvas);
        let (n, r) = (a.row_heights.len(), a.note_rect());
        // nothing happens without a click or Enter, and an empty line sends nothing
        assert!(a.click(r.x + 50, r.y + 10) && a.note_on && !a.search.open);
        assert!(a.note_key(VK_RETURN, false) && !root.exists());
        typed(&mut a, text);
        a.draw(&canvas);
        assert!(!a.search.open && !root.exists(), "nothing is kept before Enter");
        // the text waits at its session while another one is looked at
        a.select(other.clone());
        assert!(a.note.text.is_empty() && !a.note_on);
        assert!(a.note_key(VK_RETURN, false) && a.note_on, "Enter opens the line");
        typed(&mut a, "x");
        a.select(path.clone());
        assert_eq!(a.drafts.len(), 2);
        a.note = a.drafts.remove(&path).unwrap();
        a.note_on = true;
        let mut tl = Timeline::new(&path);
        tl.refresh(&[]);
        a.timeline = Some(tl);
        assert!(a.note_key(VK_RETURN, false) && a.note.text.is_empty() && a.note_on, "the line stays");
        typed(&mut a, "sec\u{f3}nd");
        a.note_key(VK_RETURN, false);
        a.draw(&canvas);
        let texts: Vec<_> = a.notes.iter().map(|n| (n.text.as_str(), n.state.clone())).collect();
        assert_eq!(texts, [(text, notes::State::Waiting), ("sec\u{f3}nd", notes::State::Waiting)]);
        assert_eq!(a.row_heights.len(), n + 2);
        assert_eq!(a.row_heights[n], a.row_heights[n - 1] + 20 + 32, "a place for the state and a button");
        assert!(a.follow_end && a.right.offset == a.right_metrics().max());
        // once more: no message stands there twice
        a.look_up_notes(true);
        assert_eq!(a.timeline.as_ref().unwrap().rows.len(), n + 2);
        assert!(!a.note_state(a.notes[0].ms).0.is_empty());
        the_buttons_of_messages(&mut a, &canvas, &root, &path);
        a.note_on = true;
        // Esc leaves the line, then typing searches again
        assert!(a.note_key(VK_ESCAPE, false));
        typed(&mut a, "st");
        assert!(a.search.open && a.note.text.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Only what works is offered, by mouse and by keyboard, and the line under a message says when it comes.
    fn the_buttons_of_messages(a: &mut App, canvas: &Canvas, root: &Path, path: &Path) {
        use NoteButton::{Cancel, Now, TurnOn};
        let first = a.notes[0].ms;
        let held = |host: Host, busy: bool| Life::Runs { host, busy, account_hooks: true };
        // the process behind the session cannot be told in a test: it is put there, and the next look takes it away
        let cases = [
            (held(Host::Print, true), Takes::Yes, vec![Now, Cancel], Key::NoteWaiting),
            (held(Host::Print, false), Takes::Yes, vec![Now, Cancel], Key::NoteWaitingIdle),
            (held(Host::Print, true), Takes::No, vec![Now, Cancel, TurnOn], Key::NoteNoHook),
            (held(Host::Print, true), Takes::Off, vec![Now, Cancel], Key::NoteNoHook),
            (held(Host::Fixed, true), Takes::Yes, vec![Cancel], Key::NoteWaitingFixed),
            (held(Host::Terminal, true), Takes::Yes, vec![Cancel], Key::NoteWaitingTerminal),
            (held(Host::Terminal, true), Takes::No, vec![Cancel, TurnOn], Key::NoteNoHookOpen),
            (held(Host::App, true), Takes::Yes, vec![Cancel], Key::NoteWaitingApp),
            (held(Host::Other, true), Takes::Yes, vec![Cancel], Key::NoteWaitingOther),
            (Life::Unknown, Takes::No, vec![Cancel], Key::NoteUnknown),
            (Life::Gone, Takes::No, vec![], Key::NoteWaking),
        ];
        for (life, takes, buttons, text) in cases {
            (a.note_life, a.note_takes) = (life, takes);
            a.row_exact.iter_mut().for_each(|e| *e = false);
            a.draw(canvas);
            assert_eq!((a.note_buttons(first), a.note_state(first).0.as_str()), (buttons.clone(), i18n::tr(text)), "{life:?} {takes:?}");
            assert_eq!(a.hits_notes.iter().filter(|h| h.1 == first).map(|h| h.2).collect::<Vec<_>>(), buttons);
            // the buttons stand under the lines, one next to the other
            assert!(a.hits_notes.windows(2).all(|w| w[0].1 != w[1].1 || w[0].0.x + w[0].0.w < w[1].0.x));
            // in a narrow window in several rows, never beside the text column
            for width in [90, 200, 330] {
                let places = a.note_places(first, width, Some(canvas));
                assert!(places.iter().all(|(_, r)| r.x == 0 || r.x + r.w <= width), "{width}");
                assert_eq!(
                    a.note_lines(first, width, Some(canvas)).2 - a.note_lines(first, width, Some(canvas)).0.len() as i32 * 18 - 2,
                    places.last().map_or(0, |p| p.1.y + 32)
                );
            }
            // Ctrl+Enter does nothing where a session cannot be interrupted
            assert_eq!(a.send_now(), buttons.contains(&Now));
        }
        // before the press it stands there that agents end too, and how many
        (a.note_life, a.note_takes) = (held(Host::Print, true), Takes::Yes);
        let words = |a: &App| a.note_lines(first, 2000, Some(canvas)).0.join(" ");
        assert!(words(a).contains(i18n::tr(Key::NoteNowStops)));
        a.note_agents = 28;
        assert!(words(a).contains(&i18n::trf(Key::NoteNowStopsMany, &["28"])));
        a.note_agents = 0;
        // a step that takes longer than a session is quiet otherwise: it is not done
        let s = a.session(path).unwrap().clone();
        let later = s.end + 5000;
        assert!(!s.is_running(later) && a.runs(&s, later));
        a.note_life = held(Host::Terminal, false);
        assert!(!a.runs(&s, later));
        // Tab from the line to the buttons and on, Shift+Tab back
        let life = held(Host::Print, true);
        (a.note_life, a.note_takes, a.note_on) = (life, Takes::Yes, true);
        assert!(a.note_key(VK_TAB, false) && !a.note_on && a.note_focus == Some((first, Now)));
        assert!(a.note_focus_key(VK_TAB, false) && a.note_focus == Some((first, Cancel)));
        assert!(a.note_focus_key(VK_TAB, true) && a.note_focus_key(VK_TAB, true) && a.note_on && a.note_focus.is_none());
        assert!(a.note_key(VK_TAB, false) && a.note_focus_key(VK_TAB, false));
        // Enter on Cancel: the message is gone from the disk and from the steps, the other one stays
        let rows = a.timeline.as_ref().unwrap().rows.len();
        assert!(a.note_focus_key(VK_RETURN, false) && a.note_focus.is_none());
        assert_eq!(notes::list(root, path).iter().map(|n| n.text.as_str()).collect::<Vec<_>>(), ["sec\u{f3}nd"]);
        a.draw(canvas);
        assert_eq!((a.timeline.as_ref().unwrap().rows.len(), a.row_heights.len()), (rows - 1, rows - 1));
        // the mouse
        (a.note_life, a.note_takes) = (life, Takes::Yes);
        a.row_exact.iter_mut().for_each(|e| *e = false);
        a.draw(canvas);
        let r = a.hits_notes.iter().find(|h| h.2 == Cancel).unwrap().0;
        assert!(a.click(r.x + 3, r.y + 3) && a.notes.is_empty() && !a.note_on);
        assert!(notes::list(root, path).is_empty());
    }

    /// Older steps come in while the user reads further up, searches and switches: the row under the eyes stays in its place.
    #[test]
    fn older_steps_do_not_move_what_is_read() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-older-{}", std::process::id()));
        let (mut a, canvas) = app_with_image(&d, 1.0);
        let session = |name: &str, n: usize| {
            let p = d.join(name);
            let line = |i: usize| {
                let words = "some words ".repeat(1 + i * 7 % 90);
                format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T{:02}:{:02}:{:02}.000Z\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{name} {i} {words}\"}}]}}}}
", i / 3600, i / 60 % 60, i % 60)
            };
            std::fs::write(&p, (0..n).map(line).collect::<String>()).unwrap();
            p
        };
        let (long, other) = (session("long", 12_000), session("other", 300));
        // a window handle that takes no messages: the threads run as in the program
        a.hwnd = 1;
        a.select(long.clone());
        a.open_selected();
        // one batch after the other, however many wait: on a busy computer the reading thread is far ahead of this one
        let one_batch = |a: &mut App| {
            let (id, news) = a.steps_in.recv_timeout(std::time::Duration::from_secs(60)).expect("the reading thread goes on");
            a.take_news(id, news)
        };
        while a.timeline.as_ref().unwrap().rows.is_empty() {
            one_batch(&mut a);
        }
        a.draw(&canvas);
        assert!(a.follow_end && a.timeline.as_ref().unwrap().rows.last().unwrap().step.text.starts_with("long 11999 "));
        a.scroll_panel(Panel::Right, -700);
        a.draw(&canvas);
        let seen = |a: &App| {
            let tl = a.timeline.as_ref().unwrap();
            let mut y = -a.right.offset;
            for (i, h) in a.row_heights.iter().enumerate() {
                if y >= 0 {
                    return (tl.rows[i].seq(), y);
                }
                y += h;
            }
            unreachable!()
        };
        let before = seen(&a);
        let mut batches = 0;
        while a.timeline.as_ref().unwrap().loading {
            if one_batch(&mut a) {
                batches += 1;
                a.draw(&canvas);
                assert_eq!(seen(&a), before, "batch {batches}");
            }
        }
        assert_eq!(a.timeline.as_ref().unwrap().rows.len(), 12_000);
        assert!(batches > 3, "{batches}");
        // the search takes several drawings, then it knows every step
        a.search_key(0x46, true, false);
        for u in "long 1".encode_utf16() {
            a.search_char(u);
        }
        a.draw(&canvas);
        let place = a.search.current.map(|c| a.timeline.as_ref().unwrap().rows[a.search.rows[c]].seq()).expect("a match at once");
        while a.search_goes_on() {
            a.draw(&canvas);
        }
        assert_eq!(a.search.rows.len(), 1 + 10 + 100 + 1000 + 2000);
        assert_eq!(a.search.current.map(|c| a.timeline.as_ref().unwrap().rows[a.search.rows[c]].seq()), Some(place), "the current match stays");
        a.search_key(VK_ESCAPE, false, false);
        // away and back: the steps are there at once, only what was added is read
        a.select(other);
        a.open_selected();
        assert_eq!(a.kept.len(), 1);
        {
            use std::io::Write;
            let line = "{\"type\":\"assistant\",\"timestamp\":\"2026-12-07T23:00:00.000Z\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"added\"}]}}
";
            std::fs::File::options().append(true).open(&long).unwrap().write_all(line.as_bytes()).unwrap();
        }
        a.select(long);
        a.open_selected();
        assert!(a.timeline.as_ref().unwrap().rows.len() >= 12_000 && a.follow_end);
        let wait = std::time::Instant::now();
        while a.timeline.as_ref().unwrap().rows.len() < 12_001 {
            assert!(wait.elapsed().as_secs() < 30);
            a.take_steps();
        }
        a.draw(&canvas);
        assert_eq!(a.timeline.as_ref().unwrap().rows.last().unwrap().step.text, "added");
        assert_eq!(a.right.offset, a.right_metrics().max());
        a.leave();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Switching between real sessions: TRAYHAWK_BENCH names a file with one main transcript per line. Prints numbers only.
    #[test]
    #[ignore]
    fn bench_switch() {
        let Ok(list) = std::env::var("TRAYHAWK_BENCH") else { return };
        let d = std::env::temp_dir().join("trayhawk").join("bench");
        let (mut a, canvas) = app_with_image(&d, 1.0);
        a.draw(&canvas);
        // a window handle that takes no messages: the threads run as in the program
        a.hwnd = 1;
        crate::reader::hurry(true);
        // the accounts of this computer, without writing anything
        (a.home, a.data_dir, a.config.show_costs) = (std::env::var_os("USERPROFILE").map(PathBuf::from), None, false);
        a.tick();
        let mut ticks: Vec<f64> = (0..5)
            .map(|_| {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let start = std::time::Instant::now();
                a.tick();
                start.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        ticks.sort_by(f64::total_cmp);
        println!("BENCH tick {:.1} to {:.1} ms, {} sessions", ticks[0], ticks[4], a.sessions.len());
        let paths: Vec<PathBuf> = std::fs::read_to_string(list).unwrap().lines().map(PathBuf::from).collect();
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
        for (n, path) in paths.iter().enumerate() {
            let start = std::time::Instant::now();
            a.select(path.clone());
            a.open_selected();
            let rows = |a: &App| a.timeline.as_ref().unwrap().rows.len();
            let loading = |a: &App| a.timeline.as_ref().unwrap().loading;
            let (opened, first) = (ms(start), rows(&a));
            a.draw(&canvas);
            let drawn = ms(start);
            let (mut steps, mut longest) = ((first > 0).then_some(drawn), 0f64);
            while loading(&a) && start.elapsed().as_secs() < 20 {
                std::thread::sleep(std::time::Duration::from_millis(1));
                let frame = std::time::Instant::now();
                if a.take_steps() {
                    a.draw(&canvas);
                    longest = longest.max(ms(frame));
                    if rows(&a) > 0 && steps.is_none() {
                        steps = Some(ms(start));
                    }
                }
            }
            let tl = a.timeline.as_ref().unwrap();
            println!(
                "BENCH {}: opened {opened:.1} ms, drawn {drawn:.1} ms with {first} steps, steps after {:.1} ms; longest frame {longest:.1} ms; after {:.0} ms {} steps, {:.1} MB, all read {}",
                n + 1, steps.unwrap_or(-1.0), ms(start), tl.rows.len(), tl.bytes as f64 / 1e6, !tl.loading
            );
        }
        // the first steps alone, without the window
        for (n, path) in paths.iter().enumerate() {
            let agents: Vec<(PathBuf, i64)> = agent_files(&path.with_extension("")).into_iter().map(|(p, m, _)| (p, m)).collect();
            let mut r = Reader::new(path);
            let start = std::time::Instant::now();
            r.prepare(agents);
            let b = r.older(&std::sync::atomic::AtomicBool::new(false)).unwrap();
            println!("BENCH first {}: {:.1} ms, {} steps, {:.1} MB read", n + 1, ms(start), b.rows.len(), r.read as f64 / 1e6);
        }
        // where the time of a return goes
        for (n, path) in paths.iter().enumerate() {
            a.select(path.clone());
            let start = std::time::Instant::now();
            a.open_selected();
            let opened = ms(start);
            a.align_rows();
            let aligned = ms(start);
            a.draw(&canvas);
            let drawn = ms(start);
            a.draw(&canvas);
            println!(
                "BENCH back {}: open {opened:.1}, rows {:.1}, draw {:.1}, draw again {:.1} ms, {} steps",
                n + 1,
                aligned - opened,
                drawn - aligned,
                ms(start) - drawn,
                a.row_heights.len()
            );
        }
        // twenty quick switches, then back to each
        let mut worst = [0f64; 2];
        for k in 0..20 {
            let start = std::time::Instant::now();
            a.select(paths[k * 7 % paths.len()].clone());
            a.open_selected();
            a.draw(&canvas);
            let t = ms(start);
            worst = [worst[0] + t, worst[1].max(t)];
        }
        println!(
            "BENCH 20 switches: {:.1} ms on average, {:.1} ms at most; kept {} sessions, {:.1} MB",
            worst[0] / 20.0,
            worst[1],
            a.kept.len(),
            a.kept.iter().map(|t| t.bytes).sum::<usize>() as f64 / 1e6
        );
    }
}
