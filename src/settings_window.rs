// The settings window (class TrayHawkSettings): drawn by TrayHawk itself like the main window (same fonts, colours,
// scale, light and dark). Opened by "Settings" in the tray menu and by Ctrl+, in the main window. Every change is saved
// at once into config.json through crate::config_write (one edit on the file as it is on disk); the main window reloads
// the file by its change time. In the demo the edits only change a copy in memory. Layout and hit testing are in
// crate::settings_model; this file only draws and handles messages.
use crate::config::{self, AccountKind, Config, LangSetting, ThemeSetting};
use crate::config_write::{self, ConfigEdit};
use crate::draw::{self, Canvas, Font, Rect, Theme};
use crate::ffi::*;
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
const WM_CLOSE: u32 = 0x0010;
const WS_SETTINGS: u32 = 0x00C0_0000 | 0x0008_0000 | 0x0002_0000; // caption, system menu, minimize box
const ICON_CHECK: &str = "\u{E73E}";
const ICON_REMOVE: &str = "\u{E711}";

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
    edit: LineEdit,
    add_text: String,
    high_surrogate: Option<u16>,
    scroll: i32,
    layout: Layout,
    fonts: Fonts,
    canvas: Option<Canvas>,
}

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
            edit: LineEdit::default(),
            add_text: String::new(),
            high_surrogate: None,
            scroll: 0,
            layout: Layout::default(),
            fonts: Fonts::new(scale),
            canvas: None,
        };
        w.reload();
        w
    }

    fn dp(&self, v: f32) -> i32 {
        (v * self.ctx.scale).round() as i32
    }

    fn theme(&self) -> Theme {
        let base = crate::window::main_theme().unwrap_or(self.ctx.theme);
        match self.config.theme {
            ThemeSetting::Auto => base,
            ThemeSetting::Light if base.dark => Theme::new(false, Some(base.accent)),
            ThemeSetting::Dark if !base.dark => Theme::new(true, Some(base.accent)),
            _ => base,
        }
    }

    /// Reads the settings again (after every change) and the state of each account.
    fn reload(&mut self) {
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
    }

    fn relayout(&mut self, width: i32, height: i32) {
        let kinds: Vec<AccountKind> = self.rows.iter().map(|r| r.kind).collect();
        let mut l = model::layout(&kinds, width, self.ctx.scale, self.error.is_some() || self.demo_text.is_some());
        self.scroll = self.scroll.clamp(0, (l.height - height).max(0));
        for (r, _) in l.controls.iter_mut() {
            r.y -= self.scroll;
        }
        for (r, _) in l.labels.iter_mut() {
            r.y -= self.scroll;
        }
        self.layout = l;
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
            _ => self.add_text.clone(),
        };
        self.focus = Some(c);
        self.edit = LineEdit { caret: text.chars().count(), text };
    }

    fn add_path(&mut self) -> Action {
        let typed = if self.focus == Some(Ctl::AddPath) { self.edit.text.clone() } else { self.add_text.clone() };
        let t = typed.trim().trim_matches('"').to_string();
        if t.is_empty() {
            return Action::None;
        }
        let p = PathBuf::from(config::expand_env(&t).replace('/', "\\"));
        if !p.is_dir() {
            self.error = Some(i18n::trf(Key::SetNotFolder, &[&t]));
            return Action::Redraw;
        }
        self.add_text.clear();
        self.edit = LineEdit::default();
        Action::Edit(vec![ConfigEdit::AddAccount(p)])
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        let hit = self.layout.hit(x, y);
        if self.focus.is_some() && hit != self.focus {
            // a click elsewhere ends editing: a changed name or budget is saved by this click
            let a = self.commit();
            if let Action::Edit(_) = a {
                return a;
            }
            if self.focus.is_some() {
                return Action::Redraw;
            }
        }
        let Some(c) = hit else { return Action::Redraw };
        let row = |i: usize| self.rows.get(i);
        match c {
            Ctl::AccName(_) | Ctl::AccBudget(_) | Ctl::AddPath => {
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
            Ctl::AddOk => self.add_path(),
            Ctl::AddBrowse => Action::Browse,
            Ctl::Lang(l) if l != self.config.language => Action::Edit(vec![ConfigEdit::Language(l)]),
            Ctl::Theme(t) if t != self.config.theme => Action::Edit(vec![ConfigEdit::Theme(t)]),
            Ctl::Notify(k) => {
                let n = self.config.notifications;
                let on = [n.waiting, n.started, n.finished][k];
                Action::Edit(vec![ConfigEdit::Notification(model::NOTIFY_KEYS[k], !on)])
            }
            Ctl::Startup if self.demo_text.is_none() => Action::Startup(!self.startup),
            Ctl::OpenConfig => Action::OpenConfig,
            _ => Action::None,
        }
    }

    fn key(&mut self, vk: usize, ctrl: bool) -> Action {
        const VK_V: usize = 0x56;
        let Some(f) = self.focus else {
            return if vk == VK_ESCAPE { Action::Close } else { Action::None };
        };
        let k = match vk {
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
        if self.focus.is_none() {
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
            (None, Some(p)) => config_write::apply_all(p, edits),
            (None, None) => Err(config_write::WriteError::Io(i18n::tr(Key::SetNoFile).into())),
        };
        self.error = result.err().map(|e| e.to_string());
        self.reload();
    }

    fn draw(&self, p: &Canvas, th: &Theme) {
        let f = &self.fonts;
        p.fill(Rect { x: 0, y: 0, w: p.w, h: p.h }, th.background);
        let left = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        let center = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        let radius = self.dp(6.0) as f32;
        for (r, l) in &self.layout.labels {
            let r = *r;
            match l {
                Label::Title => {
                    p.text(&f.title, th.text, i18n::tr(Key::MenuSettings), r, left);
                }
                Label::Error => {
                    let (text, c) = match &self.error {
                        Some(e) => (e.as_str(), th.error),
                        None => (i18n::tr(Key::SetDemo), th.muted),
                    };
                    p.text(&f.small, c, text, r, left);
                }
                Label::SectionAccounts => {
                    p.text(&f.bold, th.text, i18n::tr(Key::SetAccounts), r, left);
                }
                Label::SectionGeneral => {
                    p.text(&f.bold, th.text, i18n::tr(Key::SetGeneral), r, left);
                }
                Label::Card(_) => {
                    p.round_rect(r, radius, th.panel);
                    p.round_rect_outline(r, radius, self.ctx.scale.max(1.0), th.line);
                }
                Label::AccPath(i) => {
                    if let Some(row) = self.rows.get(*i) {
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
                Label::RowNotify => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetNotifications), r, left);
                }
                Label::RowStartup => {
                    p.text(&f.text, th.text, i18n::tr(Key::SetStartup), r, left);
                }
                Label::SavedNote => {
                    p.text(&f.small, th.muted, i18n::tr(Key::SetSaved), r, left);
                }
            }
        }
        let field = |r: Rect, c: Ctl, value: &str, placeholder: &str| {
            let focused = self.focus == Some(c);
            p.round_rect(r, radius, th.background);
            p.round_rect_outline(
                r,
                radius,
                if focused { self.ctx.scale.max(1.0) * 2.0 } else { self.ctx.scale.max(1.0) },
                if focused { th.accent } else { th.line },
            );
            let inner = Rect { x: r.x + self.dp(10.0), y: r.y, w: r.w - self.dp(20.0), h: r.h };
            let text = if focused { self.edit.text.as_str() } else { value };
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
            if on {
                p.round_rect(r, radius, th.accent);
                p.text(&f.text, draw::text_on(th.accent), text, r, center);
            } else {
                p.round_rect(r, radius, th.panel);
                p.round_rect_outline(r, radius, self.ctx.scale.max(1.0), th.line);
                p.text(&f.text, th.text, text, r, center);
            }
        };
        let check = |r: Rect, on: bool, text: &str, enabled: bool| {
            let s = self.dp(18.0);
            let b = Rect { x: r.x, y: r.y + (r.h - s) / 2, w: s, h: s };
            if on {
                p.round_rect(b, self.dp(4.0) as f32, if enabled { th.accent } else { th.faint });
                p.text(&f.icons, draw::text_on(th.accent), ICON_CHECK, b, center);
            } else {
                p.round_rect_outline(b, self.dp(4.0) as f32, self.ctx.scale.max(1.0), th.muted);
            }
            let t = Rect { x: b.x + s + self.dp(8.0), y: r.y, w: r.w - s - self.dp(8.0), h: r.h };
            p.text(&f.text, if enabled { th.text } else { th.faint }, text, t, left);
        };
        let button = |r: Rect, text: &str, enabled: bool| {
            p.round_rect(r, radius, th.panel);
            p.round_rect_outline(r, radius, self.ctx.scale.max(1.0), th.line);
            p.text(&f.text, if enabled { th.text } else { th.faint }, text, r, center);
        };
        let demo = self.demo_text.is_some();
        for (r, c) in &self.layout.controls {
            let r = *r;
            match *c {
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
                Ctl::Notify(k) => {
                    let n = self.config.notifications;
                    let key = [Key::SetNotifyWaiting, Key::SetNotifyStarted, Key::SetNotifyFinished][k];
                    check(r, [n.waiting, n.started, n.finished][k], i18n::tr(key), true);
                }
                Ctl::Startup => check(r, self.startup, i18n::tr(Key::SetStartupText), !demo),
                Ctl::OpenConfig => button(r, i18n::tr(Key::SetOpenConfig), !demo),
            }
        }
    }
}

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

unsafe fn run_action(h: HWND, a: Action) {
    match a {
        Action::None => {}
        Action::Redraw => {}
        Action::Close => {
            DestroyWindow(h);
            return;
        }
        Action::Edit(edits) => {
            with_win(|w| w.save(&edits));
            crate::window::config_saved();
        }
        Action::Remove(edits, name) => {
            let (text, cap) = (ws(&i18n::trf(Key::SetRemoveAsk, &[&name])), ws(i18n::tr(Key::MenuSettings)));
            if MessageBoxW(h, text.as_ptr(), cap.as_ptr(), MB_YESNO | MB_ICONQUESTION) == IDYES {
                with_win(|w| w.save(&edits));
                crate::window::config_saved();
            }
        }
        Action::Browse => {
            if let Some(p) = browse_folder(h) {
                with_win(|w| w.save(&[ConfigEdit::AddAccount(p)]));
                crate::window::config_saved();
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
        Action::OpenConfig => {
            if let Some(p) = with_win(|w| w.ctx.path.clone()).flatten().filter(|p| p.is_file()) {
                let (op, t) = (ws("open"), ws(&p.to_string_lossy()));
                ShellExecuteW(0, op.as_ptr(), t.as_ptr(), null(), null(), SW_SHOWNORMAL);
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

/// Opens the settings window, or brings the open one to the front.
pub fn open(ctx: Context) {
    unsafe {
        if let Some(h) = hwnd() {
            ShowWindow(h, if IsIconic(h) != 0 { SW_RESTORE } else { SW_SHOW });
            SetForegroundWindow(h);
            return;
        }
        let inst = GetModuleHandleW(null());
        let class = ws(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc_),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: inst,
            hIcon: draw::icon_from_ico(draw::ICON_BYTES, GetSystemMetrics(SM_CXICON).max(16)),
            hCursor: LoadCursorW(0, IDC_ARROW as *const u16),
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: draw::icon_from_ico(draw::ICON_BYTES, GetSystemMetrics(SM_CXSMICON).max(16)),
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
        let scale = GetDpiForWindow(h).max(96) as f32 / 96.0;
        let win = Win::new(h, Context { scale, ..ctx });
        let dark = win.theme().dark;
        WIN.with(|w| *w.borrow_mut() = Some(win));
        crate::window::dark_frame(h, dark);
        let mut wr = RECT::default();
        GetWindowRect(h, &mut wr);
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
        WM_LBUTTONDOWN => {
            let (x, y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
            let a = with_win(|w| w.click(x, y)).unwrap_or(Action::None);
            run_action(h, a);
            0
        }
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
            let a = with_win(|w| w.key(wp, key_down(VK_CONTROL))).unwrap_or(Action::None);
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
            if let Some(dark) = with_win(|w| w.theme().dark) {
                crate::window::dark_frame(h, dark);
            }
            InvalidateRect(h, null(), 0);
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
        if let Action::Edit(e) | Action::Remove(e, _) = a {
            w.save(&e);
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
        let ctx = Context { owner: 0, path: Some(path.clone()), demo: None, data: None, shown: Vec::new(), theme: Theme::new(false, None), scale: 1.5 };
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
    fn budget_text() {
        assert_eq!(fmt_budget(50.0), "50");
        assert_eq!(fmt_budget(12.5), "12.5");
    }
}
