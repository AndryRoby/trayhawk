// The menus of the tray icon and of an account header in the colours of the look: ordinary Windows menus whose items are
// drawn here (owner draw), so keyboard, submenus and closing stay as everywhere. A screen reader gets the text of every
// item through MSAAMENUINFO, the first letter still picks an item.
use crate::config::Look;
use crate::draw::{cref, Canvas, Font, Rect, Theme, INK, YELLOW};
use crate::ffi::*;
use crate::tray_menu::MenuItem;
use std::ptr::null_mut;

/// What Windows keeps for one item and gives back to be drawn; the first three fields are MSAAMENUINFO.
#[repr(C)]
pub struct Drawn {
    msaa: u32,
    len: u32,
    text16: *const u16,
    item: MenuItem,
    text: Vec<u16>,
}

const MSAA_MENU_SIG: u32 = 0xAA0D_F00D;

/// One popup of an open menu: its handle and its items in order.
struct Popup {
    menu: HMENU,
    // boxed: Windows keeps the address of every item while the list still grows
    #[allow(clippy::vec_box)]
    items: Vec<Box<Drawn>>,
}

/// A menu ready to be shown. Destroyed with everything it draws from when dropped.
pub struct Menu {
    popups: Vec<Popup>,
    brush: HGDIOBJ,
}

/// Colours of a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub background: u32,
    pub text: u32,
    pub faint: u32,
    pub line: u32,
    pub accent: u32,
    /// The item under the mouse or chosen by the keyboard.
    pub chosen: u32,
    pub chosen_text: u32,
}

pub fn colors(theme: &Theme) -> Colors {
    let th = theme.side();
    let (chosen, chosen_text) = match (theme.look, theme.dark) {
        (Look::Calm, _) => (th.hover, th.text),
        (Look::Bold, false) => (INK, YELLOW),
        _ => (YELLOW, INK),
    };
    // on yellow the disabled text cannot get paler and stay readable: it is brown like the small text
    Colors { background: th.panel, text: th.text, faint: th.faint, line: th.line, accent: th.accent, chosen, chosen_text }
}

pub struct Fonts<'a> {
    pub text: &'a Font,
    pub icons: &'a Font,
}

/// Height of an item and of a separator (logical px), the column of the check mark and the room for the arrow.
const ITEM_DP: f32 = 32.0;
const LINE_DP: f32 = 9.0;
const CHECK_DP: f32 = 36.0;
const RIGHT_DP: f32 = 34.0;

impl Menu {
    pub fn new(items: &[MenuItem], theme: &Theme) -> Option<Menu> {
        let brush = unsafe { CreateSolidBrush(cref(colors(theme).background)) };
        let mut m = Menu { popups: Vec::new(), brush };
        m.append(items)?;
        // the whole popup, its edge and its submenus in the background of the look
        let info =
            MENUINFO { cbSize: std::mem::size_of::<MENUINFO>() as u32, fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS, hbrBack: brush, ..Default::default() };
        unsafe { SetMenuInfo(m.handle(), &info) };
        Some(m)
    }

    /// Creates the popup for `items` (its children after it) and returns its handle.
    fn append(&mut self, items: &[MenuItem]) -> Option<HMENU> {
        let menu = unsafe { CreatePopupMenu() };
        if menu == 0 {
            return None;
        }
        let at = self.popups.len();
        self.popups.push(Popup { menu, items: Vec::new() });
        for it in items {
            let text = ws(&it.text);
            let mut d = Box::new(Drawn { msaa: MSAA_MENU_SIG, len: text.len() as u32 - 1, text16: null_mut(), item: it.clone(), text });
            d.text16 = d.text.as_ptr();
            let gray = if it.enabled { 0 } else { MF_GRAYED };
            let (flags, id) = if it.separator {
                (MF_SEPARATOR, 0)
            } else if !it.children.is_empty() {
                (MF_POPUP | gray, self.append(&it.children)? as usize)
            } else {
                (gray | if it.checked { MF_CHECKED } else { 0 }, it.id as usize)
            };
            // the box does not move when the list grows: Windows keeps this address as the data of the item
            unsafe { AppendMenuW(menu, flags | MF_OWNERDRAW, id, &*d as *const Drawn as *const u16) };
            self.popups[at].items.push(d);
        }
        Some(menu)
    }

    pub fn handle(&self) -> HMENU {
        self.popups.first().map_or(0, |p| p.menu)
    }

    /// WM_MENUCHAR: the item of the open popup whose text starts with the typed letter, as Windows does it for items it
    /// draws itself. One match is run, several are walked through from the chosen one.
    pub fn letter(&self, menu: HMENU, c: char, chosen: Option<usize>) -> Option<(usize, bool)> {
        let p = self.popups.iter().find(|p| p.menu == menu)?;
        let want = crate::search::fold(&c.to_string());
        let hits: Vec<usize> = (0..p.items.len())
            .filter(|&i| {
                let it = &p.items[i].item;
                !it.separator && it.enabled && !want.is_empty() && crate::search::fold(&it.text).starts_with(&want)
            })
            .collect();
        let next = hits.iter().find(|&&i| chosen.is_none_or(|k| i > k)).or(hits.first())?;
        Some((*next, hits.len() == 1))
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // the first popup destroys its submenus
        unsafe {
            DestroyMenu(self.handle());
            DeleteObject(self.brush);
        }
    }
}

/// The item behind the data Windows gives back (WM_MEASUREITEM, WM_DRAWITEM); None when it is not ours.
///
/// # Safety
/// `data` must be the item data of an owner-drawn item of an open `Menu`.
pub unsafe fn item_of<'a>(data: usize) -> Option<&'a MenuItem> {
    let d = (data as *const Drawn).as_ref()?;
    (d.msaa == MSAA_MENU_SIG).then_some(&d.item)
}

/// Width and height of an item in pixels (Windows adds the width of its own check mark to what it is told).
pub fn measure(p: &Canvas, fonts: &Fonts, it: &MenuItem, scale: f32) -> (i32, i32) {
    let dp = |v: f32| (v * scale).round() as i32;
    if it.separator {
        return (dp(80.0), dp(LINE_DP));
    }
    (dp(CHECK_DP) + p.text_width(fonts.text, &it.text) + dp(RIGHT_DP), dp(ITEM_DP))
}

/// Draws an item into the rectangle `r` of a canvas.
pub fn draw(p: &Canvas, fonts: &Fonts, it: &MenuItem, chosen: bool, theme: &Theme, scale: f32, r: Rect) {
    let c = colors(theme);
    let dp = |v: f32| (v * scale).round() as i32;
    p.fill(r, c.background);
    if it.separator {
        p.fill(Rect { x: r.x + dp(12.0), y: r.y + r.h / 2, w: r.w - dp(24.0), h: dp(1.0).max(1) }, c.line);
        return;
    }
    if chosen {
        let (mx, my) = (dp(4.0), dp(1.0));
        p.round_rect(
            Rect { x: r.x + mx, y: r.y + my, w: r.w - 2 * mx, h: r.h - 2 * my },
            dp(5.0) as f32,
            if it.enabled { c.chosen } else { theme.side().hover },
        );
    }
    let ink = match (it.enabled, chosen) {
        (false, _) => c.faint,
        (true, true) => c.chosen_text,
        (true, false) => c.text,
    };
    if it.checked {
        let mark = if chosen { ink } else { c.accent };
        let o = Rect { x: r.x + dp(4.0), y: r.y, w: dp(CHECK_DP - 8.0), h: r.h };
        if it.one_of {
            p.circle(o.x + o.w / 2, r.y + r.h / 2, 3.5 * scale, mark);
        } else {
            p.text(fonts.icons, mark, "\u{E73E}", o, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }
    let x = r.x + dp(CHECK_DP);
    p.text(fonts.text, ink, &it.text, Rect { x, y: r.y, w: r.x + r.w - x - dp(8.0), h: r.h }, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    if !it.children.is_empty() {
        p.text(fonts.icons, ink, "\u{E76C}", Rect { x: r.x + r.w - dp(28.0), y: r.y, w: dp(20.0), h: r.h }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::contrast;

    fn item(id: u32, text: &str) -> MenuItem {
        MenuItem { id, text: text.into(), enabled: true, ..Default::default() }
    }

    #[test]
    fn items_are_readable_in_all_six() {
        for look in Look::ALL {
            for dark in [false, true] {
                let c = colors(&Theme::new(dark, look));
                for (what, a, b) in
                    [("text", c.text, c.background), ("faint", c.faint, c.background), ("chosen", c.chosen_text, c.chosen), ("mark", c.accent, c.background)]
                {
                    assert!(contrast(a, b) >= 4.5, "{look:?} dark {dark}: {what} {:.2}", contrast(a, b));
                }
            }
        }
    }

    #[test]
    fn a_menu_keeps_its_items_and_letters_pick_them() {
        let sub = vec![item(20, "Calm"), item(21, "Classic"), MenuItem { enabled: false, ..item(22, "Closed") }];
        let items = vec![
            item(1, "Show"),
            item(2, "Settings"),
            MenuItem { children: sub, ..item(0, "Look") },
            MenuItem { separator: true, ..Default::default() },
            item(4, "\u{160}koda"),
        ];
        let theme = Theme::new(true, Look::Bold);
        let m = Menu::new(&items, &theme).unwrap();
        assert_eq!(m.popups.len(), 2);
        let h = m.handle();
        // three start with s: walked through from the chosen one
        assert_eq!(m.letter(h, 's', None), Some((0, false)));
        assert_eq!(m.letter(h, 'S', Some(0)), Some((1, false)));
        assert_eq!(m.letter(h, 's', Some(1)), Some((4, false)));
        assert_eq!(m.letter(h, 's', Some(4)), Some((0, false)));
        assert_eq!(m.letter(h, 'l', None), Some((2, true)));
        assert_eq!(m.letter(h, 'x', None), None);
        assert_eq!(m.letter(m.popups[1].menu, 'c', None), Some((0, false)), "a grayed item is skipped: {:?}", m.letter(m.popups[1].menu, 'c', Some(1)));
        // the data of each item gives the item back, with its text for a screen reader
        for p in &m.popups {
            for d in &p.items {
                let got = unsafe { item_of(&**d as *const Drawn as usize) }.unwrap();
                assert_eq!(got, &d.item);
                let text = unsafe { std::slice::from_raw_parts(d.text16, d.len as usize) };
                assert_eq!(String::from_utf16_lossy(text), d.item.text);
            }
        }
        assert_eq!(unsafe { item_of(0) }, None);
    }

    #[test]
    fn items_are_measured_and_drawn_inside_their_place() {
        for scale in [1.0, 1.5, 2.5] {
            let p = Canvas::new(600, 100).unwrap();
            let (text, icons) = (Font::new((14.0 * scale) as i32, FW_NORMAL), crate::draw::icon_font((14.0 * scale) as i32, false));
            let fonts = Fonts { text: &text, icons: &icons };
            let theme = Theme::new(false, Look::Bold);
            let it = MenuItem { checked: true, ..item(1, "Open config folder") };
            let (w, h) = measure(&p, &fonts, &it, scale);
            assert!(w > 0 && w < 600 && h < 100);
            p.fill(Rect { x: 0, y: 0, w: 600, h: 100 }, 0x12_34_56);
            draw(&p, &fonts, &it, true, &theme, scale, Rect { x: 0, y: 0, w, h });
            let px = p.pixels();
            assert!((0..100).all(|y| (0..600).all(|x| (x < w && y < h) || px[(y * 600 + x) as usize] & 0xFF_FFFF == 0x12_34_56)));
            assert!(px.iter().any(|&c| c & 0xFF_FFFF == INK));
        }
    }

    #[test]
    fn structures_have_the_size_windows_expects() {
        use std::mem::size_of;
        if cfg!(target_pointer_width = "64") {
            assert_eq!((size_of::<MENUINFO>(), size_of::<MEASUREITEMSTRUCT>(), size_of::<DRAWITEMSTRUCT>()), (40, 32, 64));
        }
        assert_eq!(size_of::<TEXTMETRICW>(), 60);
    }
}
