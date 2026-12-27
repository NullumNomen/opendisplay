//! This PC's keyboard as the `key` message wants it: USB HID usages of physical keys, never text.
//! The sender's own layout, input method and repeat settings decide what a key types. No key is
//! ever logged.

use opendisplay_proto::control::Key;
use std::collections::BTreeMap;

const CAPS: u32 = 1 << 16;
const SHIFT: u32 = 1 << 17;
const CONTROL: u32 = 1 << 18;
const OPTION: u32 = 1 << 19;
const COMMAND: u32 = 1 << 20;
const KEYPAD: u32 = 1 << 21;

const TAB: u32 = 43;
const ESCAPE: u32 = 41;
const F2: u32 = 59;
const F4: u32 = 61;
const DELETE: u32 = 76;
pub const CAPS_LOCK: u32 = 57;

/// The HID usage of a key by its set 1 scan code (`extended`: with the E0 prefix), or None for a
/// key the protocol does not carry. Among those are the shifts a keyboard adds around extended
/// keys (E0 2A, E0 36).
pub fn usage(scan: u16, extended: bool) -> Option<u32> {
    /// Scan codes 01 to 53, in order; 0: none.
    const PLAIN: [u8; 0x53] = [
        41, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 42, 43, // Esc, 1 to Tab
        20, 26, 8, 21, 23, 28, 24, 12, 18, 19, 47, 48, 40, 224, // Q to ], Enter, left Ctrl
        4, 22, 7, 9, 10, 11, 13, 14, 15, 51, 52, 53, 225, 49, // A to `, left Shift, backslash
        29, 27, 6, 25, 5, 17, 16, 54, 55, 56, 229, 85, // Z to /, right Shift, keypad *
        226, 44, 57, // left Alt, Space, Caps Lock
        58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 83, 0, // F1 to F10, Num Lock, Scroll Lock
        95, 96, 97, 86, 92, 93, 94, 87, 89, 90, 91, 98, 99, // keypad
    ];
    let code = if extended {
        match scan {
            0x1C => 88,  // keypad Enter
            0x1D => 228, // right Ctrl
            0x35 => 84,  // keypad /
            0x38 => 230, // right Alt
            0x47 => 74,  // Home
            0x48 => 82,  // Up
            0x49 => 75,  // Page Up
            0x4B => 80,  // Left
            0x4D => 79,  // Right
            0x4F => 77,  // End
            0x50 => 81,  // Down
            0x51 => 78,  // Page Down
            0x52 => 73,  // Insert
            0x53 => DELETE,
            0x5B => 227, // left Windows
            0x5C => 231, // right Windows
            _ => 0,
        }
    } else {
        match scan {
            0x01..=0x53 => PLAIN[scan as usize - 1].into(),
            0x56 => 100, // the key next to a short left Shift
            0x57 => 68,  // F11
            0x58 => 69,  // F12
            0x59 => 103, // keypad =
            0x64..=0x6B => 104 + u32::from(scan - 0x64), // F13 to F20
            0x71 => 145, // LANG2
            0x72 => 144, // LANG1
            0x73 => 135, // Japanese Ro
            0x7D => 137, // Yen
            _ => 0,
        }
    };
    (code != 0).then_some(code)
}

fn keypad(usage: u32) -> bool {
    matches!(usage, 83..=99 | 103)
}

/// What is held, so that a key is sent once however often Windows repeats it, and whatever the
/// sender was told is down gets released.
#[derive(Default)]
pub struct Keyboard {
    /// The session generation `Held::sent` is about.
    generation: u64,
    /// The keys that are down, by usage.
    held: BTreeMap<u32, Held>,
}

struct Held {
    /// The Windows virtual key, to ask whether it is still down.
    vk: u16,
    /// The live sender was told it is down.
    sent: bool,
}

impl Keyboard {
    fn follow(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            // The new sender never saw them go down.
            self.held.values_mut().for_each(|h| h.sent = false);
        }
    }

    /// The `mod` mask of what is held; `caps`: Caps Lock is on.
    pub fn modifiers(&self, caps: bool) -> u32 {
        self.held
            .keys()
            .map(|usage| match usage {
                224 | 228 => CONTROL,
                225 | 229 => SHIFT,
                226 | 230 => OPTION,
                227 | 231 => COMMAND,
                _ => 0,
            })
            .fold(if caps { CAPS } else { 0 }, |all, m| all | m)
    }

    /// Whether `usage`, pressed now, means something to Windows or to this app and so stays here:
    /// F2 (the overlay), Alt+F4 (quit), and the combinations Windows acts on whatever an app does.
    fn stays(&self, usage: u32) -> bool {
        let m = self.modifiers(false);
        let (alt, control) = (m & OPTION != 0, m & CONTROL != 0);
        match usage {
            F2 => true,
            F4 | TAB => alt,
            ESCAPE => alt || control,
            DELETE => alt && control,
            _ => false,
        }
    }

    /// The `key` to send for a key of this keyboard going down or up during `generation`, if any.
    pub fn key(
        &mut self,
        generation: u64,
        usage: u32,
        vk: u16,
        down: bool,
        caps: bool,
    ) -> Option<Key> {
        self.follow(generation);
        if down {
            // The sender repeats a held key by itself.
            if self.held.contains_key(&usage) {
                return None;
            }
            let sent = !self.stays(usage);
            self.held.insert(usage, Held { vk, sent });
            sent.then(|| self.message(usage, true, caps))
        } else {
            let was = self.held.remove(&usage)?;
            was.sent.then(|| self.message(usage, false, caps))
        }
    }

    fn message(&self, code: u32, down: bool, caps: bool) -> Key {
        Key {
            code,
            down,
            modifiers: self.modifiers(caps) | if keypad(code) { KEYPAD } else { 0 },
        }
    }

    /// Whether the live sender was told of a key that is down.
    pub fn any_sent(&self) -> bool {
        self.held.values().any(|h| h.sent)
    }

    /// Releases the keys that went up unseen (Ctrl+Alt+Del and UAC prompts take the keyboard away
    /// without a word); `down` asks Windows about a virtual key. Keypad keys are not asked about:
    /// their virtual key changes with Num Lock and Shift.
    pub fn gone(&mut self, caps: bool, down: impl Fn(u16) -> bool) -> Vec<Key> {
        let gone: Vec<u32> = self
            .held
            .iter()
            .filter(|(usage, h)| !keypad(**usage) && !down(h.vk))
            .map(|(usage, _)| *usage)
            .collect();
        gone.into_iter()
            .filter_map(|usage| self.key(self.generation, usage, 0, false, caps))
            .collect()
    }

    /// Forgets everything held (the keyboard goes to another window); true if the sender has to
    /// be told.
    pub fn clear(&mut self) -> bool {
        let sent = self.any_sent();
        self.held.clear();
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const A: u32 = 4;
    const LEFT_SHIFT: u32 = 225;
    const LEFT_ALT: u32 = 226;
    const LEFT_CONTROL: u32 = 224;
    const LEFT_WIN: u32 = 227;

    fn press(k: &mut Keyboard, usage: u32) -> Option<Key> {
        k.key(1, usage, usage as u16, true, false)
    }

    fn lift(k: &mut Keyboard, usage: u32) -> Option<Key> {
        k.key(1, usage, usage as u16, false, false)
    }

    fn key(code: u32, down: bool, modifiers: u32) -> Option<Key> {
        Some(Key {
            code,
            down,
            modifiers,
        })
    }

    #[test]
    fn scan_codes_are_the_keys_they_are_printed_on() {
        for (scan, extended, hid) in [
            (0x01, false, 41),
            (0x02, false, 30),
            (0x0B, false, 39),
            (0x0E, false, 42),
            (0x0F, false, 43),
            (0x10, false, 20),
            (0x19, false, 19),
            (0x1C, false, 40),
            (0x1D, false, 224),
            (0x1E, false, 4),
            (0x26, false, 15),
            (0x29, false, 53),
            (0x2A, false, 225),
            (0x2B, false, 49),
            (0x2C, false, 29),
            (0x32, false, 16),
            (0x35, false, 56),
            (0x36, false, 229),
            (0x37, false, 85),
            (0x38, false, 226),
            (0x39, false, 44),
            (0x3A, false, 57),
            (0x3B, false, 58),
            (0x44, false, 67),
            (0x45, false, 83),
            (0x47, false, 95),
            (0x4A, false, 86),
            (0x4E, false, 87),
            (0x52, false, 98),
            (0x53, false, 99),
            (0x58, false, 69),
            (0x6B, false, 111),
            (0x48, true, 82),
            (0x4B, true, 80),
            (0x53, true, 76),
            (0x5B, true, 227),
        ] {
            assert_eq!(usage(scan, extended), Some(hid), "{scan:#x} {extended}");
        }
        for (scan, extended) in [
            (0, false),
            (0x46, false),
            (0x2A, true),
            (0x36, true),
            (0xFF, false),
        ] {
            assert_eq!(usage(scan, extended), None, "{scan:#x} {extended}");
        }
    }

    /// Each key has a usage of its own, and one the Mac knows (Shared/HardwareInput.swift).
    #[test]
    fn every_usage_is_carried_and_used_once() {
        let mut seen = BTreeSet::new();
        for (scan, extended) in (0..=0xFF).flat_map(|s| [(s, false), (s, true)]) {
            if let Some(u) = usage(scan, extended) {
                assert!(seen.insert(u), "{u} twice");
                assert!(
                    matches!(u, 4..=69 | 73..=100 | 103..=111 | 135 | 137 | 144 | 145 | 224..=231),
                    "{u}"
                );
            }
        }
        assert!((4..=49).chain(51..=69).all(|u| seen.contains(&u)));
        assert!((73..=100).chain(224..=231).all(|u| seen.contains(&u)));
    }

    #[test]
    fn a_held_key_is_sent_once_with_its_modifiers() {
        let mut k = Keyboard::default();
        assert_eq!(press(&mut k, LEFT_SHIFT), key(LEFT_SHIFT, true, SHIFT));
        assert_eq!(press(&mut k, A), key(A, true, SHIFT));
        assert_eq!(
            press(&mut k, A),
            None,
            "Windows repeats, the sender does too"
        );
        assert_eq!(lift(&mut k, LEFT_SHIFT), key(LEFT_SHIFT, false, 0));
        assert_eq!(lift(&mut k, A), key(A, false, 0));
        assert_eq!(lift(&mut k, A), None);
        assert_eq!(k.key(1, A, 0, true, true), key(A, true, CAPS));
        assert_eq!(press(&mut k, 95), key(95, true, KEYPAD));
    }

    #[test]
    fn the_windows_key_is_command_and_alt_is_option() {
        let mut k = Keyboard::default();
        assert_eq!(press(&mut k, LEFT_WIN), key(LEFT_WIN, true, COMMAND));
        assert_eq!(press(&mut k, 6), key(6, true, COMMAND), "Command-C");
        assert_eq!(
            press(&mut k, LEFT_ALT),
            key(LEFT_ALT, true, COMMAND | OPTION)
        );
    }

    #[test]
    fn what_windows_or_the_app_acts_on_stays_here() {
        let mut k = Keyboard::default();
        assert_eq!(press(&mut k, F2), None);
        assert_eq!(lift(&mut k, F2), None);
        assert!(press(&mut k, F4).is_some() && lift(&mut k, F4).is_some());
        assert!(press(&mut k, DELETE).is_some() && lift(&mut k, DELETE).is_some());
        press(&mut k, LEFT_ALT);
        assert_eq!(press(&mut k, F4), None, "Alt+F4 quits");
        assert_eq!(lift(&mut k, F4), None);
        assert_eq!(press(&mut k, TAB), None);
        assert_eq!(press(&mut k, ESCAPE), None);
        lift(&mut k, ESCAPE);
        press(&mut k, LEFT_CONTROL);
        assert_eq!(press(&mut k, DELETE), None);
        lift(&mut k, LEFT_ALT);
        assert_eq!(press(&mut k, ESCAPE), None, "Ctrl+Esc opens Start");
        assert!(press(&mut k, A).is_some());
    }

    #[test]
    fn a_new_sender_hears_only_of_keys_pressed_for_it() {
        let mut k = Keyboard::default();
        press(&mut k, A);
        assert!(k.any_sent());
        assert_eq!(k.key(2, A, 0, true, false), None, "still held: a repeat");
        assert!(!k.any_sent());
        assert_eq!(k.key(2, A, 0, false, false), None);
        assert_eq!(k.key(2, A, 0, true, false), key(A, true, 0));
    }

    #[test]
    fn keys_that_went_up_unseen_are_released() {
        let mut k = Keyboard::default();
        for u in [LEFT_CONTROL, LEFT_ALT, A, 95] {
            press(&mut k, u);
        }
        assert!(k.gone(false, |_| true).is_empty());
        let up: Vec<u32> = k
            .gone(false, |vk| vk == A as u16)
            .iter()
            .map(|m| {
                assert!(!m.down);
                m.code
            })
            .collect();
        assert_eq!(
            up,
            [LEFT_CONTROL, LEFT_ALT],
            "A is down, the keypad is not asked about"
        );
        assert!(k.clear(), "A and the keypad key");
        assert!(!k.clear());
    }
}
