//! What the keys mean: hold right Option to talk, Esc to cancel, another key or a click to
//! interrupt. Pure state, no macOS calls.

/// Virtual key code of the right Option key.
pub const RIGHT_OPTION: u16 = 61;
/// Virtual key code of Esc.
pub const ESC: u16 = 53;

/// A key event as the event tap saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// Right Option went down; `chord` when another modifier was already held.
    TalkDown {
        chord: bool,
    },
    TalkUp,
    /// Any other key or modifier went down; `repeat` when it was held already.
    Down {
        key: u16,
        repeat: bool,
    },
    Up {
        key: u16,
    },
}

/// What the recorder should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Start,
    Finish,
    /// Another key or a click while talking: stop, but keep what was said.
    Interrupt,
    Cancel,
}

/// The answer to one key event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub command: Option<Command>,
    /// Hide the event from the focused app.
    pub swallow: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hold {
    #[default]
    Up,
    /// Held and talking.
    Talking,
    /// Still held after Esc cancelled. The app saw nothing of it.
    Spent,
    /// Still held, as a modifier for other keys. The app saw those, so it must see the release.
    Modifier,
}

/// Follows the talk key and Esc.
#[derive(Debug, Default)]
pub struct Hotkey {
    hold: Hold,
    /// Esc's press was hidden, so its release must be too.
    esc_hidden: bool,
}

impl Hotkey {
    /// Catches up after events were missed; `held` is whether the talk key is down now.
    pub fn resync(&mut self, held: bool) -> Option<Command> {
        self.esc_hidden = false;
        if held {
            None
        } else {
            self.feed(Input::TalkUp).command
        }
    }
    pub fn feed(&mut self, input: Input) -> Verdict {
        match input {
            // With another modifier it is a shortcut, not talking.
            Input::TalkDown { chord: true } => Verdict::default(),
            Input::TalkDown { chord: false } => {
                let start = self.hold == Hold::Up;
                if start {
                    self.hold = Hold::Talking;
                }
                Verdict {
                    command: start.then_some(Command::Start),
                    swallow: true,
                }
            }
            Input::TalkUp => {
                let was = std::mem::take(&mut self.hold);
                Verdict {
                    command: (was == Hold::Talking).then_some(Command::Finish),
                    swallow: matches!(was, Hold::Talking | Hold::Spent),
                }
            }
            // An Esc held since before belongs to the app, which must see its release: it cancels
            // like any other key below.
            Input::Down {
                key: ESC,
                repeat: false,
            } if self.hold == Hold::Talking => {
                self.hold = Hold::Spent;
                self.esc_hidden = true;
                Verdict {
                    command: Some(Command::Cancel),
                    swallow: true,
                }
            }
            Input::Down {
                key: ESC,
                repeat: true,
            } if self.esc_hidden => Verdict {
                command: None,
                swallow: true,
            },
            // Right Option is being used as a modifier: let the key through and stop listening.
            Input::Down { key, .. } => {
                let talking = self.hold == Hold::Talking;
                if self.hold != Hold::Up {
                    self.hold = Hold::Modifier;
                }
                if key == ESC {
                    // A fresh press: whatever was hidden before is over.
                    self.esc_hidden = false;
                }
                Verdict {
                    command: talking.then_some(if key == ESC {
                        Command::Cancel
                    } else {
                        Command::Interrupt
                    }),
                    swallow: false,
                }
            }
            Input::Up { key: ESC } => Verdict {
                command: None,
                swallow: std::mem::take(&mut self.esc_hidden),
            },
            Input::Up { .. } => Verdict::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: u16 = 9;
    /// Stands for a mouse button among key codes, which end at 127 (as in `tap.rs`).
    const MOUSE: u16 = u16::MAX;

    fn run(inputs: &[Input]) -> Vec<(Option<Command>, bool)> {
        let mut hotkey = Hotkey::default();
        inputs
            .iter()
            .map(|&i| hotkey.feed(i))
            .map(|v| (v.command, v.swallow))
            .collect()
    }

    fn down(key: u16) -> Input {
        Input::Down { key, repeat: false }
    }

    const ESC_REPEAT: Input = Input::Down {
        key: ESC,
        repeat: true,
    };

    const DOWN: Input = Input::TalkDown { chord: false };

    #[test]
    fn hold_and_release_is_hidden_from_the_app() {
        assert_eq!(
            run(&[DOWN, Input::TalkUp]),
            [(Some(Command::Start), true), (Some(Command::Finish), true)]
        );
    }

    #[test]
    fn esc_cancels_once_and_is_hidden_with_its_repeats_and_release() {
        assert_eq!(
            run(&[
                DOWN,
                down(ESC),
                ESC_REPEAT,
                Input::Up { key: ESC },
                Input::TalkUp,
                down(ESC),
                Input::Up { key: ESC },
            ]),
            [
                (Some(Command::Start), true),
                (Some(Command::Cancel), true),
                (None, true),
                (None, true),
                (None, true),
                (None, false),
                (None, false),
            ]
        );
    }

    #[test]
    fn esc_released_after_the_talk_key_is_still_hidden() {
        assert_eq!(
            run(&[DOWN, down(ESC), Input::TalkUp, Input::Up { key: ESC }])[3],
            (None, true)
        );
    }

    #[test]
    fn another_key_makes_it_a_modifier() {
        assert_eq!(
            run(&[DOWN, down(V), Input::Up { key: V }, Input::TalkUp]),
            [
                (Some(Command::Start), true),
                (Some(Command::Interrupt), false),
                (None, false),
                (None, false),
            ]
        );
    }

    #[test]
    fn a_click_interrupts_and_reaches_the_app() {
        assert_eq!(
            run(&[DOWN, down(MOUSE), Input::TalkUp]),
            [
                (Some(Command::Start), true),
                (Some(Command::Interrupt), false),
                (None, false),
            ]
        );
    }

    #[test]
    fn a_hidden_esc_whose_release_was_missed_does_not_hide_the_next() {
        assert_eq!(
            run(&[
                DOWN,
                down(ESC),
                Input::TalkUp,
                down(ESC),
                ESC_REPEAT,
                Input::Up { key: ESC }
            ])[3..],
            [(None, false), (None, false), (None, false)]
        );
    }

    #[test]
    fn a_chord_never_starts() {
        assert_eq!(
            run(&[Input::TalkDown { chord: true }, Input::TalkUp]),
            [(None, false), (None, false)]
        );
    }

    #[test]
    fn typing_without_the_talk_key_passes() {
        assert_eq!(
            run(&[down(V), Input::Up { key: V }]),
            [(None, false), (None, false)]
        );
    }

    #[test]
    fn esc_held_from_before_cancels_but_stays_with_the_app() {
        assert_eq!(
            run(&[down(ESC), DOWN, ESC_REPEAT, Input::Up { key: ESC }]),
            [
                (None, false),
                (Some(Command::Start), true),
                (Some(Command::Cancel), false),
                (None, false),
            ]
        );
    }

    #[test]
    fn resync_ends_a_missed_release_and_forgets_esc() {
        let mut hotkey = Hotkey::default();
        hotkey.feed(DOWN);
        assert_eq!(hotkey.resync(true), None);
        assert_eq!(hotkey.resync(false), Some(Command::Finish));
        hotkey.feed(DOWN);
        hotkey.feed(down(ESC));
        assert_eq!(hotkey.resync(false), None);
        assert!(!hotkey.feed(down(ESC)).swallow);
    }
}
