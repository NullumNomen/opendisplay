//! Which pointer owns the one contact the protocol carries (§6.1), as a plain state machine the
//! window feeds. Each touch or pen pointer is told apart by id, so one finger's capture loss
//! cannot end another's stroke. The mouse has messages of its own (`pointer`: it moves without a
//! button, and has three), and waits while a finger or pen is down, as they wait for its buttons. A contact that ends always says so, at its last
//! known position when there is no fresh one (the video went away, the pointer query failed).
//! A new session forgets the previous one's contacts: it never saw them begin.

use opendisplay_proto::control::{PencilPhase, Pointer, TouchPhase};

/// What happened to a pointer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Down,
    Move,
    Up,
    /// Ended abnormally: capture lost, or Windows flagged the contact cancelled.
    Cancel,
    /// Out of range (pen hover only).
    Leave,
}

/// An event's place on the picture: normalized and clamped, and whether it is inside the
/// video. None when there is no video or the position is unknown.
pub type At = Option<(f64, f64, bool)>;

/// What a pen event sends, in this order, at (`x`, `y`).
#[derive(Debug, PartialEq)]
pub struct Pen {
    pub pencil: Option<PencilPhase>,
    /// `proximity` entering (true) or leaving (false).
    pub proximity: Option<bool>,
    pub x: f64,
    pub y: f64,
}

#[derive(Default)]
pub struct Contacts {
    /// The session generation the contacts belong to.
    generation: u64,
    /// The touch pointer, by its Windows id, whose contact began inside the video and is still
    /// down.
    touch: Option<u32>,
    last: (f64, f64),
    /// The pen pointer that is down.
    pen: Option<u32>,
    pen_last: (f64, f64),
    /// The pen pointer the sender was told is in range.
    near: Option<u32>,
    /// The mouse buttons that went down inside the video, in order (1 left, 2 right, 3 middle).
    buttons: Vec<u32>,
    /// Where the sender was last told the mouse is.
    mouse: Option<(f64, f64)>,
}

impl Contacts {
    fn follow(&mut self, generation: u64) {
        if self.generation != generation {
            *self = Self {
                generation,
                ..Self::default()
            };
        }
    }

    /// The `touch` to send for `act` of `p` at `at` during `generation`, if any.
    pub fn touch(
        &mut self,
        generation: u64,
        p: u32,
        act: Act,
        at: At,
    ) -> Option<(TouchPhase, f64, f64)> {
        self.follow(generation);
        let owns = self.touch == Some(p);
        let phase = match act {
            Act::Down
                if self.touch.is_none()
                    && self.buttons.is_empty()
                    && matches!(at, Some((_, _, true))) =>
            {
                self.touch = Some(p);
                TouchPhase::Began
            }
            Act::Move if owns && at.is_some() => TouchPhase::Moved,
            Act::Up if owns => TouchPhase::Ended,
            // Where it was last seen: a cancelled contact's own position may be meaningless.
            Act::Cancel if owns => {
                self.touch = None;
                return Some((TouchPhase::Cancelled, self.last.0, self.last.1));
            }
            _ => return None,
        };
        if act == Act::Up {
            self.touch = None;
        }
        if let Some((x, y, _)) = at {
            self.last = (x, y);
        }
        Some((phase, self.last.0, self.last.1))
    }

    /// Whether a mouse button is down that the sender was told of.
    pub fn mouse_down(&self) -> bool {
        !self.buttons.is_empty()
    }

    /// The `pointer` to send for the mouse during `generation`, if any. It moves over the video
    /// without a button, and with one also beyond the edge (clamped). `clicks` counts for a
    /// button going down, [`Clicks`]. Windows also says "moved" for a mouse that rests; that is
    /// not sent, or it would pull the sender's own cursor back.
    pub fn mouse(
        &mut self,
        generation: u64,
        act: Act,
        button: u32,
        clicks: u32,
        at: At,
        modifiers: u32,
    ) -> Option<Pointer> {
        self.follow(generation);
        let free = self.touch.is_none() && self.pen.is_none();
        let place = at.map(|(x, y, _)| (x, y));
        let inside = matches!(at, Some((_, _, true)));
        let (phase, button) = match act {
            Act::Down if free && !self.buttons.contains(&button) && inside => {
                self.buttons.push(button);
                (TouchPhase::Began, button)
            }
            Act::Move
                if free
                    && place.is_some()
                    && place != self.mouse
                    && (inside || self.mouse_down()) =>
            {
                (
                    TouchPhase::Moved,
                    self.buttons.first().copied().unwrap_or(1),
                )
            }
            Act::Up if self.buttons.contains(&button) => {
                self.buttons.retain(|b| *b != button);
                (TouchPhase::Ended, button)
            }
            _ => return None,
        };
        let (x, y) = place.or(self.mouse).unwrap_or_default();
        self.mouse = Some((x, y));
        Some(Pointer {
            phase,
            x,
            y,
            button,
            clicks,
            modifiers,
        })
    }

    /// Ends every mouse button that is down where the mouse was last seen, as no click: the
    /// capture was lost, or the picture went away.
    pub fn mouse_cancel(&mut self, generation: u64, modifiers: u32) -> Vec<Pointer> {
        self.follow(generation);
        let (x, y) = self.mouse.unwrap_or_default();
        self.buttons
            .drain(..)
            .map(|button| Pointer {
                phase: TouchPhase::Cancelled,
                x,
                y,
                button,
                clicks: 1,
                modifiers,
            })
            .collect()
    }

    /// What pen pointer `id` sends for `act` at `at` during `generation`. A move while the pen
    /// is up is a hover; proximity follows whether the pen hovers over the video.
    pub fn pen(&mut self, generation: u64, id: u32, act: Act, at: At) -> Pen {
        self.follow(generation);
        let inside = matches!(at, Some((_, _, true)));
        let down = self.pen == Some(id);
        // Another pen hovering meanwhile does not move the stroke's last position.
        if let Some((x, y, _)) = at
            && (down || self.pen.is_none())
        {
            self.pen_last = (x, y);
        }
        let pencil = match act {
            Act::Down if inside && self.pen.is_none() && self.buttons.is_empty() => {
                self.pen = Some(id);
                Some(PencilPhase::Down)
            }
            Act::Move if down && at.is_some() => Some(PencilPhase::Move),
            Act::Move if self.pen.is_none() && inside => Some(PencilPhase::Hover),
            // `pencil` has no cancelled phase: lifting is the closest.
            Act::Up | Act::Cancel if down => {
                self.pen = None;
                Some(PencilPhase::Up)
            }
            _ => None,
        };
        // Only the pen in range can take itself out of it.
        let near = inside && !matches!(act, Act::Leave | Act::Cancel);
        let proximity = (self.pen.is_none()
            && self.near.is_none_or(|n| n == id)
            && near != self.near.is_some())
        .then(|| {
            self.near = near.then_some(id);
            near
        });
        Pen {
            pencil,
            proximity,
            x: self.pen_last.0,
            y: self.pen_last.1,
        }
    }
}

/// Counts quick presses in one place, as the sender wants them: 1, 2 (double-click), 3.
#[derive(Default)]
pub struct Clicks {
    /// The last press: button, client pixel, message time (ms) and its count.
    last: Option<(u32, (i32, i32), u32, u32)>,
}

impl Clicks {
    /// The count of a press of `button` at `px` and `time`; a press goes on counting within
    /// `ms` and `slack` pixels (each way) of the one before.
    pub fn press(
        &mut self,
        button: u32,
        px: (i32, i32),
        time: u32,
        ms: u32,
        slack: (i32, i32),
    ) -> u32 {
        let count = match self.last {
            Some((b, at, t, n))
                if b == button
                    && time.wrapping_sub(t) <= ms
                    && (px.0 - at.0).abs() <= slack.0
                    && (px.1 - at.1).abs() <= slack.1 =>
            {
                (n + 1).min(3)
            }
            _ => 1,
        };
        self.last = Some((button, px, time, count));
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::*;

    const IN: At = Some((0.5, 0.5, true));

    #[test]
    fn one_contact_owned_by_pointer_id() {
        let mut c = Contacts::default();
        let (a, b) = (7, 8);
        assert_eq!(c.touch(1, a, Act::Down, IN), Some((Began, 0.5, 0.5)));
        assert_eq!(c.touch(1, b, Act::Down, IN), None, "one contact at a time");
        assert_eq!(c.touch(1, 9, Act::Move, IN), None);
        assert_eq!(
            c.touch(1, b, Act::Cancel, None),
            None,
            "another finger's capture loss"
        );
        assert_eq!(
            c.touch(1, a, Act::Move, Some((0.6, 0.4, false))),
            Some((Moved, 0.6, 0.4))
        );
        assert_eq!(
            c.touch(1, a, Act::Up, Some((0.7, 0.4, true))),
            Some((Ended, 0.7, 0.4))
        );
        assert_eq!(
            c.touch(1, b, Act::Down, IN),
            Some((Began, 0.5, 0.5)),
            "free again"
        );
    }

    #[test]
    fn a_contact_always_ends() {
        let mut c = Contacts::default();
        let m = 1;
        c.touch(1, m, Act::Down, Some((0.2, 0.3, true)));
        assert_eq!(c.touch(1, m, Act::Move, None), None, "no position, no move");
        assert_eq!(
            c.touch(1, m, Act::Up, None),
            Some((Ended, 0.2, 0.3)),
            "the video went away: ended where last seen"
        );
        c.touch(1, m, Act::Down, Some((0.2, 0.3, true)));
        c.touch(1, m, Act::Move, Some((0.4, 0.3, true)));
        assert_eq!(
            c.touch(1, m, Act::Cancel, Some((0.9, 0.9, true))),
            Some((Cancelled, 0.4, 0.3)),
            "cancelled, not ended, at the last good position"
        );
        assert_eq!(c.touch(1, m, Act::Up, IN), None, "already over");
        assert_eq!(
            c.touch(1, m, Act::Down, Some((0.5, 0.5, false))),
            None,
            "began outside"
        );
    }

    #[test]
    fn a_new_session_forgets_contacts() {
        let mut c = Contacts::default();
        c.touch(1, 1, Act::Down, IN);
        c.pen(1, 3, Act::Down, IN);
        assert_eq!(c.touch(2, 1, Act::Up, IN), None, "never began here");
        assert_eq!(c.pen(2, 3, Act::Up, IN).pencil, None);
        assert_eq!(c.touch(2, 1, Act::Down, IN), Some((Began, 0.5, 0.5)));
    }

    #[test]
    fn pen_hover_stroke_and_cancel() {
        let mut c = Contacts::default();
        let p = c.pen(1, 3, Act::Move, Some((0.1, 0.1, true)));
        assert_eq!(
            (p.pencil, p.proximity),
            (Some(PencilPhase::Hover), Some(true))
        );
        let p = c.pen(1, 3, Act::Down, Some((0.2, 0.2, true)));
        assert_eq!((p.pencil, p.proximity), (Some(PencilPhase::Down), None));
        assert_eq!(
            c.pen(1, 4, Act::Down, IN).pencil,
            None,
            "a second pen waits"
        );
        assert_eq!(c.pen(1, 3, Act::Move, None).pencil, None);
        let p = c.pen(1, 3, Act::Cancel, None);
        assert_eq!(
            p,
            Pen {
                pencil: Some(PencilPhase::Up),
                proximity: Some(false),
                x: 0.2,
                y: 0.2
            },
            "lifted and gone, where last seen"
        );
        let p = c.pen(1, 3, Act::Move, IN);
        assert_eq!(
            (p.pencil, p.proximity),
            (Some(PencilPhase::Hover), Some(true))
        );
        assert_eq!(c.pen(1, 3, Act::Leave, None).proximity, Some(false));
    }

    #[test]
    fn only_the_pen_in_range_leaves_it() {
        let mut c = Contacts::default();
        assert_eq!(c.pen(1, 11, Act::Move, IN).proximity, Some(true));
        assert_eq!(c.pen(1, 12, Act::Cancel, None).proximity, None);
        assert_eq!(c.pen(1, 12, Act::Leave, None).proximity, None);
        assert_eq!(c.pen(1, 11, Act::Leave, None).proximity, Some(false));
        assert_eq!(c.pen(1, 12, Act::Move, IN).proximity, Some(true));
    }

    fn mouse(
        c: &mut Contacts,
        act: Act,
        button: u32,
        at: At,
    ) -> Option<(TouchPhase, u32, f64, f64)> {
        c.mouse(1, act, button, 1, at, 0)
            .map(|p| (p.phase, p.button, p.x, p.y))
    }

    #[test]
    fn the_mouse_moves_without_a_button() {
        let mut c = Contacts::default();
        let at = |x, y| Some((x, y, true));
        assert_eq!(
            mouse(&mut c, Act::Move, 1, at(0.1, 0.2)),
            Some((Moved, 1, 0.1, 0.2))
        );
        assert_eq!(mouse(&mut c, Act::Move, 1, at(0.1, 0.2)), None, "rests");
        assert_eq!(
            mouse(&mut c, Act::Move, 1, Some((0.0, 0.2, false))),
            None,
            "black bar"
        );
        assert_eq!(mouse(&mut c, Act::Move, 1, None), None, "no video");
        assert_eq!(
            mouse(&mut c, Act::Move, 1, at(0.3, 0.2)),
            Some((Moved, 1, 0.3, 0.2))
        );
        assert!(
            c.mouse(2, Act::Move, 1, 1, at(0.3, 0.2), 0).is_some(),
            "a new sender"
        );
    }

    #[test]
    fn mouse_buttons_go_down_and_up_one_by_one() {
        let mut c = Contacts::default();
        assert_eq!(
            mouse(&mut c, Act::Down, 2, Some((0.5, 0.5, false))),
            None,
            "outside"
        );
        assert_eq!(mouse(&mut c, Act::Up, 2, IN), None);
        assert_eq!(mouse(&mut c, Act::Down, 2, IN), Some((Began, 2, 0.5, 0.5)));
        assert_eq!(mouse(&mut c, Act::Down, 2, IN), None);
        assert_eq!(mouse(&mut c, Act::Down, 1, IN), Some((Began, 1, 0.5, 0.5)));
        assert_eq!(
            mouse(&mut c, Act::Move, 1, Some((1.0, 0.5, false))),
            Some((Moved, 2, 1.0, 0.5)),
            "a drag goes on beyond the edge"
        );
        assert_eq!(mouse(&mut c, Act::Up, 2, None), Some((Ended, 2, 1.0, 0.5)));
        assert!(c.mouse_down());
        let ends = c.mouse_cancel(1, 0);
        assert_eq!(ends.len(), 1);
        assert_eq!(
            (ends[0].phase, ends[0].button, ends[0].x),
            (Cancelled, 1, 1.0)
        );
        assert!(!c.mouse_down() && c.mouse_cancel(1, 0).is_empty());
        assert_eq!(mouse(&mut c, Act::Up, 1, IN), None, "already over");
    }

    #[test]
    fn a_finger_and_the_mouse_wait_for_each_other() {
        let mut c = Contacts::default();
        c.touch(1, 7, Act::Down, IN);
        assert_eq!(mouse(&mut c, Act::Move, 1, IN), None);
        assert_eq!(mouse(&mut c, Act::Down, 1, IN), None);
        c.touch(1, 7, Act::Up, IN);
        assert!(mouse(&mut c, Act::Down, 1, IN).is_some());
        assert_eq!(c.touch(1, 7, Act::Down, IN), None);
        assert_eq!(c.pen(1, 3, Act::Down, IN).pencil, None);
    }

    #[test]
    fn quick_presses_in_one_place_count_up_to_three() {
        let mut c = Clicks::default();
        let mut press = |button, x, time| c.press(button, (x, 0), time, 500, (2, 2));
        assert_eq!(
            [press(1, 0, 0), press(1, 1, 400), press(1, 1, 800)],
            [1, 2, 3]
        );
        assert_eq!(press(1, 1, 900), 3);
        assert_eq!(press(2, 1, 950), 1, "another button");
        assert_eq!(press(2, 9, 960), 1, "elsewhere");
        assert_eq!(press(2, 9, 1500), 1, "too late");
        c.last = Some((1, (0, 0), u32::MAX - 10, 1));
        assert_eq!(c.press(1, (0, 0), 10, 500, (2, 2)), 2, "the time wraps");
    }
}
