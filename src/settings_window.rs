// The settings window (class TrayHawkSettings): drawn by TrayHawk itself like the main window (same fonts, colours,
// scale, light and dark). Opened by "Settings" in the tray menu and by Ctrl+, in the main window. Every change is saved
// at once into config.json through crate::config_write (one edit on the file as it is on disk); the main window reloads
// the file by its change time. In the demo the edits only change a copy in memory. Layout and hit testing are in
// crate::settings_model; this file only draws and handles messages.
use crate::accounts::{find_usage_choice, UsageChoice};
use crate::config::{self, AccountKind, AccountOrder, Config, LangSetting, LimitsDetail, Look, ThemeSetting, TrayIcon};
use crate::config_write::{self, ConfigEdit};
use crate::draw::{self, Canvas, Font, Rect, Theme, INK, YELLOW};
use crate::ffi::*;
use crate::hawk::{self, Art};
use crate::i18n::{self, Key};
use crate::json::J;
use crate::search::{EditKey, LineEdit};
use crate::settings_model::{self as model, Ctl, Label, Layout};
use crate::startup;
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

const CLASS: &str = "TrayHawkSettings";
const WS_SETTINGS: u32 = 0x00C0_0000 | 0x0008_0000 | 0x0002_0000; // caption, system menu, minimize box
const ICON_CHECK: &str = "\u{E73E}";
const ICON_REMOVE: &str = "\u{E711}";
/// The drag handle (GlobalNavigationButton, three lines).
const ICON_GRIP: &str = "\u{E700}";
/// Scrolling while a card is dragged near the top or the bottom edge.
const TIMER_AUTOSCROLL: usize = 1;
const AUTOSCROLL_MS: u32 = 30;
/// WM_SETCURSOR hit-test code of the client area.
const HTCLIENT: LPARAM = 1;

/// What the main window passes when it opens the settings.
pub struct Context {
    pub owner: HWND,
    /// config.json; None when there is no APPDATA (nothing can be saved).
    pub path: Option<PathBuf>,
    /// The demo: its settings in memory, never saved.
    pub demo: Option<Config>,
    /// TrayHawk data folder (for the state of limits and alerts).
    pub data: Option<PathBuf>,
    /// Account folders the main window shows and their names (found ones too, not only those in config.json).
    pub shown: Vec<(PathBuf, String)>,
    pub theme: Theme,
    pub scale: f32,
    /// %USERPROFILE% (Add account creates home\.claude-<name>; the terminal opens there).
    pub home: Option<PathBuf>,
}

/// One account row.
struct Row {
    dir: PathBuf,
    /// The name written in config.json (None: the default name `shown`).
    name: Option<String>,
    shown: String,
    kind: AccountKind,
    budget: Option<f64>,
    watch: bool,
    in_config: bool,
    hooks_on: bool,
    /// `order` written in config.json.
    order: Option<i64>,
}

/// The folder text of an account row. The demo shows invented home folders instead of its temporary ones
/// (only on screen; the data is still read from the temporary folder).
pub(crate) fn path_text(demo: bool, dir: &std::path::Path) -> String {
    demo.then(|| crate::demo::display_path(dir)).flatten().unwrap_or_else(|| dir.to_string_lossy().into_owned())
}

struct Fonts {
    title: Font,
    text: Font,
    bold: Font,
    small: Font,
    icons: Font,
    /// The numbers in the pictures of the looks.
    tiny: Font,
    number: Font,
}

impl Fonts {
    fn new(scale: f32) -> Fonts {
        let p = |v: f32| (v * scale).round() as i32;
        Fonts {
            title: Font::new(p(20.0), FW_SEMIBOLD),
            text: Font::new(p(14.0), FW_NORMAL),
            bold: Font::new(p(14.0), FW_SEMIBOLD),
            small: Font::new(p(12.0), FW_NORMAL),
            icons: draw::icon_font(p(14.0), false),
            tiny: Font::new(p(9.0), FW_BOLD),
            number: Font::display(p(19.0), FW_BOLD),
        }
    }
}

struct Win {
    hwnd: HWND,
    ctx: Context,
    /// The demo settings text (edited in memory).
    demo_text: Option<String>,
    config: Config,
    rows: Vec<Row>,
    error: Option<String>,
    startup: bool,
    focus: Option<Ctl>,
    /// The control Tab has reached (a text field is edited at once and is in `focus` instead).
    key_focus: Option<Ctl>,
    /// Space has pressed a control: its character does not belong to the field that just opened.
    eat_space: bool,
    edit: LineEdit,
    add_text: String,
    high_surrogate: Option<u16>,
    scroll: i32,
    /// Height of the client area at the last layout.
    view_h: i32,
    layout: Layout,
    fonts: Fonts,
    canvas: Option<Canvas>,
    /// A press on a drag handle, until the button is released (or Esc, or the capture is lost).
    drag: Option<model::Drag>,
    /// The selected account (its folder): a thicker outline; Alt+Up and Alt+Down move it.
    selected: Option<PathBuf>,
    /// The drag handle under the mouse.
    hover_grip: Option<usize>,
    tracking_mouse: bool,
    /// The Add account panel is open; its name (while the field is not being edited) and its error.
    adding: bool,
    add_name: String,
    add_error: Option<String>,
    /// While dragging: the other cards moving aside (from the shown shifts to the target ones).
    shift_anim: Option<ShiftAnim>,
    /// The bytes of config.json the rows were built from (None: no file or the demo); a save checks them first.
    loaded: Option<Vec<u8>>,
    /// The subscription accounts the usage icon can show: (name, limits key), from the main window (without it the
    /// subscription rows, by name).
    usage: Vec<UsageChoice>,
}

/// The other cards moving aside while a card is dragged.
struct ShiftAnim {
    from: Vec<i32>,
    to: Vec<i32>,
    start: std::time::Instant,
    /// 0 when Windows animations are off: the cards move at once.
    dur: u32,
}

impl ShiftAnim {
    fn elapsed(&self) -> u32 {
        self.start.elapsed().as_millis().min(u32::MAX as u128) as u32
    }

    fn shown(&self) -> Vec<i32> {
        let e = self.elapsed();
        self.from.iter().zip(&self.to).map(|(&a, &b)| model::tween(a, b, e, self.dur)).collect()
    }

    fn done(&self) -> bool {
        self.elapsed() >= self.dur
    }
}

/// Moving the other cards aside while dragging (16 ms frames).
const TIMER_SHIFT: usize = 2;
const SHIFT_FRAME_MS: u32 = 16;

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
}

fn with_win<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.as_mut().map(f)))
}

/// The open settings window, if any.
pub fn hwnd() -> Option<HWND> {
    with_win(|w| w.hwnd)
}

/// What a click or a key asks for; done outside the borrow (dialogs pump messages).
enum Action {
    None,
    Redraw,
    Edit(Vec<ConfigEdit>),
    Hooks(PathBuf, String),
    Browse,
    Remove(Vec<ConfigEdit>, String),
    OpenConfig,
    Startup(bool),
    /// A press on a drag handle: capture the mouse.
    StartDrag,
    /// A handle pressed while a changed field was open: save the field, then press the handle of the account in
    /// `PathBuf` (at client y).
    EditThenDrag(Vec<ConfigEdit>, PathBuf, i32),
    /// Tab left a changed field: save it, then go to the control in the account row of this folder (the save may have moved
    /// the rows).
    EditThenFocus(Vec<ConfigEdit>, Ctl, Option<PathBuf>),
    /// Add account… with a checked name: create the folder, open the terminal, then save.
    CreateAccount(String),
    /// Open Claude Code with the account of this folder.
    OpenClaude(PathBuf),
    Close,
}

impl Win {
    fn new(hwnd: HWND, ctx: Context) -> Win {
        let scale = ctx.scale;
        let mut w = Win {
            hwnd,
            demo_text: ctx.demo.as_ref().map(config_write::config_text),
            ctx,
            config: Config::default(),
            rows: Vec::new(),
            error: None,
            startup: false,
            focus: None,
            key_focus: None,
            eat_space: false,
            edit: LineEdit::default(),
            add_text: String::new(),
            high_surrogate: None,
            scroll: 0,
            view_h: 0,
            layout: Layout::default(),
            fonts: Fonts::new(scale),
            canvas: None,
            drag: None,
            selected: None,
            hover_grip: None,
            tracking_mouse: false,
            adding: false,
            add_name: String::new(),
            add_error: None,
            shift_anim: None,
            loaded: None,
            usage: Vec::new(),
        };
        w.reload();
        w
    }

    fn dp(&self, v: f32) -> i32 {
        (v * self.ctx.scale).round() as i32
    }

    /// The colours of the main window; without it those of the settings.
    fn theme(&self) -> Theme {
        crate::window::main_theme().unwrap_or_else(|| {
            let dark = match self.config.theme {
                ThemeSetting::Auto => self.ctx.theme.dark,
                ThemeSetting::Light => false,
                ThemeSetting::Dark => true,
            };
            Theme::new(dark, self.config.look)
        })
    }

    /// Reads the settings again (after every change) and the state of each account.
    fn reload(&mut self) {
        let kept = self.focused_accounts();
        // rows of another list: a drag of the old one ends
        self.drag = None;
        self.shift_anim = None;
        // read before the settings, so a change in between makes the next save refuse rather than overwrite
        self.loaded = match (&self.demo_text, &self.ctx.path) {
            (None, Some(p)) => Some(config_write::current_bytes(p)),
            _ => None,
        };
        let (c, err) = match (&self.demo_text, &self.ctx.path) {
            (Some(t), _) => (config::parse(t).unwrap_or_default(), None),
            (None, Some(p)) => config::load(p),
            (None, None) => (Config::default(), Some(i18n::tr(Key::SetNoFile).to_string())),
        };
        self.config = c;
        if err.is_some() {
            self.error = err;
        }
        if let Some(s) = crate::window::shown_accounts() {
            self.ctx.shown = s;
        }
        let norm = crate::accounts::normalize_dir;
        let mut rows: Vec<Row> = Vec::new();
        for a in self.config.accounts.iter().filter(|a| !a.hidden) {
            let shown = self.ctx.shown.iter().find(|(d, _)| norm(d) == norm(&a.path)).map(|(_, n)| n.clone());
            rows.push(Row {
                dir: a.path.clone(),
                name: a.name.clone(),
                shown: shown.unwrap_or_else(|| a.path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()),
                kind: a.kind,
                budget: a.monthly_budget_usd,
                watch: a.watch,
                in_config: true,
                hooks_on: false,
                order: a.order_set.then_some(a.order),
            });
        }
        for (d, n) in &self.ctx.shown {
            let hidden = self.config.accounts.iter().any(|a| a.hidden && norm(&a.path) == norm(d));
            if !hidden && !rows.iter().any(|r| norm(&r.dir) == norm(d)) {
                rows.push(Row {
                    dir: d.clone(),
                    name: None,
                    shown: n.clone(),
                    kind: AccountKind::Subscription,
                    budget: None,
                    watch: true,
                    in_config: false,
                    hooks_on: false,
                    order: None,
                });
            }
        }
        if self.ctx.demo.is_none() {
            if let Some(data) = &self.ctx.data {
                for r in &mut rows {
                    // partly on counts as on: the button offers Undo, which removes the rest of our entries
                    r.hooks_on = crate::setup::status(&r.dir, data).has_ours();
                }
            }
            self.startup = startup::startup_dir().is_some_and(|d| startup::is_enabled_in(&d));
        }
        self.rows = rows;
        self.order_rows();
        self.restore_focus(kept);
        // without the main window nothing is known about sign-ins: every subscription row is a choice
        self.usage = crate::window::usage_choices().unwrap_or_else(|| {
            let accounts: Vec<_> = self
                .rows
                .iter()
                .filter(|r| r.kind == AccountKind::Subscription)
                .map(|r| crate::accounts::Account::sample(&r.dir.display().to_string(), &r.shown))
                .collect();
            crate::accounts::usage_choices(&accounts, &|_| true, false)
        });
    }

    /// The chosen "Number shows" choice: 0 = the highest week, k = the k-th subscription (find_usage_choice, as the tray
    /// icon does); None when the setting names no listed account.
    fn usage_choice(&self) -> Option<usize> {
        let Some(s) = self.config.tray_usage_account.as_deref() else { return Some(0) };
        find_usage_choice(&self.usage, s).map(|i| i + 1)
    }

    fn manual(&self) -> bool {
        self.config.account_order == AccountOrder::Manual
    }

    /// Rows in the order the user edits: your own order by `order` (folders without it last), the automatic one as the
    /// main window shows it (without the main window: as in config.json).
    fn sort_rows(&mut self) {
        let kept = self.focused_accounts();
        self.order_rows();
        self.restore_focus(kept);
    }

    /// The accounts of the field being edited and of the control with the keyboard focus.
    fn focused_accounts(&self) -> [Option<PathBuf>; 2] {
        [self.focus, self.key_focus].map(|c| c.and_then(Ctl::row).and_then(|i| self.rows.get(i)).map(|r| r.dir.clone()))
    }

    /// After the rows changed: both stay with their account wherever it stands now; without it they end, so a typed name
    /// or a pressed key never reaches another account.
    fn restore_focus(&mut self, kept: [Option<PathBuf>; 2]) {
        let norm = crate::accounts::normalize_dir;
        let place = |c: Option<Ctl>, dir: &Option<PathBuf>| match (c, dir) {
            (Some(c), Some(d)) => self.rows.iter().position(|r| norm(&r.dir) == norm(d)).map(|k| c.in_row(k)),
            (Some(c), None) if c.row().is_some() => None,
            (c, _) => c,
        };
        (self.focus, self.key_focus) = (place(self.focus, &kept[0]), place(self.key_focus, &kept[1]));
    }

    fn order_rows(&mut self) {
        let norm = crate::accounts::normalize_dir;
        if self.manual() {
            self.rows.sort_by_key(|r| r.order.unwrap_or(i64::MAX));
        } else if let Some(dirs) = crate::window::display_dirs() {
            let keys: Vec<String> = dirs.iter().map(|d| norm(d)).collect();
            self.rows.sort_by_key(|r| keys.iter().position(|k| *k == norm(&r.dir)).unwrap_or(usize::MAX));
        }
    }

    /// Index of the selected row.
    fn selected_index(&self) -> Option<usize> {
        let norm = crate::accounts::normalize_dir;
        let s = norm(self.selected.as_ref()?);
        self.rows.iter().position(|r| norm(&r.dir) == s)
    }

    /// The edit that saves the rows in this order (old row indexes).
    fn order_edit(&self, order: &[usize]) -> Action {
        Action::Edit(vec![ConfigEdit::SetOrder(order.iter().filter_map(|&k| self.rows.get(k)).map(|r| r.dir.clone()).collect())])
    }

    /// The mouse moved to client `y` while a handle is pressed; true when the window must be drawn again.
    fn drag_move(&mut self, y: i32) -> bool {
        let (scroll, threshold) = (self.scroll, model::drag_threshold(self.ctx.scale));
        self.drag.as_mut().is_some_and(|d| d.moved(y, scroll, threshold))
    }

    /// The button was released at client `y`: a drag saves the new order, a click only selected the row.
    fn drag_end(&mut self, y: i32) -> Action {
        self.shift_anim = None;
        let Some(mut d) = self.drag.take() else { return Action::None };
        d.y = y;
        if !d.active {
            return Action::Redraw;
        }
        match model::move_to_slot(self.rows.len(), d.row, model::drop_slot(&self.layout.cards(), y)) {
            Some(order) => self.order_edit(&order),
            None => Action::Redraw,
        }
    }

    /// Presses the handle of the account in `dir` at client `y` (its row found again after a save); false when the
    /// account is gone.
    fn press_grip_of(&mut self, dir: &std::path::Path, y: i32) -> bool {
        let norm = crate::accounts::normalize_dir;
        let Some(row) = self.rows.iter().position(|r| norm(&r.dir) == norm(dir)) else { return false };
        self.selected = Some(self.rows[row].dir.clone());
        self.drag = Some(model::Drag { row, press_y: y + self.scroll, y, active: false });
        true
    }

    /// Esc or a lost capture: the drag ends without saving.
    fn drag_cancel(&mut self) -> bool {
        self.shift_anim = None;
        self.drag.take().is_some()
    }

    /// While a card is lifted: the lifted row, how far the other cards move aside for the slot under the mouse and
    /// the place the card lands in.
    fn drag_target(&self) -> Option<(usize, Vec<i32>, Rect)> {
        let d = self.drag.filter(|d| d.active)?;
        let cards = self.layout.cards();
        if d.row >= self.rows.len() || d.row >= cards.len() {
            return None;
        }
        let (shifts, place) = model::drag_shifts(&cards, d.row, model::drop_slot(&cards, d.y), self.layout.card_gap);
        Some((d.row, shifts, place))
    }

    /// The shifts drawn now: the animation towards the target, or the target itself (no animation, a snapshot).
    fn shown_shifts(&self, target: &[i32]) -> Vec<i32> {
        match &self.shift_anim {
            Some(a) if a.to == target => a.shown(),
            _ => target.to_vec(),
        }
    }

    /// After the mouse moved: when the slot changed, the other cards start moving from where they are shown to their
    /// new place. True when the frame timer must run.
    fn retarget_shifts(&mut self, animate: bool) -> bool {
        let Some((_, target, _)) = self.drag_target() else {
            self.shift_anim = None;
            return false;
        };
        if self.shift_anim.as_ref().is_some_and(|a| a.to == target) {
            return false;
        }
        let from = match &self.shift_anim {
            Some(a) if a.from.len() == target.len() => a.shown(),
            _ => vec![0; target.len()],
        };
        let dur = if animate { model::SHIFT_MS } else { 0 };
        self.shift_anim = Some(ShiftAnim { from, to: target, start: std::time::Instant::now(), dur });
        animate
    }

    /// Alt+Up or Alt+Down: moves the selected row by one. None when the key is not ours (no row selected, a field
    /// is being edited, a drag is on).
    fn alt_move(&mut self, up: bool) -> Option<Action> {
        if self.focus.is_some() || self.drag.is_some() {
            return None;
        }
        let i = self.selected_index()?;
        let n = self.rows.len();
        Some(match model::alt_step(n, i, up) {
            Some(j) => {
                let mut order: Vec<usize> = (0..n).collect();
                order.swap(i, j);
                self.order_edit(&order)
            }
            None => Action::None,
        })
    }

    /// Up or Down without Alt (no field edited): selects the previous or next row and scrolls it into view.
    fn select_step(&mut self, up: bool) -> Action {
        let n = self.rows.len();
        if n == 0 {
            return Action::None;
        }
        let j = match (self.selected_index(), up) {
            (None, _) => 0,
            (Some(i), true) => i.saturating_sub(1),
            (Some(i), false) => (i + 1).min(n - 1),
        };
        self.selected = Some(self.rows[j].dir.clone());
        if let Some(c) = self.layout.cards().get(j) {
            let margin = self.dp(8.0);
            if c.y < 0 {
                self.scroll += c.y - margin;
            } else if c.y + c.h > self.view_h {
                self.scroll += c.y + c.h - self.view_h + margin;
            }
        }
        Action::Redraw
    }

    fn relayout(&mut self, width: i32, height: i32) {
        let kinds: Vec<AccountKind> = self.rows.iter().map(|r| r.kind).collect();
        let error = self.error.is_some() || self.demo_text.is_some();
        let mut l = model::layout_all(&kinds, self.usage.len(), width, self.ctx.scale, error, self.manual(), self.adding);
        self.view_h = height;
        // the error row comes or goes above a scrolled view: what is under the mouse stays there
        let had = self.layout.labels.iter().any(|(_, x)| *x == Label::Error);
        if self.scroll > 0 && had != error {
            let row = self.dp(model::ERROR_ROW_DP);
            self.scroll += if error { row } else { -row };
        }
        self.scroll = self.scroll.clamp(0, (l.height - height).max(0));
        for (r, _) in l.controls.iter_mut() {
            r.y -= self.scroll;
        }
        for (r, _) in l.labels.iter_mut() {
            r.y -= self.scroll;
        }
        self.layout = l;
    }

    /// Height of the bar that repeats the error at the top edge while its own row is scrolled out of view (0: no bar).
    fn error_bar_h(&self) -> i32 {
        let row_hidden = self.layout.labels.iter().any(|(r, l)| *l == Label::Error && r.y < 0);
        if self.error.is_some() && row_hidden {
            self.dp(model::ERROR_BAR_DP)
        } else {
            0
        }
    }

    /// The control under the mouse; nothing under the error bar.
    fn hit(&self, x: i32, y: i32) -> Option<Ctl> {
        if y < self.error_bar_h() {
            return None;
        }
        self.layout.hit(x, y)
    }

    /// The edits for a field of a row (a found folder is first added to config.json).
    fn field(&self, i: usize, field: &'static str, value: J) -> Vec<ConfigEdit> {
        let Some(r) = self.rows.get(i) else { return Vec::new() };
        let mut v = Vec::new();
        if !r.in_config {
            v.push(ConfigEdit::AddAccount(r.dir.clone()));
        }
        v.push(ConfigEdit::AccountField { path: r.dir.clone(), field, value });
        v
    }

    /// Ends editing a field: the name or the budget is saved (a wrong budget keeps the field open).
    fn commit(&mut self) -> Action {
        let Some(f) = self.focus else { return Action::None };
        let text = self.edit.text.trim().to_string();
        match f {
            Ctl::AccName(i) => {
                self.focus = None;
                let same = self.rows.get(i).is_some_and(|r| r.name.as_deref().unwrap_or("") == text);
                if same {
                    return Action::Redraw;
                }
                Action::Edit(self.field(i, "name", if text.is_empty() { J::Null } else { J::Str(text) }))
            }
            Ctl::AccBudget(i) => match config_write::parse_budget(&text) {
                Ok(b) => {
                    self.focus = None;
                    if self.rows.get(i).is_some_and(|r| r.budget == b) {
                        return Action::Redraw;
                    }
                    Action::Edit(self.field(i, "monthly_budget_usd", b.map(J::Num).unwrap_or(J::Null)))
                }
                Err(_) => {
                    self.error = Some(i18n::tr(Key::SetBadBudget).into());
                    Action::Redraw
                }
            },
            Ctl::AddPath => {
                self.add_text = self.edit.text.clone();
                self.focus = None;
                Action::Redraw
            }
            Ctl::AddName => {
                self.add_name = self.edit.text.clone();
                self.focus = None;
                Action::Redraw
            }
            _ => {
                self.focus = None;
                Action::Redraw
            }
        }
    }

    fn start_edit(&mut self, c: Ctl) {
        let text = match c {
            Ctl::AccName(i) => self.rows.get(i).and_then(|r| r.name.clone()).unwrap_or_default(),
            Ctl::AccBudget(i) => self.rows.get(i).and_then(|r| r.budget).map(fmt_budget).unwrap_or_default(),
            Ctl::AddName => self.add_name.clone(),
            _ => self.add_text.clone(),
        };
        self.focus = Some(c);
        self.edit = LineEdit { caret: text.chars().count(), text, all: false, cap: 0 };
    }

    fn add_path(&mut self) -> Action {
        let typed = if self.focus == Some(Ctl::AddPath) { self.edit.text.clone() } else { self.add_text.clone() };
        let t = typed.trim().trim_matches('"').to_string();
        if t.is_empty() {
            return Action::None;
        }
        let p = PathBuf::from(config::expand_env(&t).replace('/', "\\"));
        // a relative path would mean another folder for TrayHawk than for Claude Code (see launch::plan)
        if !p.is_absolute() || !p.is_dir() {
            self.error = Some(i18n::trf(Key::SetNotFolder, &[&t]));
            return Action::Redraw;
        }
        self.add_text.clear();
        self.edit = LineEdit::default();
        Action::Edit(vec![ConfigEdit::AddAccount(p)])
    }

    /// The name typed in the Add account panel.
    fn add_typed(&self) -> String {
        if self.focus == Some(Ctl::AddName) {
            self.edit.text.clone()
        } else {
            self.add_name.clone()
        }
    }

    /// Opens the Add account panel with the name field focused.
    fn open_add(&mut self) -> Action {
        self.adding = true;
        self.add_error = None;
        self.start_edit(Ctl::AddName);
        Action::Redraw
    }

    fn close_add(&mut self) -> Action {
        self.adding = false;
        self.add_name.clear();
        self.add_error = None;
        if self.focus == Some(Ctl::AddName) {
            self.focus = None;
        }
        Action::Redraw
    }

    /// Create and open: a bad name is refused here, before anything is created or started.
    fn create_account(&mut self) -> Action {
        if self.demo_text.is_some() {
            return Action::None;
        }
        if let Some(e) = self.add_problem() {
            self.add_error = Some(e);
            return Action::Redraw;
        }
        match crate::accounts::validate_account_name(&self.add_typed()) {
            Ok(name) => {
                self.add_error = None;
                Action::CreateAccount(name)
            }
            Err(e) => {
                self.add_error = Some(crate::launch::AddError::Name(e).message_in(i18n::lang()));
                Action::Redraw
            }
        }
    }

    /// What is wrong with the typed name (shown under the field at once): not a valid name, or its folder is already
    /// one of the accounts.
    fn add_problem(&self) -> Option<String> {
        let lang = i18n::lang();
        let name = match crate::accounts::validate_account_name(&self.add_typed()) {
            Ok(n) => n,
            Err(e) => return Some(crate::launch::AddError::Name(e).message_in(lang)),
        };
        let home = self.ctx.home.as_ref()?;
        let dir = crate::accounts::new_account_dir(home, &name);
        let norm = crate::accounts::normalize_dir;
        self.rows.iter().any(|r| norm(&r.dir) == norm(&dir)).then(|| crate::launch::AddError::Exists(format!("%USERPROFILE%\\.claude-{name}")).message_in(lang))
    }

    /// Tab and Shift+Tab: the next control, scrolled into view; a text field is edited at once. Leaving a field saves it.
    fn tab(&mut self, back: bool) -> Action {
        let from = self.focus.or(self.key_focus);
        let saved = if self.focus.is_some() { self.commit() } else { Action::None };
        if self.focus.is_some() {
            // the value is wrong: the field stays
            return saved;
        }
        let order = self.layout.tab_order();
        let n = order.len();
        if n == 0 {
            return Action::None;
        }
        let next = match from.and_then(|f| order.iter().position(|c| *c == f)) {
            Some(i) if back => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None if back => n - 1,
            None => 0,
        };
        let c = order[next];
        if let Action::Edit(e) = saved {
            let dir = c.row().and_then(|i| self.rows.get(i)).map(|r| r.dir.clone());
            return Action::EditThenFocus(e, c, dir);
        }
        self.go_to(c);
        Action::Redraw
    }

    /// Gives a control the keyboard focus and scrolls it into view; a text field is edited at once.
    fn go_to(&mut self, c: Ctl) {
        self.key_focus = Some(c);
        self.reveal(c);
        if matches!(c, Ctl::AccName(_) | Ctl::AccBudget(_) | Ctl::AddPath | Ctl::AddName) {
            self.key_focus = None;
            self.start_edit(c);
            self.edit.select_all();
        }
    }

    /// After a save: the control again, in the row its account has now (none when the account is gone).
    fn go_to_row_of(&mut self, c: Ctl, dir: Option<&std::path::Path>) {
        let norm = crate::accounts::normalize_dir;
        match dir {
            None => self.go_to(c),
            Some(d) => {
                if let Some(k) = self.rows.iter().position(|r| norm(&r.dir) == norm(d)) {
                    self.go_to(c.in_row(k));
                }
            }
        }
    }

    /// Scrolls so that a control is on the screen.
    fn reveal(&mut self, c: Ctl) {
        let Some(r) = self.layout.rect(c) else { return };
        let margin = self.dp(12.0);
        if r.y < margin + self.error_bar_h() {
            self.scroll += r.y - margin - self.error_bar_h();
        } else if r.y + r.h > self.view_h - margin {
            self.scroll += r.y + r.h - self.view_h + margin;
        }
    }

    /// Enter, Space, Left and Right on the control with the keyboard focus; None when the key is not for it.
    fn focus_key(&mut self, vk: usize) -> Option<Action> {
        let c = self.key_focus?;
        match vk {
            VK_RETURN | VK_SPACE => {
                self.eat_space = vk == VK_SPACE;
                Some(self.activate(c))
            }
            VK_LEFT | VK_RIGHT => {
                let next = self.layout.neighbour(c, vk == VK_RIGHT)?;
                self.key_focus = Some(next);
                self.reveal(next);
                Some(match self.activate(next) {
                    Action::None => Action::Redraw,
                    a => a,
                })
            }
            _ => None,
        }
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        self.key_focus = None;
        let hit = self.hit(x, y);
        if self.focus.is_some() && hit != self.focus {
            // a click elsewhere ends editing: a changed name or budget is saved by this click
            let a = self.commit();
            if let Action::Edit(edits) = a {
                // a press on a handle saves the field and starts the drag at once; its row is found by folder after
                // the save read the list again
                return match hit.and_then(|c| if let Ctl::AccGrip(i) = c { self.rows.get(i) } else { None }) {
                    Some(r) => Action::EditThenDrag(edits, r.dir.clone(), y),
                    None => Action::Edit(edits),
                };
            }
            if self.focus.is_some() {
                return Action::Redraw;
            }
        }
        let Some(c) = hit else { return Action::Redraw };
        if let Some(r) = c.row().and_then(|i| self.rows.get(i)) {
            // a click in a card selects it (Alt+Up and Alt+Down move the selected one)
            self.selected = Some(r.dir.clone());
        }
        if let Ctl::AccGrip(i) = c {
            self.drag = Some(model::Drag { row: i, press_y: y + self.scroll, y, active: false });
            return Action::StartDrag;
        }
        self.activate(c)
    }

    /// What a click on a control does, or Enter on it.
    fn activate(&mut self, c: Ctl) -> Action {
        let row = |i: usize| self.rows.get(i);
        match c {
            Ctl::AccName(_) | Ctl::AccBudget(_) | Ctl::AddPath | Ctl::AddName => {
                if self.focus != Some(c) {
                    self.start_edit(c);
                }
                Action::Redraw
            }
            Ctl::AccKind(i, k) if row(i).is_some_and(|r| r.kind != k) => Action::Edit(self.field(i, "kind", config_write::kind_value(k))),
            Ctl::AccWatch(i) => match row(i) {
                Some(r) => Action::Edit(self.field(i, "watch", J::Bool(!r.watch))),
                None => Action::None,
            },
            Ctl::AccHooks(i) if self.demo_text.is_none() => match row(i) {
                Some(r) => Action::Hooks(r.dir.clone(), r.shown.clone()),
                None => Action::None,
            },
            Ctl::AccRemove(i) => match row(i) {
                // removing hides the folder (a found folder would come back otherwise); adding it again shows it
                Some(r) => Action::Remove(self.field(i, "hidden", J::Bool(true)), r.shown.clone()),
                None => Action::None,
            },
            Ctl::ResetOrder if self.manual() => Action::Edit(vec![ConfigEdit::ResetOrder]),
            Ctl::AddAccount if self.demo_text.is_none() => self.open_add(),
            Ctl::AddCreate => self.create_account(),
            Ctl::AddCancel => self.close_add(),
            Ctl::AccOpen(i) if self.demo_text.is_none() => match row(i) {
                Some(r) => Action::OpenClaude(r.dir.clone()),
                None => Action::None,
            },
            Ctl::AddOk => self.add_path(),
            Ctl::AddBrowse => Action::Browse,
            Ctl::Lang(l) if l != self.config.language => Action::Edit(vec![ConfigEdit::Language(l)]),
            Ctl::Theme(t) if t != self.config.theme => Action::Edit(vec![ConfigEdit::Theme(t)]),
            Ctl::Look(l) if l != self.theme().look || l != self.config.look => Action::Edit(vec![ConfigEdit::Look(l)]),
            Ctl::Notify(k) => {
                let n = self.config.notifications;
                let on = [n.waiting, n.started, n.finished][k];
                Action::Edit(vec![ConfigEdit::Notification(model::NOTIFY_KEYS[k], !on)])
            }
            Ctl::Startup if self.demo_text.is_none() => Action::Startup(!self.startup),
            Ctl::TrayIcon(i) if i != self.config.tray_icon => Action::Edit(vec![ConfigEdit::TrayIcon(i)]),
            Ctl::UsageAccount(k) if Some(k) != self.usage_choice() => {
                let name = if k == 0 { None } else { self.usage.get(k - 1).map(|c| c.value.clone()) };
                Action::Edit(vec![ConfigEdit::TrayUsageAccount(name)])
            }
            Ctl::Detail(d) if d != self.config.limits_detail => Action::Edit(vec![ConfigEdit::LimitsDetail(d)]),
            Ctl::OpenConfig => Action::OpenConfig,
            _ => Action::None,
        }
    }

    fn key(&mut self, vk: usize, ctrl: bool) -> Action {
        const VK_V: usize = 0x56;
        if vk == VK_ESCAPE && self.drag_cancel() {
            // Esc first ends a drag (without saving), only then it closes the window
            return Action::Redraw;
        }
        self.eat_space = false;
        if self.focus.is_none() {
            if let Some(a) = self.focus_key(vk) {
                return a;
            }
        }
        let Some(f) = self.focus else {
            return match vk {
                VK_ESCAPE if self.adding => self.close_add(),
                VK_RETURN if self.adding => self.create_account(),
                VK_ESCAPE => Action::Close,
                VK_UP | VK_DOWN if self.drag.is_none() => self.select_step(vk == VK_UP),
                _ => Action::None,
            };
        };
        let k = match vk {
            VK_ESCAPE if f == Ctl::AddName => return self.close_add(),
            VK_RETURN if f == Ctl::AddName => return self.create_account(),
            VK_ESCAPE => {
                if f == Ctl::AddPath {
                    self.add_text = self.edit.text.clone();
                }
                self.focus = None;
                return Action::Redraw;
            }
            VK_RETURN if f == Ctl::AddPath => return self.add_path(),
            VK_RETURN => return self.commit(),
            VK_V if ctrl => {
                if let Some(s) = clipboard_text(self.hwnd) {
                    self.edit.insert(&s);
                }
                return Action::Redraw;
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
            _ => return Action::None,
        };
        self.edit.key(k);
        Action::Redraw
    }

    fn char(&mut self, unit: u16) -> bool {
        if self.focus.is_none() || (std::mem::take(&mut self.eat_space) && unit == 0x20) {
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
        self.edit.insert(&s)
    }

    /// Saves edits (or changes the demo copy), then reads everything again.
    fn save(&mut self, edits: &[ConfigEdit]) {
        let result = match (&mut self.demo_text, &self.ctx.path) {
            (Some(t), _) => edits.iter().try_fold(t.clone(), |acc, e| config_write::edit_text(&acc, e)).map(|n| *t = n),
            // only onto the file the rows were built from: an older copy never overwrites a newer file
            (None, Some(p)) => match &self.loaded {
                Some(b) => config_write::apply_all_if(p, b, edits),
                None => config_write::apply_all(p, edits),
            },
            (None, None) => Err(config_write::WriteError::Io(i18n::tr(Key::SetNoFile).into())),
        };
        self.error = result.err().map(|e| match e {
            config_write::WriteError::Changed => i18n::tr(Key::SetChangedOutside).to_string(),
            e => e.to_string(),
        });
        self.reload();
    }

    /// Whether the last save was one of a look and went through.
    fn saved_a_look(&self, edits: &[ConfigEdit]) -> bool {
        self.error.is_none() && edits.iter().any(|e| matches!(e, ConfigEdit::Look(_)))
    }

    /// config.json differs from the copy the rows were built from (changed by hand or by another program).
    fn changed_outside(&self) -> bool {
        match (&self.loaded, &self.ctx.path) {
            (Some(b), Some(p)) => config_write::current_bytes(p) != *b,
            _ => false,
        }
    }

    /// The window was activated or opened again: when config.json changed outside, a running drag ends (its row
    /// index would point at another account) and the rows are read again. True when it did.
    fn reload_if_changed(&mut self) -> bool {
        if !self.changed_outside() {
            return false;
        }
        self.drag_cancel();
        self.reload();
        true
    }

    fn draw(&self, p: &Canvas, th: &Theme) {
        let f = &self.fonts;
        let look = th.look;
        let th = &th.page();
        p.fill(Rect { x: 0, y: 0, w: p.w, h: p.h }, th.background);
        let head_h = self.draw_page_head(p, look, th.dark);
        // the texts on the yellow band of the Classic look
        let band = Theme { text: INK, muted: 0x3D_2F_0B, error: 0x86_12_08, ..*th };
        let top = if look == Look::Classic { &band } else { th };
        let left = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        let radius = self.dp(6.0) as f32;
        let line = self.ctx.scale.max(1.0);
        let selected = self.selected_index();
        let label = |r: Rect, l: Label| {
            match l {
                Label::Title => {
                    p.text(&f.title, top.text, i18n::tr(Key::MenuSettings), r, left);
                }
                Label::Error => {
                    let (text, c) = match &self.error {
                        Some(e) => (e.as_str(), top.error),
                        None => (i18n::tr(Key::SetDemo), top.muted),
                    };
                    // nothing is written over the hawk
                    let w = if look == Look::Calm { r.w } else { r.w.min(p.w - self.dp(238.0) - r.x) };
                    p.text(&f.small, c, text, Rect { w, ..r }, left);
                }
                Label::SectionAccounts => {
                    p.text(&f.bold, th.text, i18n::tr(Key::SetAccounts), r, left);
                }
                Label::OrderHint => {
                    let key = if self.manual() { Key::SetOrderManual } else { Key::SetOrderAuto };
                    let w = if look == Look::Bold { r.w.min(p.w - self.dp(140.0) - r.x) } else { r.w };
                    p.text(&f.small, th.muted, i18n::tr(key), Rect { w, ..r }, left);
                }
                Label::SectionGeneral => {
                    p.text(&f.bold, th.text, i18n::tr(Key::SetGeneral), r, left);
                }
                Label::Card(i) => {
                    p.round_rect(r, radius, th.panel);
                    // the selected card: a thicker outline in the accent colour (not only a colour change)
                    let (w, c) = if selected == Some(i) { (line * 2.0, th.outline) } else { (line, th.line) };
                    p.round_rect_outline(r, radius, w, c);
                }
                Label::AccPath(i) => {
                    if let Some(row) = self.rows.get(i) {
                        let path_flags = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_PATH_ELLIPSIS;
                        p.text(&f.small, th.muted, &path_text(self.ctx.demo.is_some(), &row.dir), r, path_flags);
                    }
                }
                Label::RowLang => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetLanguage), r, left);
                }
                Label::RowTheme => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetAppearance), r, left);
                }
                Label::RowLook => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetLook), r, left);
                }
                Label::RowNotify => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetNotifications), r, left);
                }
                Label::RowStartup => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetStartup), r, left);
                }
                Label::SectionUsage => {
                    p.text(&f.bold, th.text, i18n::tr(Key::SetUsage), r, left);
                }
                Label::UsageHint => {
                    p.text(&f.small, th.muted, i18n::tr(Key::SetUsageHint), r, left);
                }
                Label::RowTrayIcon => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetTrayIcon), r, left);
                }
                Label::RowUsageAccount => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetUsageAccount), r, left);
                }
                Label::RowDetail => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetDetail), r, left);
                }
                // not next to an error: the last change may be the one that was not saved
                Label::SavedNote if self.error.is_none() => {
                    p.text(&f.small, th.muted, i18n::tr(Key::SetSaved), r, left);
                }
                Label::SavedNote => {}
                Label::AddPanel => {
                    p.round_rect(r, radius, th.panel);
                    p.round_rect_outline(r, radius, line * 2.0, th.outline);
                }
                Label::AddTitle => {
                    p.text(&f.bold, th.text, i18n::tr(Key::AddTitle), r, left);
                }
                Label::AddError => {
                    // the error under the field: from Create and open, or at once while the typed name is not valid
                    let typed = self.add_typed();
                    let live = if typed.trim().is_empty() { None } else { self.add_problem() };
                    if let Some(t) = self.add_error.clone().or(live) {
                        p.text(&f.small, th.error, &t, r, left);
                    }
                }
                Label::AddFolder => {
                    if let (Ok(n), Some(h)) = (crate::accounts::validate_account_name(&self.add_typed()), &self.ctx.home) {
                        let d = crate::accounts::new_account_dir(h, &n);
                        // the demo never shows its temporary home
                        let shown = if self.ctx.demo.is_some() { format!("%USERPROFILE%\\.claude-{n}") } else { d.to_string_lossy().into_owned() };
                        let t = i18n::trf(Key::AddFolder, &[&shown]);
                        p.text(&f.small, th.muted, &t, r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_PATH_ELLIPSIS);
                    }
                }
                Label::AddLogin => {
                    p.text(&f.small, th.text, i18n::tr(Key::AddLogin), r, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
                }
            }
        };
        let field = |r: Rect, c: Ctl, value: &str, placeholder: &str| {
            let focused = self.focus == Some(c);
            p.round_rect(r, radius, if look == Look::Bold && c == Ctl::AddPath { th.panel } else { th.field });
            p.round_rect_outline(
                r,
                radius,
                if focused { self.ctx.scale.max(1.0) * 2.0 } else { self.ctx.scale.max(1.0) },
                if focused { th.outline } else { th.line },
            );
            let inner = Rect { x: r.x + self.dp(10.0), y: r.y, w: r.w - self.dp(20.0), h: r.h };
            let text = if focused { self.edit.text.as_str() } else { value };
            if focused && self.edit.all {
                let w = p.text_width(&f.text, text).min(inner.w) + 2;
                p.fill(Rect { x: inner.x - 1, y: r.y + self.dp(6.0), w, h: r.h - self.dp(12.0) }, th.found);
            }
            if text.is_empty() {
                p.text(&f.text, th.faint, placeholder, inner, left);
            } else {
                p.text(&f.text, th.text, text, inner, left);
            }
            if focused {
                let before: String = self.edit.text.chars().take(self.edit.caret).collect();
                let cx = (inner.x + p.text_width(&f.text, &before)).min(inner.x + inner.w);
                p.fill(Rect { x: cx, y: r.y + self.dp(7.0), w: self.ctx.scale.max(1.0) as i32, h: r.h - self.dp(14.0) }, th.text);
            }
        };
        let segment = |r: Rect, on: bool, text: &str| {
            // the text keeps a margin, so a long account name ends with … inside the rounded edge
            let inner = Rect { x: r.x + self.dp(8.0), w: r.w - self.dp(16.0), ..r };
            if on {
                p.round_rect(r, radius, th.fill);
                // a word that is only too wide in bold is not cut
                let font = if p.text_width(&f.bold, text) <= inner.w { &f.bold } else { &f.text };
                p.text(font, th.on_fill, text, inner, center);
            } else {
                p.round_rect(r, radius, th.panel);
                p.round_rect_outline(r, radius, self.ctx.scale.max(1.0), th.line);
                p.text(&f.text, th.text, text, inner, center);
            }
        };
        let check = |r: Rect, on: bool, text: &str, enabled: bool| {
            let s = self.dp(18.0);
            let b = Rect { x: r.x, y: r.y + (r.h - s) / 2, w: s, h: s };
            if on {
                p.round_rect(b, self.dp(4.0) as f32, if enabled { th.fill } else { th.faint });
                if !th.dark {
                    p.round_rect_outline(b, self.dp(4.0) as f32, line, INK);
                }
                p.text(&f.icons, if enabled { th.on_fill } else { th.panel }, ICON_CHECK, b, center);
            } else {
                p.round_rect_outline(b, self.dp(4.0) as f32, self.ctx.scale.max(1.0), th.muted);
            }
            let t = Rect { x: b.x + s + self.dp(8.0), y: r.y, w: r.w - s - self.dp(8.0), h: r.h };
            p.text(&f.text, if enabled { th.text } else { th.faint }, text, t, left);
        };
        // on the yellow page the small texts are dark brown; a button that is off stays grey
        let off = if th.bold() && !th.dark { 0x76_76_76 } else { th.faint };
        let button = |r: Rect, text: &str, enabled: bool| {
            p.round_rect(r, radius, th.panel);
            p.round_rect_outline(r, radius, self.ctx.scale.max(1.0), th.line);
            p.text(&f.text, if enabled { th.text } else { off }, text, r, center);
        };
        let demo = self.demo_text.is_some();
        let control = |r: Rect, c: Ctl| match c {
            Ctl::AccGrip(i) => {
                let hot = self.hover_grip == Some(i) || self.drag.is_some_and(|d| d.row == i);
                let g = Rect { x: r.x + self.dp(2.0), y: r.y, w: r.w, h: r.h };
                p.text(&f.icons, if hot { th.text } else { th.muted }, ICON_GRIP, g, center);
            }
            Ctl::ResetOrder => button(r, i18n::tr(Key::SetResetOrder), true),
            Ctl::AddAccount => button(r, i18n::tr(Key::SetAddAccount), !demo),
            Ctl::AddName => field(r, Ctl::AddName, &self.add_name, i18n::tr(Key::AddPlaceholder)),
            Ctl::AddCreate => {
                let ok = !demo && self.add_problem().is_none();
                if ok {
                    p.round_rect(r, radius, th.fill);
                    p.text(&f.bold, th.on_fill, i18n::tr(Key::AddCreate), r, center);
                } else {
                    button(r, i18n::tr(Key::AddCreate), false);
                }
            }
            Ctl::AddCancel => button(r, i18n::tr(Key::AddCancel), true),
            Ctl::AccOpen(_) => button(r, i18n::tr(Key::MenuOpenClaude), !demo),
            Ctl::AccName(i) => {
                if let Some(row) = self.rows.get(i) {
                    field(r, Ctl::AccName(i), row.name.as_deref().unwrap_or(""), &row.shown);
                }
            }
            Ctl::AccKind(i, k) => {
                let on = self.rows.get(i).is_some_and(|row| row.kind == k);
                segment(r, on, i18n::tr(if k == AccountKind::Api { Key::SetApi } else { Key::SetSubscription }));
            }
            Ctl::AccBudget(i) => {
                let v = self.rows.get(i).and_then(|row| row.budget).map(fmt_budget).unwrap_or_default();
                field(r, Ctl::AccBudget(i), &v, "0");
                let t = Rect { x: r.x + r.w + self.dp(6.0), y: r.y, w: self.dp(74.0), h: r.h };
                p.text(&f.small, th.muted, i18n::tr(Key::SetBudget), t, left);
            }
            Ctl::AccWatch(i) => check(r, self.rows.get(i).is_some_and(|row| row.watch), i18n::tr(Key::SetWatch), true),
            Ctl::AccHooks(i) => {
                let on = self.rows.get(i).is_some_and(|row| row.hooks_on);
                button(r, i18n::tr(if on { Key::SetHooksUndo } else { Key::SetHooksEnable }), !demo);
            }
            Ctl::AccRemove(_) => {
                p.text(&f.icons, th.muted, ICON_REMOVE, r, center);
            }
            Ctl::AddPath => field(r, Ctl::AddPath, &self.add_text, i18n::tr(Key::SetAddPlaceholder)),
            Ctl::AddOk => button(r, i18n::tr(Key::SetAdd), true),
            Ctl::AddBrowse => button(r, i18n::tr(Key::SetBrowse), true),
            Ctl::Lang(l) => {
                let key = match l {
                    LangSetting::Auto => Key::SetAuto,
                    LangSetting::En => Key::SetLangEnglish,
                    LangSetting::Sk => Key::SetLangSlovak,
                };
                segment(r, self.config.language == l, i18n::tr(key));
            }
            Ctl::Theme(t) => {
                let key = match t {
                    ThemeSetting::Auto => Key::SetSystem,
                    ThemeSetting::Light => Key::SetLight,
                    ThemeSetting::Dark => Key::SetDark,
                };
                segment(r, self.config.theme == t, i18n::tr(key));
            }
            Ctl::Look(l) => self.draw_look(p, r, l, th),
            Ctl::Notify(k) => {
                let n = self.config.notifications;
                let key = [Key::SetNotifyWaiting, Key::SetNotifyStarted, Key::SetNotifyFinished][k];
                check(r, [n.waiting, n.started, n.finished][k], i18n::tr(key), true);
            }
            Ctl::Startup => check(r, self.startup, i18n::tr(Key::SetStartupText), !demo),
            Ctl::TrayIcon(i) => {
                let key = if i == TrayIcon::Usage { Key::SetTrayUsage } else { Key::SetTrayLogo };
                segment(r, self.config.tray_icon == i, i18n::tr(key));
            }
            Ctl::UsageAccount(k) => {
                let text = if k == 0 { i18n::tr(Key::SetUsageHighest) } else { self.usage.get(k - 1).map(|c| c.label.as_str()).unwrap_or("") };
                segment(r, self.usage_choice() == Some(k), text);
            }
            Ctl::Detail(d) => {
                let key = if d == LimitsDetail::Full { Key::SetDetailFull } else { Key::SetDetailCompact };
                segment(r, self.config.limits_detail == d, i18n::tr(key));
            }
            Ctl::OpenConfig => button(r, i18n::tr(Key::SetOpenConfig), !demo),
        };
        // a dragged card is lifted: the other cards move aside, a dashed outline shows the place it lands in, the card
        // follows the mouse within the list
        let target = self.drag_target();
        let lifted = target.as_ref().map(|(row, _, _)| *row);
        let shifts = target.as_ref().map(|(_, s, _)| self.shown_shifts(s)).unwrap_or_default();
        let shift = |row: Option<usize>| row.and_then(|i| shifts.get(i).copied()).unwrap_or(0);
        let is_lifted = |row: Option<usize>| row.is_some() && row == lifted;
        if let Some((_, _, r)) = &target {
            let (dash, gap, t) = (self.dp(6.0), self.dp(4.0), line.round() as i32);
            let place = if th.bold() && !th.dark { 0x7A_5A_08 } else { th.scroll_thumb };
            let mut x = r.x + self.dp(6.0);
            while x < r.x + r.w - self.dp(6.0) {
                let w = dash.min(r.x + r.w - self.dp(6.0) - x);
                p.fill(Rect { x, y: r.y, w, h: t }, place);
                p.fill(Rect { x, y: r.y + r.h - t, w, h: t }, place);
                x += dash + gap;
            }
            let mut y = r.y + self.dp(6.0);
            while y < r.y + r.h - self.dp(6.0) {
                let h = dash.min(r.y + r.h - self.dp(6.0) - y);
                p.fill(Rect { x: r.x, y, w: t, h }, place);
                p.fill(Rect { x: r.x + r.w - t, y, w: t, h }, place);
                y += dash + gap;
            }
        }
        for (r, l) in &self.layout.labels {
            if !is_lifted(l.row()) {
                label(Rect { y: r.y + shift(l.row()), ..*r }, *l);
            }
        }
        for (r, c) in &self.layout.controls {
            if !is_lifted(c.row()) {
                control(Rect { y: r.y + shift(c.row()), ..*r }, *c);
            }
        }
        if let (Some(row), Some(d)) = (lifted, self.drag) {
            // the lifted card stays within the list (never over the heading, never below the last card)
            let cards = self.layout.cards();
            let (first, last) = (cards[0], cards[cards.len() - 1]);
            let lo = first.y;
            let hi = (last.y + last.h - cards[row].h).max(lo);
            let top = (cards[row].y + d.offset(self.scroll)).clamp(lo, hi);
            let dy = top - cards[row].y;
            let moved = |r: &Rect| Rect { y: r.y + dy, ..*r };
            // a soft shadow under the lifted card
            if let Some(c) = self.layout.cards().get(row).map(moved) {
                let s = self.dp(3.0);
                p.round_rect(Rect { x: c.x + s, y: c.y + s, ..c }, radius, draw::mix(th.background, 0, 0.18));
            }
            for (r, l) in &self.layout.labels {
                if l.row() == Some(row) {
                    label(moved(r), *l);
                    if let Label::Card(_) = l {
                        p.round_rect_outline(moved(r), radius, line * 2.0, th.outline);
                    }
                }
            }
            for (r, c) in &self.layout.controls {
                if c.row() == Some(row) {
                    control(moved(r), *c);
                }
            }
        }
        // the control Tab has reached: an outline around it with a gap, seen on a chosen (yellow) one too
        if let Some(r) = self.key_focus.and_then(|c| self.layout.rect(c)) {
            let g = self.dp(3.0);
            p.round_rect_outline(Rect { x: r.x - g, y: r.y - g, w: r.w + 2 * g, h: r.h + 2 * g }, radius + g as f32, line * 2.0, th.outline);
        }
        // the error over the top edge while its row is scrolled away: a click far down never fails without a word
        let bar = self.error_bar_h();
        if let Some(e) = self.error.as_deref().filter(|_| bar > 0) {
            p.fill(Rect { x: 0, y: 0, w: p.w, h: bar }, th.panel);
            let edge = (line * 2.0).round() as i32;
            p.fill(Rect { x: 0, y: bar - edge, w: p.w, h: edge }, th.error);
            let pad = self.dp(24.0);
            p.text(&f.small, th.error, e, Rect { x: pad, y: 0, w: p.w - 2 * pad, h: bar - edge }, left);
        }
        // more than fits: a thin bar on the right shows where the view is (the wheel and the arrows scroll)
        let page = self.layout.height;
        if page > p.h && p.h > 0 {
            // it starts under the hawk, not on it
            let first = head_h.max(0) + self.dp(4.0);
            let track = p.h - first - self.dp(4.0);
            let h = (track as i64 * p.h as i64 / page as i64) as i32;
            let y = first + (track - h) * self.scroll / (page - p.h).max(1);
            let c = if th.bold() && !th.dark { 0x8A_65_08 } else { th.scroll_thumb };
            p.round_rect(Rect { x: p.w - self.dp(6.0), y, w: self.dp(3.0), h }, self.dp(1.5) as f32, c);
        }
    }

    /// What the look draws behind the top of the page: the sign (Calm), the yellow band (Classic) or the hawk alone
    /// (Bold). It scrolls with the page. Returns where it ends (0 or less: scrolled away, or nothing to keep clear of).
    fn draw_page_head(&self, p: &Canvas, look: Look, dark: bool) -> i32 {
        let button = self.layout.rect(Ctl::AddAccount).map_or(0, |r| r.y);
        let hawk = |h: i32, c: u32| {
            if let Some(m) = hawk::mask(Art::Settings, self.ctx.scale) {
                p.mask(&m, p.w - m.w, -self.scroll, c, Rect { x: 0, y: 0, w: p.w, h });
            }
        };
        match look {
            Look::Calm => {
                // smaller when the button stands higher (no line under the title)
                let room = button + self.scroll - self.dp(8.0);
                let s = self.dp(44.0).min(room - self.dp(8.0));
                let r = Rect { x: p.w - self.dp(24.0) - s, y: (room - s) / 2 + self.dp(2.0) - self.scroll, w: s, h: s };
                p.round_rect(r, s as f32 * 0.25, YELLOW);
                if let Some(m) = hawk::mask(Art::Sign, s as f32 / Art::Sign.size().0) {
                    p.mask(&m, r.x, r.y, INK, r);
                }
                0
            }
            Look::Classic => {
                let h = button - self.dp(3.0);
                p.fill(Rect { x: 0, y: 0, w: p.w, h }, YELLOW);
                hawk(h, INK);
                h
            }
            Look::Bold => {
                let end = self.dp(Art::Settings.size().1) - self.scroll;
                hawk(end, if dark { YELLOW } else { INK });
                self.layout.cards().first().map_or(end, |c| c.y.min(end))
            }
        }
    }

    /// The picture of a look: the main window in small, in the light or dark colours used now, and its name.
    fn draw_look(&self, p: &Canvas, r: Rect, look: Look, th: &Theme) {
        let f = &self.fonts;
        let on = th.look == look;
        let s = self.ctx.scale;
        let radius = self.dp(6.0) as f32;
        p.round_rect(r, radius, th.panel);
        let name_h = self.dp(26.0);
        let name = Rect { x: r.x, y: r.y + r.h - name_h, w: r.w, h: name_h };
        if on {
            p.round_rect(name, radius, th.fill);
            p.fill(Rect { h: name_h / 2, ..name }, th.fill);
        }
        let key = match look {
            Look::Calm => Key::SetLookCalm,
            Look::Classic => Key::SetLookClassic,
            Look::Bold => Key::SetLookBold,
        };
        let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        p.text(if on { &f.bold } else { &f.text }, if on { th.on_fill } else { th.text }, i18n::tr(key), name, flags);
        // the small window
        let t = Theme::new(th.dark, look);
        let side = t.side();
        let at = |x: f32, y: f32, w: f32, h: f32| {
            let d = |v: f32| (v * s).round() as i32;
            Rect { x: r.x + d(x), y: r.y + d(y), w: d(x + w) - d(x), h: (d(y + h) - d(y)).max(1) }
        };
        let (w, h, lw) = (USAGE_W, model::LOOK_DP - 26.0, 62.0);
        p.fill(at(1.0, 6.0, w - 2.0, h - 6.0), t.background);
        p.round_rect(at(1.0, 1.0, w - 2.0, 14.0), radius - s, t.background);
        p.fill(at(1.0, 6.0, lw, h - 6.0), side.panel);
        p.round_rect(at(1.0, 1.0, lw, 14.0), radius - s, side.panel);
        p.fill(at(lw - 6.0, 1.0, 7.0, 14.0), side.panel);
        let bar = |x: f32, y: f32, w: f32, h: f32, c: u32| p.round_rect(at(x, y, w, h), h * s / 2.0, c);
        let art = |a: Art, k: f32, right: f32, c: u32, clip: Rect| {
            if let Some(m) = hawk::mask(a, k * s) {
                p.mask(&m, r.x + self.dp(right) - m.w, r.y + self.dp(1.0), c, clip);
            }
        };
        match look {
            Look::Calm => {
                p.round_rect(at(6.0, 6.0, 8.0, 8.0), 2.0 * s, YELLOW);
                bar(17.0, 9.0, 24.0, 3.0, t.text);
                for (k, (share, c)) in [(0.45, t.bar), (0.85, t.warn)].into_iter().enumerate() {
                    let y = 21.0 + 34.0 * k as f32;
                    bar(6.0, y + 2.0, 20.0, 3.0, t.text);
                    p.text_mid(
                        &f.tiny,
                        if k == 0 { t.text } else { t.warn },
                        if k == 0 { "41%" } else { "88%" },
                        r.x + self.dp(lw - 5.0),
                        r.y + self.dp(y + 3.5),
                        true,
                    );
                    bar(6.0, y + 9.0, 51.0, 2.0, t.track);
                    bar(6.0, y + 9.0, 51.0 * share, 2.0, c);
                    bar(6.0, y + 16.0, 42.0, 2.0, t.dot);
                    bar(6.0, y + 22.0, 34.0, 2.0, t.dot);
                }
            }
            Look::Classic => {
                p.round_rect(at(1.0, 1.0, lw, 14.0), radius - s, YELLOW);
                p.fill(at(8.0, 1.0, lw - 7.0, 14.0), YELLOW);
                p.fill(at(1.0, 8.0, lw, 7.0), YELLOW);
                art(Art::Classic, 0.235, lw + 1.0, INK, at(1.0, 1.0, lw, 14.0));
            }
            Look::Bold => {
                bar(6.0, 9.0, 24.0, 3.0, side.number);
                let c = t.card(false);
                p.round_rect(at(3.0, 51.0, lw - 5.0, 37.0), 3.0 * s, c.background);
                let head = at(lw + 1.0, 1.0, w - lw - 2.0, 18.0);
                p.round_rect(head, radius - s, side.panel);
                p.fill(Rect { w: head.w / 2, ..head }, side.panel);
                p.fill(Rect { y: head.y + head.h / 2, h: head.h - head.h / 2, ..head }, side.panel);
                art(Art::Bold, 0.2, w - 1.0, if t.dark { YELLOW } else { INK }, head);
            }
        }
        if look != Look::Calm {
            for (k, share) in [0.45, 0.85].into_iter().enumerate() {
                let y = 18.0 + 35.0 * k as f32;
                let card = (look == Look::Bold && k == 1).then(|| t.card(false));
                let c = match card {
                    Some(c) => c.text,
                    None if k == 1 => t.warn,
                    None => side.number,
                };
                p.text_mid(&f.number, c, if k == 0 { "41" } else { "88" }, r.x + self.dp(6.0), r.y + self.dp(y + 10.0), false);
                bar(29.0, y + 6.0, 24.0, 2.5, card.map_or(side.text, |c| c.text));
                bar(29.0, y + 11.0, 18.0, 2.0, card.map_or(side.dot, |c| c.text));
                bar(6.0, y + 19.0, 51.0, 3.0, card.map_or(side.track, |c| c.track));
                bar(6.0, y + 19.0, 51.0 * share, 3.0, card.map_or(if k == 1 { t.warn } else { side.bar }, |c| c.text));
                bar(6.0, y + 26.0, 42.0, 2.0, card.map_or(side.dot, |c| c.text));
            }
        }
        // the steps on the right
        bar(lw + 8.0, 9.0, 40.0, 3.0, if look == Look::Bold { side.text } else { t.text });
        for k in 0..6 {
            let y = 26.0 + 10.0 * k as f32;
            bar(lw + 8.0, y, 5.0, 3.0, t.accent);
            bar(lw + 17.0, y, [52.0, 40.0, 60.0, 34.0, 55.0, 46.0][k], 2.5, t.dot);
        }
        p.round_rect_outline(r, radius, if on { 2.0 * s } else { s.max(1.0) }, if on { th.outline } else { th.line });
    }
}

/// Logical width of the picture of a look.
const USAGE_W: f32 = model::USAGE_CHOICE_DP;

/// 12.5 as "12.5", 50 as "50".
fn fmt_budget(b: f64) -> String {
    if b.fract() == 0.0 {
        format!("{b:.0}")
    } else {
        format!("{b}")
    }
}

#[repr(C)]
struct BrowseInfoW {
    owner: HWND,
    root: *const c_void,
    display_name: *mut u16,
    title: *const u16,
    flags: u32,
    callback: usize,
    param: LPARAM,
    image: i32,
}

#[link(name = "shell32")]
extern "system" {
    fn SHBrowseForFolderW(bi: *const BrowseInfoW) -> *mut c_void;
    fn SHGetPathFromIDListW(pidl: *const c_void, path: *mut u16) -> BOOL;
}

#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(p: *mut c_void);
}

/// The Windows folder picker; None when cancelled.
unsafe fn browse_folder(owner: HWND) -> Option<PathBuf> {
    if !crate::ffi::may_show("the folder picker") {
        return None;
    }
    let mut name = [0u16; 260];
    let title = ws(i18n::tr(Key::SetAccounts));
    let bi =
        BrowseInfoW { owner, root: null(), display_name: name.as_mut_ptr(), title: title.as_ptr(), flags: 0x0001 | 0x0040, callback: 0, param: 0, image: 0 };
    let _com = startup::ComThread::new();
    let pidl = SHBrowseForFolderW(&bi);
    if pidl.is_null() {
        return None;
    }
    let mut path = [0u16; 1024];
    let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr()) != 0;
    CoTaskMemFree(pidl);
    let s = String::from_utf16_lossy(&path[..path.iter().position(|c| *c == 0).unwrap_or(0)]);
    (ok && !s.is_empty()).then(|| PathBuf::from(s))
}

/// The settings of the demo as they are in memory now (None: config.json is the truth).
fn demo_config() -> Option<Config> {
    with_win(|w| w.demo_text.is_some().then(|| w.config.clone())).flatten()
}

/// The main window took over another look, or Windows went light or dark: this window follows with its next drawing.
pub fn theme_changed() {
    let Some((h, th)) = with_win(|w| (w.hwnd, w.theme())) else { return };
    if h != 0 {
        crate::window::window_frame(h, &th);
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

/// A look was chosen in the tray menu while this window is open.
pub fn look_chosen(look: Look) {
    with_win(|w| {
        if let Some(t) = &mut w.demo_text {
            if let Ok(n) = config_write::edit_text(t, &ConfigEdit::Look(look)) {
                *t = n;
            }
            w.config.look = look;
        }
    });
    if let Some(h) = hwnd() {
        unsafe { refresh_if_changed(h) };
        theme_changed();
    }
}

unsafe fn run_action(h: HWND, a: Action) {
    match a {
        Action::None => {}
        Action::Redraw => {}
        Action::Close => {
            DestroyWindow(h);
            return;
        }
        Action::StartDrag => {
            SetCapture(h);
        }
        Action::EditThenDrag(edits, dir, y) => {
            run_action(h, Action::Edit(edits));
            if with_win(|w| w.press_grip_of(&dir, y)) == Some(true) {
                SetCapture(h);
            }
        }
        Action::EditThenFocus(edits, c, dir) => {
            run_action(h, Action::Edit(edits));
            with_win(|w| w.go_to_row_of(c, dir.as_deref()));
        }
        Action::Edit(edits) => {
            with_win(|w| w.save(&edits));
            let look = with_win(|w| w.saved_a_look(&edits)) == Some(true);
            crate::window::config_saved(demo_config(), look);
            // the main window has read the file now: the rows follow its order (Reset to automatic)
            with_win(|w| w.sort_rows());
        }
        Action::Remove(edits, name) => {
            let (text, cap) = (ws(&i18n::trf(Key::SetRemoveAsk, &[&name])), ws(i18n::tr(Key::MenuSettings)));
            if crate::ffi::may_show(&name) && MessageBoxW(h, text.as_ptr(), cap.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES {
                with_win(|w| w.save(&edits));
                crate::window::config_saved(demo_config(), false);
            }
        }
        Action::Browse => {
            if let Some(p) = browse_folder(h) {
                with_win(|w| w.save(&[ConfigEdit::AddAccount(p)]));
                crate::window::config_saved(demo_config(), false);
            }
        }
        Action::Hooks(dir, name) => {
            let data = with_win(|w| w.ctx.data.clone()).flatten();
            crate::window::toggle_folder(h, &dir, &name, data);
            with_win(|w| w.reload());
        }
        Action::Startup(on) => {
            let r = match (startup::startup_dir(), std::env::current_exe()) {
                (Some(d), Ok(exe)) if on => startup::enable_in(&d, &exe),
                (Some(d), _) if !on => startup::disable_in(&d),
                _ => Err("no Startup folder".into()),
            };
            with_win(|w| {
                w.error = r.err();
                w.reload();
            });
        }
        Action::CreateAccount(name) => {
            // the new account's order comes from config.json as it is now, not from an older copy
            with_win(|w| w.reload_if_changed());
            let got = with_win(|w| (w.ctx.home.clone(), w.ctx.path.clone(), w.config.clone(), w.demo_text.is_some()));
            if let Some((home, path, config, false)) = got {
                let r = match (home, path) {
                    (Some(home), Some(path)) => {
                        crate::launch::add_account_in(&home, &path, &config, &name, &mut |d| crate::launch::open_claude(Some(d), &home))
                            .map_err(|e| e.message_in(i18n::lang()))
                    }
                    _ => Err(format!("{} {}", i18n::tr(Key::SetNoFile), i18n::tr(Key::NothingSaved))),
                };
                match r {
                    Ok(_) => {
                        with_win(|w| {
                            w.close_add();
                            w.error = None;
                            w.reload();
                        });
                        crate::window::config_saved(demo_config(), false);
                        with_win(|w| w.sort_rows());
                    }
                    Err(e) => {
                        with_win(|w| w.add_error = Some(e));
                    }
                }
            }
        }
        Action::OpenClaude(dir) => {
            let home = with_win(|w| w.ctx.home.clone()).flatten();
            if let Some(home) = home {
                if let Err(e) = crate::launch::open_claude(crate::launch::account_arg(&dir, Some(&home)), &home) {
                    with_win(|w| w.error = Some(e.message()));
                }
            }
        }
        Action::OpenConfig => {
            if let Some(p) = with_win(|w| w.ctx.path.clone()).flatten().filter(|p| p.is_file()) {
                let (op, t) = (ws("open"), ws(&p.to_string_lossy()));
                if crate::ffi::may_show("config.json") {
                    ShellExecuteW(0, op.as_ptr(), t.as_ptr(), null(), null(), SW_SHOWNORMAL);
                }
            }
        }
    }
    let size = client_size(h);
    with_win(|w| w.relayout(size.0, size.1));
    InvalidateRect(h, null(), 0);
}

unsafe fn client_size(h: HWND) -> (i32, i32) {
    let mut rc = RECT::default();
    GetClientRect(h, &mut rc);
    (rc.right - rc.left, rc.bottom - rc.top)
}

/// Sets the outer size so the client area is the logical size at the scale.
unsafe fn fit(h: HWND, scale: f32, x: i32, y: i32) {
    let (mut wr, mut cr) = (RECT::default(), RECT::default());
    GetWindowRect(h, &mut wr);
    GetClientRect(h, &mut cr);
    let extra_w = (wr.right - wr.left) - (cr.right - cr.left);
    let extra_h = (wr.bottom - wr.top) - (cr.bottom - cr.top);
    let w = (model::WIDTH_DP * scale).round() as i32 + extra_w;
    let hh = (model::HEIGHT_DP * scale).round() as i32 + extra_h;
    SetWindowPos(h, 0, x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
}

fn paint_into(h: HWND, dc: HDC) {
    let (w, hh) = unsafe { client_size(h) };
    with_win(|win| {
        let th = win.theme();
        if win.canvas.as_ref().is_none_or(|c| c.w != w.max(1) || c.h != hh.max(1)) {
            win.canvas = None;
            win.canvas = Canvas::new(w, hh);
            win.relayout(w, hh);
        }
        if let Some(c) = win.canvas.take() {
            win.draw(&c, &th);
            unsafe { BitBlt(dc, 0, 0, w, hh, c.dc, 0, 0, SRCCOPY) };
            win.canvas = Some(c);
        }
    });
}

/// config.json changed outside since the rows were built: a running drag ends (capture, timers) and the rows are
/// read again.
unsafe fn refresh_if_changed(h: HWND) {
    if with_win(|w| w.reload_if_changed()) == Some(true) {
        KillTimer(h, TIMER_AUTOSCROLL);
        KillTimer(h, TIMER_SHIFT);
        if GetCapture() == h {
            ReleaseCapture();
        }
        InvalidateRect(h, null(), 0);
    }
}

/// Opens the settings window, or brings the open one to the front.
pub fn open(ctx: Context) {
    if !crate::ffi::may_show("the settings") {
        return;
    }
    unsafe {
        if let Some(h) = hwnd() {
            refresh_if_changed(h);
            ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
            SetForegroundWindow(h);
            return;
        }
        let inst = GetModuleHandleW(null());
        let class = ws(CLASS);
        // the window class is registered once, so its two icons are made once
        static ICONS: std::sync::OnceLock<(HICON, HICON)> = std::sync::OnceLock::new();
        let icon = |metric: i32| draw::icon_from_ico(draw::ICON_BYTES, GetSystemMetrics(metric).max(16));
        let (large, small) = *ICONS.get_or_init(|| (icon(SM_CXICON), icon(SM_CXSMICON)));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: inst,
            hIcon: large,
            hCursor: LoadCursorW(0, IDC_ARROW as *const u16),
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: small,
        };
        RegisterClassExW(&wc);
        let title = ws(&format!("TrayHawk: {}", i18n::tr(Key::MenuSettings)));
        let s = ctx.scale;
        let h = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_SETTINGS,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (model::WIDTH_DP * s) as i32,
            (model::HEIGHT_DP * s) as i32,
            ctx.owner,
            0,
            inst,
            null_mut(),
        );
        if h == 0 {
            return;
        }
        let scale = crate::window::scale_of(h);
        let win = Win::new(h, Context { scale, ..ctx });
        let th = win.theme();
        WIN.with(|w| *w.borrow_mut() = Some(win));
        crate::window::window_frame(h, &th);
        let mut wr = RECT::default();
        GetWindowRect(h, &mut wr);
        if crate::window::snapshot_off_screen() {
            fit(h, scale, wr.left.min(-12_000), wr.top);
            ShowWindow(h, SW_SHOWNOACTIVATE);
            return;
        }
        fit(h, scale, wr.left, wr.top);
        ShowWindow(h, SW_SHOW);
        SetForegroundWindow(h);
    }
}

unsafe extern "system" fn proc_(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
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
        WM_ACTIVATE => {
            // back from editing config.json by hand: the list shows the file as it is now
            if wp & 0xFFFF != 0 {
                refresh_if_changed(h);
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let a = with_win(|w| w.click(x, y)).unwrap_or(Action::None);
            run_action(h, a);
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let ch = client_size(h).1;
            let mut frames = false;
            let (redraw, scroll, track) = with_win(|w| {
                let track = !w.tracking_mouse;
                w.tracking_mouse = true;
                if w.drag.is_some() {
                    let active = w.drag_move(y);
                    frames = w.retarget_shifts(client_animations());
                    let edge = model::autoscroll(y, ch, w.dp(32.0), w.dp(12.0)) != 0;
                    (active, active && edge, track)
                } else {
                    let g = match w.hit(x, y) {
                        Some(Ctl::AccGrip(i)) => Some(i),
                        _ => None,
                    };
                    let changed = g != w.hover_grip;
                    w.hover_grip = g;
                    (changed, false, track)
                }
            })
            .unwrap_or((false, false, false));
            if track {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                TrackMouseEvent(&mut t);
            }
            if scroll {
                SetTimer(h, TIMER_AUTOSCROLL, AUTOSCROLL_MS, null());
            }
            if frames {
                SetTimer(h, TIMER_SHIFT, SHIFT_FRAME_MS, null());
            }
            if redraw {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_TIMER if wp == TIMER_SHIFT => {
            InvalidateRect(h, null(), 0);
            if with_win(|w| w.shift_anim.as_ref().is_some_and(|a| !a.done())) != Some(true) {
                KillTimer(h, TIMER_SHIFT);
            }
            0
        }
        WM_MOUSELEAVE => {
            if with_win(|w| {
                w.tracking_mouse = false;
                w.hover_grip.take().is_some()
            }) == Some(true)
            {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_TIMER if wp == TIMER_AUTOSCROLL => {
            let (cw, ch) = client_size(h);
            let mut frames = false;
            let moved = with_win(|w| {
                let Some(d) = w.drag.filter(|d| d.active) else { return false };
                let step = model::autoscroll(d.y, ch, w.dp(32.0), w.dp(12.0));
                let before = w.scroll;
                w.scroll += step;
                w.relayout(cw, ch);
                frames = w.retarget_shifts(client_animations());
                step != 0 && w.scroll != before
            });
            if frames {
                SetTimer(h, TIMER_SHIFT, SHIFT_FRAME_MS, null());
            }
            if moved == Some(true) {
                InvalidateRect(h, null(), 0);
            } else {
                KillTimer(h, TIMER_AUTOSCROLL);
            }
            0
        }
        WM_LBUTTONUP => {
            let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
            KillTimer(h, TIMER_AUTOSCROLL);
            KillTimer(h, TIMER_SHIFT);
            // the drag is taken first, so the WM_CAPTURECHANGED of ReleaseCapture finds nothing to cancel
            let a = with_win(|w| w.drag_end(y)).unwrap_or(Action::None);
            if GetCapture() == h {
                ReleaseCapture();
            }
            run_action(h, a);
            0
        }
        WM_CAPTURECHANGED => {
            // another window took the mouse (Alt+Tab, a dialog): the drag ends without saving
            KillTimer(h, TIMER_AUTOSCROLL);
            KillTimer(h, TIMER_SHIFT);
            if with_win(|w| w.drag_cancel()) == Some(true) {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_SETCURSOR if lp & 0xFFFF == HTCLIENT => {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            ScreenToClient(h, &mut pt);
            let grip = with_win(|w| w.drag.is_some() || matches!(w.hit(pt.x, pt.y), Some(Ctl::AccGrip(_)))) == Some(true);
            SetCursor(LoadCursorW(0, if grip { IDC_SIZENS } else { IDC_ARROW } as *const u16));
            1
        }
        WM_SYSKEYDOWN if wp == VK_UP || wp == VK_DOWN => match with_win(|w| w.alt_move(wp == VK_UP)).flatten() {
            Some(a) => {
                run_action(h, a);
                0
            }
            None => DefWindowProcW(h, msg, wp, lp),
        },
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
            let (cw, ch) = client_size(h);
            with_win(|w| {
                w.scroll -= delta * w.dp(48.0) / 120;
                w.relayout(cw, ch);
            });
            InvalidateRect(h, null(), 0);
            0
        }
        WM_KEYDOWN => {
            let a = with_win(|w| if wp == VK_TAB { w.tab(key_down(VK_SHIFT)) } else { w.key(wp, key_down(VK_CONTROL)) }).unwrap_or(Action::None);
            if with_win(|w| w.drag.is_none()) == Some(true) && GetCapture() == h {
                // Esc ended the drag
                KillTimer(h, TIMER_AUTOSCROLL);
                KillTimer(h, TIMER_SHIFT);
                ReleaseCapture();
            }
            run_action(h, a);
            0
        }
        WM_CHAR => {
            if with_win(|w| w.char(wp as u16)) == Some(true) {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        WM_DPICHANGED => {
            let scale = (wp & 0xFFFF) as f32 / 96.0;
            with_win(|w| {
                w.ctx.scale = scale;
                w.fonts = Fonts::new(scale);
                w.canvas = None;
            });
            let rc = lp as *const RECT;
            fit(h, scale, (*rc).left, (*rc).top);
            InvalidateRect(h, null(), 0);
            0
        }
        WM_SETTINGCHANGE => {
            theme_changed();
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_CLOSE => {
            DestroyWindow(h);
            0
        }
        WM_DESTROY => {
            WIN.with(|w| w.borrow_mut().take());
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Test snapshot (--snapshot-settings-drag from,slot): card `from` lifted by its handle with the mouse over `slot`.
pub fn snapshot_drag(from: usize, slot: usize) {
    with_win(|w| {
        let (cw, ch) = unsafe { client_size(w.hwnd) };
        w.relayout(cw, ch);
        let cards = w.layout.cards();
        let Some(c) = cards.get(from).copied() else { return };
        // the mouse holds the card just over the place that opened for it (a little further in the direction it moves),
        // still over the same slot; else the middle between the cards of that slot
        let (_, place) = model::drag_shifts(&cards, from, slot, w.layout.card_gap);
        let lift = w.layout.card_gap * 3 / 4;
        let y = place.y + c.h / 2 + if place.y < c.y { -lift } else { lift };
        let y = if model::drop_slot(&cards, y) == slot { y } else { model::line_y(&cards, slot, w.layout.card_gap) };
        w.selected = w.rows.get(from).map(|r| r.dir.clone());
        w.drag = Some(model::Drag { row: from, press_y: c.y + c.h / 2 + w.scroll, y, active: true });
    });
    if let Some(h) = hwnd() {
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

/// Test snapshot (--snapshot-add-account text): the Add account panel open with `text` typed in its field.
/// Test snapshot (--snapshot-settings with --snapshot-scroll): the page scrolled to `percent` of its scroll range.
pub fn snapshot_scroll(percent: i32) {
    with_win(|w| {
        let (cw, ch) = unsafe { client_size(w.hwnd) };
        w.relayout(cw, ch);
        let max = w.layout.height - ch;
        w.scroll = (max.max(0) as i64 * percent.clamp(0, 100) as i64 / 100) as i32;
        w.relayout(cw, ch);
    });
    if let Some(h) = hwnd() {
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

pub fn snapshot_add_account(text: &str) {
    with_win(|w| {
        w.open_add();
        w.edit.insert(text);
        let (cw, ch) = unsafe { client_size(w.hwnd) };
        w.relayout(cw, ch);
    });
    if let Some(h) = hwnd() {
        unsafe { InvalidateRect(h, null(), 0) };
    }
}

/// Closes the window (the main window quits).
pub fn close() {
    if let Some(h) = hwnd() {
        unsafe { DestroyWindow(h) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browse_info_size() {
        assert_eq!(std::mem::size_of::<BrowseInfoW>(), if cfg!(target_pointer_width = "64") { 64 } else { 32 });
    }

    fn click(w: &mut Win, c: Ctl) -> Action {
        let r = w.layout.rect(c).unwrap_or_else(|| panic!("{c:?}"));
        w.click(r.x + r.w / 2, r.y + r.h / 2)
    }

    /// Runs what the window would run for an action that only saves.
    fn run(w: &mut Win, a: Action) {
        match a {
            Action::Edit(e) | Action::Remove(e, _) => w.save(&e),
            Action::EditThenDrag(e, dir, y) => {
                w.save(&e);
                w.press_grip_of(&dir, y);
            }
            _ => {}
        }
        w.relayout((model::WIDTH_DP * w.ctx.scale) as i32, 2000);
    }

    fn typed(w: &mut Win, s: &str) {
        for u in s.encode_utf16() {
            w.char(u);
        }
    }

    #[test]
    fn settings_window_click_type_save() {
        let dir = std::env::temp_dir().join("trayhawk").join(format!("sw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let acc = dir.join(".claude-work");
        std::fs::create_dir_all(&acc).unwrap();
        let path = dir.join("TrayHawk").join("config.json");
        let ctx = Context {
            owner: 0,
            path: Some(path.clone()),
            demo: None,
            data: None,
            shown: Vec::new(),
            theme: Theme::new(false, Look::Calm),
            scale: 1.5,
            home: None,
        };
        let mut w = Win::new(0, ctx);
        w.relayout(1080, 2000);
        assert!(w.rows.is_empty() && !path.exists());
        // a folder pasted into the field and Enter
        let _ = click(&mut w, Ctl::AddPath);
        typed(&mut w, &format!("\"{}\"", acc.display()));
        let a = w.key(VK_RETURN, false);
        run(&mut w, a);
        assert_eq!(w.rows.len(), 1, "{:?}", w.error);
        // a file is not a folder: an error, nothing added
        std::fs::write(dir.join("f.txt"), "x").unwrap();
        let _ = click(&mut w, Ctl::AddPath);
        typed(&mut w, &dir.join("f.txt").to_string_lossy());
        let a = w.key(VK_RETURN, false);
        run(&mut w, a);
        assert!(w.error.is_some() && w.rows.len() == 1);
        let _ = w.key(VK_ESCAPE, false);
        // name: typed, saved by a click elsewhere
        let _ = click(&mut w, Ctl::AccName(0));
        typed(&mut w, "Work");
        let a = click(&mut w, Ctl::Lang(LangSetting::Sk));
        run(&mut w, a);
        assert_eq!(w.rows[0].name.as_deref(), Some("Work"));
        // API with a budget; a wrong budget keeps the field open and saves nothing
        let a = click(&mut w, Ctl::AccKind(0, AccountKind::Api));
        run(&mut w, a);
        let _ = click(&mut w, Ctl::AccBudget(0));
        typed(&mut w, "abc");
        let a = w.key(VK_RETURN, false);
        run(&mut w, a);
        assert!(w.focus.is_some() && w.rows[0].budget.is_none());
        for _ in 0..3 {
            w.edit.key(EditKey::Back);
        }
        typed(&mut w, "12,5");
        let a = w.key(VK_RETURN, false);
        run(&mut w, a);
        assert_eq!(w.rows[0].budget, Some(12.5));
        // language, appearance, a notification, watch
        for c in [Ctl::Lang(LangSetting::Sk), Ctl::Theme(ThemeSetting::Dark), Ctl::Notify(1), Ctl::AccWatch(0)] {
            let a = click(&mut w, c);
            run(&mut w, a);
        }
        let (c, err) = config::load(&path);
        assert_eq!(err, None);
        assert_eq!((c.language, c.theme, c.notifications.started, c.accounts[0].watch), (LangSetting::Sk, ThemeSetting::Dark, false, false));
        assert_eq!((c.accounts[0].kind, c.accounts[0].monthly_budget_usd), (AccountKind::Api, Some(12.5)));
        assert!(path.with_file_name("config.json.bak").is_file());
        // remove hides the folder
        let a = click(&mut w, Ctl::AccRemove(0));
        assert!(matches!(a, Action::Remove(..)));
        run(&mut w, a);
        assert!(w.rows.is_empty());
        assert!(config::load(&path).0.accounts[0].hidden);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_choices_save_and_scroll_into_view() {
        let (dir, path, dirs, mut w) = three("usage");
        // c is an API account: it is no choice for the usage icon
        let a = click(&mut w, Ctl::AccKind(2, AccountKind::Api));
        run(&mut w, a);
        let names: Vec<String> = w.usage.iter().map(|c| c.label.clone()).collect();
        assert_eq!(names, vec![".claude-a".to_string(), ".claude-b".to_string()], "{:?}", w.error);
        assert_eq!(w.usage_choice(), Some(0), "nothing set: the highest week");
        // tray icon, whose week, header detail: saved into config.json, a second click on the same choice saves nothing
        for (c, check) in [(Ctl::TrayIcon(TrayIcon::Usage), 0), (Ctl::UsageAccount(2), 1), (Ctl::Detail(LimitsDetail::Full), 2)] {
            let a = click(&mut w, c);
            assert!(matches!(&a, Action::Edit(_)), "{c:?}");
            run(&mut w, a);
            assert!(matches!(click(&mut w, c), Action::None), "{c:?} again");
            let (cfg, err) = config::load(&path);
            assert_eq!(err, None);
            match check {
                0 => assert_eq!(cfg.tray_icon, TrayIcon::Usage),
                1 => assert_eq!(cfg.tray_usage_account.as_deref(), Some(".claude-b")),
                _ => assert_eq!(cfg.limits_detail, LimitsDetail::Full),
            }
        }
        assert_eq!(w.usage_choice(), Some(2));
        // back to the highest week and the logo: the keys go away again
        for c in [Ctl::UsageAccount(0), Ctl::TrayIcon(TrayIcon::Logo), Ctl::Detail(LimitsDetail::Compact)] {
            let a = click(&mut w, c);
            run(&mut w, a);
        }
        let (cfg, _) = config::load(&path);
        assert_eq!((cfg.tray_icon, cfg.tray_usage_account, cfg.limits_detail), (TrayIcon::Logo, None, LimitsDetail::Compact));
        // a name nobody has: no choice is shown as chosen
        w.config.tray_usage_account = Some("nobody".into());
        assert_eq!(w.usage_choice(), None);
        // at the window size of every scale the usage rows lie below the fold and scrolling brings all of them into view
        for scale in [1.0f32, 1.5, 2.0] {
            w.ctx.scale = scale;
            let (cw, ch) = ((model::WIDTH_DP * scale) as i32, (model::HEIGHT_DP * scale) as i32);
            w.scroll = 0;
            w.relayout(cw, ch);
            assert!(w.layout.height > ch, "scale {scale}: the page scrolls");
            assert!(w.layout.rect(Ctl::Detail(LimitsDetail::Full)).unwrap().y >= ch, "scale {scale}: below the fold at first");
            w.scroll = i32::MAX / 2;
            w.relayout(cw, ch);
            let page = model::layout_all(&[AccountKind::Subscription, AccountKind::Subscription, AccountKind::Api], 2, cw, scale, false, false, false);
            assert_eq!(w.scroll, page.height - ch, "scale {scale}: scrolled to the end, not past it");
            let wanted = [Ctl::TrayIcon(TrayIcon::Logo), Ctl::TrayIcon(TrayIcon::Usage), Ctl::UsageAccount(0), Ctl::UsageAccount(1), Ctl::UsageAccount(2)];
            for c in wanted.into_iter().chain([Ctl::Detail(LimitsDetail::Compact), Ctl::Detail(LimitsDetail::Full), Ctl::OpenConfig]) {
                let r = w.layout.rect(c).unwrap();
                assert!(r.y >= 0 && r.y + r.h <= ch && r.x >= 0 && r.x + r.w <= cw, "scale {scale}: {c:?} {r:?} in view");
                assert_eq!(w.layout.hit(r.x + r.w / 2, r.y + r.h / 2), Some(c), "scale {scale}");
            }
            assert!(w.layout.rect(Ctl::UsageAccount(3)).is_none());
        }
        // drawn in both languages without a panic (the texts are in i18n.rs)
        let canvas = Canvas::new(1080, 990).unwrap();
        for l in [crate::i18n::Lang::En, crate::i18n::Lang::Sk] {
            assert!(!crate::i18n::t(l, Key::SetUsageHighest).is_empty() && !crate::i18n::t(l, Key::SetTrayUsage).is_empty());
            w.draw(&canvas, &Theme::new(true, Look::Bold));
        }
        let _ = (dirs, std::fs::remove_dir_all(&dir));
    }

    /// A failed save far down the page: the error is on the screen, the page does not jump, nothing under the bar is
    /// clicked, and the next good save takes the bar away.
    #[test]
    fn a_failed_save_is_seen_on_a_scrolled_page() {
        let (dir, path, dirs, mut w) = three("error-bar");
        let (cw, ch) = ((model::WIDTH_DP * 1.5) as i32, (model::HEIGHT_DP * 1.5) as i32);
        w.scroll = i32::MAX / 2;
        w.relayout(cw, ch);
        let choice = w.layout.rect(Ctl::TrayIcon(TrayIcon::Usage)).unwrap();
        assert_eq!(w.error_bar_h(), 0);
        // config.json changes outside between the click and the save
        let Action::Edit(edits) = click(&mut w, Ctl::TrayIcon(TrayIcon::Usage)) else { panic!("a new choice saves") };
        config_write::apply(&path, &ConfigEdit::SetOrder(vec![dirs[2].clone(), dirs[0].clone(), dirs[1].clone()])).unwrap();
        w.save(&edits);
        w.relayout(cw, ch);
        assert_eq!(w.error.as_deref(), Some(i18n::tr(Key::SetChangedOutside)));
        let error_row = w.layout.labels.iter().find(|(_, l)| *l == Label::Error).unwrap().0;
        assert!(error_row.y < 0, "its own row is out of view");
        let bar = w.error_bar_h();
        assert_eq!(bar, w.dp(model::ERROR_BAR_DP));
        assert_eq!(w.layout.rect(Ctl::TrayIcon(TrayIcon::Usage)), Some(choice), "the choice stays under the mouse");
        assert!((0..cw).all(|x| w.hit(x, bar - 1).is_none()));
        // drawn: the line of the bar in the error colour, across the whole window
        let th = Theme::new(false, Look::Calm);
        let canvas = Canvas::new(cw, ch).unwrap();
        w.draw(&canvas, &th);
        // the same click again saves on the new file and the bar goes
        let Action::Edit(edits) = click(&mut w, Ctl::TrayIcon(TrayIcon::Usage)) else { panic!("still a new choice") };
        w.save(&edits);
        w.relayout(cw, ch);
        assert_eq!((w.error.as_deref(), w.error_bar_h()), (None, 0));
        assert_eq!(config::load(&path).0.tray_icon, TrayIcon::Usage);
        assert_eq!(w.layout.rect(Ctl::TrayIcon(TrayIcon::Usage)), Some(choice));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A settings window on a temporary config.json with accounts a, b, c (in this order in the file).
    fn three(name: &str) -> (PathBuf, PathBuf, Vec<PathBuf>, Win) {
        let dir = std::env::temp_dir().join("trayhawk").join(format!("sw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dirs: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| dir.join(format!(".claude-{n}"))).collect();
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let path = dir.join("TrayHawk").join("config.json");
        let adds: Vec<ConfigEdit> = dirs.iter().map(|d| ConfigEdit::AddAccount(d.clone())).collect();
        config_write::apply_all(&path, &adds).unwrap();
        let ctx = Context {
            owner: 0,
            path: Some(path.clone()),
            demo: None,
            data: None,
            shown: Vec::new(),
            theme: Theme::new(false, Look::Calm),
            scale: 1.5,
            home: None,
        };
        let mut w = Win::new(0, ctx);
        w.relayout(1080, 2000);
        (dir, path, dirs, w)
    }

    fn names(w: &Win) -> Vec<String> {
        w.rows.iter().map(|r| r.dir.file_name().unwrap().to_string_lossy().trim_start_matches(".claude-").to_string()).collect()
    }

    #[test]
    fn add_folder_refuses_relative_path() {
        let (dir, path, _, mut w) = three("relative");
        let before = std::fs::read(&path).unwrap();
        // "." is a folder for the process, but not a full path
        w.add_text = ".".into();
        assert!(matches!(w.add_path(), Action::Redraw));
        assert!(w.error.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before, "nothing is written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Presses the handle of row `i` and moves the mouse to client `y`.
    fn drag_to(w: &mut Win, i: usize, y: i32) {
        let g = w.layout.rect(Ctl::AccGrip(i)).unwrap();
        assert!(matches!(w.click(g.x + g.w / 2, g.y + g.h / 2), Action::StartDrag));
        assert!(w.drag_move(y), "past the threshold it is a drag");
    }

    #[test]
    fn drag_moves_and_saves() {
        let (dir, path, dirs, mut w) = three("drag");
        assert_eq!(names(&w), ["a", "b", "c"]);
        assert!(w.layout.rect(Ctl::ResetOrder).is_none(), "no Reset in the automatic order");
        // the third card over the top half of the first
        let top = w.layout.cards()[0].y;
        drag_to(&mut w, 2, top + 5);
        let a = w.drag_end(top + 5);
        assert!(matches!(&a, Action::Edit(e) if e.len() == 1));
        assert!(w.drag.is_none());
        run(&mut w, a);
        assert_eq!(names(&w), ["c", "a", "b"]);
        let c = config::load(&path).0;
        assert_eq!(c.account_order, AccountOrder::Manual);
        let order = |d: &PathBuf| c.accounts.iter().find(|x| &x.path == d).map(|x| x.order);
        assert_eq!((order(&dirs[2]), order(&dirs[0]), order(&dirs[1])), (Some(10), Some(20), Some(30)));
        assert!(path.with_file_name("config.json.bak").is_file());
        // the dragged card stays selected
        assert_eq!(w.selected_index(), Some(0));
        // dropped on its own place: nothing is saved
        let before = std::fs::read(&path).unwrap();
        let c1 = w.layout.cards()[1];
        drag_to(&mut w, 1, c1.y + c1.h / 2 + 20);
        assert!(matches!(w.drag_end(c1.y + c1.h / 2 + 20), Action::Redraw));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_outside_is_never_overwritten_by_the_old_list() {
        let (dir, path, dirs, mut w) = three("outside");
        assert_eq!(names(&w), ["a", "b", "c"]);
        // config.json edited by hand while the window is open
        config_write::apply(&path, &ConfigEdit::SetOrder(vec![dirs[2].clone(), dirs[0].clone(), dirs[1].clone()])).unwrap();
        let outside = std::fs::read(&path).unwrap();
        // the old list: card a dragged below the last card
        let last = *w.layout.cards().last().unwrap();
        let y = last.y + last.h + 10;
        drag_to(&mut w, 0, y);
        let Action::Edit(edits) = w.drag_end(y) else { panic!("a drag saves") };
        w.save(&edits);
        assert_eq!(std::fs::read(&path).unwrap(), outside, "nothing written over the change");
        assert_eq!(w.error.as_deref(), Some(i18n::tr(Key::SetChangedOutside)));
        assert_eq!(names(&w), ["c", "a", "b"], "the list was read again");
        // now the list is the file: the next drag saves
        let top = w.layout.cards()[0].y;
        drag_to(&mut w, 2, top + 5);
        let Action::Edit(edits) = w.drag_end(top + 5) else { panic!("a drag saves") };
        w.save(&edits);
        assert_eq!(w.error, None);
        assert_eq!(names(&w), ["b", "c", "a"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_handle_pressed_while_editing_saves_and_drags() {
        let (dir, path, dirs, mut w) = three("edit-grip");
        assert!(matches!(click(&mut w, Ctl::AccName(0)), Action::Redraw | Action::None));
        typed(&mut w, "Renamed");
        let a = click(&mut w, Ctl::AccGrip(1));
        assert!(matches!(&a, Action::EditThenDrag(_, d, _) if *d == dirs[1]));
        run(&mut w, a);
        assert_eq!(w.focus, None);
        assert!(config::load(&path).0.accounts.iter().any(|x| x.name.as_deref().is_some_and(|n| n.ends_with("Renamed"))));
        let d = w.drag.expect("the drag started with the first press");
        assert_eq!(w.rows[d.row].dir, dirs[1]);
        assert!(!d.active, "a press, not yet a drag");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reading_again_ends_a_drag() {
        let (dir, path, dirs, mut w) = three("reload-drag");
        let top = w.layout.cards()[0].y;
        drag_to(&mut w, 2, top + 5);
        w.reload();
        assert!(w.drag.is_none());
        // activation after a change outside: the drag ends and the rows are read again
        drag_to(&mut w, 2, top + 5);
        assert!(!w.reload_if_changed(), "nothing changed");
        assert!(w.drag.is_some());
        config_write::apply(&path, &ConfigEdit::SetOrder(vec![dirs[1].clone(), dirs[0].clone(), dirs[2].clone()])).unwrap();
        assert!(w.reload_if_changed());
        assert!(w.drag.is_none());
        assert_eq!(names(&w), ["b", "a", "c"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_escape_cancels() {
        let (dir, path, _, mut w) = three("esc");
        let before = std::fs::read(&path).unwrap();
        let top = w.layout.cards()[0].y;
        drag_to(&mut w, 2, top);
        // Esc ends the drag only; the window stays open
        assert!(matches!(w.key(VK_ESCAPE, false), Action::Redraw));
        assert!(w.drag.is_none());
        // the release after Esc does nothing
        assert!(matches!(w.drag_end(top), Action::None));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(names(&w), ["a", "b", "c"]);
        // a second Esc closes the window as before
        assert!(matches!(w.key(VK_ESCAPE, false), Action::Close));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_lost_cancels() {
        let (dir, path, _, mut w) = three("capture");
        let before = std::fs::read(&path).unwrap();
        drag_to(&mut w, 0, 5000);
        assert!(w.drag_cancel(), "WM_CAPTURECHANGED during a drag cancels it");
        assert!(!w.drag_cancel());
        assert!(matches!(w.drag_end(5000), Action::None));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alt_arrows_move_selected() {
        let (dir, path, _, mut w) = three("alt");
        // nothing selected: the key is not ours (Windows handles Alt+arrow)
        assert!(w.alt_move(true).is_none());
        // a press on the handle without moving is a click: it selects the row and saves nothing
        let g = w.layout.rect(Ctl::AccGrip(0)).unwrap();
        assert!(matches!(w.click(g.x + 4, g.y + 4), Action::StartDrag));
        assert!(!w.drag_move(g.y + 4 + model::drag_threshold(1.5) - 1));
        assert!(matches!(w.drag_end(g.y + 5), Action::Redraw));
        assert_eq!(w.selected_index(), Some(0));
        assert!(!path.with_file_name("config.json.bak").exists(), "nothing written yet");
        // Alt+Up on the first row: nothing to do, nothing written
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(w.alt_move(true), Some(Action::None)));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        // Alt+Down twice: a goes to the bottom, still selected
        for expected in [["b", "a", "c"], ["b", "c", "a"]] {
            let a = w.alt_move(false).unwrap();
            run(&mut w, a);
            assert_eq!(names(&w), expected);
        }
        assert_eq!(w.selected_index(), Some(2));
        assert!(matches!(w.alt_move(false), Some(Action::None)));
        assert_eq!(config::load(&path).0.account_order, AccountOrder::Manual);
        // Up and Down without Alt only change the selection
        let _ = w.key(VK_UP, false);
        assert_eq!(w.selected_index(), Some(1));
        // while a name is edited, Alt+arrow is not ours
        let _ = click(&mut w, Ctl::AccName(0));
        assert!(w.alt_move(true).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_to_automatic() {
        let (dir, path, dirs, mut w) = three("reset");
        let a = w.order_edit(&[1, 2, 0]);
        run(&mut w, a);
        assert_eq!(names(&w), ["b", "c", "a"]);
        // the button is there only with your own order; a click removes every order
        let a = click(&mut w, Ctl::ResetOrder);
        assert!(matches!(&a, Action::Edit(e) if e == &vec![ConfigEdit::ResetOrder]));
        run(&mut w, a);
        let c = config::load(&path).0;
        assert_eq!(c.account_order, AccountOrder::Auto);
        assert!(c.accounts.iter().all(|x| !x.order_set));
        assert_eq!(c.accounts.len(), dirs.len());
        assert!(w.layout.rect(Ctl::ResetOrder).is_none());
        // without the main window the rows follow config.json
        assert_eq!(names(&w), ["a", "b", "c"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rows_follow_display_order() {
        let (dir, path, dirs, _) = three("rows");
        // your own order written by hand: c first, a second, b without an order goes last
        let edits = vec![
            ConfigEdit::AccountField { path: dirs[2].clone(), field: "order", value: J::Num(-5.0) },
            ConfigEdit::AccountField { path: dirs[0].clone(), field: "order", value: J::Num(100.0) },
            ConfigEdit::Theme(ThemeSetting::Dark),
        ];
        config_write::apply_all(&path, &edits).unwrap();
        let text = std::fs::read_to_string(&path).unwrap().replacen('{', "{\"account_order\": \"manual\",", 1);
        std::fs::write(&path, text).unwrap();
        let ctx = Context {
            owner: 0,
            path: Some(path.clone()),
            demo: None,
            data: None,
            shown: Vec::new(),
            theme: Theme::new(false, Look::Calm),
            scale: 1.0,
            home: None,
        };
        let mut w = Win::new(0, ctx);
        assert_eq!(names(&w), ["c", "a", "b"]);
        w.relayout(720, 660);
        assert!(w.layout.rect(Ctl::ResetOrder).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn budget_text() {
        assert_eq!(fmt_budget(50.0), "50");
        assert_eq!(fmt_budget(12.5), "12.5");
    }

    #[test]
    fn add_account_panel_checks_name_first() {
        let (dir, path, _dirs, mut w) = three("add");
        w.ctx.home = Some(dir.clone());
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(click(&mut w, Ctl::AddAccount), Action::Redraw));
        assert!(w.adding && w.focus == Some(Ctl::AddName));
        w.relayout(1080, 2000);
        // a bad name is refused before anything: no action, an error, no folder
        typed(&mut w, "-zly");
        assert!(matches!(w.key(VK_RETURN, false), Action::Redraw));
        assert_eq!(w.add_error.as_deref(), Some(i18n::tr(Key::AddBadName)));
        assert!(!dir.join(".claude--zly").exists());
        // a good name asks for the creation (done by run_action through launch::add_account_in)
        w.edit = LineEdit::default();
        typed(&mut w, "work");
        assert!(matches!(click(&mut w, Ctl::AddCreate), Action::CreateAccount(n) if n == "work"));
        assert_eq!(w.add_error, None);
        // a name whose folder is already an account is refused at once
        w.start_edit(Ctl::AddName);
        w.edit = LineEdit::default();
        typed(&mut w, "b");
        assert!(matches!(w.key(VK_RETURN, false), Action::Redraw));
        assert!(w.add_error.as_deref().is_some_and(|e| e.starts_with("%USERPROFILE%\\.claude-b ")), "{:?}", w.add_error);
        // Esc closes the panel, the next Esc the window
        w.start_edit(Ctl::AddName);
        assert!(matches!(w.key(VK_ESCAPE, false), Action::Redraw));
        assert!(!w.adding && w.focus.is_none());
        assert!(matches!(w.key(VK_ESCAPE, false), Action::Close));
        // Open Claude Code on a card asks for that account's folder
        w.relayout(1080, 2000);
        let first = w.rows[0].dir.clone();
        assert!(matches!(click(&mut w, Ctl::AccOpen(0)), Action::OpenClaude(d) if d == first));
        assert_eq!(std::fs::read(&path).unwrap(), before, "nothing saved by the panel itself");
        // in the demo Add account and Open Claude Code do nothing
        w.demo_text = Some(String::new());
        assert!(matches!(click(&mut w, Ctl::AccOpen(0)), Action::None));
        assert!(matches!(click(&mut w, Ctl::AddAccount), Action::None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn looks_by_mouse_and_keyboard() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-set-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("config.json");
        std::fs::write(&path, "{\"accounts\": [{\"path\": \"C:\\\\a\"}], \"theme\": \"light\"}").unwrap();
        let ctx = Context {
            owner: 0,
            path: Some(path.clone()),
            demo: None,
            data: None,
            shown: Vec::new(),
            theme: Theme::new(false, Look::Calm),
            scale: 1.0,
            home: None,
        };
        let mut w = Win::new(0, ctx);
        w.relayout(720, 660);
        let saved = || config::load(&path).0.look;
        let a = click(&mut w, Ctl::Look(Look::Bold));
        run(&mut w, a);
        assert_eq!((saved(), w.theme().look), (Look::Bold, Look::Bold));
        assert!(matches!(click(&mut w, Ctl::Look(Look::Bold)), Action::None), "the look in use is not written again");
        // Tab goes through everything in reading order and comes round; the text fields are edited at once
        w.relayout(720, 660);
        let order = w.layout.tab_order();
        assert!(order.windows(2).all(|p| {
            let (a, b) = (w.layout.rect(p[0]).unwrap(), w.layout.rect(p[1]).unwrap());
            (a.y, a.x) < (b.y, b.x)
        }));
        for c in &order {
            let a = w.tab(false);
            assert!(matches!(a, Action::Redraw), "{c:?}");
            assert_eq!(w.focus.or(w.key_focus), Some(*c));
            w.relayout(720, 660);
            let r = w.layout.rect(*c).unwrap();
            assert!(r.y >= 0 && r.y + r.h <= 660, "{c:?} is scrolled into view: {r:?}");
        }
        w.tab(false);
        assert_eq!(w.key_focus, Some(order[0]), "round again");
        w.tab(true);
        assert_eq!(w.key_focus, order.last().copied());
        // on a look the arrows choose, Space and Enter press
        w.key_focus = Some(Ctl::Look(Look::Bold));
        for (vk, look) in [(VK_LEFT, Look::Classic), (VK_LEFT, Look::Calm), (VK_RIGHT, Look::Classic)] {
            let a = w.key(vk, false);
            run(&mut w, a);
            assert_eq!((saved(), w.key_focus), (look, Some(Ctl::Look(look))));
        }
        w.key_focus = Some(Ctl::Look(Look::Calm));
        assert!(matches!(w.key(VK_LEFT, false), Action::None), "nothing left of the first one");
        let a = w.key(VK_SPACE, false);
        run(&mut w, a);
        assert_eq!(saved(), Look::Calm);
        // Space on Add account opens its field, and the space itself is not typed there
        w.key_focus = Some(Ctl::AddAccount);
        w.key(VK_SPACE, false);
        assert!(!w.char(0x20) && w.focus == Some(Ctl::AddName) && w.edit.text.is_empty());
        w.key(0x41, false);
        assert!(w.char('a' as u16) && w.edit.text == "a");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The page in every look, mode and scale, at random scroll positions and with random focus; nothing panics and the
    /// drawing stays the same when it is drawn twice (nothing depends on what was there before).
    #[test]
    fn page_is_drawn_whole_in_all_six_and_all_scales() {
        for (k, scale) in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.5].into_iter().enumerate() {
            let shown = vec![(PathBuf::from("C:\\a"), "work".to_string()), (PathBuf::from("C:\\b"), "personal".to_string())];
            let ctx = Context {
                owner: 0,
                path: None,
                demo: (k % 2 == 0).then(Config::default),
                data: None,
                shown,
                theme: Theme::new(false, Look::Calm),
                scale,
                home: None,
            };
            let mut w = Win::new(0, ctx);
            w.error = None;
            let (pw, ph) = ((model::WIDTH_DP * scale) as i32, (model::HEIGHT_DP * scale) as i32);
            let (p, again) = (Canvas::new(pw, ph).unwrap(), Canvas::new(pw, ph).unwrap());
            for look in Look::ALL {
                for dark in [false, true] {
                    for scroll in [0, 40, 300, 100_000] {
                        w.scroll = scroll;
                        w.relayout(pw, ph);
                        w.key_focus = w.layout.tab_order().get(scroll as usize % 7).copied();
                        let th = Theme::new(dark, look);
                        // another test may switch the language between the two drawings: then once more
                        let same = (0..5).any(|_| {
                            w.draw(&p, &th);
                            again.fill(Rect { x: 0, y: 0, w: pw, h: ph }, 0xFF_00_FF);
                            w.draw(&again, &th);
                            p.pixels() == again.pixels()
                        });
                        assert!(same, "{look:?} dark {dark} at {scale}, scrolled {scroll}");
                        assert!(!again.pixels().contains(&0xFF_00_FF));
                        if let Some(d) = std::env::var_os("TRAYHAWK_PICTURES").filter(|_| scroll == 100_000 || scroll == 0) {
                            std::fs::create_dir_all(&d).unwrap();
                            let name = format!("page-{}-{}-{scale}-{}.bmp", look.name(), if dark { "dark" } else { "light" }, scroll.min(1));
                            draw::save_bmp(&PathBuf::from(d).join(name), &p.snapshot_pixels(), pw, ph).unwrap();
                        }
                    }
                }
            }
        }
    }

    /// Tab out of a changed name: the next control belongs to the same account, also when the save moved the rows.
    #[test]
    fn tab_after_a_changed_name_stays_with_the_account() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-set-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("config.json");
        std::fs::write(&path, "{\"accounts\": [{\"path\": \"C:\\\\a\"}]}").unwrap();
        // two folders were found but are not in the file: a changed one is added to it and moves up
        let shown = vec![(PathBuf::from("C:\\b"), "b".to_string()), (PathBuf::from("C:\\c"), "c".to_string())];
        let ctx = Context { owner: 0, path: Some(path.clone()), demo: None, data: None, shown, theme: Theme::new(false, Look::Calm), scale: 1.0, home: None };
        let mut w = Win::new(0, ctx);
        w.relayout(720, 660);
        assert_eq!(w.rows[2].dir, PathBuf::from("C:\\c"));
        w.go_to(Ctl::AccName(2));
        for u in "new".encode_utf16() {
            w.char(u);
        }
        let Action::EditThenFocus(edits, c, dir) = w.tab(false) else { panic!("the name is saved") };
        assert_eq!((c, dir.as_deref()), (Ctl::AccKind(2, AccountKind::Subscription), Some(std::path::Path::new("C:\\c"))));
        w.save(&edits);
        w.relayout(720, 660);
        w.go_to_row_of(c, dir.as_deref());
        assert_eq!(w.rows[1].dir, PathBuf::from("C:\\c"), "it moved up");
        assert_eq!(w.key_focus, Some(Ctl::AccKind(1, AccountKind::Subscription)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The rows change places while a name is being typed and while a control has the focus: both stay with their account.
    #[test]
    fn a_typed_name_stays_with_its_account_when_the_rows_move() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-set-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("config.json");
        let text = |order: [&str; 2]| format!("{{\"accounts\": [{{\"path\": \"C:\\\\{}\"}}, {{\"path\": \"C:\\\\{}\"}}]}}", order[0], order[1]);
        std::fs::write(&path, text(["a", "b"])).unwrap();
        let ctx = Context {
            owner: 0,
            path: Some(path.clone()),
            demo: None,
            data: None,
            shown: Vec::new(),
            theme: Theme::new(false, Look::Calm),
            scale: 1.0,
            home: None,
        };
        let mut w = Win::new(0, ctx);
        w.relayout(720, 660);
        w.start_edit(Ctl::AccName(0));
        w.key_focus = Some(Ctl::AccWatch(1));
        for u in "typed".encode_utf16() {
            w.char(u);
        }
        std::fs::write(&path, text(["b", "a"])).unwrap();
        assert!(w.reload_if_changed());
        assert_eq!((w.focus, w.key_focus), (Some(Ctl::AccName(1)), Some(Ctl::AccWatch(0))));
        assert_eq!(w.edit.text, "typed");
        let Action::Edit(edits) = w.commit() else { panic!("the name is saved") };
        assert!(matches!(&edits[..], [ConfigEdit::AccountField { path, field: "name", .. }] if path == std::path::Path::new("C:\\a")), "{edits:?}");
        // the account goes away: nothing is left to write to
        w.start_edit(Ctl::AccName(1));
        std::fs::write(&path, "{\"accounts\": [{\"path\": \"C:\\\\b\"}]}").unwrap();
        assert!(w.reload_if_changed());
        assert_eq!((w.focus, w.key_focus), (None, Some(Ctl::AccWatch(0))));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A look that could not be written is not taken over.
    #[test]
    fn a_look_counts_only_when_it_was_saved() {
        let d = std::env::temp_dir().join("trayhawk").join(format!("test-set-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("config.json");
        std::fs::write(&path, "{\"look\": \"classic\"}").unwrap();
        let ctx = Context {
            owner: 0,
            path: Some(path.clone()),
            demo: None,
            data: None,
            shown: Vec::new(),
            theme: Theme::new(false, Look::Calm),
            scale: 1.0,
            home: None,
        };
        let mut w = Win::new(0, ctx);
        let look = [ConfigEdit::Look(Look::Bold)];
        w.save(&look);
        assert!(w.saved_a_look(&look) && !w.saved_a_look(&[ConfigEdit::Theme(ThemeSetting::Dark)]));
        // changed outside in the meantime: the save is refused
        std::fs::write(&path, "{\"look\": \"calm\"}").unwrap();
        w.save(&look);
        assert!(!w.saved_a_look(&look) && w.config.look == Look::Calm);
        let _ = std::fs::remove_dir_all(&d);
    }
}
