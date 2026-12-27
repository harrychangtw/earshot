//! One dictation after another: what happens at each key command, at each minute of a long hold
//! and when a transcript is done. The microphone, the model and the screen sit behind `Stage`.

use crate::audio::{SAMPLE_RATE, has_speech};
use crate::hotkey::Command;
use std::collections::VecDeque;
use std::time::Instant;

/// Shorter recordings are taps, not talking: they end without a message.
const TAP: usize = SAMPLE_RATE * 3 / 10;

#[derive(Debug, PartialEq)]
pub enum Event {
    Key(Command, Instant),
    /// Recording number `.0` has a minute of sound to transcribe; the hold goes on.
    Chunk(u64),
    /// A transcript was inserted, or not.
    Done(Result<(), Problem>),
    /// A command recording was transcribed; classify it and act on the result.
    CommandText {
        id: u64,
        text: String,
        /// The app in front when the keys were released, for a fallback paste.
        target: Option<i32>,
        released: Instant,
    },
    /// What a command is doing right now, for a pill that describes it.
    Progress {
        id: u64,
        text: String,
    },
    /// A command finished: its actions ran, or it fell back to pasting.
    CommandDone {
        id: u64,
        outcome: Result<Finished, Problem>,
    },
}

/// How a command finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finished {
    /// The actions ran.
    Acted,
    /// No action ran, so the transcript was pasted. `None` lands like a dictation;
    /// `Some(note)` shows the note instead.
    Pasted(Option<String>),
}

/// What a recording is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// Plain dictation: insert at the cursor.
    Insert,
    /// An interrupted recording: copy the transcript to the clipboard only.
    Copy,
    /// A spoken command: route it through Roost.
    Command,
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
    /// A command action could not be carried out.
    Command(String),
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
            Problem::Command(why) => format!("Command failed: {why}"),
        }
    }
}

/// What the overlay shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Listening,
    /// Listening for a spoken command: the same animated pill as dictation, with light blue bar tips.
    CommandListening,
    Writing,
    /// A command's current stage: "Transcribing…", "Thinking…", an action description.
    Progress(String),
    /// A transcript was typed: the pill gathers into a dot and leaves by itself.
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
    /// Takes the sound so far, leaving the microphone open for the rest of a long hold.
    fn chunk(&mut self) -> Vec<f32>;
    /// Closes the microphone and returns the sound.
    fn close(&mut self) -> Vec<f32>;
    /// Transcribes the recording and either inserts it, copies it, or routes a command.
    fn transcribe(&mut self, id: u64, samples: Vec<f32>, released: Instant, task: Task);
    /// Asks the router what the command transcript means and carries it out.
    fn classify(&mut self, id: u64, text: String, target: Option<i32>, released: Instant);
    /// The command key went down: let the stage warm whatever routing needs.
    fn command_started(&mut self) {}
    fn show(&mut self, status: Status);
}

/// How far the current command has got with the pill.
#[derive(Clone, Debug)]
enum CommandRun {
    /// The command for this recording is being routed or carried out.
    Running(u64),
    /// Its outcome waits for older plain transcripts to finish landing.
    Landed(u64, Result<Finished, Problem>),
}

/// What an older plain transcript has to tell the user while a command is still under way.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PlainNotice {
    Failed(Problem),
    Copied,
}

pub struct Session<S> {
    stage: S,
    /// Number of the latest recording.
    id: u64,
    recording: bool,
    /// The current recording is a command.
    command: bool,
    /// Sound heard in the current plain recording, and whether any of it was speech.
    length: usize,
    heard: bool,
    /// Sound from earlier chunks of a long command hold, transcribed with its tail on release.
    command_audio: Vec<f32>,
    /// Plain transcripts not done yet, oldest first: `true` when only going to the clipboard.
    /// `Done` reports them in the same order.
    pending: VecDeque<bool>,
    /// The current command's progress on the pill, if one was just finished.
    run: Option<CommandRun>,
    /// An older plain transcript's failure or clipboard notice, held until the command lands.
    plain_notice: Option<PlainNotice>,
}

fn plain_notice(result: Result<(), Problem>, copied: bool) -> Option<PlainNotice> {
    match result {
        Err(problem) => Some(PlainNotice::Failed(problem)),
        Ok(()) if copied => Some(PlainNotice::Copied),
        Ok(()) => None,
    }
}

fn notice_text(notice: PlainNotice) -> (String, bool) {
    match notice {
        PlainNotice::Failed(problem) => problem_text(&problem),
        PlainNotice::Copied => ("Copied to clipboard".into(), false),
    }
}

fn problem_text(problem: &Problem) -> (String, bool) {
    (problem.message(), *problem != Problem::NoSpeech)
}

impl<S: Stage> Session<S> {
    pub fn new(stage: S) -> Self {
        Session {
            stage,
            id: 0,
            recording: false,
            command: false,
            length: 0,
            heard: false,
            command_audio: Vec::new(),
            pending: VecDeque::new(),
            run: None,
            plain_notice: None,
        }
    }

    pub fn on(&mut self, event: Event) {
        let copied = if matches!(event, Event::Done(_)) {
            self.pending.pop_front().unwrap_or(false)
        } else {
            false
        };
        match event {
            Event::Key(Command::Start, _) if !self.recording => self.start(false),
            Event::Key(Command::StartVoice, _) if !self.recording => self.start(true),
            Event::Key(Command::Upgrade, _) if self.recording && !self.command => {
                self.command = true;
                self.stage.show(Status::CommandListening);
                self.stage.command_started();
            }
            Event::Key(Command::Finish, at) if self.recording => self.finish(at, false),
            Event::Key(Command::Interrupt, at) if self.recording => self.finish(at, true),
            Event::Key(Command::Cancel, _) if self.recording => {
                self.recording = false;
                self.command = false;
                self.command_audio.clear();
                self.stage.close();
                self.stage.show(Status::Idle);
            }
            Event::Key(..) => {}
            // A minute has passed and the key is still held: transcribe it now, keep recording,
            // and stay listening.
            Event::Chunk(id) if self.recording && id == self.id => {
                let samples = self.stage.chunk();
                if self.command {
                    // A command is routed as one utterance: keep its sound for the release.
                    self.command_audio.extend_from_slice(&samples);
                } else {
                    self.length += samples.len();
                    self.send(samples, Instant::now(), false);
                }
            }
            Event::Chunk(_) => {}
            // A later recording already has the overlay.
            Event::Done(_) if self.recording || !self.pending.is_empty() => {}
            Event::Done(result) => self.plain_done(result, copied),
            Event::CommandText {
                id,
                text,
                target,
                released,
            } => {
                if self.current(id) {
                    self.stage.show(Status::Progress("Thinking…".into()));
                }
                self.stage.classify(id, text, target, released);
            }
            Event::Progress { id, text } if self.current(id) => {
                self.stage.show(Status::Progress(text));
            }
            Event::Progress { .. } => {}
            Event::CommandDone { id, outcome } if id == self.id && !self.recording => {
                if matches!(self.run, Some(CommandRun::Running(run_id)) if run_id == id) {
                    if self.pending.is_empty() {
                        self.run = None;
                        let notice = self.plain_notice.take();
                        self.finish_command(outcome, notice);
                    } else {
                        self.run = Some(CommandRun::Landed(id, outcome));
                    }
                }
            }
            Event::CommandDone { .. } => {}
        }
    }

    fn start(&mut self, command: bool) {
        let id = self.id + 1;
        match self.stage.open(id) {
            Ok(()) => {
                self.id = id;
                self.recording = true;
                self.command = command;
                self.length = 0;
                self.heard = false;
                self.command_audio.clear();
                self.run = None;
                self.plain_notice = None;
                self.stage.show(if command {
                    Status::CommandListening
                } else {
                    Status::Listening
                });
                if command {
                    self.stage.command_started();
                }
            }
            Err(problem) => self.report(&problem),
        }
    }

    /// Sends a plain chunk to be transcribed if it holds speech, leaving the pill as it is.
    fn send(&mut self, samples: Vec<f32>, at: Instant, copy: bool) {
        if samples.len() < TAP || !has_speech(&samples) {
            return;
        }
        self.heard = true;
        self.pending.push_back(copy);
        let task = if copy { Task::Copy } else { Task::Insert };
        self.stage.transcribe(self.id, samples, at, task);
    }

    fn finish(&mut self, at: Instant, copy: bool) {
        self.recording = false;
        let command = self.command && !copy;
        self.command = false;
        let mut samples = self.stage.close();
        if !self.command_audio.is_empty() {
            // A long command hold: transcribe all of it as one utterance.
            let mut whole = std::mem::take(&mut self.command_audio);
            whole.extend_from_slice(&samples);
            samples = whole;
        }
        if command {
            if samples.len() < TAP {
                self.stage.show(Status::Idle);
            } else if !has_speech(&samples) {
                self.report(&Problem::NoSpeech);
            } else {
                self.run = Some(CommandRun::Running(self.id));
                self.stage.show(Status::Progress("Transcribing…".into()));
                self.stage.transcribe(self.id, samples, at, Task::Command);
            }
            return;
        }
        self.length += samples.len();
        if samples.len() >= TAP && has_speech(&samples) {
            self.heard = true;
            self.pending.push_back(copy);
            self.stage.show(Status::Writing);
            let task = if copy { Task::Copy } else { Task::Insert };
            self.stage.transcribe(self.id, samples, at, task);
        } else if !self.heard && self.length >= TAP {
            // Nothing in the whole hold was speech, however many silent chunks it took.
            self.report(&Problem::NoSpeech);
        } else if self.pending.is_empty() {
            self.stage.show(Status::Idle);
        } else {
            // Chunks taken during the hold are still being written: keep the pill for them.
            self.stage.show(Status::Writing);
        }
    }

    /// A plain transcript landed, with the last held one's `Done` now delivered.
    fn plain_done(&mut self, result: Result<(), Problem>, copied: bool) {
        if matches!(self.run, Some(CommandRun::Running(id)) if id == self.id) {
            // The command for this recording is still under way: keep the pill for it, but keep
            // any failure or clipboard notice until the command lands.
            if let Some(notice) = plain_notice(result, copied) {
                self.plain_notice = Some(notice);
            }
            return;
        }
        if matches!(self.run, Some(CommandRun::Landed(id, _)) if id == self.id) {
            if let Some(notice) = plain_notice(result, copied) {
                self.plain_notice = Some(notice);
            }
            if let Some(CommandRun::Landed(_, outcome)) = self.run.take() {
                let notice = self.plain_notice.take();
                self.finish_command(outcome, notice);
            }
            return;
        }
        match result {
            Ok(()) => self.show_plain_ok(copied),
            Err(problem) => self.report(&problem),
        }
    }

    fn show_plain_ok(&mut self, copied: bool) {
        if copied {
            self.stage.show(Status::Message {
                text: "Copied to clipboard".into(),
                beep: false,
            });
        } else {
            self.stage.show(Status::Done);
        }
    }

    fn finish_command(&mut self, outcome: Result<Finished, Problem>, notice: Option<PlainNotice>) {
        let command_notice = match outcome {
            Ok(Finished::Pasted(Some(note))) => Some((note, false)),
            Ok(_) => None,
            Err(problem) => Some(problem_text(&problem)),
        };
        let plain = notice.map(notice_text);
        match (command_notice, plain) {
            (Some((first, first_beep)), Some((second, second_beep))) if first == second => {
                self.stage.show(Status::Message {
                    text: first,
                    beep: first_beep || second_beep,
                });
            }
            (Some((first, first_beep)), Some((second, second_beep))) => {
                self.stage.show(Status::Message {
                    text: format!("{first} · {second}"),
                    beep: first_beep || second_beep,
                });
            }
            (Some((text, beep)), None) | (None, Some((text, beep))) => {
                self.stage.show(Status::Message { text, beep });
            }
            (None, None) => self.stage.show(Status::Done),
        }
    }

    /// Whether status for recording `id` should still show: nothing newer is recording or
    /// waiting to be typed.
    fn current(&self, id: u64) -> bool {
        id == self.id && !self.recording && self.pending.is_empty()
    }

    fn report(&mut self, problem: &Problem) {
        let (text, beep) = problem_text(problem);
        self.stage.show(Status::Message { text, beep });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        sound: Vec<f32>,
        /// Sound the microphone hands over at each minute of a long hold.
        chunks: VecDeque<Vec<f32>>,
        chunk_calls: usize,
        refuse: Option<Problem>,
        open: bool,
        transcribed: Vec<usize>,
        /// Whether each transcription was told to copy only.
        copies: Vec<bool>,
        tasks: Vec<Task>,
        classified: Vec<String>,
        warmed: usize,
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
        fn chunk(&mut self) -> Vec<f32> {
            assert!(self.open);
            self.chunk_calls += 1;
            self.chunks.pop_front().unwrap_or_default()
        }
        fn close(&mut self) -> Vec<f32> {
            assert!(std::mem::take(&mut self.open));
            self.sound.clone()
        }
        fn transcribe(&mut self, _: u64, samples: Vec<f32>, _: Instant, task: Task) {
            self.transcribed.push(samples.len());
            self.copies.push(task == Task::Copy);
            self.tasks.push(task);
        }
        fn classify(&mut self, _: u64, text: String, _: Option<i32>, _: Instant) {
            self.classified.push(text);
        }
        fn command_started(&mut self) {
            self.warmed += 1;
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
    fn a_long_hold_transcribes_each_minute_and_the_tail_while_staying_listening() {
        let minute = SAMPLE_RATE * 60;
        let mut s = session(0.1, SAMPLE_RATE);
        s.stage.chunks.push_back(vec![0.1; minute]);
        s.on(key(Command::Start));
        s.on(Event::Chunk(1));
        assert_eq!(s.stage.transcribed, [minute]);
        assert_eq!(s.stage.copies, [false]);
        // Still held: the pill keeps listening, and a chunk that lands now is not the end.
        assert_eq!(s.stage.shown, [Status::Listening]);
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown, [Status::Listening]);
        s.on(key(Command::Finish));
        assert_eq!(s.stage.transcribed, [minute, SAMPLE_RATE]);
        assert_eq!(s.stage.copies, [false, false]);
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown,
            [Status::Listening, Status::Writing, Status::Done]
        );
    }

    #[test]
    fn a_silent_chunk_is_skipped_and_a_silent_long_hold_says_no_speech() {
        let mut s = session(0.001, SAMPLE_RATE);
        s.stage.chunks.push_back(vec![0.001; SAMPLE_RATE * 60]);
        s.on(key(Command::Start));
        s.on(Event::Chunk(1));
        assert!(s.stage.transcribed.is_empty());
        assert_eq!(s.stage.shown, [Status::Listening]);
        s.on(key(Command::Finish));
        assert!(s.stage.transcribed.is_empty());
        assert_eq!(s.stage.shown.last(), Some(&message(Problem::NoSpeech)));
    }

    #[test]
    fn a_chunk_still_being_written_when_the_key_is_released_keeps_the_pill() {
        let mut s = session(0.001, 0);
        s.stage.chunks.push_back(vec![0.1; SAMPLE_RATE * 60]);
        s.on(key(Command::Start));
        s.on(Event::Chunk(1));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown, [Status::Listening, Status::Writing]);
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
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
    fn a_chunk_from_the_recording_before_is_ignored() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.stage.chunks.push_back(vec![0.1; SAMPLE_RATE * 60]);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(Event::Done(Ok(())));
        s.on(key(Command::Start));
        s.on(Event::Chunk(1));
        assert!(s.stage.open);
        assert_eq!(s.stage.chunk_calls, 0);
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
    fn a_microphone_that_does_not_open_leaves_a_running_command_showing() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.stage.refuse = Some(Problem::MicrophoneDenied);
        s.on(key(Command::Start));
        assert_eq!(
            s.stage.shown.last(),
            Some(&message(Problem::MicrophoneDenied))
        );
        s.on(command_text(1, "open slack"));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Pasted(Some("Roost key missing, pasted".into()))),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Roost key missing, pasted".into(),
                beep: false,
            })
        );
    }

    #[test]
    fn a_microphone_that_does_not_open_is_reported() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.stage.refuse = Some(Problem::MicrophoneDenied);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown, [message(Problem::MicrophoneDenied)]);
    }

    fn command_text(id: u64, text: &str) -> Event {
        Event::CommandText {
            id,
            text: text.into(),
            target: Some(7),
            released: Instant::now(),
        }
    }

    #[test]
    fn a_plain_transcript_landing_while_a_command_runs_waits_for_the_command() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown.last(), Some(&Status::Writing));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        let before = s.stage.shown.len();
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown.len(),
            before,
            "the older plain Done must not hide the running command"
        );
        s.on(command_text(2, "search rust"));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Thinking…".into()))
        );
        s.on(Event::Progress {
            id: 2,
            text: "Searching AI Mode for rust…".into(),
        });
        s.on(Event::CommandDone {
            id: 2,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
        assert_eq!(
            s.stage.shown.iter().filter(|s| **s == Status::Done).count(),
            1
        );
    }

    #[test]
    fn a_plain_failure_is_held_and_reported_when_the_command_lands() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        let problem = Problem::SecureInput;
        s.on(Event::Done(Err(problem.clone())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Transcribing…".into())),
            "the failure waits instead of overwriting the command's status"
        );
        s.on(Event::CommandDone {
            id: 2,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(s.stage.shown.last(), Some(&message(problem)));
    }

    #[test]
    fn a_plain_failure_survives_a_command_that_landed_first() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(Event::CommandDone {
            id: 2,
            outcome: Ok(Finished::Pasted(Some("Roost key missing, pasted".into()))),
        });
        let problem = Problem::SecureInput;
        s.on(Event::Done(Err(problem.clone())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: format!("Roost key missing, pasted · {}", problem.message()),
                beep: true,
            })
        );
    }

    #[test]
    fn a_copied_plain_transcript_waits_for_the_command_to_land() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Interrupt));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Transcribing…".into())),
            "the copied notice waits instead of hiding the command pill"
        );
        s.on(Event::CommandDone {
            id: 2,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Copied to clipboard".into(),
                beep: false,
            })
        );
    }

    #[test]
    fn a_command_landing_before_an_older_plain_transcript_shows_after_it() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(Event::CommandDone {
            id: 2,
            outcome: Ok(Finished::Pasted(Some("Roost key missing, pasted".into()))),
        });
        assert!(
            !matches!(
                s.stage.shown.last(),
                Some(Status::Message { text, .. }) if text == "Roost key missing, pasted"
            ),
            "the command outcome waits for the older plain transcript"
        );
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Roost key missing, pasted".into(),
                beep: false
            })
        );
    }

    #[test]
    fn a_command_recording_shows_its_status_sequence() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.shown, [Status::CommandListening]);
        assert_eq!(s.stage.warmed, 1);
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Command]);
        assert!(s.stage.classified.is_empty());
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Transcribing…".into()))
        );
        s.on(command_text(1, "search rust"));
        assert_eq!(s.stage.classified, ["search rust"]);
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Thinking…".into()))
        );
        s.on(Event::Progress {
            id: 1,
            text: "Searching AI Mode for rust…".into(),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Searching AI Mode for rust…".into()))
        );
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn shift_pressed_during_plain_dictation_upgrades_it_to_a_command() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        assert_eq!(s.stage.shown, [Status::Listening]);
        s.on(key(Command::Upgrade));
        assert_eq!(s.stage.shown, [Status::Listening, Status::CommandListening]);
        assert_eq!(s.stage.warmed, 1);
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Command]);
    }

    #[test]
    fn interrupting_a_command_copies_it_without_classifying() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Interrupt));
        assert_eq!(s.stage.tasks, [Task::Copy]);
        assert!(s.stage.classified.is_empty());
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Copied to clipboard".into(),
                beep: false
            })
        );
    }

    #[test]
    fn a_command_with_no_action_lands_as_a_paste() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "hello there"));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Pasted(None)),
        });
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn a_command_fallback_note_is_shown_without_a_beep() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "search rust"));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Pasted(Some("Roost key missing, pasted".into()))),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Roost key missing, pasted".into(),
                beep: false
            })
        );
    }

    #[test]
    fn a_failed_command_action_is_reported() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "open ghostty"));
        let problem = Problem::Command("could not open Obsidian".into());
        s.on(Event::CommandDone {
            id: 1,
            outcome: Err(problem.clone()),
        });
        assert_eq!(s.stage.shown.last(), Some(&message(problem)));
    }

    #[test]
    fn status_from_an_older_command_does_not_replace_a_newer_recording() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(key(Command::Start));
        s.on(command_text(1, "search rust"));
        s.on(Event::Progress {
            id: 1,
            text: "Searching AI Mode for rust…".into(),
        });
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(s.stage.classified, ["search rust"]);
        assert_eq!(s.stage.shown.last(), Some(&Status::Listening));
    }

    #[test]
    fn a_silent_command_says_no_speech() {
        let mut s = session(0.001, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        assert!(s.stage.tasks.is_empty());
        assert_eq!(s.stage.shown[1], message(Problem::NoSpeech));
    }

    #[test]
    fn a_long_command_hold_is_routed_as_one_utterance() {
        let minute = SAMPLE_RATE * 60;
        let mut s = session(0.1, SAMPLE_RATE);
        s.stage.chunks.push_back(vec![0.1; minute]);
        s.on(key(Command::StartVoice));
        s.on(Event::Chunk(1));
        // Still listening, with the minute kept for the release.
        assert!(s.stage.tasks.is_empty());
        assert_eq!(s.stage.shown, [Status::CommandListening]);
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Command]);
        assert_eq!(s.stage.transcribed, [minute + SAMPLE_RATE]);
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Transcribing…".into()))
        );
        s.on(command_text(1, "open obsidian"));
        assert_eq!(s.stage.classified, ["open obsidian"]);
    }
}
