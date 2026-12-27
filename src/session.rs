//! One dictation after another: what happens at each key command, at each minute of a long hold
//! and when a transcript is done. The microphone, the model and the screen sit behind `Stage`.

use crate::ask::{Answer, Ask};
use crate::audio::{SAMPLE_RATE, has_speech};
use crate::director::stops;
use crate::feed::Activity;
use crate::hotkey::{AnswerKey, Command};
use std::collections::VecDeque;
use std::time::Instant;

/// Shorter recordings are taps, not talking: they end without a message.
const TAP: usize = SAMPLE_RATE * 3 / 10;

/// What the question capsule is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskPhase {
    /// Waiting for a number key, Enter, Esc or a spoken answer.
    Idle,
    /// The microphone is open for a spoken answer.
    Listening,
    /// A spoken answer is being transcribed.
    Writing,
}

/// The question on the capsule and what is happening to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionView {
    pub ask: Ask,
    /// The option highlighted for Up/Down and Enter, counted from 0.
    pub selected: usize,
    pub phase: AskPhase,
}

/// A reply from the director on its card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyView {
    pub text: String,
    /// The microphone is open for the next command, which answers it.
    pub listening: bool,
    /// The card is folded into a single compact line.
    pub collapsed: bool,
}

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
        released: Instant,
    },
    /// What a command is doing right now, for a pill that describes it.
    Progress {
        id: u64,
        text: String,
    },
    /// How many tokens the director has written for a command so far, such as `1.2k`.
    Tokens {
        id: u64,
        tokens: String,
    },
    /// The director began or ended a tool call for a command.
    Activity {
        id: u64,
        activity: Activity,
    },
    /// A command finished: its director exited, or failed.
    CommandDone {
        id: u64,
        outcome: Result<Finished, Problem>,
    },
    /// The director woke by itself for a notice about a session it started: what it said for the
    /// user. No spoken command owns it.
    Wake(Result<Finished, Problem>),
    /// A Claude session asked the user a question.
    Ask(Ask),
    /// The director reported what it has just done, in one line.
    Report(String),
    /// A spoken answer to the question on screen was transcribed.
    AnswerText {
        id: u64,
        result: Result<String, Problem>,
    },
    /// The user has left the reply card alone for long enough: close it.
    ReplyExpired,
    /// The user scrolled down on the capsule: fold the reply card back to its compact line. A
    /// question is never dismissed this way.
    Collapse,
    /// The user scrolled up on the capsule: open a folded reply card back to its full size.
    Expand,
}

/// How a command finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finished {
    /// The actions ran.
    Acted,
    /// No action ran: the pill shows `note`. Command text is never inserted into the app.
    Nothing(String),
    /// The director had something to say, in Markdown: it stays up until the user is done with it.
    Reply(String),
}

/// What a recording is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// Plain dictation: insert at the cursor.
    Insert,
    /// An interrupted recording: copy the transcript to the clipboard only.
    Copy,
    /// A spoken command: run the director for it.
    Command,
    /// A spoken answer to a question on the capsule.
    Answer,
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

/// What the user's voice is up to, below a command under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    Listening,
    CommandListening,
    /// It is being transcribed.
    Writing,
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
    /// The user speaks while a command is under way: what it is doing on the first row, and the
    /// voice on a second below it.
    Busy {
        text: String,
        voice: Voice,
    },
    /// A transcript was typed: the pill gathers into a dot and leaves by itself.
    Done,
    /// A short message that goes away by itself; `beep` when something needs attention.
    Message {
        text: String,
        beep: bool,
    },
    /// A question from a Claude session, expanded on the capsule for the user to answer.
    Question(QuestionView),
    /// What the director said, on a card that stays until it is dismissed or answered, or its time is up.
    Reply(ReplyView),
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
    fn classify(&mut self, id: u64, text: String, released: Instant);
    /// The command key went down: let the stage warm whatever routing needs.
    fn command_started(&mut self) {}
    /// Opens the microphone to record a spoken answer to a question, which is never typed.
    fn open_answer(&mut self, id: u64) -> Result<(), Problem> {
        self.open(id)
    }
    /// Hands `answer` back to whoever asked question `ask_id`.
    fn answer(&mut self, _ask_id: u64, _answer: Answer) {}
    fn show(&mut self, status: Status);
    /// Shows a director's one-line report beside the pill, whatever the pill is doing.
    fn report(&mut self, _text: String) {}
    /// Shows a dot for a command queued while another is under way, which clicks to send it now.
    fn queued(&mut self, text: &str) {
        self.report(format!("Queued: {text}"));
    }
    /// Counts the tokens the director has written, beside the progress the pill shows.
    fn tokens(&mut self, _tokens: String) {}
    /// Adds to the rows of what the director does, below that progress.
    fn activity(&mut self, _activity: Activity) {}
    /// Another command is under way now: its count and its rows start from nothing.
    fn next_command(&mut self) {}
}

/// A command that is not finished.
#[derive(Clone, Debug)]
struct Work {
    /// The recording it was spoken in.
    id: u64,
    /// What it is doing, for the pill.
    text: String,
    /// It has been transcribed and handed to the director.
    heard: bool,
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
    /// The commands not finished yet, oldest first. The director carries them out one by one, so
    /// the first is the one under way.
    commands: VecDeque<Work>,
    /// The voice of a recording made while a command was under way is still being transcribed.
    writing: bool,
    /// How the last command ended, held while the user speaks or a transcript is on its way.
    landed: Option<Result<Finished, Problem>>,
    /// An older plain transcript's failure or clipboard notice, held until the command lands.
    plain_notice: Option<PlainNotice>,
    /// Questions waiting to be shown, oldest first.
    asks: VecDeque<Ask>,
    /// The question on the capsule, if one is showing.
    question: Option<QuestionView>,
    /// The director's reply, until it is dismissed or answered, or its time is up. A question goes on top of it.
    reply: Option<ReplyView>,
    /// The recording is a spoken answer, not dictation or a command.
    answering: bool,
    /// A status that arrived while a question was up, to show once it is answered.
    deferred: Option<Status>,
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
            commands: VecDeque::new(),
            writing: false,
            landed: None,
            plain_notice: None,
            asks: VecDeque::new(),
            question: None,
            reply: None,
            answering: false,
            deferred: None,
        }
    }

    pub fn on(&mut self, event: Event) {
        let copied = if matches!(event, Event::Done(_)) {
            self.pending.pop_front().unwrap_or(false)
        } else {
            false
        };
        match event {
            // Right Option is always plain dictation, even with a reply or a question showing.
            Event::Key(Command::Start, _) if !self.recording => self.start(false),
            // Right Shift speaks to the director: a spoken answer while a question is showing, or
            // a new voice command, which waits for the one under way. With only a reply up, it is
            // the next command, which goes on with the director.
            Event::Key(Command::StartVoice, _) if !self.recording => {
                if self.question.is_some() {
                    self.start_answer();
                } else {
                    self.start(true);
                }
            }
            // Right Shift during plain dictation turns the hold into a command, or into a spoken
            // answer when a question is showing, whichever start command the hotkey sent.
            Event::Key(Command::Upgrade | Command::StartVoice, _)
                if self.recording && !self.command && !self.answering =>
            {
                if self.question.is_some() {
                    self.answering = true;
                    self.set_phase(AskPhase::Listening);
                } else {
                    self.command = true;
                    if let Some(reply) = self.reply.as_mut() {
                        reply.listening = true;
                    }
                    self.refresh();
                    self.stage.command_started();
                }
            }
            Event::Key(Command::Finish, at) if self.recording => self.finish(at, false),
            Event::Key(Command::Interrupt, at) if self.recording && self.answering => {
                self.finish(at, false)
            }
            Event::Key(Command::Interrupt, at) if self.recording => self.finish(at, true),
            Event::Key(Command::Cancel, _) if self.recording && self.answering => {
                self.cancel_answer()
            }
            Event::Key(Command::Cancel, _) if self.recording => {
                self.cancel_recording();
            }
            Event::Key(Command::Answer(key), _) => self.answer_key(key),
            Event::Key(..) => {}
            // A minute has passed and the key is still held: transcribe it now, keep recording,
            // and stay listening. An answer is short: its sound stays buffered for the release.
            Event::Chunk(id) if self.recording && id == self.id && self.answering => {}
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
            Event::Done(_) if self.recording || !self.pending.is_empty() => self.end_writing(),
            Event::Done(result) => self.plain_done(result, copied),
            Event::CommandText { id, text, released } => {
                let place = self.commands.iter().position(|work| work.id == id);
                if let Some(work) = place.and_then(|place| self.commands.get_mut(place)) {
                    work.heard = true;
                    work.text = "Thinking…".into();
                }
                self.end_writing();
                if place.is_some_and(|place| place > 0) && !stops(&text) {
                    self.stage.queued(&text);
                }
                self.refresh_work();
                self.stage.classify(id, text, released);
            }
            Event::Progress { id, text } => {
                if let Some(work) = self.commands.front_mut().filter(|work| work.id == id) {
                    work.text = text;
                    self.refresh_work();
                }
            }
            Event::Tokens { id, tokens } if self.under_way(id) => self.stage.tokens(tokens),
            Event::Tokens { .. } => {}
            Event::Activity { id, activity } if self.under_way(id) => self.stage.activity(activity),
            Event::Activity { .. } => {}
            Event::CommandDone { id, outcome } => self.command_done(id, outcome),
            Event::Wake(outcome) => self.wake_done(outcome),
            Event::Ask(ask) => {
                // A question from a command that is already over is cancelled instead of showing; a
                // child session's question (no owner) always queues.
                if let Some(owner) = ask.owner
                    && !self.under_way(owner)
                {
                    self.stage.answer(ask.id, Answer::Cancelled);
                } else {
                    self.asks.push_back(ask);
                    self.pump_ask();
                }
            }
            Event::Report(text) => self.stage.report(text),
            Event::ReplyExpired => self.close_reply(),
            Event::Collapse => self.collapse(),
            Event::Expand => self.expand(),
            Event::AnswerText { id, result } => {
                if id == self.id
                    && self
                        .question
                        .as_ref()
                        .is_some_and(|view| view.phase == AskPhase::Writing)
                {
                    match result {
                        Ok(text) => self.resolve_ask(Answer::Text { text }),
                        Err(_) => self.set_phase(AskPhase::Idle),
                    }
                }
            }
        }
    }

    fn start(&mut self, command: bool) {
        let id = self.id + 1;
        match self.stage.open(id) {
            Ok(()) => {
                self.id = id;
                self.recording = true;
                self.command = command;
                self.answering = false;
                self.length = 0;
                self.heard = false;
                self.command_audio.clear();
                self.deferred = None;
                if command && let Some(reply) = self.reply.as_mut() {
                    reply.listening = true;
                }
                self.refresh();
                if command {
                    self.stage.command_started();
                }
            }
            Err(problem) => {
                self.reply = None;
                self.report(&problem);
            }
        }
    }

    /// Drops the recording, and shows again what was up before it.
    fn cancel_recording(&mut self) {
        self.recording = false;
        self.command = false;
        self.command_audio.clear();
        self.stage.close();
        self.silent();
        self.pump_ask();
    }

    /// Folds the reply card into its compact line when the user scrolls down on the capsule.
    /// Nothing changes while the user is recording, while a question is up, when the card is
    /// already compact, or when there is nothing expanded. A question is closed only by an answer
    /// or a deliberate dismiss, never by a scroll.
    fn collapse(&mut self) {
        if self.recording || self.question.is_some() {
            return;
        }
        let Some(reply) = self.reply.as_mut() else {
            return;
        };
        if reply.collapsed {
            return;
        }
        reply.collapsed = true;
        let status = Status::Reply(reply.clone());
        self.stage.show(status);
    }

    /// Opens a folded reply card back to its full size when the user scrolls up on the capsule.
    /// Nothing changes while the user is recording, while a question is up, or when the card is
    /// already expanded.
    fn expand(&mut self) {
        if self.recording || self.question.is_some() {
            return;
        }
        let Some(reply) = self.reply.as_mut() else {
            return;
        };
        if !reply.collapsed {
            return;
        }
        reply.collapsed = false;
        let status = Status::Reply(reply.clone());
        self.stage.show(status);
    }

    /// Closes the reply card once it has been up long enough, unless the user is recording an
    /// answer or a question covers it.
    fn close_reply(&mut self) {
        if self.recording || self.question.is_some() {
            return;
        }
        if self.reply.take().is_none() {
            return;
        }
        if self.commands.is_empty() {
            self.stage.show(Status::Done);
        } else {
            self.refresh();
        }
    }

    /// What the capsule shows between questions, going by what is under way: a recording first,
    /// then a reply, then the command.
    fn status(&self) -> Status {
        let voice = match (self.recording, self.command) {
            (true, true) => Some(Voice::CommandListening),
            (true, false) => Some(Voice::Listening),
            (false, _) => self.writing.then_some(Voice::Writing),
        };
        let text = self.commands.front().map(|work| work.text.clone());
        match (&self.reply, text, voice) {
            (Some(reply), ..) => Status::Reply(reply.clone()),
            (None, Some(text), Some(voice)) => Status::Busy { text, voice },
            (None, Some(text), None) => Status::Progress(text),
            (None, None, Some(Voice::CommandListening)) => Status::CommandListening,
            (None, None, Some(Voice::Listening)) => Status::Listening,
            (None, None, _) if !self.pending.is_empty() => Status::Writing,
            (None, None, _) => Status::Idle,
        }
    }

    /// Shows what is under way, unless a question is up: it comes back after that.
    fn refresh(&mut self) {
        if self.question.is_none() {
            let status = self.status();
            self.stage.show(status);
        }
    }

    /// Shows that the command under way has moved on. A reply on top of it stays as it is.
    fn refresh_work(&mut self) {
        if self.reply.is_none() {
            self.refresh();
        }
    }

    /// A recording ended with nothing to transcribe: shows what it covered.
    fn silent(&mut self) {
        if let Some(reply) = self.reply.as_mut() {
            reply.listening = false;
        }
        if self.pending.is_empty()
            && let Some(outcome) = self.landed.take()
        {
            let notice = self.plain_notice.take();
            self.finish_command(outcome, notice);
        } else {
            self.refresh();
        }
    }

    /// The second row goes once nothing said over the command under way is left to transcribe.
    fn end_writing(&mut self) {
        self.writing &=
            !self.pending.is_empty() || self.commands.iter().skip(1).any(|work| !work.heard);
    }

    /// Starts recording a spoken answer to the question on screen.
    fn start_answer(&mut self) {
        let id = self.id + 1;
        match self.stage.open_answer(id) {
            Ok(()) => {
                self.id = id;
                self.recording = true;
                self.answering = true;
                self.command = false;
                self.length = 0;
                self.heard = false;
                self.command_audio.clear();
                self.set_phase(AskPhase::Listening);
            }
            Err(problem) => {
                // Nothing can be heard: dismiss the question so its asker is not left waiting.
                self.resolve_ask(Answer::Cancelled);
                self.report(&problem);
            }
        }
    }

    /// Esc while recording a spoken answer: close the microphone, keep the question up.
    fn cancel_answer(&mut self) {
        self.recording = false;
        self.answering = false;
        self.stage.close();
        self.set_phase(AskPhase::Idle);
    }

    /// A key from the question capsule or the reply card.
    fn answer_key(&mut self, key: AnswerKey) {
        if self.recording {
            if self.answering && key == AnswerKey::Escape {
                self.cancel_answer();
            } else if self.reply.is_some() && key == AnswerKey::Escape {
                self.cancel_recording();
            }
            return;
        }
        let Some(view) = self.question.as_ref() else {
            if key == AnswerKey::Escape && self.reply.take().is_some() {
                self.refresh();
            }
            return;
        };
        let options = view.ask.options.clone();
        let selected = view.selected.min(options.len().saturating_sub(1));
        match key {
            AnswerKey::Digit(n) => {
                let n = n as usize;
                if (1..=options.len()).contains(&n) {
                    let label = options[n - 1].clone();
                    self.resolve_ask(Answer::Choice { index: n, label });
                }
            }
            AnswerKey::Up if !options.is_empty() => {
                if let Some(view) = self.question.as_mut() {
                    view.selected = (selected + options.len() - 1) % options.len();
                }
                self.set_phase(AskPhase::Idle);
            }
            AnswerKey::Down if !options.is_empty() => {
                if let Some(view) = self.question.as_mut() {
                    view.selected = (selected + 1) % options.len();
                }
                self.set_phase(AskPhase::Idle);
            }
            AnswerKey::Enter if !options.is_empty() => {
                let label = options[selected].clone();
                self.resolve_ask(Answer::Choice {
                    index: selected + 1,
                    label,
                });
            }
            AnswerKey::Escape => self.resolve_ask(Answer::Cancelled),
            _ => {}
        }
    }

    /// Answers the question on screen, shows the next one or restores what was showing.
    fn resolve_ask(&mut self, answer: Answer) {
        let Some(view) = self.question.take() else {
            return;
        };
        self.answering = false;
        self.stage.answer(view.ask.id, answer);
        self.after_question();
    }

    /// Updates the question on screen and shows its new phase.
    fn set_phase(&mut self, phase: AskPhase) {
        let Some(view) = self.question.as_mut() else {
            return;
        };
        view.phase = phase;
        let status = Status::Question(view.clone());
        self.stage.show(status);
    }

    /// Shows the oldest waiting question when nothing else owns the capsule.
    fn pump_ask(&mut self) {
        if self.question.is_some() || self.recording || !self.pending.is_empty() {
            return;
        }
        let Some(ask) = self.asks.pop_front() else {
            return;
        };
        self.question = Some(QuestionView {
            ask,
            selected: 0,
            phase: AskPhase::Idle,
        });
        self.deferred = None;
        self.set_phase(AskPhase::Idle);
    }

    /// Puts the capsule back on what it showed before a question came up.
    fn after_question(&mut self) {
        if self.question.is_some() || self.recording {
            return;
        }
        if !self.pending.is_empty() && !self.asks.is_empty() {
            // Let the plain transcript land first; its Done pumps the queue.
            return;
        }
        if !self.asks.is_empty() {
            self.pump_ask();
            return;
        }
        if let Some(status) = self.deferred.take() {
            self.stage.show(status);
            return;
        }
        self.refresh();
    }

    /// Dismisses the questions of command `id`, which is over, without touching any others.
    fn cancel_owned(&mut self, id: u64) {
        self.asks.retain(|ask| ask.owner != Some(id));
        if let Some(view) = self.question.take_if(|view| view.ask.owner == Some(id)) {
            if self.answering {
                self.answering = false;
                self.recording = false;
                self.stage.close();
            }
            self.stage.answer(view.ask.id, Answer::Cancelled);
        }
    }

    /// Shows `status` on the capsule, or holds it while a question is on screen.
    fn present(&mut self, status: Status) {
        if self.question.is_some() {
            self.deferred = Some(status);
            return;
        }
        self.stage.show(status);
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
        if self.answering {
            self.answering = false;
            self.recording = false;
            let samples = self.stage.close();
            if self.question.is_some() {
                if samples.len() >= TAP && has_speech(&samples) {
                    self.set_phase(AskPhase::Writing);
                    self.stage.transcribe(self.id, samples, at, Task::Answer);
                } else {
                    self.set_phase(AskPhase::Idle);
                }
            } else {
                self.pump_ask();
            }
            return;
        }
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
        if self.reply.is_some() {
            if samples.len() < TAP || !has_speech(&samples) {
                self.silent();
                self.pump_ask();
                return;
            }
            // Only a command answers a reply; plain dictation leaves the card up.
            if command {
                self.reply = None;
            }
        }
        let busy = !self.commands.is_empty();
        if command {
            if samples.len() < TAP {
                self.silent();
            } else if !has_speech(&samples) {
                self.unheard();
            } else {
                // Something else takes the pill now, so how the last command ended goes beside it.
                if let Some(outcome) = self.landed.take() {
                    self.land_beside(outcome);
                }
                self.writing |= busy;
                self.commands.push_back(Work {
                    id: self.id,
                    text: "Transcribing…".into(),
                    heard: false,
                });
                if !busy {
                    self.stage.next_command();
                }
                self.refresh();
                self.stage.transcribe(self.id, samples, at, Task::Command);
            }
            self.pump_ask();
            return;
        }
        self.length += samples.len();
        if samples.len() >= TAP && has_speech(&samples) {
            self.heard = true;
            self.pending.push_back(copy);
            self.writing |= busy;
            self.refresh();
            let task = if copy { Task::Copy } else { Task::Insert };
            self.stage.transcribe(self.id, samples, at, task);
        } else if !self.heard && self.length >= TAP {
            // Nothing in the whole hold was speech, however many silent chunks it took.
            self.unheard();
        } else {
            // Chunks taken during the hold may still be being written: the pill stays for them.
            self.writing |= busy && !self.pending.is_empty();
            self.silent();
        }
        self.pump_ask();
    }

    /// Says that a recording held no speech.
    fn unheard(&mut self) {
        if self.commands.is_empty() && self.landed.is_none() {
            self.report(&Problem::NoSpeech);
        } else {
            self.stage.report(Problem::NoSpeech.message());
            self.silent();
        }
    }

    /// A plain transcript landed, with the last held one's `Done` now delivered.
    fn plain_done(&mut self, result: Result<(), Problem>, copied: bool) {
        let notice = plain_notice(result.clone(), copied);
        let over = self.writing;
        self.end_writing();
        if !self.commands.is_empty() {
            if !over {
                // The command came after it: any failure or clipboard notice waits for that.
                self.plain_notice = notice.or(self.plain_notice.take());
                return;
            }
            // Said over the command, which goes on for who knows how long.
            if let Some(notice) = notice {
                self.stage.report(notice_text(notice).0);
            }
            if let Some(outcome) = self.landed.take() {
                self.land_beside(outcome);
            }
            self.refresh();
            self.pump_ask();
            return;
        }
        if let Some(outcome) = self.landed.take() {
            let notice = notice.or(self.plain_notice.take());
            self.finish_command(outcome, notice);
            return;
        }
        match result {
            Ok(()) => self.show_plain_ok(copied),
            Err(problem) => self.report(&problem),
        }
        self.pump_ask();
    }

    fn show_plain_ok(&mut self, copied: bool) {
        if self.reply.is_some() {
            // Plain dictation leaves a reply card up.
            self.refresh();
            return;
        }
        let status = if copied {
            Status::Message {
                text: "Copied to clipboard".into(),
                beep: false,
            }
        } else {
            Status::Done
        };
        self.present(status);
    }

    /// Command `id` is over, whether it ran or was never understood.
    fn command_done(&mut self, id: u64, outcome: Result<Finished, Problem>) {
        let Some(place) = self.commands.iter().position(|work| work.id == id) else {
            return;
        };
        self.commands.remove(place);
        self.cancel_owned(id);
        self.end_writing();
        if place > 0 {
            // It never had its turn, and the one that has goes on.
            self.land_beside(outcome);
            self.refresh_work();
            self.pump_ask();
            return;
        }
        if !self.commands.is_empty() {
            self.stage.next_command();
        }
        if self.recording || !self.pending.is_empty() {
            self.hold(outcome);
            self.refresh_work();
            return;
        }
        let notice = self.plain_notice.take();
        self.finish_command(outcome, notice);
    }

    /// What the director said after Earshot woke it with a notice about a session it started. A
    /// reply opens the card (held for the user's voice while they speak); a short line or a
    /// failure is a report beside the pill; acting alone says nothing more.
    fn wake_done(&mut self, outcome: Result<Finished, Problem>) {
        match outcome {
            Ok(Finished::Acted) => {}
            Ok(Finished::Nothing(note)) => self.stage.report(note),
            Err(Problem::Command(why)) => {
                self.stage.report(format!("No report on a session: {why}"));
            }
            Err(problem) => self.stage.report(problem.message()),
            Ok(Finished::Reply(text)) => {
                if self.recording || !self.pending.is_empty() {
                    self.hold(Ok(Finished::Reply(text)));
                } else {
                    let mut text = text;
                    // One that is still up has perhaps not been read.
                    if let Some(earlier) = self.reply.take() {
                        text = format!("{}\n\n{text}", earlier.text);
                    }
                    self.reply = Some(ReplyView {
                        text,
                        listening: false,
                        collapsed: false,
                    });
                    self.refresh();
                    self.pump_ask();
                }
            }
        }
    }

    /// Keeps how a command ended until the user's voice is dealt with. A reply that is held already
    /// is not given up for it.
    fn hold(&mut self, outcome: Result<Finished, Problem>) {
        let held = match (self.landed.take(), outcome) {
            (None, outcome) => outcome,
            (Some(Ok(Finished::Reply(first))), Ok(Finished::Reply(second))) => {
                Ok(Finished::Reply(format!("{first}\n\n{second}")))
            }
            (Some(Ok(Finished::Reply(reply))), outcome) => {
                self.land_beside(outcome);
                Ok(Finished::Reply(reply))
            }
            (Some(older), outcome) => {
                self.land_beside(older);
                outcome
            }
        };
        self.landed = Some(held);
    }

    /// Tells how a command ended without taking the pill: something else has it. Only a reply gets
    /// its card, on top of that.
    fn land_beside(&mut self, outcome: Result<Finished, Problem>) {
        match outcome {
            Ok(Finished::Acted) => {}
            Ok(Finished::Nothing(note)) => self.stage.report(note),
            Err(problem) => self.stage.report(problem.message()),
            Ok(Finished::Reply(text)) => {
                self.reply = Some(ReplyView {
                    text,
                    listening: false,
                    collapsed: false,
                });
            }
        }
    }

    fn finish_command(&mut self, outcome: Result<Finished, Problem>, notice: Option<PlainNotice>) {
        let replies = matches!(outcome, Ok(Finished::Reply(_)));
        if !replies && (!self.commands.is_empty() || self.reply.is_some()) {
            // The next command has the pill, or an earlier reply.
            if let Some(notice) = notice {
                self.stage.report(notice_text(notice).0);
            }
            self.land_beside(outcome);
            self.refresh();
            self.pump_ask();
            return;
        }
        if let Ok(Finished::Reply(mut text)) = outcome {
            if let Some((notice, _)) = notice.map(notice_text) {
                text = format!("{text}\n\n{notice}");
            }
            // One that is still up has perhaps not been read.
            if let Some(earlier) = self.reply.take() {
                text = format!("{}\n\n{text}", earlier.text);
            }
            let reply = ReplyView {
                text,
                listening: false,
                collapsed: false,
            };
            self.reply = Some(reply);
            self.refresh();
            self.pump_ask();
            return;
        }
        let command_notice = match outcome {
            Ok(Finished::Nothing(note)) => Some((note, false)),
            Ok(Finished::Acted | Finished::Reply(_)) => None,
            Err(problem) => Some(problem_text(&problem)),
        };
        let plain = notice.map(notice_text);
        let status = match (command_notice, plain) {
            (Some((first, first_beep)), Some((second, second_beep))) if first == second => {
                Status::Message {
                    text: first,
                    beep: first_beep || second_beep,
                }
            }
            (Some((first, first_beep)), Some((second, second_beep))) => Status::Message {
                text: format!("{first} · {second}"),
                beep: first_beep || second_beep,
            },
            (Some((text, beep)), None) | (None, Some((text, beep))) => {
                Status::Message { text, beep }
            }
            (None, None) => Status::Done,
        };
        self.present(status);
        self.pump_ask();
    }

    /// Whether command `id` is the one the director is carrying out.
    fn under_way(&self, id: u64) -> bool {
        self.commands.front().is_some_and(|work| work.id == id)
    }

    fn report(&mut self, problem: &Problem) {
        let (text, beep) = problem_text(problem);
        self.present(Status::Message { text, beep });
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
        /// Answers handed back, as (question id, answer).
        answers: Vec<(u64, Answer)>,
        reports: Vec<String>,
        /// Microphones opened for a spoken answer.
        answer_opens: usize,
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
        fn classify(&mut self, _: u64, text: String, _: Instant) {
            self.classified.push(text);
        }
        fn command_started(&mut self) {
            self.warmed += 1;
        }
        fn open_answer(&mut self, _: u64) -> Result<(), Problem> {
            assert!(!self.open);
            match self.refuse.take() {
                Some(problem) => Err(problem),
                None => {
                    self.open = true;
                    self.answer_opens += 1;
                    Ok(())
                }
            }
        }
        fn answer(&mut self, ask_id: u64, answer: Answer) {
            self.answers.push((ask_id, answer));
        }
        fn report(&mut self, text: String) {
            self.reports.push(text);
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
            outcome: Ok(Finished::Nothing("Roost key missing".into())),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Roost key missing".into(),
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
            outcome: Ok(Finished::Nothing("Roost key missing".into())),
        });
        let problem = Problem::SecureInput;
        s.on(Event::Done(Err(problem.clone())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: format!("Roost key missing · {}", problem.message()),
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
            outcome: Ok(Finished::Nothing("Roost key missing".into())),
        });
        assert!(
            !matches!(
                s.stage.shown.last(),
                Some(Status::Message { text, .. }) if text == "Roost key missing"
            ),
            "the command outcome waits for the older plain transcript"
        );
        s.on(Event::Done(Ok(())));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Roost key missing".into(),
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
        for upgrade in [Command::Upgrade, Command::StartVoice] {
            let mut s = session(0.1, SAMPLE_RATE);
            s.on(key(Command::Start));
            assert_eq!(s.stage.shown, [Status::Listening]);
            s.on(key(upgrade));
            assert_eq!(s.stage.shown, [Status::Listening, Status::CommandListening]);
            assert_eq!(s.stage.warmed, 1);
            s.on(key(Command::Finish));
            assert_eq!(s.stage.tasks, [Task::Command]);
        }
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
    fn a_command_with_no_action_shows_a_note_and_types_nothing() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "hello there"));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Nothing("No action taken".into())),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "No action taken".into(),
                beep: false,
            })
        );
        assert_eq!(s.stage.tasks, [Task::Command]);
    }

    #[test]
    fn a_command_note_is_shown_without_a_beep() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "search rust"));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Nothing("Roost key missing".into())),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Message {
                text: "Roost key missing".into(),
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

    fn ask(id: u64, question: &str, options: &[&str], owner: Option<u64>) -> Ask {
        Ask {
            id,
            source: "Claude".into(),
            question: question.into(),
            options: options.iter().map(|o| (*o).into()).collect(),
            allow_free_text: true,
            owner,
        }
    }

    fn on_screen(ask: Ask) -> Status {
        Status::Question(QuestionView {
            ask,
            selected: 0,
            phase: AskPhase::Idle,
        })
    }

    #[test]
    fn a_question_shows_and_a_number_key_answers_it() {
        let mut s = session(0.1, SAMPLE_RATE);
        let q = ask(7, "Which browser?", &["Safari", "Zen"], None);
        s.on(Event::Ask(q.clone()));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q)));
        s.on(key(Command::Answer(AnswerKey::Digit(2))));
        assert_eq!(
            s.stage.answers,
            [(
                7,
                Answer::Choice {
                    index: 2,
                    label: "Zen".into()
                }
            )]
        );
        assert_eq!(s.stage.shown.last(), Some(&Status::Idle));
    }

    #[test]
    fn arrows_move_the_highlight_and_enter_picks_it() {
        let mut s = session(0.1, SAMPLE_RATE);
        let q = ask(3, "Which?", &["one", "two", "three"], None);
        s.on(Event::Ask(q.clone()));
        s.on(key(Command::Answer(AnswerKey::Down)));
        s.on(key(Command::Answer(AnswerKey::Down)));
        s.on(key(Command::Answer(AnswerKey::Up)));
        let expected = Status::Question(QuestionView {
            ask: q,
            selected: 1,
            phase: AskPhase::Idle,
        });
        assert_eq!(s.stage.shown.last(), Some(&expected));
        s.on(key(Command::Answer(AnswerKey::Enter)));
        assert_eq!(
            s.stage.answers,
            [(
                3,
                Answer::Choice {
                    index: 2,
                    label: "two".into()
                }
            )]
        );
    }

    #[test]
    fn a_number_past_the_options_is_ignored_and_esc_dismisses() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(Event::Ask(ask(5, "Pick", &["a", "b"], None)));
        s.on(key(Command::Answer(AnswerKey::Digit(4))));
        assert!(s.stage.answers.is_empty());
        s.on(key(Command::Answer(AnswerKey::Escape)));
        assert_eq!(s.stage.answers, [(5, Answer::Cancelled)]);
    }

    #[test]
    fn a_voice_answer_is_transcribed_and_returned_as_text() {
        let mut s = session(0.1, SAMPLE_RATE);
        let q = ask(4, "Which profile?", &["Work", "Personal"], None);
        s.on(Event::Ask(q.clone()));
        // Right Shift records an answer instead of starting a command.
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.answer_opens, 1);
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Question(QuestionView {
                ask: q.clone(),
                selected: 0,
                phase: AskPhase::Listening,
            }))
        );
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Answer]);
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Question(QuestionView {
                ask: q,
                selected: 0,
                phase: AskPhase::Writing,
            }))
        );
        s.on(Event::AnswerText {
            id: 1,
            result: Ok("the work one".into()),
        });
        assert_eq!(
            s.stage.answers,
            [(
                4,
                Answer::Text {
                    text: "the work one".into()
                }
            )]
        );
        assert_eq!(
            s.stage.copies,
            [false],
            "an answer is never typed as plain text"
        );
    }

    #[test]
    fn a_silent_voice_answer_leaves_the_question_up() {
        let mut s = session(0.001, SAMPLE_RATE);
        s.on(Event::Ask(ask(4, "Which?", &[], None)));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        assert!(s.stage.tasks.is_empty());
        assert!(s.stage.answers.is_empty());
        assert_eq!(
            s.stage.shown.last(),
            Some(&on_screen(ask(4, "Which?", &[], None)))
        );
    }

    #[test]
    fn esc_while_recording_an_answer_keeps_the_question() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(Event::Ask(ask(4, "Which?", &["A", "B"], None)));
        s.on(key(Command::StartVoice));
        s.on(key(Command::Answer(AnswerKey::Escape)));
        assert!(!s.stage.open);
        assert!(s.stage.tasks.is_empty());
        assert!(s.stage.answers.is_empty());
        assert_eq!(
            s.stage.shown.last(),
            Some(&on_screen(ask(4, "Which?", &["A", "B"], None)))
        );
    }

    #[test]
    fn the_running_command_status_returns_after_a_question_is_answered() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "open safari full screen"));
        s.on(Event::Progress {
            id: 1,
            text: "Opening Safari…".into(),
        });
        let q = ask(8, "Which window?", &["New", "Current"], Some(1));
        s.on(Event::Ask(q.clone()));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q)));
        s.on(key(Command::Answer(AnswerKey::Digit(1))));
        assert_eq!(
            s.stage.answers,
            [(
                8,
                Answer::Choice {
                    index: 1,
                    label: "New".into()
                }
            )]
        );
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Progress("Opening Safari…".into()))
        );
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn a_question_from_a_finished_director_is_cancelled() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "open safari"));
        s.on(Event::Ask(ask(9, "Sure?", &["Yes", "No"], Some(1))));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(s.stage.answers, [(9, Answer::Cancelled)]);
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn right_shift_with_a_question_showing_answers_it_by_voice() {
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        let own = ask(10, "Own question?", &["Yes"], Some(1));
        s.on(Event::Ask(own.clone()));
        s.on(Event::Ask(ask(11, "Child question?", &["Yes"], None)));
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.answer_opens, 1);
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Question(QuestionView {
                ask: own,
                selected: 0,
                phase: AskPhase::Listening,
            }))
        );
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks.last(), Some(&Task::Answer));
        s.on(Event::AnswerText {
            id: 2,
            result: Ok("yes do it".into()),
        });
        assert_eq!(
            s.stage.answers,
            [(
                10,
                Answer::Text {
                    text: "yes do it".into()
                }
            )]
        );
        // The next question comes up, and the command goes on behind it.
        assert!(matches!(s.stage.shown.last(), Some(Status::Question(_))));
        s.on(key(Command::Answer(AnswerKey::Digit(1))));
        assert_eq!(s.stage.answers.len(), 2);
        assert_eq!(s.stage.shown.last(), Some(&progress("Thinking…")));
    }

    fn busy(text: &str, voice: Voice) -> Status {
        Status::Busy {
            text: text.into(),
            voice,
        }
    }

    fn progress(text: &str) -> Status {
        Status::Progress(text.into())
    }

    fn finished(id: u64, outcome: Finished) -> Event {
        Event::CommandDone {
            id,
            outcome: Ok(outcome),
        }
    }

    /// Command 1 is under way.
    fn running(s: &mut Session<Fake>) {
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "open safari"));
        assert_eq!(s.stage.shown.last(), Some(&progress("Thinking…")));
    }

    #[test]
    fn dictating_over_a_command_adds_a_row_and_leaves_the_command_alone() {
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::Start));
        assert_eq!(
            s.stage.shown.last(),
            Some(&busy("Thinking…", Voice::Listening))
        );
        // The first row goes on.
        s.on(Event::Progress {
            id: 1,
            text: "Opening Safari…".into(),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&busy("Opening Safari…", Voice::Listening))
        );
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Command, Task::Insert]);
        assert_eq!(
            s.stage.shown.last(),
            Some(&busy("Opening Safari…", Voice::Writing))
        );
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&progress("Opening Safari…")));
        s.on(finished(1, Finished::Acted));
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn a_second_command_is_queued_and_shows_after_the_first() {
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        assert_eq!(
            s.stage.shown.last(),
            Some(&busy("Thinking…", Voice::Writing))
        );
        s.on(command_text(2, "open notes"));
        assert_eq!(s.stage.classified, ["open safari", "open notes"]);
        assert_eq!(s.stage.reports, ["Queued: open notes"]);
        assert_eq!(s.stage.shown.last(), Some(&progress("Thinking…")));
        // What the first one said is told beside the pill, which goes on with the second.
        s.on(finished(1, Finished::Nothing("No such app".into())));
        assert_eq!(s.stage.reports[1], "No such app");
        s.on(Event::Progress {
            id: 2,
            text: "Opening Notes…".into(),
        });
        assert_eq!(s.stage.shown.last(), Some(&progress("Opening Notes…")));
        s.on(finished(2, Finished::Acted));
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    #[test]
    fn a_reply_that_lands_during_a_recording_shows_after_it() {
        let reply = |s: &Session<Fake>| match s.stage.shown.last() {
            Some(Status::Reply(view)) => Some((view.text.clone(), view.listening)),
            _ => None,
        };
        let said = || finished(1, Finished::Reply("Which one?".into()));
        // After a dictation.
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::Start));
        s.on(said());
        assert_eq!(s.stage.shown.last(), Some(&Status::Listening));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown.last(), Some(&Status::Writing));
        s.on(Event::Done(Ok(())));
        assert_eq!(reply(&s), Some(("Which one?".into(), false)));
        // After a recording that was given up.
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::StartVoice));
        s.on(said());
        s.on(key(Command::Cancel));
        assert_eq!(reply(&s), Some(("Which one?".into(), false)));
        // Over the command that was spoken meanwhile.
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::StartVoice));
        s.on(said());
        s.on(key(Command::Finish));
        assert_eq!(reply(&s), Some(("Which one?".into(), false)));
        s.on(command_text(2, "the first"));
        s.on(key(Command::Answer(AnswerKey::Escape)));
        assert_eq!(s.stage.shown.last(), Some(&progress("Thinking…")));
    }

    #[test]
    fn two_replies_in_one_recording_are_both_kept() {
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(2, "b"));
        s.on(key(Command::Start));
        s.on(finished(1, Finished::Reply("One.".into())));
        s.on(finished(2, Finished::Reply("Two.".into())));
        s.on(key(Command::Cancel));
        assert!(matches!(
            s.stage.shown.last(),
            Some(Status::Reply(view)) if view.text == "One.\n\nTwo."
        ));
    }

    #[test]
    fn a_transcript_that_lands_during_the_next_recording_leaves_no_row_behind() {
        let mut s = session(0.1, SAMPLE_RATE);
        running(&mut s);
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        s.on(key(Command::Start));
        s.on(Event::Done(Ok(())));
        s.on(key(Command::Cancel));
        assert_eq!(s.stage.shown.last(), Some(&progress("Thinking…")));
    }

    #[test]
    fn a_stale_director_question_is_cancelled_without_showing() {
        let mut s = session(0.1, SAMPLE_RATE);
        let before = s.stage.shown.len();
        s.on(Event::Ask(ask(13, "Old?", &["Yes"], Some(99))));
        assert_eq!(s.stage.answers, [(13, Answer::Cancelled)]);
        assert_eq!(s.stage.shown.len(), before);
    }

    #[test]
    fn a_directors_follow_up_on_a_session_opens_the_card_without_a_command() {
        let mut s = session(0.1, SAMPLE_RATE);
        let text = "earshot-15 finished: the tests pass.\nIt changed two files.";
        s.on(Event::Wake(Ok(Finished::Reply(text.into()))));
        assert_eq!(
            s.stage.shown.last(),
            Some(&Status::Reply(ReplyView {
                text: text.into(),
                listening: false,
                collapsed: false,
            }))
        );
        assert!(s.stage.reports.is_empty());
    }

    #[test]
    fn a_short_follow_up_or_a_failed_one_is_a_report_beside_the_pill() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(Event::Wake(Ok(Finished::Nothing(
            "earshot-15 finished: fixed".into(),
        ))));
        s.on(Event::Wake(Err(Problem::Command(
            "this Mac is offline".into(),
        ))));
        s.on(Event::Wake(Ok(Finished::Acted)));
        assert_eq!(
            s.stage.reports,
            [
                "earshot-15 finished: fixed",
                "No report on a session: this Mac is offline"
            ]
        );
        assert!(s.stage.shown.is_empty());
    }

    #[test]
    fn a_report_shows_at_once_and_leaves_the_pill_alone() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(Event::Report("Opened Safari".into()));
        s.on(Event::Ask(ask(1, "Which?", &["a", "b"], None)));
        let shown = s.stage.shown.len();
        s.on(Event::Report("Started Claude in earshot".into()));
        assert_eq!(
            s.stage.reports,
            ["Opened Safari", "Started Claude in earshot"]
        );
        assert_eq!(s.stage.shown.len(), shown);
        assert!(s.stage.answers.is_empty());
    }

    #[test]
    fn questions_show_one_at_a_time_in_order() {
        let mut s = session(0.1, SAMPLE_RATE);
        let first = ask(1, "First?", &["A"], None);
        let second = ask(2, "Second?", &["B"], None);
        s.on(Event::Ask(first.clone()));
        s.on(Event::Ask(second.clone()));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(first)));
        s.on(key(Command::Answer(AnswerKey::Digit(1))));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(second)));
        s.on(key(Command::Answer(AnswerKey::Digit(1))));
        assert_eq!(
            s.stage.answers,
            [
                (
                    1,
                    Answer::Choice {
                        index: 1,
                        label: "A".into()
                    }
                ),
                (
                    2,
                    Answer::Choice {
                        index: 1,
                        label: "B".into()
                    }
                )
            ]
        );
        assert_eq!(s.stage.shown.last(), Some(&Status::Idle));
    }

    #[test]
    fn a_question_waits_for_a_plain_transcript_to_land() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::Start));
        let q = ask(6, "Which?", &["A", "B"], None);
        s.on(Event::Ask(q.clone()));
        assert_eq!(s.stage.shown.last(), Some(&Status::Listening));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown.last(), Some(&Status::Writing));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q)));
    }

    #[test]
    fn a_child_question_holds_until_answered_while_the_director_finishes() {
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "start claude in earshot"));
        let q = ask(14, "Which file?", &["A", "B"], None);
        s.on(Event::Ask(q.clone()));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q.clone())));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Acted),
        });
        assert_eq!(
            s.stage.shown.last(),
            Some(&on_screen(q)),
            "the director finishing does not hide the child's question"
        );
        s.on(key(Command::Answer(AnswerKey::Digit(2))));
        assert_eq!(
            s.stage.answers,
            [(
                14,
                Answer::Choice {
                    index: 2,
                    label: "B".into()
                }
            )]
        );
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
    }

    /// A session whose director has just replied to its first command.
    fn replied() -> Session<Fake> {
        let mut s = session(0.5, SAMPLE_RATE);
        s.on(key(Command::StartVoice));
        s.on(key(Command::Finish));
        s.on(command_text(1, "what do you think"));
        s.on(Event::CommandDone {
            id: 1,
            outcome: Ok(Finished::Reply("Two ways.".into())),
        });
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        s
    }

    fn reply(listening: bool) -> Status {
        Status::Reply(ReplyView {
            text: "Two ways.".into(),
            listening,
            collapsed: false,
        })
    }

    fn reply_collapsed(listening: bool) -> Status {
        Status::Reply(ReplyView {
            text: "Two ways.".into(),
            listening,
            collapsed: true,
        })
    }

    #[test]
    fn right_option_dictates_while_a_reply_is_up() {
        let mut s = replied();
        s.on(key(Command::Start));
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Command, Task::Insert]);
        assert_eq!(s.stage.classified, ["what do you think"]);
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        assert!(
            s.reply.is_some(),
            "the reply stays until answered or closed"
        );
    }

    #[test]
    fn right_option_dictates_while_a_question_is_showing() {
        let mut s = session(0.1, SAMPLE_RATE);
        let q = ask(4, "Which profile?", &["Work", "Personal"], None);
        s.on(Event::Ask(q.clone()));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q.clone())));
        s.on(key(Command::Start));
        assert_eq!(s.stage.answer_opens, 0);
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q.clone())));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks, [Task::Insert]);
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q.clone())));
        s.on(Event::Done(Ok(())));
        assert_eq!(s.stage.shown.last(), Some(&on_screen(q)));
        assert!(s.stage.answers.is_empty());
    }

    #[test]
    fn right_shift_answers_a_reply_too() {
        let mut s = replied();
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.shown.last(), Some(&reply(true)));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks.last(), Some(&Task::Command));
        s.on(command_text(2, "the first"));
        assert_eq!(s.stage.classified.last().unwrap(), "the first");
        s.on(Event::CommandDone {
            id: 2,
            outcome: Ok(Finished::Acted),
        });
        assert!(s.reply.is_none());
    }

    #[test]
    fn right_shift_during_dictation_over_a_question_answers_it() {
        for upgrade in [Command::Upgrade, Command::StartVoice] {
            let mut s = session(0.1, SAMPLE_RATE);
            let q = ask(4, "Which?", &["A", "B"], None);
            s.on(Event::Ask(q.clone()));
            s.on(key(Command::Start));
            assert_eq!(s.stage.answer_opens, 0);
            s.on(key(upgrade));
            assert_eq!(
                s.stage.shown.last(),
                Some(&Status::Question(QuestionView {
                    ask: q,
                    selected: 0,
                    phase: AskPhase::Listening,
                }))
            );
            s.on(key(Command::Finish));
            assert_eq!(s.stage.tasks, [Task::Answer]);
        }
    }

    #[test]
    fn a_reply_stays_until_esc() {
        let mut s = replied();
        s.stage.sound = vec![0.0; SAMPLE_RATE];
        // Silence, a cancelled hold and Esc during one leave it up.
        s.on(key(Command::Start));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        for cancel in [Command::Cancel, Command::Answer(AnswerKey::Escape)] {
            s.on(key(Command::Start));
            s.on(key(cancel));
            assert_eq!(s.stage.shown.last(), Some(&reply(false)));
            assert!(!s.stage.open);
        }
        s.on(key(Command::Answer(AnswerKey::Escape)));
        assert_eq!(s.stage.shown.last(), Some(&Status::Idle));
        s.on(key(Command::Start));
        assert_eq!(s.stage.shown.last(), Some(&Status::Listening));
    }

    #[test]
    fn a_question_goes_on_top_of_a_reply() {
        let mut s = replied();
        s.on(Event::Ask(ask(7, "Which?", &["A", "B"], None)));
        assert!(matches!(s.stage.shown.last(), Some(Status::Question(_))));
        s.on(key(Command::Answer(AnswerKey::Digit(1))));
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
    }

    #[test]
    fn a_reply_closes_once_it_has_been_up_long_enough() {
        let mut s = replied();
        s.on(Event::ReplyExpired);
        assert_eq!(s.stage.shown.last(), Some(&Status::Done));
        // A second expiry, and an Esc that comes too late, change nothing.
        let shown = s.stage.shown.len();
        s.on(Event::ReplyExpired);
        s.on(key(Command::Answer(AnswerKey::Escape)));
        assert_eq!(s.stage.shown.len(), shown);
        // The key dictates again.
        s.on(key(Command::Start));
        assert_eq!(s.stage.shown.last(), Some(&Status::Listening));
    }

    #[test]
    fn a_reply_does_not_close_while_being_answered_or_covered() {
        let mut s = replied();
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.shown.last(), Some(&reply(true)));
        s.on(Event::ReplyExpired);
        assert_eq!(s.stage.shown.last(), Some(&reply(true)));
        s.on(key(Command::Cancel));
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        s.on(Event::Ask(ask(7, "Which?", &["A", "B"], None)));
        s.on(Event::ReplyExpired);
        assert!(matches!(s.stage.shown.last(), Some(Status::Question(_))));
        s.on(key(Command::Answer(AnswerKey::Escape)));
        // The question goes away; the reply is back at full size to be shown again.
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
    }

    #[test]
    fn the_next_command_keeps_a_folded_reply_compact() {
        let mut s = replied();
        s.reply.as_mut().expect("a reply").collapsed = true;
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.shown.last(), Some(&reply_collapsed(true)));
        s.on(key(Command::Finish));
        assert_eq!(s.stage.tasks.last(), Some(&Task::Command));
    }

    #[test]
    fn scrolling_down_folds_the_reply_into_its_compact_line() {
        let mut s = replied();
        s.on(Event::Collapse);
        assert_eq!(s.stage.shown.last(), Some(&reply_collapsed(false)));
        // Folding it again changes nothing, and Esc still closes the compact pill.
        let shown = s.stage.shown.len();
        s.on(Event::Collapse);
        assert_eq!(s.stage.shown.len(), shown);
        s.on(key(Command::Answer(AnswerKey::Escape)));
        assert_eq!(s.stage.shown.last(), Some(&Status::Idle));
    }

    #[test]
    fn scrolling_never_dismisses_a_question() {
        let mut s = session(0.1, SAMPLE_RATE);
        let q = ask(7, "Which?", &["A", "B"], None);
        s.on(Event::Ask(q.clone()));
        let shown = s.stage.shown.len();
        for event in [Event::Collapse, Event::Expand] {
            s.on(event);
            assert!(s.stage.answers.is_empty());
            assert_eq!(s.stage.shown.len(), shown);
            assert_eq!(s.stage.shown.last(), Some(&on_screen(q.clone())));
        }
        // A question on top of a reply stays up and leaves the reply expanded as it was.
        let mut s = replied();
        s.on(Event::Ask(ask(8, "Which?", &["A", "B"], None)));
        s.on(Event::Collapse);
        s.on(Event::Expand);
        assert!(s.stage.answers.is_empty());
        assert!(matches!(s.stage.shown.last(), Some(Status::Question(_))));
        s.on(key(Command::Answer(AnswerKey::Digit(1))));
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
    }

    #[test]
    fn scrolling_up_opens_a_folded_reply_again() {
        let mut s = replied();
        s.on(Event::Collapse);
        assert_eq!(s.stage.shown.last(), Some(&reply_collapsed(false)));
        s.on(Event::Expand);
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        // Opening an expanded card changes nothing.
        let shown = s.stage.shown.len();
        s.on(Event::Expand);
        assert_eq!(s.stage.shown.len(), shown);
        // It waits while the user is recording, then opens once they stop.
        s.on(Event::Collapse);
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.shown.last(), Some(&reply_collapsed(true)));
        s.on(Event::Expand);
        assert_eq!(s.stage.shown.last(), Some(&reply_collapsed(true)));
        s.on(key(Command::Cancel));
        assert_eq!(s.stage.shown.last(), Some(&reply_collapsed(false)));
        s.on(Event::Expand);
        assert_eq!(s.stage.shown.last(), Some(&reply(false)));
        // Nothing on show, or no folded reply, changes nothing.
        let mut empty = session(0.1, SAMPLE_RATE);
        empty.on(Event::Expand);
        assert!(empty.stage.shown.is_empty());
    }

    #[test]
    fn scrolling_down_does_nothing_while_recording_or_when_nothing_is_expanded() {
        let mut s = replied();
        s.on(key(Command::StartVoice));
        assert_eq!(s.stage.shown.last(), Some(&reply(true)));
        let shown = s.stage.shown.len();
        s.on(Event::Collapse);
        assert_eq!(s.stage.shown.len(), shown);
        assert_eq!(s.stage.shown.last(), Some(&reply(true)));
        // Nothing on show at all.
        let mut empty = session(0.1, SAMPLE_RATE);
        empty.on(Event::Collapse);
        assert!(empty.stage.shown.is_empty());
        // A question stays up even while its spoken answer is recording.
        let mut s = session(0.1, SAMPLE_RATE);
        s.on(Event::Ask(ask(9, "Which?", &["A"], None)));
        s.on(key(Command::StartVoice));
        s.on(Event::Collapse);
        s.on(Event::Expand);
        assert!(s.stage.answers.is_empty());
        assert!(matches!(s.stage.shown.last(), Some(Status::Question(_))));
    }
}
