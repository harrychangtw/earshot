//! What the keys mean: hold right Option to talk, Esc to cancel. Pure state, no macOS calls.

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
    /// Any other key or modifier went down.
    Down {
        key: u16,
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
    /// Still held after a cancel.
    Spent,
}

/// Follows the talk key and Esc.
#[derive(Debug, Default)]
pub struct Hotkey {
    hold: Hold,
    /// Esc's press was hidden, so its release must be too.
    esc_hidden: bool,
}

impl Hotkey {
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
                    swallow: was != Hold::Up,
                }
            }
            Input::Down { key: ESC } if self.hold == Hold::Talking => {
                self.hold = Hold::Spent;
                self.esc_hidden = true;
                Verdict {
                    command: Some(Command::Cancel),
                    swallow: true,
                }
            }
            // Autorepeat of the Esc that cancelled.
            Input::Down { key: ESC } if self.esc_hidden => Verdict {
                command: None,
                swallow: true,
            },
            // Right Option is being used as a modifier: let the key through and stop listening.
            Input::Down { .. } => {
                let talking = self.hold == Hold::Talking;
                if talking {
                    self.hold = Hold::Spent;
                }
                Verdict {
                    command: talking.then_some(Command::Cancel),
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

    fn run(inputs: &[Input]) -> Vec<(Option<Command>, bool)> {
        let mut hotkey = Hotkey::default();
        inputs
            .iter()
            .map(|&i| hotkey.feed(i))
            .map(|v| (v.command, v.swallow))
            .collect()
    }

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
                Input::Down { key: ESC },
                Input::Down { key: ESC },
                Input::Up { key: ESC },
                Input::TalkUp,
                Input::Down { key: ESC },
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
            run(&[
                DOWN,
                Input::Down { key: ESC },
                Input::TalkUp,
                Input::Up { key: ESC }
            ])[3],
            (None, true)
        );
    }

    #[test]
    fn another_key_makes_it_a_modifier() {
        assert_eq!(
            run(&[
                DOWN,
                Input::Down { key: V },
                Input::Up { key: V },
                Input::TalkUp
            ]),
            [
                (Some(Command::Start), true),
                (Some(Command::Cancel), false),
                (None, false),
                (None, true),
            ]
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
            run(&[Input::Down { key: V }, Input::Up { key: V }]),
            [(None, false), (None, false)]
        );
    }
}
