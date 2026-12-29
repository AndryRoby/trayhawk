// Colours of the windows: three looks (Calm, Classic, Bold), each light and dark. Only colours are here; what a look
// draws in another place (the hawk, the large numbers, the inverted card) is in crate::window and crate::settings_window.
// A state never depends on its colour alone: next to it stands a word, a sign, another shape or a filled label.
use crate::config::Look;

/// The two colours of TrayHawk.
pub const YELLOW: u32 = 0xF6_B9_1C;
pub const INK: u32 = 0x17_13_0F;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub look: Look,
    pub dark: bool,
    pub background: u32,
    pub panel: u32,
    pub line: u32,
    pub text: u32,
    pub muted: u32,
    pub faint: u32,
    pub hover: u32,
    /// Icons, links and small headings.
    pub accent: u32,
    /// A chosen button or a ticked box, and the text on it.
    pub fill: u32,
    pub on_fill: u32,
    /// The outline of a field, a card or a button with the focus, and the bar at the selected session.
    pub outline: u32,
    pub mark: u32,
    /// Inside of a text field.
    pub field: u32,
    /// Limit bars: the empty part, the filled part and the large number while nothing is wrong, the small tick at its end.
    pub track: u32,
    pub bar: u32,
    pub number: u32,
    pub tick: u32,
    /// Behind the letters a search found.
    pub found: u32,
    /// A session that is done.
    pub dot: u32,
    /// Usage went up (orange).
    pub warn: u32,
    /// Runs (green).
    pub ok: u32,
    /// Waits for your reply (blue).
    pub reply: u32,
    pub error: u32,
    /// Scrollbar: the track (only under the mouse) and the thumb at rest, under the mouse and while dragged.
    pub scroll_track: u32,
    pub scroll_thumb: u32,
    pub scroll_thumb_hover: u32,
    pub scroll_thumb_drag: u32,
}

/// The inverted card of an account in the Bold look: its background, everything written on it and the bar's empty part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    pub background: u32,
    pub text: u32,
    pub track: u32,
}

impl Theme {
    pub fn new(dark: bool, look: Look) -> Theme {
        let base = if dark {
            Theme {
                look,
                dark,
                background: 0x1C_1C_1C,
                panel: 0x24_24_24,
                line: 0x38_38_38,
                text: 0xF2_F2_F2,
                muted: 0xB4_B4_B4,
                faint: 0x90_90_90,
                hover: 0x30_30_30,
                accent: YELLOW,
                fill: YELLOW,
                on_fill: INK,
                outline: YELLOW,
                mark: YELLOW,
                field: 0x1C_1C_1C,
                track: 0x45_45_45,
                bar: YELLOW,
                number: 0xF2_F2_F2,
                tick: 0xF2_F2_F2,
                found: 0x6B_54_12,
                dot: 0x8A_8A_8A,
                warn: 0xFF_A2_4A,
                ok: 0x5F_D6_8E,
                reply: 0x6C_B8_FF,
                error: 0xFF_7B_7B,
                scroll_track: 0x2B_2B_2B,
                scroll_thumb: 0x8A_8A_8A,
                scroll_thumb_hover: 0xA4_A4_A4,
                scroll_thumb_drag: 0xC0_C0_C0,
            }
        } else {
            Theme {
                look,
                dark,
                background: 0xF3_F3_F3,
                panel: 0xFF_FF_FF,
                line: 0xE0_E0_E0,
                text: 0x1B_1B_1B,
                muted: 0x5E_5E_5E,
                faint: 0x68_68_68,
                hover: 0xEE_EE_EE,
                accent: 0x7A_52_00,
                fill: YELLOW,
                on_fill: INK,
                outline: INK,
                mark: INK,
                field: 0xF3_F3_F3,
                track: 0xDD_DD_DD,
                bar: YELLOW,
                number: 0x1B_1B_1B,
                tick: 0x1B_1B_1B,
                found: 0xFF_E0_8A,
                dot: 0x8A_8A_8A,
                warn: 0xB0_51_00,
                ok: 0x10_74_3D,
                reply: 0x00_5F_B8,
                error: 0xC4_2B_1C,
                scroll_track: 0xE8_E8_E8,
                scroll_thumb: 0x8A_8A_8A,
                scroll_thumb_hover: 0x6A_6A_6A,
                scroll_thumb_drag: 0x50_50_50,
            }
        };
        match look {
            // the yellow bar at the selected session is a darker gold on white
            Look::Calm if !dark => Theme { mark: 0x96_6C_00, ..base },
            _ => base,
        }
    }

    pub fn bold(&self) -> bool {
        self.look == Look::Bold
    }

    /// The left panel and the right header. Bold: yellow with everything in ink (light), or ink with yellow (dark).
    pub fn side(&self) -> Theme {
        if !self.bold() {
            return *self;
        }
        if self.dark {
            return Theme { background: INK, panel: INK, number: YELLOW, warn: YELLOW, field: 0x24_20_1C, ..*self };
        }
        Theme {
            background: YELLOW,
            panel: YELLOW,
            line: 0xC9_92_08,
            text: INK,
            muted: 0x3D_2F_0B,
            faint: 0x3D_2F_0B,
            hover: 0xFF_D2_57,
            accent: INK,
            fill: INK,
            on_fill: YELLOW,
            field: 0xFF_F1_CC,
            track: 0xD3_9B_10,
            bar: INK,
            number: INK,
            tick: INK,
            found: 0xFF_F1_CC,
            dot: INK,
            warn: INK,
            ok: INK,
            reply: INK,
            error: 0x86_12_08,
            scroll_track: 0xE3_A8_12,
            scroll_thumb: 0x8A_65_08,
            scroll_thumb_hover: 0x5E_44_05,
            scroll_thumb_drag: 0x3D_2F_0B,
            ..*self
        }
    }

    /// The page of the settings window. Bold: the whole page yellow or ink, the cards stay white or grey.
    pub fn page(&self) -> Theme {
        match (self.bold(), self.dark) {
            (false, _) => *self,
            (true, true) => Theme { background: INK, ..*self },
            (true, false) => Theme {
                background: YELLOW,
                line: 0xD8_D0_BC,
                muted: 0x3D_2F_0B,
                faint: 0x57_43_0C,
                accent: INK,
                fill: INK,
                on_fill: YELLOW,
                error: 0x86_12_08,
                ..*self
            },
        }
    }

    /// The Bold look: an account that runs out before its reset (`red` false) or is nearly used up (`red`).
    pub fn card(&self, red: bool) -> Card {
        match (red, self.dark) {
            (false, true) => Card { background: YELLOW, text: INK, track: 0xC9_92_08 },
            (false, false) => Card { background: INK, text: YELLOW, track: 0x5A_47_12 },
            (true, true) => Card { background: 0xFF_6B_5E, text: INK, track: 0xC4_45_3A },
            (true, false) => Card { background: 0xA8_1F_12, text: 0xFF_FF_FF, track: 0xD8_6B_5E },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::contrast;

    const LOOKS: [Look; 3] = [Look::Calm, Look::Classic, Look::Bold];

    #[test]
    fn text_is_readable_in_all_six() {
        for look in LOOKS {
            for dark in [false, true] {
                let t = Theme::new(dark, look);
                let mut pairs: Vec<(String, u32, u32)> = Vec::new();
                for (part, th) in [("window", t), ("side", t.side()), ("page", t.page())] {
                    for (name, c) in [
                        ("text", th.text),
                        ("muted", th.muted),
                        ("faint", th.faint),
                        ("accent", th.accent),
                        ("warn", th.warn),
                        ("ok", th.ok),
                        ("reply", th.reply),
                        ("error", th.error),
                        ("number", th.number),
                    ] {
                        // the settings page writes these on its cards only; there the error row is on the page
                        let skip_page = part == "page" && !["text", "muted", "faint", "error"].contains(&name);
                        if !skip_page {
                            pairs.push((format!("{part} {name} on background"), c, th.background));
                        }
                        // the right side has no panel of its own
                        pairs.push((format!("{part} {name} on panel"), c, th.panel));
                    }
                    pairs.push((format!("{part} text on hover"), th.text, th.hover));
                    pairs.push((format!("{part} muted on hover"), th.muted, th.hover));
                    pairs.push((format!("{part} ok on hover"), th.ok, th.hover));
                    pairs.push((format!("{part} on fill"), th.on_fill, th.fill));
                    pairs.push((format!("{part} text on found"), th.text, th.found));
                    pairs.push((format!("{part} text on field"), th.text, th.field));
                    pairs.push((format!("{part} faint on field"), th.faint, th.field));
                }
                for red in [false, true] {
                    let c = t.card(red);
                    pairs.push((format!("card {red}"), c.text, c.background));
                }
                for (what, a, b) in pairs {
                    assert!(contrast(a, b) >= 4.5, "{look:?} dark {dark}: {what} {:.2}", contrast(a, b));
                }
                // shapes: the bar at the selected session, the outline of the focus, the tick at the end of a bar
                for th in [t, t.side()] {
                    for (what, a, b) in [("mark", th.mark, th.hover), ("outline", th.outline, th.panel), ("tick", th.tick, th.panel), ("dot", th.dot, th.panel)]
                    {
                        assert!(contrast(a, b) >= 3.0, "{look:?} dark {dark}: {what} {:.2}", contrast(a, b));
                    }
                }
            }
        }
    }

    #[test]
    fn states_differ_where_colour_carries_them() {
        for look in [Look::Calm, Look::Classic] {
            for dark in [false, true] {
                let t = Theme::new(dark, look);
                let all = [t.text, t.warn, t.error, t.ok, t.reply, t.dot];
                for (i, a) in all.iter().enumerate() {
                    assert!(all[i + 1..].iter().all(|b| a != b), "{look:?} dark {dark}");
                }
            }
        }
        for dark in [false, true] {
            let t = Theme::new(dark, Look::Bold);
            assert_ne!(t.card(false).background, t.card(true).background);
            assert_ne!(t.card(false).background, t.side().panel);
        }
    }

    #[test]
    fn only_bold_changes_its_side() {
        for dark in [false, true] {
            assert_eq!(Theme::new(dark, Look::Calm).side(), Theme::new(dark, Look::Calm));
            assert_eq!(Theme::new(dark, Look::Classic).page(), Theme::new(dark, Look::Classic));
            assert_eq!(Theme::new(dark, Look::Bold).side().panel, if dark { INK } else { YELLOW });
        }
    }
}
