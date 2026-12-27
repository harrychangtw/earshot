//! What the keys mean: hold right Option to talk, hold right Shift for a command (right Option +
//! right Shift also works in either order), Esc to cancel, another key or a click to interrupt.
//! Pure state, no macOS calls.

/// Virtual key code of the right Option key.
pub const RIGHT_OPTION: u16 = 61;
/// Virtual key codes of the left and right Shift keys.
pub const LEFT_SHIFT: u16 = 56;
pub const RIGHT_SHIFT: u16 = 60;
/// Virtual key code of Esc.
pub const ESC: u16 = 53;

/// A key event as the event tap saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// Right Option went down; `chord` says which modifiers were already held.
    TalkDown {
        chord: Chord,
    },
    TalkUp,
    /// Right Shift, the command key, went down or up.
    Shift {
        down: bool,
    },
    /// Any other key or modifier went down; `repeat` when it was held already.
    Down {
        key: u16,
        repeat: bool,
    },
    Up {
        key: u16,
    },
}

/// The modifiers already held when right Option goes down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chord {
    /// Right Option alone: ordinary dictation.
    None,
    /// Right Option with only right Shift: a voice command.
    Shift,
    /// Right Option with Control, Command or left Option: a shortcut, never a recording.
    Other,
}

/// A key picked on the question capsule, swallowed from the focused app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerKey {
    /// A number key 1 to 9, picking that option.
    Digit(u8),
    Up,
    Down,
    Enter,
    Escape,
}

/// What the recorder should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Start,
    /// Right Shift went down, or right Option went down while it was held: a command recording
    /// starts.
    StartVoice,
    /// Right Shift went down during plain dictation: the recording is now a command.
    Upgrade,
    Finish,
    /// Another key or a click while talking: stop, but keep what was said.
    Interrupt,
    Cancel,
    /// A key for the question capsule.
    Answer(AnswerKey),
}

/// The answer to one key event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub command: Option<Command>,
    /// Hide the event from the focused app.
    pub swallow: bool,
}

/// What the current hold is recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plain,
    Command,
}

/// Follows the talk keys, right Shift and Esc.
#[derive(Debug, Default)]
pub struct Hotkey {
    /// Right Option is down.
    ro: bool,
    /// Right Shift, the command key, is down.
    shift: bool,
    /// The app has not seen this right Option press, so its release is hidden too.
    ro_hidden: bool,
    /// The app has not seen this right Shift press, so its release is hidden too.
    shift_hidden: bool,
    /// The recording in progress, if any.
    recording: Option<Kind>,
    /// A third key or click turned the hold into a modifier: releases pass through to the app.
    modifier: bool,
    /// Esc's press was hidden, so its release must be too.
    esc_hidden: bool,
}

impl Hotkey {
    /// Catches up after events were missed; `ro_held` and `shift_held` are whether the keys are
    /// down now. Ends a recording whose key was released in the gap.
    pub fn resync(&mut self, ro_held: bool, shift_held: bool) -> Option<Command> {
        self.esc_hidden = false;
        let mut command = None;
        match self.recording {
            // Right Shift wins over a released right Option: a held Shift always makes the
            // recording a command, never a plain insertion.
            Some(Kind::Plain) if shift_held => {
                self.recording = Some(Kind::Command);
                command = Some(Command::Upgrade);
            }
            Some(Kind::Plain) if !ro_held => {
                self.recording = None;
                command = Some(Command::Finish);
            }
            Some(Kind::Command) if !shift_held => {
                self.recording = None;
                command = Some(Command::Finish);
            }
            _ => {}
        }
        self.ro = ro_held;
        self.shift = shift_held;
        // Only a key still down keeps its hidden release.
        if !ro_held {
            self.ro_hidden = false;
        }
        if !shift_held {
            self.shift_hidden = false;
        }
        if !self.ro && !self.shift {
            self.modifier = false;
        }
        command
    }

    pub fn feed(&mut self, input: Input) -> Verdict {
        // With neither key down there is no hold left to be a modifier: drop any stale flag so
        // the next right Shift press starts a command instead of being ignored.
        if !self.ro && !self.shift {
            self.modifier = false;
        }
        match input {
            // With another modifier it is a shortcut, not talking.
            Input::TalkDown {
                chord: Chord::Other,
            } => {
                self.ro = true;
                self.ro_hidden = false;
                self.shift = false;
                self.shift_hidden = false;
                self.modifier = false;
                Verdict::default()
            }
            Input::TalkDown { chord: Chord::None } => {
                if self.ro {
                    return Verdict {
                        command: None,
                        swallow: true,
                    };
                }
                self.ro = true;
                self.ro_hidden = true;
                self.shift = false;
                self.shift_hidden = false;
                self.modifier = false;
                self.recording = Some(Kind::Plain);
                Verdict {
                    command: Some(Command::Start),
                    swallow: true,
                }
            }
            Input::TalkDown {
                chord: Chord::Shift,
            } => {
                if self.recording == Some(Kind::Command) {
                    // Right Shift already started the command; right Option joins the hold.
                    if !self.ro {
                        self.ro = true;
                        self.ro_hidden = true;
                    }
                    return Verdict {
                        command: None,
                        swallow: true,
                    };
                }
                if self.recording == Some(Kind::Plain) {
                    // Right Shift is held during plain dictation: never fall back to an
                    // insertion, whichever right Option event arrives next.
                    if !self.ro {
                        self.ro = true;
                        self.ro_hidden = true;
                    }
                    self.shift = true;
                    self.modifier = false;
                    self.recording = Some(Kind::Command);
                    return Verdict {
                        command: Some(Command::Upgrade),
                        swallow: true,
                    };
                }
                if self.ro {
                    return Verdict {
                        command: None,
                        swallow: true,
                    };
                }
                self.ro = true;
                self.ro_hidden = true;
                self.shift = true;
                self.modifier = false;
                self.recording = Some(Kind::Command);
                Verdict {
                    command: Some(Command::StartVoice),
                    swallow: true,
                }
            }
            Input::TalkUp => {
                if !self.ro {
                    return Verdict::default();
                }
                self.ro = false;
                let swallow = self.ro_hidden && !self.modifier;
                self.ro_hidden = false;
                let command = if self.recording.take().is_some() {
                    Some(Command::Finish)
                } else {
                    None
                };
                if !self.ro && !self.shift {
                    self.modifier = false;
                }
                Verdict { command, swallow }
            }
            Input::Shift { down: true } => {
                if self.recording == Some(Kind::Plain) && self.ro {
                    // Right Option was held first: right Shift makes the hold a command. The app
                    // never saw Shift go down, so its release stays hidden too.
                    self.shift = true;
                    self.recording = Some(Kind::Command);
                    self.shift_hidden = true;
                    self.modifier = false;
                    return Verdict {
                        command: Some(Command::Upgrade),
                        swallow: true,
                    };
                }
                if self.shift {
                    return Verdict::default();
                }
                self.shift = true;
                if self.recording.is_none() && !self.modifier {
                    // Right Shift alone is the command key. The app sees Shift normally, so a
                    // quick Shift + letter still types its capital.
                    self.shift_hidden = false;
                    self.modifier = false;
                    self.recording = Some(Kind::Command);
                    return Verdict {
                        command: Some(Command::StartVoice),
                        swallow: false,
                    };
                }
                Verdict::default()
            }
            Input::Shift { down: false } => {
                if !self.shift {
                    return Verdict::default();
                }
                self.shift = false;
                let swallow = self.shift_hidden && !self.modifier;
                self.shift_hidden = false;
                let command = if self.recording == Some(Kind::Command) {
                    self.recording = None;
                    Some(Command::Finish)
                } else {
                    None
                };
                if !self.ro && !self.shift {
                    self.modifier = false;
                }
                Verdict { command, swallow }
            }
            Input::Down { key, repeat } => {
                if !repeat && key == RIGHT_SHIFT {
                    // This right Shift event belongs to another shortcut, not a command hold.
                    self.shift = false;
                    self.shift_hidden = false;
                }
                if key == ESC && repeat && self.esc_hidden {
                    return Verdict {
                        command: None,
                        swallow: true,
                    };
                }
                if key == ESC && !repeat {
                    // A fresh press: whatever was hidden before is over.
                    self.esc_hidden = false;
                }
                if let Some(_kind) = self.recording.take() {
                    if key == ESC && !repeat {
                        self.esc_hidden = true;
                        return Verdict {
                            command: Some(Command::Cancel),
                            swallow: true,
                        };
                    }
                    // Right Option is being used as a modifier: let the key through and stop
                    // listening. Repeats of an Esc held since before also cancel.
                    self.modifier = true;
                    return Verdict {
                        command: Some(if key == ESC {
                            Command::Cancel
                        } else {
                            Command::Interrupt
                        }),
                        swallow: false,
                    };
                }
                // Held keys after a cancel, or already a modifier: a fresh key turns the hold
                // into an ordinary modifier, so its releases pass through.
                if self.ro || self.shift {
                    self.modifier = true;
                }
                Verdict::default()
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

    fn shift(down: bool) -> Input {
        Input::Shift { down }
    }

    const ESC_REPEAT: Input = Input::Down {
        key: ESC,
        repeat: true,
    };

    const DOWN: Input = Input::TalkDown { chord: Chord::None };
    const CHORD_SHIFT: Input = Input::TalkDown {
        chord: Chord::Shift,
    };
    const CHORD_OTHER: Input = Input::TalkDown {
        chord: Chord::Other,
    };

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
            run(&[CHORD_OTHER, Input::TalkUp]),
            [(None, false), (None, false)]
        );
    }

    #[test]
    fn shift_with_another_modifier_is_still_a_chord() {
        let cmd: u16 = 55;
        assert_eq!(
            run(&[down(cmd), down(RIGHT_SHIFT), down(cmd), Input::TalkUp]),
            [(None, false), (None, false), (None, false), (None, false)]
        );
    }

    #[test]
    fn right_shift_alone_starts_and_finishes_a_command() {
        assert_eq!(
            run(&[shift(true), shift(false)]),
            [
                (Some(Command::StartVoice), false),
                (Some(Command::Finish), false)
            ]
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
    fn right_shift_starts_a_command_and_right_option_joins_it() {
        // Releasing Shift finishes; right Option's hidden release is swallowed.
        assert_eq!(
            run(&[shift(true), CHORD_SHIFT, shift(false), Input::TalkUp]),
            [
                (Some(Command::StartVoice), false),
                (None, true),
                (Some(Command::Finish), false),
                (None, true),
            ]
        );
        // Releasing right Option finishes; Shift's release passes because the app saw its press.
        assert_eq!(
            run(&[shift(true), CHORD_SHIFT, Input::TalkUp, shift(false)]),
            [
                (Some(Command::StartVoice), false),
                (None, true),
                (Some(Command::Finish), true),
                (None, false),
            ]
        );
    }

    #[test]
    fn a_shift_used_in_another_shortcut_does_not_stay_held() {
        let cmd: u16 = 55;
        let mut hotkey = Hotkey::default();
        assert_eq!(hotkey.feed(down(cmd)).command, None);
        assert_eq!(hotkey.feed(down(RIGHT_SHIFT)).command, None);
        assert_eq!(hotkey.feed(down(LEFT_SHIFT)).command, None);
        assert_eq!(hotkey.feed(DOWN).command, Some(Command::Start));
        assert_eq!(hotkey.feed(shift(true)).command, Some(Command::Upgrade));
    }

    #[test]
    fn shift_during_plain_dictation_upgrades_it_to_a_command() {
        // Releasing right Option finishes; the hidden Shift release is swallowed afterwards.
        assert_eq!(
            run(&[DOWN, shift(true), Input::TalkUp, shift(false)]),
            [
                (Some(Command::Start), true),
                (Some(Command::Upgrade), true),
                (Some(Command::Finish), true),
                (None, true),
            ]
        );
        // Releasing Shift finishes; right Option's hidden release is swallowed afterwards.
        assert_eq!(
            run(&[DOWN, shift(true), shift(false), Input::TalkUp]),
            [
                (Some(Command::Start), true),
                (Some(Command::Upgrade), true),
                (Some(Command::Finish), true),
                (None, true),
            ]
        );
    }

    #[test]
    fn a_shifted_right_option_during_plain_dictation_upgrades_it() {
        // Even if a right Option press arrives with right Shift already held while a plain
        // hold is under way, the recording becomes a command and never a plain insertion.
        let mut hotkey = Hotkey::default();
        assert_eq!(hotkey.feed(DOWN).command, Some(Command::Start));
        assert_eq!(hotkey.feed(CHORD_SHIFT).command, Some(Command::Upgrade));
        assert_eq!(hotkey.feed(Input::TalkUp).command, Some(Command::Finish));
    }

    #[test]
    fn a_third_key_in_a_command_interrupts_and_releases_pass() {
        assert_eq!(
            run(&[
                DOWN,
                shift(true),
                down(V),
                Input::Up { key: V },
                shift(false),
                Input::TalkUp
            ]),
            [
                (Some(Command::Start), true),
                (Some(Command::Upgrade), true),
                (Some(Command::Interrupt), false),
                (None, false),
                (None, false),
                (None, false),
            ]
        );
        assert_eq!(
            run(&[
                shift(true),
                CHORD_SHIFT,
                down(MOUSE),
                Input::TalkUp,
                shift(false)
            ]),
            [
                (Some(Command::StartVoice), false),
                (None, true),
                (Some(Command::Interrupt), false),
                (None, false),
                (None, false),
            ]
        );
    }

    #[test]
    fn esc_cancels_a_command_and_hides_both_keys() {
        assert_eq!(
            run(&[
                DOWN,
                shift(true),
                down(ESC),
                ESC_REPEAT,
                Input::Up { key: ESC },
                shift(false),
                Input::TalkUp,
            ]),
            [
                (Some(Command::Start), true),
                (Some(Command::Upgrade), true),
                (Some(Command::Cancel), true),
                (None, true),
                (None, true),
                (None, true),
                (None, true),
            ]
        );
        // Right Shift went down first, so the app saw it and must see its release too.
        assert_eq!(
            run(&[
                shift(true),
                CHORD_SHIFT,
                down(ESC),
                Input::Up { key: ESC },
                Input::TalkUp,
                shift(false),
            ]),
            [
                (Some(Command::StartVoice), false),
                (None, true),
                (Some(Command::Cancel), true),
                (None, true),
                (None, true),
                (None, false),
            ]
        );
    }

    #[test]
    fn resync_ends_a_missed_release_and_forgets_esc() {
        let mut hotkey = Hotkey::default();
        hotkey.feed(DOWN);
        assert_eq!(hotkey.resync(true, false), None);
        assert_eq!(hotkey.resync(false, false), Some(Command::Finish));
        hotkey.feed(DOWN);
        hotkey.feed(down(ESC));
        assert_eq!(hotkey.resync(false, false), None);
        assert!(!hotkey.feed(down(ESC)).swallow);
    }

    #[test]
    fn resync_turns_a_plain_recording_into_a_command_when_shift_is_held() {
        let mut hotkey = Hotkey::default();
        hotkey.feed(DOWN);
        assert_eq!(hotkey.resync(true, true), Some(Command::Upgrade));
        assert_eq!(hotkey.resync(true, false), Some(Command::Finish));
        // Right Option's release was missed while right Shift is held: still a command, not an
        // insertion.
        let mut hotkey = Hotkey::default();
        hotkey.feed(DOWN);
        assert_eq!(hotkey.resync(false, true), Some(Command::Upgrade));
        assert_eq!(hotkey.resync(false, false), Some(Command::Finish));
    }

    #[test]
    fn right_shift_still_upgrades_after_a_missed_shift_release() {
        // A stale right Shift flag must not make the next Shift press pass through as plain.
        let mut hotkey = Hotkey::default();
        hotkey.feed(shift(true));
        hotkey.feed(DOWN);
        assert_eq!(hotkey.feed(shift(true)).command, Some(Command::Upgrade));
        assert_eq!(hotkey.feed(Input::TalkUp).command, Some(Command::Finish));
    }

    #[test]
    fn a_stale_modifier_flag_does_not_swallow_the_next_right_shift() {
        // Right Shift, then Cmd+D interrupts; releasing Shift before Cmd must not leave the
        // modifier flag set for the next right Shift press.
        let cmd: u16 = 55;
        let mut hotkey = Hotkey::default();
        assert_eq!(hotkey.feed(shift(true)).command, Some(Command::StartVoice));
        assert_eq!(hotkey.feed(down(cmd)).command, Some(Command::Interrupt));
        assert_eq!(hotkey.feed(down(RIGHT_SHIFT)).command, None);
        assert_eq!(hotkey.feed(Input::Up { key: cmd }).command, None);
        assert_eq!(hotkey.feed(shift(true)).command, Some(Command::StartVoice));
    }

    #[test]
    fn resync_ends_a_command_when_right_shift_is_missing() {
        let mut hotkey = Hotkey::default();
        hotkey.feed(shift(true));
        assert_eq!(hotkey.resync(false, true), None);
        assert_eq!(hotkey.resync(false, false), Some(Command::Finish));
        let mut hotkey = Hotkey::default();
        hotkey.feed(DOWN);
        hotkey.feed(shift(true));
        assert_eq!(hotkey.resync(true, true), None);
        assert_eq!(hotkey.resync(true, false), Some(Command::Finish));
    }
}
