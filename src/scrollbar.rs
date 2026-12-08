// A scrollbar drawn by the window itself (thin like Windows 11, wider under the mouse).
// This module is the pure logic without Win32: thumb size and position, dragging, paging, the wheel and hit tests.
// All values are physical pixels; the window converts logical sizes with its DPI scale before calling in.

/// Geometry of one scrollbar: the scrolled content, the visible part and the track the thumb moves in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    /// Height of the whole content.
    pub content: i32,
    /// Height of the visible part.
    pub viewport: i32,
    /// Top and height of the track.
    pub track_y: i32,
    pub track_h: i32,
    /// Smallest thumb height (a very long content still gets a thumb that can be grabbed).
    pub min_thumb: i32,
}

impl Metrics {
    /// Largest scroll offset of this content.
    pub fn max(&self) -> i32 {
        max_offset(self.content, self.viewport)
    }
}

/// Largest scroll offset: how much of the content does not fit.
pub fn max_offset(content: i32, viewport: i32) -> i32 {
    (content - viewport).max(0)
}

/// Keeps an offset between 0 and max.
pub fn clamp(offset: i32, max: i32) -> i32 {
    offset.clamp(0, max.max(0))
}

/// Thumb top and height for an offset; None when nothing can be scrolled (no thumb is drawn).
/// The height is proportional to viewport / content, rounded down (content 1000, viewport 250, track 250: 62 px),
/// at least `min_thumb` and at most the track. The top is rounded to the nearest pixel, so offset 0 puts the thumb at the
/// start of the track and offset max exactly at its end.
pub fn thumb(m: &Metrics, offset: i32) -> Option<(i32, i32)> {
    let max = m.max();
    if max == 0 || m.track_h <= 0 || m.content <= 0 {
        return None;
    }
    let h = (m.track_h as i64 * m.viewport.max(0) as i64 / m.content as i64) as i32;
    let h = h.max(m.min_thumb.min(m.track_h)).min(m.track_h);
    let free = (m.track_h - h) as i64;
    let y = m.track_y + div_round(free * clamp(offset, max) as i64, max as i64) as i32;
    Some((y, h))
}

/// Offset while the thumb is dragged: the mouse at `mouse_y`, grabbed `grab_dy` px below the thumb top.
/// The inverse of `thumb`; above or below the track it stays at 0 or max.
pub fn offset_from_drag(m: &Metrics, grab_dy: i32, mouse_y: i32) -> i32 {
    let max = m.max();
    let Some((_, h)) = thumb(m, 0) else { return 0 };
    let free = (m.track_h - h) as i64;
    if free <= 0 {
        return 0;
    }
    let pos = (mouse_y - grab_dy - m.track_y) as i64;
    clamp(div_round(pos * max as i64, free).clamp(i32::MIN as i64, i32::MAX as i64) as i32, max)
}

/// What the mouse is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    None,
    /// The thumb, grabbed `grab_dy` px below its top.
    Thumb {
        grab_dy: i32,
    },
    TrackAbove,
    TrackBelow,
}

/// Extra vertical tolerance around the thumb in px.
pub const THUMB_SLACK: i32 = 2;

/// Hit test of the scrollbar whose right edge is `right`: the area is `hit_w` wide (wider than the drawn thumb, so a thin
/// bar is easy to grab), x in [right - hit_w, right), y in the track. The thumb has a tolerance of THUMB_SLACK px above and below.
pub fn hit_test(m: &Metrics, offset: i32, x: i32, y: i32, right: i32, hit_w: i32) -> Hit {
    if x < right - hit_w || x >= right || y < m.track_y || y >= m.track_y + m.track_h {
        return Hit::None;
    }
    let Some((ty, h)) = thumb(m, offset) else { return Hit::None };
    if y >= ty - THUMB_SLACK && y < ty + h + THUMB_SLACK {
        Hit::Thumb { grab_dy: y - ty }
    } else if y < ty {
        Hit::TrackAbove
    } else {
        Hit::TrackBelow
    }
}

/// One page: the viewport less two lines of overlap, at least one line.
pub fn page(viewport: i32, line: i32) -> i32 {
    (viewport - 2 * line).max(line)
}

/// One step of a click on the track towards the cursor (repeated while the button is held).
/// None when the thumb already covers the cursor or cannot move further (the repeat stops).
pub fn track_step(m: &Metrics, offset: i32, mouse_y: i32, page: i32) -> Option<i32> {
    let max = m.max();
    let (ty, h) = thumb(m, offset)?;
    let next = if mouse_y < ty {
        clamp(offset - page, max)
    } else if mouse_y >= ty + h {
        clamp(offset + page, max)
    } else {
        return None;
    };
    (next != offset).then_some(next)
}

/// Wheel deltas are summed so that fine touchpad deltas (below 120 per event) are not lost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelAccum {
    rest: i64,
}

impl WheelAccum {
    /// Adds one WM_MOUSEWHEEL delta and returns whole pixels to scroll (positive = up, towards the start).
    /// One notch (120) moves `lines_per_notch` lines of `line_px`; -1 (WHEEL_PAGESCROLL) moves `page_px`; 0 nothing.
    /// A change of direction drops the remainder of the old direction.
    pub fn feed(&mut self, delta: i32, lines_per_notch: i32, line_px: i32, page_px: i32) -> i32 {
        let unit = match lines_per_notch {
            n if n < 0 => page_px as i64,
            n => n as i64 * line_px as i64,
        };
        if unit <= 0 || delta == 0 {
            return 0;
        }
        if self.rest != 0 && (self.rest > 0) != (delta > 0) {
            self.rest = 0;
        }
        self.rest += delta as i64 * unit;
        let px = self.rest / 120;
        self.rest -= px * 120;
        px.clamp(i32::MIN as i64, i32::MAX as i64) as i32
    }

    pub fn reset(&mut self) {
        self.rest = 0;
    }
}

/// How a scrollbar is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarState {
    /// Thin thumb, no track.
    #[default]
    Rest,
    /// Mouse over the bar: wide thumb on a visible track.
    Hover,
    /// The thumb is dragged (or the track is held).
    Drag,
}

/// Drawn width of the bar: 3 logical px at rest, 8 under the mouse or while dragged.
pub fn bar_width(state: BarState, dp: impl Fn(f32) -> i32) -> i32 {
    match state {
        BarState::Rest => dp(3.0),
        BarState::Hover | BarState::Drag => dp(8.0),
    }
}

/// Scroll state of one panel: the offset, the geometry from the last drawing, how the bar looks and the wheel remainder.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollState {
    pub offset: i32,
    pub metrics: Option<Metrics>,
    pub state: BarState,
    pub wheel: WheelAccum,
}

impl ScrollState {
    /// Largest offset by the last drawing (0 before the first one).
    pub fn max(&self) -> i32 {
        self.metrics.map(|m| m.max()).unwrap_or(0)
    }

    /// Moves by `by` px within 0..=max; true when the offset changed.
    pub fn scroll_by(&mut self, by: i32) -> bool {
        self.set(self.offset.saturating_add(by))
    }

    /// Sets the offset within 0..=max; true when it changed.
    pub fn set(&mut self, offset: i32) -> bool {
        let v = clamp(offset, self.max());
        let changed = v != self.offset;
        self.offset = v;
        changed
    }
}

/// Division of signed numbers rounded to the nearest integer (halves away from zero); `b` must be positive.
fn div_round(a: i64, b: i64) -> i64 {
    if a >= 0 {
        (a + b / 2) / b
    } else {
        -((-a + b / 2) / b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(content: i32, viewport: i32, track_h: i32) -> Metrics {
        Metrics { content, viewport, track_y: 100, track_h, min_thumb: 32 }
    }

    #[test]
    fn thumb_ratio() {
        // 250 * 250 / 1000 = 62.5, rounded down to 62
        let k = m(1000, 250, 250);
        assert_eq!(k.max(), 750);
        assert_eq!(thumb(&k, 0), Some((100, 62)));
        // half a page: proportional height, no thumb without overflow
        assert_eq!(thumb(&m(1000, 500, 500), 0).unwrap().1, 250);
        assert_eq!(thumb(&m(400, 500, 500), 0), None);
        assert_eq!(thumb(&m(500, 500, 500), 0), None);
        assert_eq!(max_offset(400, 500), 0);
    }

    #[test]
    fn smallest_thumb() {
        assert_eq!(thumb(&m(100_000, 250, 250), 0).unwrap().1, 32);
        // a track shorter than the smallest thumb: the thumb fills the track and does not overflow it
        let k = m(100_000, 20, 20);
        assert_eq!(thumb(&k, 0), Some((100, 20)));
        assert_eq!(offset_from_drag(&k, 0, 150), 0);
        // huge numbers do not overflow
        let big = Metrics { content: i32::MAX, viewport: 1000, track_y: 0, track_h: 1000, min_thumb: 32 };
        let (y, h) = thumb(&big, big.max()).unwrap();
        assert_eq!(y + h, 1000);
    }

    #[test]
    fn start_and_end_of_the_track() {
        let k = m(1000, 250, 250);
        let (y0, h) = thumb(&k, 0).unwrap();
        assert_eq!(y0, k.track_y);
        let (y1, _) = thumb(&k, k.max()).unwrap();
        assert_eq!(y1 + h, k.track_y + k.track_h);
        // out of range offsets are clamped
        assert_eq!(thumb(&k, -50), thumb(&k, 0));
        assert_eq!(thumb(&k, 10_000), thumb(&k, k.max()));
    }

    #[test]
    fn drag_is_the_inverse_of_thumb() {
        // one free pixel of the track per offset unit (track longer than the viewport): the offset comes back within 1
        let k = Metrics { content: 1000, viewport: 100, track_y: 40, track_h: 1000, min_thumb: 32 };
        for o in 0..=k.max() {
            let (y, _) = thumb(&k, o).unwrap();
            let back = offset_from_drag(&k, 0, y);
            assert!((back - o).abs() <= 1, "offset {o} back {back}");
            assert_eq!(offset_from_drag(&k, 20, y + 20), back, "grabbed lower in the thumb: the same");
        }
        // usual case (track about as long as the viewport): one pixel is several offset units; the thumb comes back to the
        // same pixel and the offset within one pixel's worth of units
        for k in [m(1000, 250, 250), m(600, 500, 500), m(1300, 700, 680), m(100_000, 600, 560)] {
            let free = k.track_h - thumb(&k, 0).unwrap().1;
            let unit = k.max() / free + 1;
            for o in (0..=k.max()).step_by(7).chain([k.max()]) {
                let (y, _) = thumb(&k, o).unwrap();
                let back = offset_from_drag(&k, 5, y + 5);
                assert_eq!(thumb(&k, back).unwrap().0, y, "content {} offset {o}", k.content);
                assert!((back - o).abs() <= unit, "content {} offset {o} back {back}", k.content);
            }
        }
    }

    #[test]
    fn drag_beyond_the_track_is_clamped() {
        let k = m(1000, 250, 250);
        assert_eq!(offset_from_drag(&k, 10, -500), 0);
        assert_eq!(offset_from_drag(&k, 10, 50), 0);
        assert_eq!(offset_from_drag(&k, 10, 5000), k.max());
        assert_eq!(offset_from_drag(&k, 10, k.track_y + k.track_h + 100), k.max());
        // nothing to scroll: always 0
        assert_eq!(offset_from_drag(&m(100, 250, 250), 0, 300), 0);
    }

    #[test]
    fn paging() {
        assert_eq!(page(800, 40), 720);
        // a small viewport still moves one line
        assert_eq!(page(60, 40), 40);
        assert_eq!(page(0, 40), 40);
        assert_eq!(clamp(-5, 100), 0);
        assert_eq!(clamp(150, 100), 100);
        assert_eq!(clamp(50, -1), 0);
    }

    #[test]
    fn track_steps_stop_under_the_cursor() {
        let k = m(10_000, 500, 500);
        let p = page(500, 40);
        // click near the bottom of the track: steps down until the thumb covers the cursor
        let cursor = k.track_y + 400;
        let mut o = 0;
        let mut steps = 0;
        while let Some(n) = track_step(&k, o, cursor, p) {
            assert!(n > o && n <= k.max());
            o = n;
            steps += 1;
            assert!(steps < 100);
        }
        let (ty, h) = thumb(&k, o).unwrap();
        assert!(ty <= cursor && cursor < ty + h + p, "stopped at the cursor");
        // at the very end of the track: never past max
        let mut o = k.max() - 10;
        o = track_step(&k, o, k.track_y + k.track_h - 1, p).unwrap_or(o);
        assert!(o <= k.max());
        assert_eq!(track_step(&k, k.max(), k.track_y + k.track_h + 50, p), None);
        // upwards and at the start
        assert_eq!(track_step(&k, 2000, k.track_y, p), Some(2000 - p));
        assert_eq!(track_step(&k, 0, k.track_y - 1, p), None);
        // on the thumb: no step
        let (ty, _) = thumb(&k, 3000).unwrap();
        assert_eq!(track_step(&k, 3000, ty + 1, p), None);
        // nothing to scroll
        assert_eq!(track_step(&m(100, 500, 500), 0, 900, p), None);
    }

    #[test]
    fn hit_test_with_a_wider_area() {
        let k = m(1000, 250, 250);
        let (right, hit_w) = (1000, 16);
        let (ty, h) = thumb(&k, 300).unwrap();
        // the drawn bar is 3 to 8 px, the area 16 px from the right edge
        assert_eq!(hit_test(&k, 300, right - hit_w, ty + 5, right, hit_w), Hit::Thumb { grab_dy: 5 });
        assert_eq!(hit_test(&k, 300, right - 1, ty, right, hit_w), Hit::Thumb { grab_dy: 0 });
        assert_eq!(hit_test(&k, 300, right - hit_w - 1, ty + 5, right, hit_w), Hit::None);
        assert_eq!(hit_test(&k, 300, right, ty + 5, right, hit_w), Hit::None);
        // tolerance above and below the thumb
        assert_eq!(hit_test(&k, 300, right - 4, ty - 2, right, hit_w), Hit::Thumb { grab_dy: -2 });
        assert_eq!(hit_test(&k, 300, right - 4, ty + h + 1, right, hit_w), Hit::Thumb { grab_dy: h + 1 });
        assert_eq!(hit_test(&k, 300, right - 4, ty - 3, right, hit_w), Hit::TrackAbove);
        assert_eq!(hit_test(&k, 300, right - 4, ty + h + 2, right, hit_w), Hit::TrackBelow);
        // outside the track, or nothing to scroll
        assert_eq!(hit_test(&k, 300, right - 4, k.track_y - 1, right, hit_w), Hit::None);
        assert_eq!(hit_test(&k, 300, right - 4, k.track_y + k.track_h, right, hit_w), Hit::None);
        assert_eq!(hit_test(&m(100, 250, 250), 0, right - 4, 150, right, hit_w), Hit::None);
    }

    #[test]
    fn wheel_fine_deltas_add_up() {
        // 40 touchpad events of 3 make one notch of 120: 3 lines of 20 px
        let mut a = WheelAccum::default();
        let sum: i32 = (0..40).map(|_| a.feed(3, 3, 20, 700)).sum();
        let mut b = WheelAccum::default();
        assert_eq!(b.feed(120, 3, 20, 700), 60);
        assert!((sum - 60).abs() <= 1, "{sum}");
        // one tiny delta alone does not move but is not lost
        let mut c = WheelAccum::default();
        assert_eq!(c.feed(1, 3, 20, 700), 0);
        assert_eq!(c.feed(1, 3, 20, 700), 1);
        // down is negative
        assert_eq!(WheelAccum::default().feed(-120, 3, 20, 700), -60);
        // a change of direction drops the old remainder
        let mut d = WheelAccum::default();
        assert_eq!(d.feed(1, 3, 20, 700), 0);
        assert_eq!(d.feed(-1, 3, 20, 700), 0);
        assert_eq!(d.feed(-1, 3, 20, 700), -1);
        // WHEEL_PAGESCROLL moves a page per notch, 0 lines nothing
        assert_eq!(WheelAccum::default().feed(120, -1, 20, 700), 700);
        assert_eq!(WheelAccum::default().feed(240, 0, 20, 700), 0);
        let mut e = WheelAccum::default();
        e.feed(1, 3, 20, 700);
        e.reset();
        assert_eq!(e, WheelAccum::default());
    }

    #[test]
    fn no_scrolling_without_overflow() {
        let mut s = ScrollState { metrics: Some(m(200, 500, 500)), ..Default::default() };
        assert!(!s.scroll_by(-60));
        assert!(!s.scroll_by(60));
        assert_eq!(s.offset, 0);
        // with overflow: within 0..=max
        s.metrics = Some(m(1000, 250, 250));
        assert!(s.scroll_by(500));
        assert!(s.scroll_by(500));
        assert_eq!(s.offset, 750);
        assert!(!s.set(9999));
        assert!(s.set(-3));
        assert_eq!(s.offset, 0);
        // before the first drawing nothing can be scrolled
        assert_eq!(ScrollState::default().max(), 0);
    }

    #[test]
    fn widths_by_state_and_dpi() {
        let dp1 = |v: f32| v.round() as i32;
        let dp15 = |v: f32| (v * 1.5).round() as i32;
        assert_eq!(bar_width(BarState::Rest, dp1), 3);
        assert_eq!(bar_width(BarState::Hover, dp1), 8);
        assert_eq!(bar_width(BarState::Drag, dp15), 12);
        assert_eq!(bar_width(BarState::Rest, dp15), 5);
    }
}
