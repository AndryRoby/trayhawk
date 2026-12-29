// Rules of the long lists in the window, without any drawing: how many rows show (5, 10, all), which sessions never hide,
// equal steps in a row as one row, and how far the window grows when a list opens.
use crate::data::{Row, StepKind};

/// Rows shown before the first and after the second step.
pub const FIRST: usize = 5;
pub const SECOND: usize = 10;

/// A session that wrote something within this time never hides behind a number. Longer than "running" (data::RUNNING_S):
/// a long tool call or an agent at work writes nothing for minutes.
pub const STAYS_S: i64 = 600;

/// How much of a list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Level {
    #[default]
    Five,
    Ten,
    All,
}

/// Rows of `n` that show.
pub fn shown(n: usize, level: Level) -> usize {
    match level {
        Level::Five => n.min(FIRST),
        Level::Ten => n.min(SECOND),
        Level::All => n,
    }
}

/// The buttons under a list of `n` rows, each as the level it sets: more first, then back. None when everything fits.
pub fn buttons(n: usize, level: Level) -> &'static [Level] {
    match level {
        _ if n <= FIRST => &[],
        Level::Five if n <= SECOND => &[Level::All],
        Level::Five => &[Level::Ten],
        Level::Ten if n > SECOND => &[Level::All, Level::Five],
        Level::Ten | Level::All => &[Level::Five],
    }
}

pub fn stays(last_change: i64, t: i64) -> bool {
    t - last_change <= STAYS_S
}

/// What a timeline row stands for: `count` equal steps, the newest one at index `last`. Count 0: the row belongs to one
/// above and is not drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub count: u32,
    pub last: u32,
}

/// Equal steps in a row (same kind, text and agent, no image) become one row. A "thinking" step between two equal steps
/// says nothing, so it does not break the row; after the last one it stays visible.
pub fn merge_runs(rows: &[Row]) -> Vec<Run> {
    let mut out: Vec<Run> = (0..rows.len()).map(|i| Run { count: 1, last: i as u32 }).collect();
    let equal =
        |a: &Row, b: &Row| a.step.kind == b.step.kind && a.agent == b.agent && a.step.image.is_none() && b.step.image.is_none() && a.step.text == b.step.text;
    // the row that collects, and the first thinking step after it
    let (mut head, mut thinking): (Option<usize>, Option<usize>) = (None, None);
    for i in 0..rows.len() {
        let into = [head, thinking].into_iter().flatten().find(|&h| equal(&rows[h], &rows[i]));
        match into {
            Some(h) => {
                out[h] = Run { count: out[h].count + 1, last: i as u32 };
                out[i].count = 0;
                if head == Some(h) {
                    if let Some(k) = thinking.take() {
                        out[k..i].iter_mut().for_each(|r| r.count = 0);
                    }
                }
            }
            None if rows[i].step.kind == StepKind::Thinking && head.is_some_and(|h| rows[h].agent == rows[i].agent) && thinking.is_none() => thinking = Some(i),
            None => (head, thinking) = (Some(i), None),
        }
    }
    out
}

/// The window height after a list opened or closed: `overflow` is what does not fit now (negative: free space), `room` the
/// free space below the window on its screen, `base` the height before it grew for the first time. Opening only grows,
/// closing goes back, never below `base` and never above the height now.
pub fn grown_height(now: i32, overflow: i32, room: i32, base: i32, opened: bool) -> i32 {
    if opened {
        now + overflow.clamp(0, room.max(0))
    } else {
        (now + overflow.min(0)).max(base.min(now))
    }
}

/// Height at `part` (0 to 1) of the way, fast first, then slowing down.
pub fn eased(from: i32, to: i32, part: f32) -> i32 {
    let k = 1.0 - (1.0 - part.clamp(0.0, 1.0)).powi(3);
    from + ((to - from) as f32 * k).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{ImageRef, Step};

    #[test]
    fn five_ten_all_and_back() {
        use Level::*;
        for n in 0..=5 {
            for l in [Five, Ten, All] {
                assert_eq!((shown(n, l), buttons(n, l).len()), (n, 0), "{n} {l:?}: everything fits, no button");
            }
        }
        // 6 to 10: straight to all of them
        assert_eq!((shown(7, Five), buttons(7, Five)), (5, &[All][..]));
        assert_eq!((shown(7, All), buttons(7, All)), (7, &[Five][..]));
        // more than 10: ten, then all
        assert_eq!((shown(23, Five), buttons(23, Five)), (5, &[Ten][..]));
        assert_eq!((shown(23, Ten), buttons(23, Ten)), (10, &[All, Five][..]));
        assert_eq!((shown(23, All), buttons(23, All)), (23, &[Five][..]));
        // the list got shorter while ten were shown
        assert_eq!((shown(8, Ten), buttons(8, Ten)), (8, &[Five][..]));
        assert!(stays(1000, 1000 + STAYS_S) && !stays(1000, 1001 + STAYS_S));
    }

    fn row(kind: StepKind, text: &str, agent: Option<&str>) -> Row {
        Row::sample(Step { time: 0, kind, icon: 'x', text: text.into(), image: None }, agent)
    }

    #[test]
    fn equal_steps_in_a_row_are_one() {
        use StepKind::*;
        let counts = |rows: &[Row]| merge_runs(rows).iter().map(|r| r.count).collect::<Vec<_>>();
        let wait = || row(Tool, "Wait for the build", None);
        assert_eq!(counts(&[wait(), wait(), row(Text, "Done", None), wait()]), [2, 0, 1, 1], "only neighbours");
        assert_eq!(merge_runs(&[wait(), wait(), wait()])[0], Run { count: 3, last: 2 });
        // thinking between equal steps does not break the row, the last one stays visible
        let think = || row(Thinking, "Thinks", None);
        assert_eq!(counts(&[wait(), think(), wait(), think(), think(), wait(), think()]), [3, 0, 0, 0, 0, 0, 1]);
        assert_eq!(counts(&[wait(), think(), think(), row(Tool, "Other", None)]), [1, 2, 0, 1]);
        assert_eq!(counts(&[think(), think(), wait()]), [2, 0, 1]);
        // another kind, another agent or an image is another step
        assert_eq!(counts(&[wait(), row(Error, "Wait for the build", None)]), [1, 1]);
        assert_eq!(counts(&[wait(), row(Tool, "Wait for the build", Some("a"))]), [1, 1]);
        let mut image = wait();
        image.step.image = Some(ImageRef { id: "t".into(), file: "a.png".into(), transcript: None });
        assert_eq!(counts(&[image.clone(), image]), [1, 1]);
        assert!(counts(&[]).is_empty());
    }

    #[test]
    fn window_grows_into_the_free_space_and_back() {
        assert_eq!(grown_height(800, 300, 500, 800, true), 1100);
        assert_eq!(grown_height(800, 900, 500, 800, true), 1300, "not below the edge of the screen");
        assert_eq!(grown_height(800, -100, 500, 800, true), 800, "everything already fits");
        assert_eq!(grown_height(800, 300, -40, 800, true), 800);
        // closing: back, but another open list keeps its space
        assert_eq!(grown_height(1100, -300, 200, 800, false), 800);
        assert_eq!(grown_height(1100, -120, 200, 800, false), 980);
        assert_eq!(grown_height(1100, 50, 200, 800, false), 1100);
        assert_eq!(grown_height(700, -300, 200, 800, false), 700, "made smaller by the user: it stays");
        assert_eq!((eased(800, 1100, 0.0), eased(800, 1100, 1.0)), (800, 1100));
        assert!(eased(800, 1100, 0.5) > 950 && eased(1100, 800, 0.5) < 950);
    }
}
