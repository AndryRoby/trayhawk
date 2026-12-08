// The settings window without Win32: what is on it, where (in pixels at a scale) and what a click hits.
// One page: Accounts (one card per folder in config.json, then a path field with Add and Browse), then General
// (language, appearance, notifications, start with Windows), then a footer. The window draws exactly these rectangles.
use crate::config::{AccountKind, LangSetting, ThemeSetting};
use crate::draw::Rect;

/// Logical width of the window content.
pub const WIDTH_DP: f32 = 720.0;
/// Logical height of the window content.
pub const HEIGHT_DP: f32 = 660.0;
pub const NOTIFY_KEYS: [&str; 3] = ["waiting", "started", "finished"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ctl {
    AccName(usize),
    AccKind(usize, AccountKind),
    AccBudget(usize),
    AccWatch(usize),
    AccHooks(usize),
    AccRemove(usize),
    AddPath,
    AddOk,
    AddBrowse,
    Lang(LangSetting),
    Theme(ThemeSetting),
    Notify(usize),
    Startup,
    OpenConfig,
}

/// What is drawn without being clickable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Label {
    Title,
    SectionAccounts,
    SectionGeneral,
    /// The card behind account i.
    Card(usize),
    /// The folder path of account i (small, muted).
    AccPath(usize),
    RowLang,
    RowTheme,
    RowNotify,
    RowStartup,
    SavedNote,
    /// The error line (config.json invalid, save failed).
    Error,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub controls: Vec<(Rect, Ctl)>,
    pub labels: Vec<(Rect, Label)>,
    /// Height of the whole page in pixels.
    pub height: i32,
}

impl Layout {
    pub fn hit(&self, x: i32, y: i32) -> Option<Ctl> {
        self.controls.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, c)| *c)
    }
    pub fn rect(&self, c: Ctl) -> Option<Rect> {
        self.controls.iter().find(|(_, x)| *x == c).map(|(r, _)| *r)
    }
}

fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

/// The page at `scale` for the accounts (their kinds decide whether a budget field is shown), `width` pixels wide.
pub fn layout(kinds: &[AccountKind], width: i32, scale: f32, error: bool) -> Layout {
    let p = |v: f32| (v * scale).round() as i32;
    let mut l = Layout::default();
    let (pad, inner) = (p(24.0), width - 2 * p(24.0));
    let mut y = p(16.0);
    l.labels.push((r(pad, y, inner, p(32.0)), Label::Title));
    y += p(36.0);
    if error {
        l.labels.push((r(pad, y, inner, p(20.0)), Label::Error));
        y += p(24.0);
    }
    l.labels.push((r(pad, y, inner, p(24.0)), Label::SectionAccounts));
    y += p(30.0);
    for (i, kind) in kinds.iter().enumerate() {
        let card = r(pad, y, inner, p(80.0));
        l.labels.push((card, Label::Card(i)));
        let (x0, y1, y2) = (pad + p(12.0), y + p(8.0), y + p(44.0));
        l.controls.push((r(x0, y1, p(200.0), p(30.0)), Ctl::AccName(i)));
        let kx = x0 + p(212.0);
        l.controls.push((r(kx, y1, p(110.0), p(30.0)), Ctl::AccKind(i, AccountKind::Subscription)));
        l.controls.push((r(kx + p(110.0), y1, p(60.0), p(30.0)), Ctl::AccKind(i, AccountKind::Api)));
        l.controls.push((r(kx + p(184.0), y1, p(110.0), p(30.0)), Ctl::AccWatch(i)));
        l.controls.push((r(pad + inner - p(44.0), y1, p(32.0), p(30.0)), Ctl::AccRemove(i)));
        let hooks_w = p(200.0);
        let hooks_x = pad + inner - p(12.0) - hooks_w;
        l.controls.push((r(hooks_x, y2, hooks_w, p(28.0)), Ctl::AccHooks(i)));
        let path_w = if *kind == AccountKind::Api {
            l.controls.push((r(hooks_x - p(8.0) - p(170.0), y2, p(90.0), p(28.0)), Ctl::AccBudget(i)));
            hooks_x - p(186.0) - x0
        } else {
            hooks_x - p(8.0) - x0
        };
        l.labels.push((r(x0, y2, path_w.max(0), p(28.0)), Label::AccPath(i)));
        y += p(88.0);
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
    row(&mut l, y, Label::RowNotify);
    for k in 0..NOTIFY_KEYS.len() {
        l.controls.push((r(cx + k as i32 * p(130.0), y, p(124.0), p(32.0)), Ctl::Notify(k)));
    }
    y += p(40.0);
    row(&mut l, y, Label::RowStartup);
    l.controls.push((r(cx, y, inner - p(188.0), p(32.0)), Ctl::Startup));
    y += p(48.0);
    l.labels.push((r(pad, y, inner - p(180.0), p(28.0)), Label::SavedNote));
    l.controls.push((r(pad + inner - p(170.0), y, p(170.0), p(28.0)), Ctl::OpenConfig));
    y += p(44.0);
    l.height = y;
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn center(l: &Layout, c: Ctl) -> (i32, i32) {
        let r = l.rect(c).unwrap_or_else(|| panic!("{c:?}"));
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn settings_hit_test() {
        for scale in [1.0, 1.5, 2.0] {
            let w = (WIDTH_DP * scale) as i32;
            let l = layout(&[AccountKind::Subscription, AccountKind::Api], w, scale, false);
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
                Ctl::OpenConfig,
            ];
            for c in all {
                let (x, y) = center(&l, c);
                assert_eq!(l.hit(x, y), Some(c), "scale {scale}");
                let r = l.rect(c).unwrap();
                assert!(r.x >= 0 && r.x + r.w <= w, "{c:?} inside the width at {scale}");
            }
            // a subscription has no budget field
            assert!(l.rect(Ctl::AccBudget(0)).is_none());
            // nothing overlaps
            for (i, (a, ca)) in l.controls.iter().enumerate() {
                for (b, cb) in &l.controls[i + 1..] {
                    let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                    assert!(apart, "{ca:?} overlaps {cb:?} at {scale}");
                }
            }
            assert_eq!(l.hit(1, 1), None);
        }
        // three accounts and the error line fit into the window at 100 %
        let l = layout(&[AccountKind::Subscription, AccountKind::Subscription, AccountKind::Api], WIDTH_DP as i32, 1.0, true);
        assert!(l.height <= HEIGHT_DP as i32, "{}", l.height);
    }
}
