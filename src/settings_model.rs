// The settings window without Win32: what is on it, where (in pixels at a scale) and what a click hits.
// One page: Accounts (a heading with Reset to automatic and Add account, a line about the order, one card per folder
// in config.json with a drag handle on the left, then a path field with Add and Browse), then General (language,
// appearance, notifications, start with Windows), then Usage limits (tray icon, whose week it shows, header detail),
// then a footer. The window draws exactly these rectangles; a page taller than the window scrolls.
// Dragging the accounts: the pure parts (threshold, where a card lands, where the line goes, the new order, Alt+arrow
// and scrolling at the edge) are here so the tests check them without a window.
use crate::config::{AccountKind, LangSetting, LimitsDetail, Look, ThemeSetting, TrayIcon};
use crate::draw::Rect;

/// Logical width of the window content.
pub const WIDTH_DP: f32 = 720.0;
/// Logical height of the window content (at 150 % on a 1080 p screen nothing larger fits; longer pages scroll).
pub const HEIGHT_DP: f32 = 660.0;
pub const NOTIFY_KEYS: [&str; 3] = ["waiting", "started", "finished"];
/// Height of an account card and the step from one card to the next (logical).
pub const CARD_DP: f32 = 104.0;
pub const CARD_STEP_DP: f32 = 112.0;
/// Width of the drag handle strip on the left of a card (logical; at least 24 for a mouse).
pub const GRIP_DP: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ctl {
    /// The drag handle (≡) of account i.
    AccGrip(usize),
    AccName(usize),
    AccKind(usize, AccountKind),
    AccBudget(usize),
    AccWatch(usize),
    AccHooks(usize),
    AccRemove(usize),
    /// Open Claude Code with this account (a terminal with its CLAUDE_CONFIG_DIR).
    AccOpen(usize),
    /// The short name field of the Add account panel, its Create and open and its Cancel.
    AddName,
    AddCreate,
    AddCancel,
    /// Back to the order by last activity (only shown with your own order).
    ResetOrder,
    AddAccount,
    AddPath,
    AddOk,
    AddBrowse,
    Lang(LangSetting),
    Theme(ThemeSetting),
    /// One of the three looks: a small picture of the window with its name.
    Look(Look),
    Notify(usize),
    Startup,
    /// What the tray icon shows ("tray_icon").
    TrayIcon(TrayIcon),
    /// Whose week the usage icon shows ("tray_usage_account"): 0 = the highest week, k = the k-th subscription account.
    UsageAccount(usize),
    /// How much the account header says ("limits_detail").
    Detail(LimitsDetail),
    OpenConfig,
}

impl Ctl {
    /// The same control of another account row.
    pub fn in_row(self, k: usize) -> Ctl {
        match self {
            Ctl::AccGrip(_) => Ctl::AccGrip(k),
            Ctl::AccName(_) => Ctl::AccName(k),
            Ctl::AccKind(_, kind) => Ctl::AccKind(k, kind),
            Ctl::AccBudget(_) => Ctl::AccBudget(k),
            Ctl::AccWatch(_) => Ctl::AccWatch(k),
            Ctl::AccHooks(_) => Ctl::AccHooks(k),
            Ctl::AccRemove(_) => Ctl::AccRemove(k),
            Ctl::AccOpen(_) => Ctl::AccOpen(k),
            c => c,
        }
    }

    /// The account row a control belongs to.
    pub fn row(self) -> Option<usize> {
        match self {
            Ctl::AccGrip(i)
            | Ctl::AccName(i)
            | Ctl::AccKind(i, _)
            | Ctl::AccBudget(i)
            | Ctl::AccWatch(i)
            | Ctl::AccHooks(i)
            | Ctl::AccRemove(i)
            | Ctl::AccOpen(i) => Some(i),
            _ => None,
        }
    }
}

/// Height of the error row under the title.
pub const ERROR_ROW_DP: f32 = 24.0;
/// Height of the error bar over the top of a scrolled page.
pub const ERROR_BAR_DP: f32 = 36.0;

/// What is drawn without being clickable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Label {
    Title,
    SectionAccounts,
    /// How the accounts are ordered and how to change it (small, muted).
    OrderHint,
    SectionGeneral,
    /// The card behind account i.
    Card(usize),
    /// The folder path of account i (small, muted).
    AccPath(usize),
    RowLang,
    RowTheme,
    RowLook,
    RowNotify,
    RowStartup,
    /// The usage section: its heading, its rows, and a line on compact and full under the last one.
    SectionUsage,
    UsageHint,
    RowTrayIcon,
    RowUsageAccount,
    RowDetail,
    SavedNote,
    /// The error line (config.json invalid, save failed).
    Error,
    /// The Add account panel: its background, title, folder preview, the sentence about /login and its error line.
    AddPanel,
    AddTitle,
    AddFolder,
    AddLogin,
    AddError,
}

impl Label {
    /// The account row a label belongs to.
    pub fn row(self) -> Option<usize> {
        match self {
            Label::Card(i) | Label::AccPath(i) => Some(i),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub controls: Vec<(Rect, Ctl)>,
    pub labels: Vec<(Rect, Label)>,
    /// Height of the whole page in pixels.
    pub height: i32,
    /// Gap between two cards in pixels.
    pub card_gap: i32,
}

impl Layout {
    pub fn hit(&self, x: i32, y: i32) -> Option<Ctl> {
        self.controls.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, c)| *c)
    }
    /// The controls in reading order for Tab: every one but the drag handles (Alt+Up and Alt+Down move an account).
    pub fn tab_order(&self) -> Vec<Ctl> {
        let mut v: Vec<(Rect, Ctl)> = self.controls.iter().filter(|(_, c)| !matches!(c, Ctl::AccGrip(_))).copied().collect();
        v.sort_by_key(|(r, _)| (r.y, r.x));
        v.into_iter().map(|(_, c)| c).collect()
    }

    /// The neighbour of a choice in its own row (Left and Right), for the choices of which exactly one is on.
    pub fn neighbour(&self, c: Ctl, right: bool) -> Option<Ctl> {
        let same = |x: &Ctl| match (c, x) {
            (Ctl::AccKind(i, _), Ctl::AccKind(j, _)) => i == *j,
            (Ctl::Lang(_), Ctl::Lang(_))
            | (Ctl::Theme(_), Ctl::Theme(_))
            | (Ctl::Look(_), Ctl::Look(_))
            | (Ctl::TrayIcon(_), Ctl::TrayIcon(_))
            | (Ctl::UsageAccount(_), Ctl::UsageAccount(_))
            | (Ctl::Detail(_), Ctl::Detail(_)) => true,
            _ => false,
        };
        let row: Vec<Ctl> = self.controls.iter().map(|(_, x)| *x).filter(same).collect();
        let i = row.iter().position(|x| *x == c)?;
        if right { row.get(i + 1) } else { i.checked_sub(1).and_then(|i| row.get(i)) }.copied()
    }

    pub fn rect(&self, c: Ctl) -> Option<Rect> {
        self.controls.iter().find(|(_, x)| *x == c).map(|(r, _)| *r)
    }
    /// The account cards from the first to the last.
    pub fn cards(&self) -> Vec<Rect> {
        let mut v: Vec<(usize, Rect)> = self.labels.iter().filter_map(|(r, l)| if let Label::Card(i) = l { Some((*i, *r)) } else { None }).collect();
        v.sort_by_key(|(i, _)| *i);
        v.into_iter().map(|(_, r)| r).collect()
    }
}

fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

/// The page at `scale` for the accounts (their kinds decide whether a budget field is shown), `width` pixels wide.
/// `manual`: the accounts are in your own order (the Reset to automatic button is shown).
pub fn layout(kinds: &[AccountKind], width: i32, scale: f32, error: bool, manual: bool) -> Layout {
    layout_with(kinds, width, scale, error, manual, false)
}

/// Height of the Add account panel (logical).
pub const ADD_PANEL_DP: f32 = 176.0;

/// Height of the picture of a look with its name under it (logical).
pub const LOOK_DP: f32 = 118.0;

/// Width of one choice in the usage rows (logical) and how many fit on one line of the "Icon shows" row.
pub const USAGE_CHOICE_DP: f32 = 156.0;
pub const USAGE_PER_LINE: usize = 3;

/// Like layout; `adding`: the Add account panel is open under the line about the order, above the cards.
pub fn layout_with(kinds: &[AccountKind], width: i32, scale: f32, error: bool, manual: bool, adding: bool) -> Layout {
    layout_all(kinds, 0, width, scale, error, manual, adding)
}

/// Like layout_with; `usage_accounts`: how many subscription accounts the "Icon shows" row offers after "Highest week".
pub fn layout_all(kinds: &[AccountKind], usage_accounts: usize, width: i32, scale: f32, error: bool, manual: bool, adding: bool) -> Layout {
    let p = |v: f32| (v * scale).round() as i32;
    let mut l = Layout { card_gap: p(CARD_STEP_DP - CARD_DP), ..Layout::default() };
    let (pad, inner) = (p(24.0), width - 2 * p(24.0));
    let mut y = p(16.0);
    l.labels.push((r(pad, y, inner, p(32.0)), Label::Title));
    y += p(36.0);
    if error {
        l.labels.push((r(pad, y, inner, p(20.0)), Label::Error));
        y += p(ERROR_ROW_DP);
    }
    // heading: Accounts on the left, the buttons on the right
    let (add_w, reset_w) = (p(140.0), p(200.0));
    let add_x = pad + inner - add_w;
    let mut head_w = add_x - p(8.0) - pad;
    l.controls.push((r(add_x, y, add_w, p(32.0)), Ctl::AddAccount));
    if manual {
        let reset_x = add_x - p(8.0) - reset_w;
        l.controls.push((r(reset_x, y, reset_w, p(32.0)), Ctl::ResetOrder));
        head_w = reset_x - p(8.0) - pad;
    }
    l.labels.push((r(pad, y, head_w.max(0), p(32.0)), Label::SectionAccounts));
    y += p(36.0);
    l.labels.push((r(pad, y, inner, p(18.0)), Label::OrderHint));
    y += p(26.0);
    if adding {
        // panel: title; the name field with Create and open and Cancel on its right; the folder; /login; the error
        let (x0, w0) = (pad + p(16.0), inner - p(32.0));
        l.labels.push((r(pad, y, inner, p(ADD_PANEL_DP - 8.0)), Label::AddPanel));
        l.labels.push((r(x0, y + p(12.0), w0, p(24.0)), Label::AddTitle));
        let fy = y + p(42.0);
        let (create_w, cancel_w) = (p(170.0), p(100.0));
        let cancel_x = x0 + w0 - cancel_w;
        let create_x = cancel_x - p(8.0) - create_w;
        l.controls.push((r(x0, fy, create_x - p(12.0) - x0, p(32.0)), Ctl::AddName));
        l.controls.push((r(create_x, fy, create_w, p(32.0)), Ctl::AddCreate));
        l.controls.push((r(cancel_x, fy, cancel_w, p(32.0)), Ctl::AddCancel));
        l.labels.push((r(x0, fy + p(36.0), w0, p(18.0)), Label::AddError));
        l.labels.push((r(x0, fy + p(58.0), w0, p(18.0)), Label::AddFolder));
        l.labels.push((r(x0, fy + p(80.0), w0, p(36.0)), Label::AddLogin));
        y += p(ADD_PANEL_DP);
    }
    for (i, kind) in kinds.iter().enumerate() {
        let card = r(pad, y, inner, p(CARD_DP));
        l.labels.push((card, Label::Card(i)));
        l.controls.push((r(pad, y, p(GRIP_DP), p(CARD_DP)), Ctl::AccGrip(i)));
        // row 1: name, kind, watch, remove; row 2: budget (API), hooks; row 3: the folder
        let (x0, y1, y2, y3) = (pad + p(GRIP_DP + 4.0), y + p(8.0), y + p(44.0), y + p(78.0));
        l.controls.push((r(x0, y1, p(200.0), p(30.0)), Ctl::AccName(i)));
        let kx = x0 + p(212.0);
        l.controls.push((r(kx, y1, p(110.0), p(30.0)), Ctl::AccKind(i, AccountKind::Subscription)));
        l.controls.push((r(kx + p(110.0), y1, p(60.0), p(30.0)), Ctl::AccKind(i, AccountKind::Api)));
        l.controls.push((r(kx + p(184.0), y1, p(110.0), p(30.0)), Ctl::AccWatch(i)));
        l.controls.push((r(pad + inner - p(44.0), y1, p(32.0), p(30.0)), Ctl::AccRemove(i)));
        let hooks_w = p(200.0);
        let hooks_x = pad + inner - p(12.0) - hooks_w;
        l.controls.push((r(hooks_x, y2, hooks_w, p(28.0)), Ctl::AccHooks(i)));
        let open_w = p(160.0);
        l.controls.push((r(hooks_x - p(8.0) - open_w, y2, open_w, p(28.0)), Ctl::AccOpen(i)));
        if *kind == AccountKind::Api {
            l.controls.push((r(x0, y2, p(90.0), p(28.0)), Ctl::AccBudget(i)));
        }
        l.labels.push((r(x0, y3, pad + inner - p(12.0) - x0, p(18.0)), Label::AccPath(i)));
        y += p(CARD_STEP_DP);
    }
    let (ok_w, browse_w) = (p(72.0), p(100.0));
    l.controls.push((r(pad, y, inner - ok_w - browse_w - p(16.0), p(32.0)), Ctl::AddPath));
    l.controls.push((r(pad + inner - ok_w - browse_w - p(8.0), y, ok_w, p(32.0)), Ctl::AddOk));
    l.controls.push((r(pad + inner - browse_w, y, browse_w, p(32.0)), Ctl::AddBrowse));
    y += p(48.0);
    l.labels.push((r(pad, y, inner, p(24.0)), Label::SectionGeneral));
    y += p(30.0);
    let (lw, cx) = (p(180.0), pad + p(188.0));
    let row = |l: &mut Layout, y: i32, label: Label| l.labels.push((r(pad, y, lw, p(32.0)), label));
    row(&mut l, y, Label::RowLang);
    for (k, s) in [LangSetting::Auto, LangSetting::En, LangSetting::Sk].into_iter().enumerate() {
        l.controls.push((r(cx + k as i32 * p(110.0), y, p(110.0), p(32.0)), Ctl::Lang(s)));
    }
    y += p(40.0);
    row(&mut l, y, Label::RowTheme);
    for (k, s) in [ThemeSetting::Auto, ThemeSetting::Light, ThemeSetting::Dark].into_iter().enumerate() {
        l.controls.push((r(cx + k as i32 * p(110.0), y, p(110.0), p(32.0)), Ctl::Theme(s)));
    }
    y += p(40.0);
    row(&mut l, y, Label::RowLook);
    for (k, s) in Look::ALL.into_iter().enumerate() {
        l.controls.push((r(cx + k as i32 * p(USAGE_CHOICE_DP + 6.0), y, p(USAGE_CHOICE_DP), p(LOOK_DP)), Ctl::Look(s)));
    }
    y += p(LOOK_DP + 10.0);
    row(&mut l, y, Label::RowNotify);
    for k in 0..NOTIFY_KEYS.len() {
        l.controls.push((r(cx + k as i32 * p(130.0), y, p(124.0), p(32.0)), Ctl::Notify(k)));
    }
    y += p(40.0);
    row(&mut l, y, Label::RowStartup);
    l.controls.push((r(cx, y, inner - p(188.0), p(32.0)), Ctl::Startup));
    y += p(48.0);
    // usage limits: the tray icon, whose week the number shows (the highest, or one subscription account; three
    // choices per line, more wrap) and how much the account header says
    l.labels.push((r(pad, y, inner, p(24.0)), Label::SectionUsage));
    y += p(30.0);
    let (cw, cstep) = (p(USAGE_CHOICE_DP), p(USAGE_CHOICE_DP + 6.0));
    row(&mut l, y, Label::RowTrayIcon);
    for (k, s) in [TrayIcon::Logo, TrayIcon::Usage].into_iter().enumerate() {
        l.controls.push((r(cx + k as i32 * cstep, y, cw, p(32.0)), Ctl::TrayIcon(s)));
    }
    y += p(40.0);
    row(&mut l, y, Label::RowUsageAccount);
    for k in 0..=usage_accounts {
        let (line, col) = ((k / USAGE_PER_LINE) as i32, (k % USAGE_PER_LINE) as i32);
        l.controls.push((r(cx + col * cstep, y + line * p(40.0), cw, p(32.0)), Ctl::UsageAccount(k)));
    }
    y += p(40.0) * (usage_accounts / USAGE_PER_LINE + 1) as i32;
    row(&mut l, y, Label::RowDetail);
    for (k, s) in [LimitsDetail::Compact, LimitsDetail::Full].into_iter().enumerate() {
        l.controls.push((r(cx + k as i32 * cstep, y, cw, p(32.0)), Ctl::Detail(s)));
    }
    // what compact and full mean, right under their choice
    y += p(36.0);
    l.labels.push((r(pad, y, inner, p(18.0)), Label::UsageHint));
    y += p(30.0);
    l.labels.push((r(pad, y, inner - p(180.0), p(28.0)), Label::SavedNote));
    l.controls.push((r(pad + inner - p(170.0), y, p(170.0), p(28.0)), Ctl::OpenConfig));
    y += p(44.0);
    l.height = y;
    l
}

/// A drag of an account card by its handle. `press_y` is in page coordinates (client y plus the scroll at the press),
/// so the card stays under the mouse while the page scrolls; `y` is the client y of the mouse now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drag {
    pub row: usize,
    pub press_y: i32,
    pub y: i32,
    /// The mouse moved past the threshold: it is a drag, not a click.
    pub active: bool,
}

impl Drag {
    /// How far the card moved (pixels) with the page scrolled by `scroll`.
    pub fn offset(&self, scroll: i32) -> i32 {
        self.y + scroll - self.press_y
    }
    /// Moves the mouse to client `y`; true when the drag is (or just became) active.
    pub fn moved(&mut self, y: i32, scroll: i32, threshold: i32) -> bool {
        self.y = y;
        if !self.active && self.offset(scroll).abs() >= threshold {
            self.active = true;
        }
        self.active
    }
}

/// Pixels the mouse must move before a press on the handle becomes a drag (smaller is a click that selects the row).
pub fn drag_threshold(scale: f32) -> i32 {
    (4.0 * scale).round() as i32
}

/// The slot a card dropped at client `y` goes into: 0 above the first card, n below the last.
pub fn drop_slot(cards: &[Rect], y: i32) -> usize {
    cards.iter().position(|c| y < c.y + c.h / 2).unwrap_or(cards.len())
}

/// The y of the drop line for a slot: the middle of the gap between two cards, half a gap above the first, half a
/// gap below the last.
pub fn line_y(cards: &[Rect], slot: usize, gap: i32) -> i32 {
    match (slot, cards.len()) {
        (_, 0) => 0,
        (0, _) => cards[0].y - gap / 2,
        (s, n) if s >= n => cards[n - 1].y + cards[n - 1].h + gap / 2,
        (s, _) => (cards[s - 1].y + cards[s - 1].h + cards[s].y) / 2,
    }
}

/// The new order (old row indexes) after moving row `from` into `slot` of `n` rows; None when nothing changes.
pub fn move_to_slot(n: usize, from: usize, slot: usize) -> Option<Vec<usize>> {
    if from >= n || slot > n || slot == from || slot == from + 1 {
        return None;
    }
    let mut v: Vec<usize> = (0..n).filter(|&i| i != from).collect();
    let at = if slot > from { slot - 1 } else { slot };
    v.insert(at, from);
    Some(v)
}

/// While card `from` is dragged over `slot`: how far each other card moves aside (0 for `from` itself) and the
/// place the lifted card lands in. Uses the same target index as `move_to_slot`, so what is shown is what is saved.
pub fn drag_shifts(cards: &[Rect], from: usize, slot: usize, gap: i32) -> (Vec<i32>, Rect) {
    let n = cards.len();
    if from >= n {
        return (vec![0; n], Rect::default());
    }
    let t = if slot > from { slot - 1 } else { slot }.min(n - 1);
    let k = cards[from].h + gap;
    let shifts = (0..n)
        .map(|i| match i {
            _ if i == from => 0,
            _ if from < i && i <= t => -k,
            _ if t <= i && i < from => k,
            _ => 0,
        })
        .collect();
    let y = if t > from { cards[t].y + cards[t].h - cards[from].h } else { cards[t].y };
    (shifts, Rect { y, ..cards[from] })
}

/// How long the other cards take to move aside while dragging.
pub const SHIFT_MS: u32 = 140;

/// Ease-out progress (0.0 to 1.0) of an animation `elapsed_ms` into `dur_ms`: fast at first, slowing to the end.
pub fn ease_out(elapsed_ms: u32, dur_ms: u32) -> f32 {
    if dur_ms == 0 || elapsed_ms >= dur_ms {
        return 1.0;
    }
    let t = elapsed_ms as f32 / dur_ms as f32;
    1.0 - (1.0 - t).powi(3)
}

/// The shown value of an animation from `start` to `target`, `elapsed_ms` into `dur_ms`; exactly `target` at the end.
pub fn tween(start: i32, target: i32, elapsed_ms: u32, dur_ms: u32) -> i32 {
    let p = ease_out(elapsed_ms, dur_ms);
    if p >= 1.0 {
        return target;
    }
    start + ((target - start) as f32 * p).round() as i32
}

/// The new place of row `i` after Alt+Up (`up`) or Alt+Down; None at the edge.
pub fn alt_step(n: usize, i: usize, up: bool) -> Option<usize> {
    match up {
        _ if i >= n => None,
        true if i > 0 => Some(i - 1),
        false if i + 1 < n => Some(i + 1),
        _ => None,
    }
}

/// While dragging, how far to scroll for the mouse at client `y` in a view `view_h` high: negative (up) within
/// `edge_px` of the top or above it, positive (down) near the bottom or below it, 0 elsewhere.
pub fn autoscroll(y: i32, view_h: i32, edge_px: i32, step_px: i32) -> i32 {
    if y < edge_px {
        -step_px
    } else if y > view_h - edge_px {
        step_px
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn center(l: &Layout, c: Ctl) -> (i32, i32) {
        let r = l.rect(c).unwrap_or_else(|| panic!("{c:?}"));
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    fn no_overlap(l: &Layout, scale: f32) {
        for (i, (a, ca)) in l.controls.iter().enumerate() {
            for (b, cb) in &l.controls[i + 1..] {
                let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                assert!(apart, "{ca:?} overlaps {cb:?} at {scale}");
            }
        }
    }

    #[test]
    fn settings_hit_test() {
        for scale in [1.0, 1.5, 2.0] {
            let w = (WIDTH_DP * scale) as i32;
            let l = layout(&[AccountKind::Subscription, AccountKind::Api], w, scale, false, false);
            let all = [
                Ctl::AccName(0),
                Ctl::AccKind(0, AccountKind::Api),
                Ctl::AccKind(1, AccountKind::Subscription),
                Ctl::AccWatch(1),
                Ctl::AccHooks(0),
                Ctl::AccRemove(1),
                Ctl::AccBudget(1),
                Ctl::AddPath,
                Ctl::AddOk,
                Ctl::AddBrowse,
                Ctl::Lang(LangSetting::Sk),
                Ctl::Theme(ThemeSetting::Dark),
                Ctl::Notify(2),
                Ctl::Startup,
                Ctl::TrayIcon(TrayIcon::Logo),
                Ctl::TrayIcon(TrayIcon::Usage),
                Ctl::UsageAccount(0),
                Ctl::Detail(LimitsDetail::Compact),
                Ctl::Detail(LimitsDetail::Full),
                Ctl::OpenConfig,
            ];
            for c in all {
                let (x, y) = center(&l, c);
                assert_eq!(l.hit(x, y), Some(c), "scale {scale}");
                let r = l.rect(c).unwrap();
                assert!(r.x >= 0 && r.x + r.w <= w, "{c:?} inside the width at {scale}");
            }
            // a subscription has no budget field; without subscription accounts handed over only "Highest week"
            assert!(l.rect(Ctl::AccBudget(0)).is_none());
            assert!(l.rect(Ctl::UsageAccount(1)).is_none());
            no_overlap(&l, scale);
            assert_eq!(l.hit(1, 1), None);
        }
        // two accounts and the error line: everything down to the three looks fits into the window at 100 %, what is
        // below them is reached by scrolling (crate::settings_window tests scroll to it)
        let l = layout(&[AccountKind::Subscription, AccountKind::Api], WIDTH_DP as i32, 1.0, true, true);
        let looks = Look::ALL.map(|k| l.rect(Ctl::Look(k)).unwrap());
        assert!(looks.iter().all(|r| r.y == looks[0].y && r.y + r.h <= HEIGHT_DP as i32 && r.x + r.w <= WIDTH_DP as i32), "{looks:?}");
    }

    #[test]
    fn usage_rows_wrap_and_hit_all_scales() {
        for scale in [1.0, 1.5, 2.0] {
            let w = (WIDTH_DP * scale) as i32;
            for n in [0usize, 1, 2, 3, 5] {
                let l = layout_all(&[AccountKind::Subscription; 2], n, w, scale, false, false, false);
                no_overlap(&l, scale);
                // "Highest week" and one choice per account, three per line, all inside the width and hit
                for k in 0..=n {
                    let c = Ctl::UsageAccount(k);
                    let (x, y) = center(&l, c);
                    assert_eq!(l.hit(x, y), Some(c), "scale {scale}, {n} accounts");
                    let r = l.rect(c).unwrap();
                    assert!(r.x >= 0 && r.x + r.w <= w, "{c:?} inside the width at {scale}");
                    assert_eq!(r.y, l.rect(Ctl::UsageAccount(0)).unwrap().y + (k / USAGE_PER_LINE) as i32 * (40.0 * scale).round() as i32);
                }
                assert!(l.rect(Ctl::UsageAccount(n + 1)).is_none());
                // the rows follow each other: icon, account lines, detail, then the footer
                let icon = l.rect(Ctl::TrayIcon(TrayIcon::Usage)).unwrap();
                let last = l.rect(Ctl::UsageAccount(n)).unwrap();
                let detail = l.rect(Ctl::Detail(LimitsDetail::Full)).unwrap();
                let open = l.rect(Ctl::OpenConfig).unwrap();
                assert!(icon.y + icon.h <= l.rect(Ctl::UsageAccount(0)).unwrap().y);
                assert!(last.y + last.h <= detail.y && detail.y + detail.h <= open.y && open.y + open.h <= l.height);
                // more accounts make the page taller by whole lines
                let more = layout_all(&[AccountKind::Subscription; 2], n + USAGE_PER_LINE, w, scale, false, false, false);
                assert_eq!(more.height - l.height, (40.0 * scale).round() as i32);
            }
        }
    }

    #[test]
    fn grip_and_buttons_hit_all_scales() {
        for scale in [1.0, 1.5, 2.0] {
            let w = (WIDTH_DP * scale) as i32;
            for manual in [false, true] {
                let l = layout(&[AccountKind::Api, AccountKind::Subscription, AccountKind::Api], w, scale, true, manual);
                let mut all = vec![Ctl::AccGrip(0), Ctl::AccGrip(2), Ctl::AddAccount];
                if manual {
                    all.push(Ctl::ResetOrder);
                }
                for c in all {
                    let (x, y) = center(&l, c);
                    assert_eq!(l.hit(x, y), Some(c), "scale {scale}");
                    let r = l.rect(c).unwrap();
                    assert!(r.x >= 0 && r.x + r.w <= w, "{c:?} inside the width at {scale}");
                }
                // the Reset button only with your own order
                assert_eq!(l.rect(Ctl::ResetOrder).is_some(), manual);
                // the handle: the whole height of the card on its left, at least 24 dp wide
                let (g, card) = (l.rect(Ctl::AccGrip(1)).unwrap(), l.cards()[1]);
                assert!(g.x == card.x && g.y == card.y && g.h == card.h && g.w as f32 >= 24.0 * scale);
                // the heading text never runs under the buttons
                let head = l.labels.iter().find(|(_, x)| *x == Label::SectionAccounts).unwrap().0;
                let first_button = l.rect(if manual { Ctl::ResetOrder } else { Ctl::AddAccount }).unwrap();
                assert!(head.x + head.w <= first_button.x);
                no_overlap(&l, scale);
            }
        }
    }

    #[test]
    fn drop_slot_and_line_between_cards() {
        let l = layout(&[AccountKind::Subscription; 3], WIDTH_DP as i32, 1.0, false, false);
        let cards = l.cards();
        // at 100 %: cards 104 high, 8 apart
        assert_eq!((cards[0].h, cards[1].y - cards[0].y, l.card_gap), (104, 112, 8));
        let top = cards[0].y;
        assert_eq!(drop_slot(&cards, top - 50), 0);
        assert_eq!(drop_slot(&cards, top + 51), 0);
        assert_eq!(drop_slot(&cards, top + 52), 1);
        assert_eq!(drop_slot(&cards, top + 112 + 51), 1);
        assert_eq!(drop_slot(&cards, top + 2 * 112 + 52), 3);
        assert_eq!(drop_slot(&cards, 5000), 3);
        assert_eq!(line_y(&cards, 0, 8), top - 4);
        assert_eq!(line_y(&cards, 1, 8), top + 108);
        assert_eq!(line_y(&cards, 2, 8), top + 220);
        assert_eq!(line_y(&cards, 3, 8), top + 2 * 112 + 104 + 4);
        assert_eq!(drop_slot(&[], 10), 0);
    }

    #[test]
    fn drag_shifts_open_the_place_where_the_card_lands() {
        let card = |y| Rect { x: 0, y, w: 300, h: 104 };
        let cards = [card(0), card(112), card(224)];
        let (s, p) = drag_shifts(&cards, 2, 1, 8);
        assert_eq!((s, p.y), (vec![0, 112, 0], 112));
        let (s, p) = drag_shifts(&cards, 0, 3, 8);
        assert_eq!((s, p.y), (vec![0, -112, -112], 224));
        let (s, p) = drag_shifts(&cards, 1, 1, 8);
        assert_eq!((s, p.y), (vec![0, 0, 0], 112));
        assert_eq!((p.h, p.w), (104, 300));
        // no hole under the list, no two cards in one place
        for from in 0..3 {
            for slot in 0..=3 {
                let (s, p) = drag_shifts(&cards, from, slot, 8);
                let mut ys: Vec<i32> = (0..3).filter(|&i| i != from).map(|i| cards[i].y + s[i]).collect();
                ys.push(p.y);
                ys.sort();
                assert_eq!(ys, vec![0, 112, 224], "from {from} slot {slot}");
                assert_eq!(s[from], 0);
                // the place is where move_to_slot puts the card
                let order = move_to_slot(3, from, slot).unwrap_or_else(|| vec![0, 1, 2]);
                let at = order.iter().position(|&r| r == from).unwrap();
                assert_eq!(p.y, cards[at].y, "from {from} slot {slot}");
            }
        }
    }

    #[test]
    fn shift_animation_eases_out_to_the_target() {
        assert_eq!(ease_out(0, SHIFT_MS), 0.0);
        assert_eq!(ease_out(SHIFT_MS, SHIFT_MS), 1.0);
        assert_eq!(ease_out(5000, SHIFT_MS), 1.0);
        assert_eq!(ease_out(0, 0), 1.0);
        assert!((120..=150).contains(&SHIFT_MS));
        let mut last = 0.0;
        for ms in 1..=SHIFT_MS {
            let p = ease_out(ms, SHIFT_MS);
            assert!(p >= last, "monotone at {ms}");
            last = p;
        }
        // ease-out: more than half the way in the first half of the time
        assert!(ease_out(SHIFT_MS / 2, SHIFT_MS) > 0.75);
        assert_eq!(tween(0, 112, 0, SHIFT_MS), 0);
        assert_eq!(tween(0, 112, SHIFT_MS, SHIFT_MS), 112);
        assert_eq!(tween(112, -112, SHIFT_MS, SHIFT_MS), -112);
        let mut last = 112;
        for ms in 0..=SHIFT_MS {
            let v = tween(112, -112, ms, SHIFT_MS);
            assert!(v <= last && v >= -112, "monotone at {ms}");
            last = v;
        }
    }

    #[test]
    fn move_to_slot_cases() {
        // the third card above the first
        assert_eq!(move_to_slot(3, 2, 0), Some(vec![2, 0, 1]));
        // the first card below the last
        assert_eq!(move_to_slot(3, 0, 3), Some(vec![1, 2, 0]));
        assert_eq!(move_to_slot(3, 0, 2), Some(vec![1, 0, 2]));
        assert_eq!(move_to_slot(4, 3, 1), Some(vec![0, 3, 1, 2]));
        // dropped on its own place: nothing changes
        assert_eq!(move_to_slot(3, 1, 1), None);
        assert_eq!(move_to_slot(3, 1, 2), None);
        assert_eq!(move_to_slot(1, 0, 0), None);
        assert_eq!(move_to_slot(3, 5, 0), None);
        assert_eq!(move_to_slot(3, 0, 4), None);
    }

    #[test]
    fn alt_step_edges() {
        assert_eq!(alt_step(3, 0, true), None);
        assert_eq!(alt_step(3, 0, false), Some(1));
        assert_eq!(alt_step(3, 2, false), None);
        assert_eq!(alt_step(3, 2, true), Some(1));
        assert_eq!(alt_step(0, 0, false), None);
        assert_eq!(alt_step(3, 7, true), None);
    }

    #[test]
    fn click_below_threshold_is_not_drag() {
        for scale in [1.0f32, 1.5, 2.0] {
            let t = drag_threshold(scale);
            assert_eq!(t, (4.0 * scale).round() as i32);
            let mut d = Drag { row: 1, press_y: 300, y: 300, active: false };
            assert!(!d.moved(300 + t - 1, 0, t));
            assert!(!d.moved(300 - t + 1, 0, t));
            assert!(d.moved(300 + t, 0, t), "the threshold itself starts the drag");
            // once a drag, back at the press point it stays a drag
            assert!(d.moved(300, 0, t));
        }
        // scrolled while pressed: the page moved under the mouse, so the card moved
        let mut d = Drag { row: 0, press_y: 300, y: 300, active: false };
        assert!(d.moved(300, 10, 4));
        assert_eq!(d.offset(10), 10);
    }

    #[test]
    fn autoscroll_edges() {
        assert_eq!(autoscroll(5, 600, 32, 12), -12);
        assert_eq!(autoscroll(-40, 600, 32, 12), -12);
        assert_eq!(autoscroll(32, 600, 32, 12), 0);
        assert_eq!(autoscroll(300, 600, 32, 12), 0);
        assert_eq!(autoscroll(568, 600, 32, 12), 0);
        assert_eq!(autoscroll(569, 600, 32, 12), 12);
        assert_eq!(autoscroll(900, 600, 32, 12), 12);
    }

    #[test]
    fn add_panel_and_open_claude_hit_all_scales() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let w = (WIDTH_DP * scale) as i32;
            let kinds = [AccountKind::Api, AccountKind::Subscription];
            let closed = layout(&kinds, w, scale, true, true);
            let l = layout_with(&kinds, w, scale, true, true, true);
            no_overlap(&l, scale);
            for c in [Ctl::AddName, Ctl::AddCreate, Ctl::AddCancel, Ctl::AccOpen(0), Ctl::AccOpen(1), Ctl::AddAccount] {
                let (x, y) = center(&l, c);
                assert_eq!(l.hit(x, y), Some(c), "{c:?} at {scale}");
            }
            assert!(closed.rect(Ctl::AddName).is_none());
            // the panel pushes the cards down by its height and sits above them
            let p = (ADD_PANEL_DP * scale).round() as i32;
            assert_eq!(l.cards()[0].y, closed.cards()[0].y + p);
            let panel = l.labels.iter().find(|(_, k)| *k == Label::AddPanel).unwrap().0;
            assert!(panel.y + panel.h <= l.cards()[0].y);
            for (r, k) in &l.labels {
                if matches!(k, Label::AddTitle | Label::AddFolder | Label::AddLogin | Label::AddError) {
                    assert!(r.y >= panel.y && r.y + r.h <= panel.y + panel.h, "{k:?} at {scale}");
                }
            }
            // Open Claude Code sits in the second row of the card, right of the budget and its label
            let (b, o) = (l.rect(Ctl::AccBudget(0)).unwrap(), l.rect(Ctl::AccOpen(0)).unwrap());
            assert!(b.x + b.w + (80.0 * scale) as i32 <= o.x, "{scale}");
            assert_eq!(Ctl::AccOpen(1).row(), Some(1));
        }
    }
}
