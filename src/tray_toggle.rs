// One click on the tray icon toggles the window: first click shows it, the next click hides it.
// Pure decision logic without Win32 so it can be tested. The Win32 window only supplies events and the time in ms.
//
// When the icon is pressed, the taskbar (not our window) becomes the foreground window. "In front" therefore
// means: the window is in the foreground, or it lost activation less than 300 ms ago (the press on the taskbar
// took it). The state is sampled when the button goes down (WM_LBUTTONDOWN on the icon) and the click
// (WM_LBUTTONUP) uses it, so even a long button hold does not change the result.

/// Until this long after losing activation the window still counts as being in front.
pub const GUARD_MS: u64 = 300;
/// The state from a press is valid for the release for at most this long.
const PRESS_MS: u64 = 3_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The window is visible and in front: hide it.
    Hide,
    /// The window is hidden, minimized or behind others: show it and bring it to the front.
    Show,
}

/// What the X of the window (or Alt+F4) does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnClose {
    /// The icon is in the tray: only the window goes away, alerts and the history of the limits go on. Quit is in the
    /// menu of the icon.
    Hide,
    /// No icon (the taskbar has not accepted it): nothing could bring a hidden window back, so TrayHawk ends.
    Quit,
}

pub fn on_close(icon_in_tray: bool) -> OnClose {
    if icon_in_tray {
        OnClose::Hide
    } else {
        OnClose::Quit
    }
}

#[derive(Debug, Default)]
pub struct TrayToggle {
    deactivated_at: Option<u64>,
    pressed: Option<(u64, bool)>,
}

impl TrayToggle {
    pub fn activated(&mut self) {
        self.deactivated_at = None;
    }

    pub fn deactivated(&mut self, t: u64) {
        self.deactivated_at = Some(t);
    }

    fn in_front(&self, t: u64, foreground: bool) -> bool {
        foreground || self.deactivated_at.is_some_and(|d| t.saturating_sub(d) < GUARD_MS)
    }

    /// Button down on the icon: remembers whether the window was in front.
    pub fn press(&mut self, t: u64, foreground: bool) {
        self.pressed = Some((t, self.in_front(t, foreground)));
    }

    /// Click (button released on the icon). `foreground` = our window is the foreground window now.
    pub fn click(&mut self, t: u64, visible: bool, minimized: bool, foreground: bool) -> Action {
        let from_press = self.pressed.take().filter(|(ts, _)| t.saturating_sub(*ts) <= PRESS_MS).map(|(_, v)| v);
        let in_front = from_press.unwrap_or(false) || self.in_front(t, foreground);
        if visible && !minimized && in_front {
            Action::Hide
        } else {
            Action::Show
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deactivation_then_click_edges_299_300() {
        let mut p = TrayToggle::default();
        p.deactivated(1_000);
        assert_eq!(p.click(1_299, true, false, false), Action::Hide);
        let mut p = TrayToggle::default();
        p.deactivated(1_000);
        assert_eq!(p.click(1_300, true, false, false), Action::Show);
    }

    #[test]
    fn click_then_deactivation() {
        // the window is still in front at click time: it hides, the deactivation only arrives after hiding
        let mut p = TrayToggle::default();
        assert_eq!(p.click(1_000, true, false, true), Action::Hide);
        p.deactivated(1_005);
        // the next click on the hidden window shows it, even within 300 ms
        assert_eq!(p.click(1_100, false, false, false), Action::Show);
    }

    #[test]
    fn press_keeps_state_during_long_hold() {
        let mut p = TrayToggle::default();
        p.deactivated(1_000);
        p.press(1_010, false);
        // button held for 800 ms: the state from the press decides
        assert_eq!(p.click(1_810, true, false, false), Action::Hide);
        // press 299 and 300 ms after the deactivation
        let mut p = TrayToggle::default();
        p.deactivated(2_000);
        p.press(2_299, false);
        assert_eq!(p.click(2_400, true, false, false), Action::Hide);
        let mut p = TrayToggle::default();
        p.deactivated(2_000);
        p.press(2_300, false);
        assert_eq!(p.click(2_400, true, false, false), Action::Show);
    }

    #[test]
    fn old_press_is_ignored() {
        let mut p = TrayToggle::default();
        p.press(1_000, true);
        assert_eq!(p.click(4_001, true, false, false), Action::Show);
        // a press is used up by one click
        let mut p = TrayToggle::default();
        p.press(1_000, true);
        assert_eq!(p.click(1_050, true, false, false), Action::Hide);
        assert_eq!(p.click(1_100, true, false, false), Action::Show);
    }

    #[test]
    fn hidden_minimized_and_behind_are_shown() {
        let mut p = TrayToggle::default();
        assert_eq!(p.click(10, false, false, false), Action::Show);
        assert_eq!(p.click(10, false, false, true), Action::Show);
        assert_eq!(p.click(10, true, true, true), Action::Show);
        // behind: visible, but it lost activation long ago
        p.deactivated(0);
        assert_eq!(p.click(5_000, true, false, false), Action::Show);
        // activated again and in front: hide
        p.activated();
        assert_eq!(p.click(5_100, true, false, true), Action::Hide);
    }

    #[test]
    fn closing_hides_only_when_the_icon_can_bring_the_window_back() {
        assert_eq!(on_close(true), OnClose::Hide);
        assert_eq!(on_close(false), OnClose::Quit);
        // the window hidden by the X: the next click on the icon shows it, even right after it lost activation
        let mut p = TrayToggle::default();
        p.deactivated(1_000);
        assert_eq!(p.click(1_050, false, false, false), Action::Show);
    }

    #[test]
    fn activation_cancels_deactivation() {
        let mut p = TrayToggle::default();
        p.deactivated(1_000);
        p.activated();
        assert_eq!(p.click(1_100, true, false, false), Action::Show);
    }
}
