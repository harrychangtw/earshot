//! One dictation after another: what happens at each key command, at the cap and when a
//! transcript is done. The microphone, the model and the screen sit behind `Stage`.

use crate::audio::{MAX_SAMPLES, SAMPLE_RATE, has_speech};
use crate::hotkey::Command;
use std::collections::VecDeque;
use std::time::Instant;

/// Shorter recordings are taps, not talking: they end without a message.
const TAP: usize = SAMPLE_RATE * 3 / 10;

#[derive(Debug, PartialEq)]
pub enum Event {
    Key(Command, Instant),
    /// Recording number `.0` reached the cap.
    Full(u64),
    /// A transcript was inserted, or not.
    Done(Result<(), Problem>),
}

/// Why nothing was inserted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    NoSpeech,
    MicrophoneDenied,
    ModelMissing,
    SecureInput,
    /// Another app came to the front before the text was ready.
    AppChanged,
    Failed(String),
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Problem::NoSpeech => "No speech heard".into(),
            Problem::MicrophoneDenied => {
                "Microphone is off. System Settings > Privacy & Security > Microphone: turn on Earshot"
                    .into()
            }
            Problem::ModelMissing => format!(
                "Model missing. Run: {} download",
                std::env::current_exe().unwrap_or_default().display()
            ),
            Problem::SecureInput => {
                "Typing is protected here, nothing typed. Copied to clipboard.".into()
            }
            Problem::AppChanged => {
                "Another app is in front, nothing typed. Copied to clipboard.".into()
            }
            Problem::Failed(why) => format!("Dictation failed: {why}"),
        }
    }
}

/// What the overlay shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Listening,
    Writing,
    /// A transcript was typed: the pill folds into a check and leaves by itself.
    Done,
    /// A short message that goes away by itself; `beep` when something needs attention.
    Message {
        text: String,
        beep: bool,
    },
}

/// Everything a session does to the world.
pub trait Stage {
    /// Opens the microphone for recording `id`.
    fn open(&mut self, id: u64) -> Result<(), Problem>;
    /// Closes the microphone and returns the sound.
    fn close(&mut self) -> Vec<f32>;
    /// Transcribes and inserts, or only copies to the clipboard when `copy`, then reports
    /// `Event::Done`.
    fn transcribe(&mut self, samples: Vec<f32>, released: Instant, copy: bool);
    fn show(&mut self, status: Status);
}

pub struct Session<S> {
    stage: S,
    /// Number of the latest recording.
    id: u64,
    recording: bool,
    /// The last recording was cut off at the cap.
    capped: bool,
    /// Transcripts not done yet, oldest first: `true` when only going to the clipboard. `Done`
    /// reports them in the same order.
    pending: VecDeque<bool>,
}

impl<S: Stage> Session<S> {
    pub fn new(stage: S) -> Self {
        Session {
            stage,
            id: 0,
            recording: false,
            capped: false,
            pending: VecDeque::new(),
        }
    }

    pub fn on(&mut self, event: Event) {
        let copied = if matches!(event, Event::Done(_)) {
            self.pending.pop_front().unwrap_or(false)
        } else {
            false
        };
        match event {
            Event::Key(Command::Start, _) if !self.recording => {
                self.id += 1;
                match self.stage.open(self.id) {
                    Ok(()) => {
                        self.recording = true;
                        self.capped = false;
                        self.stage.show(Status::Listening);
                    }
                    Err(problem) => self.report(&problem),
                }
            }
            Event::Key(Command::Finish, at) if self.recording => self.finish(at, false),
            Event::Key(Command::Interrupt, at) if self.recording => self.finish(at, true),
            Event::Key(Command::Cancel, _) if self.recording => {
                self.recording = false;
                self.stage.close();
                self.stage.show(Status::Idle);
            }
            Event::Key(..) => {}
            Event::Full(id) if self.recording && id == self.id => {
                self.capped = true;
                self.finish(Instant::now(), false);
            }
            Event::Full(_) => {}
            // A later recording already has the overlay.
            Event::Done(_) if self.recording || !self.pending.is_empty() => {}
            Event::Done(Ok(())) if self.capped => self.stage.show(Status::Message {
                text: "Stopped at 60 seconds, the longest recording".into(),
                beep: false,
            }),
            Event::Done(Ok(())) if copied => self.stage.show(Status::Message {
                text: "Copied to clipboard".into(),
                beep: false,
            }),
            Event::Done(Ok(())) => self.stage.show(Status::Done),
            Event::Done(Err(problem)) => self.report(&problem),
        }
    }

    fn finish(&mut self, at: Instant, copy: bool) {
        self.recording = false;
        let samples = self.stage.close();
        // `Event::Full` may still be on its way: the sound itself says the cap was reached.
        self.capped = samples.len() >= MAX_SAMPLES;
        if samples.len() < TAP {
            self.stage.show(Status::Idle);
        } else if !has_speech(&samples) {
            self.report(&Problem::NoSpeech);
        } else {
            self.pending.push_back(copy);
            self.stage.show(Status::Writing);
            self.stage.transcribe(samples, at, copy);
        }
    }

    fn report(&mut self, problem: &Problem) {
        self.stage.show(Status::Message {
            text: problem.message(),
            beep: *problem != Problem::NoSpeech,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        sound: Vec<f32>,
        refuse: Option<Problem>,
        open: bool,
        transcribed: Vec<usize>,
        /// Whether each transcription was told to copy only.
        copies: Vec<bool>,
        shown: Vec<Status>,
    }

    impl Stage for Fake {
        fn open(&mut self, _: u64) -> Result<(), Problem> {
            assert!(!self.open);
            match self.refuse.take() {
                Some(problem) => Err(problem),
                None => {
                    self.open = true;
                    Ok(())
                }
            }
        }
        fn close(&mut self) -> Vec<f32> {
            assert!(std::mem::take(&mut self.open));
            self.sound.clone()
        }
        fn transcribe(&mut self, samples: Vec<f32>, _: Instant, copy: bool) {
            self.transcribed.push(samples.len());
            self.copies.push(copy);
        }
        fn show(&mut self, status: Status) {
            self.shown.push(status);
        }
    }

    fn session(level: f32, samples: usize) -> Session<Fake> {
        Session::new(Fake {
            sound: vec![level; samples],
            ..Fake::default()
        })
    }

    fn key(command: Command) -> Event {
        Event::Key(command, Instant::now())
    }

    fn message(problem: Problem) -> Status {
        Status::Message {
            text: problem.message(),
            beep: problem != Problem::NoSpeech,
        }
    }

    #[test]
    fn hold_talk_release_transcribes_once() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.transcribed, [SAMPLE_RATE]);
        assert_eq!(s.stage.copies, [false]);
        assert_eq!(
            s.stage.shown,
            [Status::Listening, Status::Writing, Status::Done]
        );
    }

    #[test]
    fn interrupt_transcribes_to_clipboard() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        assert_eq!(s.stage.transcribed, [SAMPLE_RATE]);
        assert_eq!(s.stage.copies, [true]);
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown,
            [
                Status::Listening,
                Status::Writing,
                Status::Message {
                    text: "Copied to clipboard".into(),
                    beep: false
                }
            ]
        );
    }

    #[test]
    fn a_tap_interrupt_ends_quietly() {
        let mut s = session(0.1, TAP - 1);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        assert!(s.stage.transcribed.is_empty());
        assert_eq!(s.stage.shown, [Status::Listening, Status::Idle]);
    }

    #[test]
    fn a_silent_interrupt_says_no_speech() {
        let mut s = session(0.001, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        assert!(s.stage.transcribed.is_empty());
        assert_eq!(s.stage.shown[1], message(Problem::NoSpeech));
    }

    #[test]
    fn an_interrupt_done_while_talking_again_is_not_announced() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        s.on(key(Command::Start));
        s.on(Event::Done(Ok(())));
        s.on(key(Command::Finish));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.copies, [true, false]);
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn a_failed_interrupt_does_not_mark_the_next_dictation_copied() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        s.on(Event::Done(Err(Problem::Failed("model".into()))));
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn only_a_typed_transcript_shows_the_check() {
        let copied = Status::Message {
            text: "Copied to clipboard".into(),
            beep: false,
        };
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&copied));
        // The next dictation, typed as usual, lands with the check.
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
        assert_eq!(
            s.stage.shown.iter().filter(|s| **s == Status::Done).count(),
            1
        );
    }

    #[test]
    fn an_interrupt_at_the_cap_still_says_it_stopped_at_60_seconds() {
        let mut s = session(0.1, MAX_SAMPLES);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        s.on(Event::Full(1));
        assert_eq!(s.stage.copies, [true]);
        s.on(Event::Done(Ok(())));
        assert!(matches!(
            s.stage.shown.last(),
            Some(Status::Message { text, .. }) if text.contains("60 seconds")
        ));
    }

    #[test]
    fn an_empty_recording_or_a_tap_ends_quietly() {
        for samples in [0, TAP - 1] {
            let mut s = session(0.1, samples);
            s.on(key(Command::Start));
            s.on(key(Command::Finish));
            assert!(s.stage.transcribed.is_empty());
            assert_eq!(s.stage.shown, [Status::Listening, Status::Idle]);
        }
    }

    #[test]
    fn silence_says_so_and_inserts_nothing() {
        let mut s = session(0.001, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        assert!(s.stage.transcribed.is_empty());
        assert_eq!(s.stage.shown[1], message(Problem::NoSpeech));
    }

    #[test]
    fn cancel_closes_the_microphone_and_drops_the_sound() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Cancel));
        assert!(!s.stage.open);
        assert!(s.stage.transcribed.is_empty());
        assert_eq!(s.stage.shown, [Status::Listening, Status::Idle]);
    }

    #[test]
    fn the_cap_transcribes_and_the_late_release_does_nothing() {
        let mut s = session(0.1, MAX_SAMPLES);
        s.on(key(Command::Start));
        s.on(Event::Full(1));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.transcribed, [MAX_SAMPLES]);
        s.on(Event::Done(Ok(())));
        let message = Status::Message {
            text: "Stopped at 60 seconds, the longest recording".into(),
            beep: false,
        };
        assert_eq!(s.stage.shown.last(), Some(&message));
    }

    #[test]
    fn a_cap_from_the_recording_before_is_ignored() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(key(Command::Start));
        s.on(Event::Full(1));
        assert!(s.stage.open);
        assert_eq!(s.stage.transcribed.len(), 1);
    }

    #[test]
    fn a_transcript_done_while_talking_again_leaves_the_overlay() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(key(Command::Start));
        s.on(Event::Done(Err(Problem::NoSpeech)));
        assert_eq!(s.stage.shown.last(), Some(&Status::Listening));
    }

    #[test]
    fn the_overlay_stays_until_the_last_transcript_is_done() {
        let mut s = session(0.1, SAMPLE_RATE);
        for _ in 0..2 {
            s.on(key(Command::Start));
            s.on(key(Command::Finish));
        }
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&Status::Writing));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn a_microphone_that_does_not_open_is_reported() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.stage.refuse = Some(Problem::MicrophoneDenied);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown, [message(Problem::MicrophoneDenied)]);
    }
}
