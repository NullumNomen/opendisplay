//! The receiver's keyboard, mouse and trackpad (`control::HardwareInput`):
//! what is held, key repeat and which key a key is on Windows. No Windows
//! API, so it unit-tests anywhere; `input::Injector` carries the acts out.
//!
//! A receiver sends keys, not text: the PC's own layout and IME decide what
//! a key types.

use std::time::{Duration, Instant};

use opendisplay_proto::control::{HardwareInput, ScrollPhase, TouchPhase};

/// A key as `SendInput` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stroke {
    /// A set 1 scan code; `extended`: with the E0 prefix.
    Scan { code: u16, extended: bool },
    /// A virtual key, for the few that have no scan code on every layout.
    Virtual(u16),
}

const fn scan(code: u16) -> Stroke {
    Stroke::Scan {
        code,
        extended: false,
    }
}

const fn ext(code: u16) -> Stroke {
    Stroke::Scan {
        code,
        extended: true,
    }
}

const LEFT_CONTROL: Stroke = scan(0x1d);

/// Scan codes of HID usages 4..=57: letters, digits, punctuation, Caps Lock.
#[rustfmt::skip]
const MAIN: [u16; 54] = [
    0x1e, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, // a..m
    0x31, 0x18, 0x19, 0x10, 0x13, 0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c, // n..z
    0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, // 1..9, 0
    0x1c, 0x01, 0x0e, 0x0f, 0x39, // Enter, Esc, Backspace, Tab, Space
    0x0c, 0x0d, 0x1a, 0x1b, 0x2b, 0x2b, // - = [ ] \ and the ISO # key
    0x27, 0x28, 0x29, 0x33, 0x34, 0x35, 0x3a, // ; ' ` , . / Caps Lock
];

/// The key a USB HID usage (keyboard page) is on Windows. `None`: a key
/// that has no counterpart there.
///
/// `command_is_control`: the left Command key is Ctrl, so that the shortcuts
/// a Mac or iPad user's fingers know (Command-C, -V, -Z) do what they do
/// there. The right one is the Windows key either way.
pub fn stroke(usage: u32, command_is_control: bool) -> Option<Stroke> {
    let u = usage as u16;
    Some(match usage {
        4..=57 => scan(MAIN[usage as usize - 4]),
        58..=67 => scan(0x3b + u - 58), // F1..F10
        68 => scan(0x57),
        69 => scan(0x58),
        73 => ext(0x52), // Insert
        74 => ext(0x47), // Home
        75 => ext(0x49), // Page Up
        76 => ext(0x53), // Delete forward
        77 => ext(0x4f), // End
        78 => ext(0x51), // Page Down
        79 => ext(0x4d), // Right
        80 => ext(0x4b), // Left
        81 => ext(0x50), // Down
        82 => ext(0x48), // Up
        83 => scan(0x45),
        84 => ext(0x35), // keypad / * - + Enter
        85 => scan(0x37),
        86 => scan(0x4a),
        87 => scan(0x4e),
        88 => ext(0x1c),
        89..=91 => scan(0x4f + u - 89), // keypad 1..3
        92..=94 => scan(0x4b + u - 92), // 4..6
        95..=97 => scan(0x47 + u - 95), // 7..9
        98 => scan(0x52),
        99 => scan(0x53),
        100 => scan(0x56), // the ISO key next to left Shift
        103 => scan(0x59),
        104..=111 => scan(0x64 + u - 104), // F13..F20
        135 => scan(0x73),                 // JIS Ro
        137 => scan(0x7d),                 // JIS Yen
        144 => Stroke::Virtual(0x16),      // Kana: IME on
        145 => Stroke::Virtual(0x1a),      // Eisu: IME off
        224 => LEFT_CONTROL,
        225 => scan(0x2a),
        226 => scan(0x38),
        227 if command_is_control => LEFT_CONTROL,
        227 => ext(0x5b),
        228 => ext(0x1d),
        229 => scan(0x36),
        230 => ext(0x38),
        231 => ext(0x5c),
        _ => return None,
    })
}

fn is_modifier(usage: u32) -> bool {
    (224..=231).contains(&usage)
}

const CAPS_LOCK: u32 = 57;
/// Keys held at once beyond which more are ignored.
const MAX_HELD: usize = 64;

/// What to do on Windows, in order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Key {
        stroke: Stroke,
        down: bool,
    },
    /// 1 left, 2 right, 3 middle.
    Button {
        button: u32,
        down: bool,
    },
    /// To a position on the streamed screen, normalised.
    MoveTo {
        x: f64,
        y: f64,
    },
    /// By desktop points, anywhere on the PC's screens.
    MoveBy {
        dx: f64,
        dy: f64,
    },
    /// A mouse wheel, in video pixels like `scroll`.
    Wheel {
        dx: f64,
        dy: f64,
    },
    /// Two fingers on a trackpad, in desktop points.
    Glide {
        dx: f64,
        dy: f64,
    },
}

/// How a held key repeats: Windows does not repeat injected keys by itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Repeat {
    pub delay: Duration,
    pub interval: Duration,
}

impl Repeat {
    /// From the user's keyboard settings as Windows gives them: delay 0..=3
    /// in quarters of a second, speed 0..=31 for 2.5 to 30 keys a second.
    pub fn from_windows(delay: u32, speed: u32) -> Self {
        let per_second = 2.5 + 27.5 * speed.min(31) as f64 / 31.0;
        Self {
            delay: Duration::from_millis(250 * (delay.min(3) as u64 + 1)),
            interval: Duration::from_secs_f64(1.0 / per_second),
        }
    }
}

pub struct Hardware {
    command_is_control: bool,
    repeat: Repeat,
    /// Usages held, oldest first.
    keys: Vec<u32>,
    buttons: Vec<u32>,
    /// The key that repeats, and when next.
    repeating: Option<(u32, Instant)>,
}

impl Hardware {
    pub fn new(command_is_control: bool, repeat: Repeat) -> Self {
        Self {
            command_is_control,
            repeat,
            keys: Vec::new(),
            buttons: Vec::new(),
            repeating: None,
        }
    }

    fn stroke(&self, usage: u32) -> Option<Stroke> {
        stroke(usage, self.command_is_control)
    }

    /// Whether a held key is `stroke` on Windows (Command and Control can
    /// both be Ctrl).
    fn holds(&self, stroke: Stroke) -> bool {
        self.keys.iter().any(|&k| self.stroke(k) == Some(stroke))
    }

    pub fn handle(&mut self, input: &HardwareInput, now: Instant) -> Vec<Act> {
        match input {
            HardwareInput::Key(k) => self.key(k.code, k.down, now),
            HardwareInput::Pointer(p) => {
                self.pointer(Act::MoveTo { x: p.x, y: p.y }, p.phase, p.button)
            }
            HardwareInput::PointerRelative(p) => {
                self.pointer(Act::MoveBy { dx: p.dx, dy: p.dy }, p.phase, p.button)
            }
            HardwareInput::PointerScroll(s) => vec![Act::Wheel { dx: s.dx, dy: s.dy }],
            HardwareInput::TrackpadScroll(s) => match s.phase {
                ScrollPhase::Began | ScrollPhase::Changed if s.dx != 0.0 || s.dy != 0.0 => {
                    vec![Act::Glide { dx: s.dx, dy: s.dy }]
                }
                _ => Vec::new(),
            },
            HardwareInput::Reset => self.release(),
        }
    }

    fn key(&mut self, usage: u32, down: bool, now: Instant) -> Vec<Act> {
        let Some(stroke) = self.stroke(usage) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if down {
            // The receiver may repeat a held key; the repeat here is the one.
            if self.keys.contains(&usage) || self.keys.len() >= MAX_HELD {
                return out;
            }
            if !self.holds(stroke) {
                out.push(Act::Key { stroke, down: true });
            }
            self.keys.push(usage);
        } else {
            let Some(i) = self.keys.iter().position(|&k| k == usage) else {
                return out;
            };
            self.keys.remove(i);
            if !self.holds(stroke) {
                out.push(Act::Key {
                    stroke,
                    down: false,
                });
            }
        }
        // The last key pressed that is still down repeats.
        let last = self
            .keys
            .iter()
            .rev()
            .copied()
            .find(|&k| !is_modifier(k) && k != CAPS_LOCK);
        if last != self.repeating.map(|(k, _)| k) {
            self.repeating = last.map(|k| (k, now + self.repeat.delay));
        }
        out
    }

    fn pointer(&mut self, to: Act, phase: TouchPhase, button: u32) -> Vec<Act> {
        let mut out = Vec::new();
        if !matches!(to, Act::MoveBy { dx, dy } if dx == 0.0 && dy == 0.0) {
            out.push(to);
        }
        match phase {
            TouchPhase::Began if !self.buttons.contains(&button) => {
                self.buttons.push(button);
                out.push(Act::Button { button, down: true });
            }
            TouchPhase::Ended | TouchPhase::Cancelled if self.buttons.contains(&button) => {
                self.buttons.retain(|&b| b != button);
                out.push(Act::Button {
                    button,
                    down: false,
                });
            }
            _ => {}
        }
        out
    }

    /// When `tick` has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.repeating.map(|(_, at)| at)
    }

    /// The held key again, when its time has come: once, however late.
    pub fn tick(&mut self, now: Instant) -> Vec<Act> {
        let Some((usage, at)) = self.repeating else {
            return Vec::new();
        };
        if now < at {
            return Vec::new();
        }
        self.repeating = Some((usage, now.max(at) + self.repeat.interval));
        self.stroke(usage)
            .map(|stroke| Act::Key { stroke, down: true })
            .into_iter()
            .collect()
    }

    /// Let go of everything: keys while their modifiers are still down, then
    /// the modifiers, then the buttons.
    pub fn release(&mut self) -> Vec<Act> {
        self.repeating = None;
        let (modifiers, keys): (Vec<u32>, Vec<u32>) = std::mem::take(&mut self.keys)
            .into_iter()
            .partition(|&k| is_modifier(k));
        let mut lifted: Vec<Stroke> = Vec::new();
        for usage in keys.into_iter().chain(modifiers) {
            if let Some(s) = self.stroke(usage)
                && !lifted.contains(&s)
            {
                lifted.push(s);
            }
        }
        lifted
            .into_iter()
            .map(|stroke| Act::Key {
                stroke,
                down: false,
            })
            .chain(
                std::mem::take(&mut self.buttons)
                    .into_iter()
                    .map(|button| Act::Button {
                        button,
                        down: false,
                    }),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendisplay_proto::control::{Key, Pointer, PointerRelative, TrackpadScroll};

    const REPEAT: Repeat = Repeat {
        delay: Duration::from_millis(500),
        interval: Duration::from_millis(33),
    };
    const C: u32 = 6;
    const COMMAND: u32 = 227;
    const CONTROL: u32 = 224;

    fn key(code: u32, down: bool) -> HardwareInput {
        HardwareInput::Key(Key {
            code,
            down,
            modifiers: 0,
        })
    }

    fn press(stroke: Stroke) -> Act {
        Act::Key { stroke, down: true }
    }

    fn lift(stroke: Stroke) -> Act {
        Act::Key {
            stroke,
            down: false,
        }
    }

    #[test]
    fn command_c_copies() {
        let now = Instant::now();
        let mut h = Hardware::new(true, REPEAT);
        assert_eq!(h.handle(&key(COMMAND, true), now), [press(LEFT_CONTROL)]);
        assert_eq!(h.handle(&key(C, true), now), [press(scan(0x2e))]);
        assert_eq!(h.handle(&key(C, false), now), [lift(scan(0x2e))]);
        assert_eq!(h.handle(&key(COMMAND, false), now), [lift(LEFT_CONTROL)]);
        // The right one opens the Start menu, and so does the left when the
        // user wants the keys where a PC has them.
        assert_eq!(stroke(231, true), Some(ext(0x5c)));
        assert_eq!(stroke(COMMAND, false), Some(ext(0x5b)));
    }

    #[test]
    fn two_keys_that_are_the_same_key_on_windows_are_one_press() {
        let now = Instant::now();
        let mut h = Hardware::new(true, REPEAT);
        assert_eq!(h.handle(&key(CONTROL, true), now), [press(LEFT_CONTROL)]);
        assert_eq!(h.handle(&key(COMMAND, true), now), []);
        assert_eq!(h.handle(&key(CONTROL, false), now), []);
        assert_eq!(h.release(), [lift(LEFT_CONTROL)]);
    }

    #[test]
    fn a_held_key_repeats_at_the_users_rate_until_it_is_lifted() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut h = Hardware::new(true, REPEAT);
        h.handle(&key(C, true), t);
        // Repeats the receiver sends do not add to ours.
        assert_eq!(h.handle(&key(C, true), ms(100)), []);
        assert_eq!(h.deadline(), Some(ms(500)));
        assert_eq!(h.tick(ms(499)), []);
        assert_eq!(h.tick(ms(500)), [press(scan(0x2e))]);
        assert_eq!(h.tick(ms(501)), []);
        // Held up for a second: one, not thirty.
        assert_eq!(h.tick(ms(1500)), [press(scan(0x2e))]);
        assert_eq!(h.tick(ms(1501)), []);
        h.handle(&key(C, false), ms(1600));
        assert_eq!(h.deadline(), None);
        assert_eq!(h.tick(ms(9000)), []);
    }

    #[test]
    fn modifiers_and_caps_lock_do_not_repeat() {
        let t = Instant::now();
        let mut h = Hardware::new(true, REPEAT);
        h.handle(&key(225, true), t);
        h.handle(&key(CAPS_LOCK, true), t);
        assert_eq!(h.deadline(), None);
    }

    #[test]
    fn a_right_click_and_a_drag() {
        let now = Instant::now();
        let mut h = Hardware::new(true, REPEAT);
        let at = |phase, button| {
            HardwareInput::Pointer(Pointer {
                phase,
                x: 0.5,
                y: 0.25,
                button,
                clicks: 1,
                modifiers: 0,
            })
        };
        let to = Act::MoveTo { x: 0.5, y: 0.25 };
        let button = |button, down| Act::Button { button, down };
        assert_eq!(
            h.handle(&at(TouchPhase::Began, 2), now),
            [to, button(2, true)]
        );
        assert_eq!(
            h.handle(&at(TouchPhase::Ended, 2), now),
            [to, button(2, false)]
        );
        // An up without its down moves, and lifts nothing.
        assert_eq!(h.handle(&at(TouchPhase::Ended, 2), now), [to]);
        let by = |phase, dx| {
            HardwareInput::PointerRelative(PointerRelative {
                phase,
                dx,
                dy: 0.0,
                button: 1,
                clicks: 1,
                modifiers: 0,
            })
        };
        assert_eq!(
            h.handle(&by(TouchPhase::Began, 0.0), now),
            [button(1, true)]
        );
        assert_eq!(
            h.handle(&by(TouchPhase::Moved, 3.0), now),
            [Act::MoveBy { dx: 3.0, dy: 0.0 }]
        );
        assert_eq!(h.release(), [button(1, false)]);
    }

    #[test]
    fn everything_held_is_let_go_keys_before_their_modifiers() {
        let now = Instant::now();
        let mut h = Hardware::new(true, REPEAT);
        h.handle(&key(225, true), now);
        h.handle(&key(C, true), now);
        assert_eq!(
            h.handle(&HardwareInput::Reset, now),
            [lift(scan(0x2e)), lift(scan(0x2a))]
        );
        assert_eq!(h.deadline(), None);
        assert_eq!(h.release(), []);
        // Their late ups lift nothing again.
        assert_eq!(h.handle(&key(C, false), now), []);
    }

    #[test]
    fn two_fingers_scroll_and_the_end_of_it_does_not() {
        let now = Instant::now();
        let mut h = Hardware::new(true, REPEAT);
        let glide = |phase, dy| {
            HardwareInput::TrackpadScroll(TrackpadScroll {
                dx: 0.0,
                dy,
                modifiers: 0,
                phase,
            })
        };
        assert_eq!(
            h.handle(&glide(ScrollPhase::Changed, -4.5), now),
            [Act::Glide { dx: 0.0, dy: -4.5 }]
        );
        assert_eq!(h.handle(&glide(ScrollPhase::Ended, 0.0), now), []);
    }

    /// Every usage the receiver may send (`HardwareInput.supportedKey`) is a
    /// key, and none is another's.
    #[test]
    fn every_key_of_the_receiver_is_one_key_here() {
        let usages = (4..=69).chain(73..=100).chain(103..=111);
        let usages = usages.chain([135, 137, 144, 145]).chain(224..=231);
        let mut seen: Vec<(u32, Stroke)> = Vec::new();
        for u in usages {
            let s = stroke(u, false).unwrap_or_else(|| panic!("usage {u} is no key"));
            if let Some((other, _)) = seen.iter().find(|(_, t)| *t == s) {
                // The ISO # key and the ANSI \ key are the same key.
                assert_eq!((*other, u), (49, 50));
            }
            seen.push((u, s));
        }
        assert_eq!(stroke(0, true), None);
        assert_eq!(stroke(102, true), None);
        assert_eq!(stroke(u32::MAX, true), None);
    }

    #[test]
    fn the_repeat_follows_the_keyboard_settings() {
        let r = Repeat::from_windows(1, 31);
        assert_eq!(r.delay, Duration::from_millis(500));
        assert!((r.interval.as_secs_f64() - 1.0 / 30.0).abs() < 1e-6);
        let slow = Repeat::from_windows(3, 0);
        assert_eq!(slow.delay, Duration::from_secs(1));
        assert_eq!(slow.interval, Duration::from_millis(400));
    }
}
