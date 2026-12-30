//! The live monitor: listens to what the Mac plays and to the microphone until it is told to
//! finish, has each utterance transcribed here, asks the model after each whether there is
//! something the user could use, and sums everything up at the end. Sound and transcript stay in
//! memory and go with the monitor; only the transcript is sent, with what the user has attached as
//! its context (see [`context`]), and a picture of the screen when an answer needs it.

mod brain;
mod context;
mod resample;
pub mod screen;
mod segment;
mod system;

use crate::audio::{Input, Recording, SAMPLE_RATE};
use crate::config::{self, Config};
use crate::folders::Index;
use crate::hlog;
use crate::locate;
use crate::writer::{self, Job};
use brain::{Brain, Line, Reply, Speaker};
use context::{Context, Shelf};
pub use context::{Attached, Kind, likely_name};
use segment::{Segmenter, Utterance};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use system::SystemAudio;

const STEP: Duration = Duration::from_millis(80);
/// A stream this many seconds behind the clock has stalled, as when no app plays anything: silence
/// takes its place, which also ends what was being said.
const STALL: f64 = 0.5;
/// How long an answer stays, and how much longer for each of its words.
const ANSWER: Duration = Duration::from_secs(12);
const PER_WORD: Duration = Duration::from_millis(400);
/// Fewer words than this from the others are not worth asking about by themselves.
const WORDS: usize = 3;
/// The least time the capsule says that it answers a question, so that it never only flickers.
const HOLD: Duration = Duration::from_millis(900);
/// How long to wait for the last words to be transcribed.
const LAST_WORDS: Duration = Duration::from_secs(8);

/// The user is dictating or giving a command: that is for Huss, not part of the conversation.
static MUTED: AtomicBool = AtomicBool::new(false);

/// Leaves the microphone out of the monitor while the user talks to Huss.
pub fn mute(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
}

/// What the capsule shows of the monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// It listens, and all is well.
    Listening,
    /// It listens, but something is amiss: what.
    Quiet(String),
    /// It is done listening: what it does now.
    Busy(String),
    /// It has heard `question` and works on it. An `answer` to an earlier one is still up.
    Answering {
        question: String,
        answer: Option<Said>,
    },
    /// Something the user can use now.
    Answer(Said),
}

/// An answer, and the question it is to when one was heard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub question: Option<String>,
    pub text: String,
}

impl View {
    /// Whether it still listens, and so can be given a context.
    pub fn listens(&self) -> bool {
        !matches!(self, View::Busy(_))
    }
}

/// What the monitor tells whoever started it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Show(View),
    /// Something was said: who, and what. Only the terminal shows it.
    Heard(&'static str, String),
    /// Where the model found the context of the answer that follows. Only the terminal shows it.
    Found(String),
    /// What the capsule calls the context the user has attached; `None` when there is none now.
    Context(Option<Attached>),
    /// It is over, with the summary, or a word on why there is none.
    Over(Result<String, String>),
}

pub type Tell = Box<dyn Fn(Update) + Send>;

/// The running monitor.
pub struct Monitor {
    stop: Arc<AtomicBool>,
    context: Shelf,
}

impl Monitor {
    /// Starts listening. `tell` runs on the monitor's own thread.
    pub fn start(
        input: Input,
        settings: config::Monitor,
        jobs: Sender<Job>,
        tell: Tell,
    ) -> Result<Monitor, String> {
        let mic = Recording::listen(&input);
        let mac = SystemAudio::start();
        let state = match (&mic, &mac) {
            (Ok(_), Ok(_)) => View::Listening,
            (Ok(_), Err(why)) => {
                hlog!("monitor cannot hear the Mac: {why}");
                View::Quiet("Listening to the microphone only".into())
            }
            (Err(why), Ok(_)) => {
                hlog!("monitor has no microphone: {why}");
                View::Quiet("Listening to this Mac only".into())
            }
            (Err(mic), Err(mac)) => return Err(format!("nothing to listen to: {mic}; {mac}")),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let ears = Ears {
            mac: mac.ok().map(|mac| Ear::new(Speaker::Them, Source::Mac(mac))),
            mic: mic.ok().map(|mic| Ear::new(Speaker::Me, Source::Microphone(mic))),
        };
        let stopped = stop.clone();
        let context = Shelf::default();
        let shelf = context.clone();
        std::thread::Builder::new()
            .name("huss-monitor".into())
            .spawn(move || Listener::new(settings, shelf, jobs, tell, state).run(ears, &stopped))
            .map_err(|e| e.to_string())?;
        Ok(Monitor { stop, context })
    }

    /// Puts what `text` names, one thing to a line, in the place of the context attached before; an
    /// empty text takes it away. Folders are looked up in `folders`. `done` runs on another thread
    /// once it is read, with what the capsule calls it and with what could not be attached, unless
    /// something else was attached meanwhile.
    pub fn attach(
        &self,
        text: String,
        folders: &config::Commands,
        done: impl FnOnce(Option<Attached>, Vec<String>) + Send + 'static,
    ) {
        let (shelf, number) = (self.context.clone(), self.context.issue());
        let (roots, aliases) = (folders.root_paths(), folders.folders.clone());
        std::thread::spawn(move || {
            let start = Instant::now();
            let index = Index::scan(&roots, &aliases);
            let (context, problems) = Context::read(&text, &roots, &index);
            hlog!(
                "monitor context: {} bytes, read in {} ms",
                context.describe().len(),
                start.elapsed().as_millis()
            );
            let name = context.name();
            if shelf.put(number, context) {
                done(name, problems);
            }
        });
    }

    /// Ends the listening; the summary follows.
    pub fn finish(self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

enum Source {
    Mac(SystemAudio),
    Microphone(Recording),
}

/// One stream of sound, cut into utterances.
struct Ear {
    speaker: Speaker,
    source: Source,
    segmenter: Segmenter,
    /// Samples given to the segmenter, whose clock they are.
    fed: usize,
}

impl Ear {
    fn new(speaker: Speaker, source: Source) -> Ear {
        Ear {
            speaker,
            source,
            segmenter: Segmenter::default(),
            fed: 0,
        }
    }

    /// Takes in what has sounded, `elapsed` seconds since the start.
    fn hear(&mut self, elapsed: f64) -> Vec<Utterance> {
        let mut sound = match &mut self.source {
            Source::Mac(mac) => mac.take(),
            Source::Microphone(mic) => mic.take(),
        };
        if self.speaker == Speaker::Me && MUTED.load(Ordering::Relaxed) {
            sound.fill(0.0);
        }
        sound.splice(0..0, std::iter::repeat_n(0.0, stalled(self.fed + sound.len(), elapsed)));
        self.fed += sound.len();
        self.segmenter.push(&sound)
    }
}

/// How many samples of silence a stream with `fed` samples needs to keep up with the clock.
fn stalled(fed: usize, elapsed: f64) -> usize {
    let behind = elapsed - fed as f64 / SAMPLE_RATE as f64;
    if behind > STALL {
        ((behind - STALL / 2.0) * SAMPLE_RATE as f64) as usize
    } else {
        0
    }
}

struct Ears {
    mac: Option<Ear>,
    mic: Option<Ear>,
}

impl Ears {
    fn each(&mut self) -> impl Iterator<Item = &mut Ear> {
        self.mac.iter_mut().chain(&mut self.mic)
    }
}

/// An utterance back from the model.
struct Heard {
    speaker: Speaker,
    start: f64,
    end: f64,
    text: Result<Option<String>, String>,
}

/// A question that was heard and has no answer yet.
struct Asked {
    text: String,
    since: Instant,
    /// The model has been asked about it.
    sent: bool,
    /// The model had nothing to say to it.
    over: bool,
}

struct Listener {
    brain: Brain,
    /// What the user has said this is about.
    context: Shelf,
    /// The window in front goes with each question.
    read_window: bool,
    jobs: Sender<Job>,
    tell: Tell,
    /// What the capsule says while there is no answer.
    state: View,
    lines: Vec<Line>,
    said: Vec<String>,
    /// Utterances being transcribed.
    pending: usize,
    heard: (Sender<Heard>, Receiver<Heard>),
    /// A question to the model is on its way.
    asking: bool,
    thoughts: (Sender<Result<Reply, String>>, Receiver<Result<Reply, String>>),
    /// The question the capsule says it answers.
    asked: Option<Asked>,
    /// The question the model is being asked about, or was last.
    about: Option<String>,
    /// The answer on show, and when it goes away.
    answer: Option<(Said, Instant)>,
    shown: Option<View>,
    /// Why the model did not answer the last time.
    trouble: bool,
}

impl Listener {
    fn new(
        settings: config::Monitor,
        context: Shelf,
        jobs: Sender<Job>,
        tell: Tell,
        state: View,
    ) -> Listener {
        Listener {
            read_window: settings.read_window,
            brain: Brain::new(settings),
            context,
            jobs,
            tell,
            state,
            lines: Vec::new(),
            said: Vec::new(),
            pending: 0,
            heard: channel(),
            asking: false,
            thoughts: channel(),
            asked: None,
            about: None,
            answer: None,
            shown: None,
            trouble: false,
        }
    }

    fn run(mut self, mut ears: Ears, stop: &AtomicBool) {
        let start = Instant::now();
        self.refresh();
        if self.read_window {
            // A browser takes a moment to describe its page the first time: not at the first answer.
            std::thread::spawn(locate::here);
        }
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(STEP);
            let elapsed = start.elapsed().as_secs_f64();
            for ear in ears.each() {
                for utterance in ear.hear(elapsed) {
                    self.transcribe(ear.speaker, utterance);
                }
            }
            while let Ok(heard) = self.heard.1.try_recv() {
                self.take_in(heard);
            }
            while let Ok(thought) = self.thoughts.1.try_recv() {
                self.consider(thought);
            }
            if !self.asking && worth_asking(&self.lines) {
                self.ask();
            }
            self.refresh();
        }
        self.show(View::Busy("Summing up…".into()));
        for ear in ears.each() {
            if let Some(utterance) = ear.segmenter.finish() {
                self.transcribe(ear.speaker, utterance);
            }
        }
        // Closes the microphone and the tap.
        drop(ears);
        let deadline = Instant::now() + LAST_WORDS;
        while self.pending > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.heard.1.recv_timeout(left) {
                Ok(heard) => self.take_in(heard),
                Err(_) => break,
            }
        }
        (self.tell)(Update::Over(self.recap()));
    }

    fn recap(&self) -> Result<String, String> {
        if self.lines.is_empty() {
            return Err("The monitor heard nobody speak".into());
        }
        self.brain.recap(&self.lines, &self.context.get().describe()).or_else(|why| {
            // What was said is all there is, and it is gone after this.
            let text: Vec<_> = self
                .lines
                .iter()
                .map(|line| format!("- {}: {}", line.speaker.name(), line.text))
                .collect();
            Ok(format!(
                "No summary, as the model did not answer: {why}. This was said:\n\n{}",
                text.join("\n")
            ))
        })
    }

    fn transcribe(&mut self, speaker: Speaker, utterance: Utterance) {
        let (start, end) = (utterance.start, utterance.end);
        let heard = self.heard.0.clone();
        let job = Job::Hear {
            samples: utterance.samples,
            done: Box::new(move |text| {
                let _ = heard.send(Heard {
                    speaker,
                    start,
                    end,
                    text,
                });
            }),
        };
        if self.jobs.send(job).is_ok() {
            self.pending += 1;
        }
    }

    fn take_in(&mut self, heard: Heard) {
        self.pending = self.pending.saturating_sub(1);
        match heard.text {
            Ok(Some(text)) => {
                let line = Line {
                    speaker: heard.speaker,
                    start: heard.start,
                    end: heard.end,
                    text: text.trim().to_owned(),
                    fresh: true,
                };
                (self.tell)(Update::Heard(line.speaker.name(), line.text.clone()));
                add(&mut self.lines, line);
            }
            Ok(None) => {}
            Err(why) => hlog!("monitor: {why}"),
        }
        self.notice();
    }

    /// Takes up the latest question the model has not been asked about, if there is one.
    fn notice(&mut self) {
        let waiting = self.asked.as_ref().filter(|asked| !asked.sent);
        match question(&self.lines) {
            Some(text) if waiting.is_none_or(|asked| asked.text != text) => {
                self.asked = Some(Asked {
                    text,
                    since: Instant::now(),
                    sent: false,
                    over: false,
                });
            }
            Some(_) => {}
            // It was only the speakers, heard by the microphone.
            None if waiting.is_some() => self.asked = None,
            None => {}
        }
    }

    /// The model is asked about all there is.
    fn sent(&mut self) {
        self.asking = true;
        self.about = None;
        if let Some(asked) = self.asked.as_mut().filter(|asked| !asked.sent) {
            asked.sent = true;
            self.about = Some(asked.text.clone());
        }
        for line in &mut self.lines {
            line.fresh = false;
        }
    }

    /// Asks the model about what is new, on a thread of its own.
    fn ask(&mut self) {
        let (brain, said) = (self.brain.clone(), self.said.clone());
        let (lines, back) = (self.lines.clone(), self.thoughts.0.clone());
        self.sent();
        let read_window = self.read_window;
        let context = self.context.get().describe();
        std::thread::spawn(move || {
            // Where the user is comes first, so the model need not guess what the words are about.
            let place = read_window.then(locate::here).and_then(|place| {
                place
                    .inspect_err(|why| hlog!("monitor cannot tell the window: {why}"))
                    .ok()
            });
            let reply = match brain.live(&lines, &said, &context, place.as_ref(), None) {
                Ok(Reply::Screen) => {
                    let start = Instant::now();
                    let picture = screen::picture();
                    hlog!(
                        "monitor looked at the screen in {} ms, {} KB",
                        start.elapsed().as_millis(),
                        picture.as_ref().map_or(0, |p| p.len() / 1024)
                    );
                    if let Err(why) = &picture {
                        hlog!("monitor cannot see the screen: {why}");
                    }
                    brain.live(&lines, &said, &context, place.as_ref(), Some(picture))
                }
                reply => reply,
            };
            let _ = back.send(reply);
        });
    }

    fn consider(&mut self, thought: Result<Reply, String>) {
        self.asking = false;
        // One heard since then still waits for its turn.
        let about = self.asked.as_mut().filter(|asked| asked.sent);
        let failed = thought.is_err();
        match thought {
            Ok(Reply::Answer { at, text }) => {
                if !at.is_empty() {
                    (self.tell)(Update::Found(at));
                }
                let words = text.split_whitespace().count() as u32;
                if about.is_some() {
                    self.asked = None;
                }
                let question = self.about.take();
                let until = Instant::now() + ANSWER + PER_WORD * words;
                self.said.push(text.clone());
                self.answer = Some((Said { question, text }, until));
            }
            Ok(Reply::Pass | Reply::Screen) => {
                if let Some(asked) = about {
                    asked.over = true;
                }
            }
            Err(why) => {
                hlog!("monitor: no answer from the model: {why}");
                if let Some(asked) = about {
                    asked.over = true;
                }
            }
        }
        self.trouble = failed;
    }

    /// Shows how things are now, and lets go of what has been up for long enough.
    fn refresh(&mut self) {
        let now = Instant::now();
        self.answer.take_if(|(_, until)| now >= *until);
        self.asked
            .take_if(|asked| asked.over && now >= asked.since + HOLD);
        let answer = self.answer.as_ref().map(|(said, _)| said.clone());
        self.show(match (&self.asked, answer) {
            (Some(asked), answer) => View::Answering {
                question: asked.text.clone(),
                answer,
            },
            (None, Some(answer)) => View::Answer(answer),
            (None, None) if self.trouble => {
                View::Quiet("Listening · no answer from the model".into())
            }
            (None, None) => self.state.clone(),
        });
    }

    fn show(&mut self, view: View) {
        if self.shown.as_ref() != Some(&view) {
            self.shown = Some(view.clone());
            (self.tell)(Update::Show(view));
        }
    }
}

/// Whether something new was said that may need an answer: enough words from the others, or a
/// question of the user's own.
fn worth_asking(lines: &[Line]) -> bool {
    lines.iter().any(worth)
}

fn worth(line: &Line) -> bool {
    line.fresh
        && match line.speaker {
            Speaker::Them => words(&line.text).len() >= WORDS,
            Speaker::Me => line.text.ends_with(['?', '？']),
        }
}

/// The latest question among what the model is about to be asked about. The model is asked about
/// nearly everything and mostly has nothing to say, so only this shows on the capsule.
fn question(lines: &[Line]) -> Option<String> {
    let mut new = lines.iter().rev().filter(|line| worth(line));
    new.find_map(|line| last_question(&line.text))
}

/// The last sentence of `text` that asks for something: with a question mark, or without one in
/// words that only a question or a request has.
fn last_question(text: &str) -> Option<String> {
    const OPENINGS: [&str; 20] = [
        "what is ", "what's ", "what are ", "what does ", "what do ", "how do ", "how does ",
        "how many ", "how much ", "how long ", "why is ", "why do ", "why does ", "why did ",
        "can you ", "could you ", "do you know ", "tell me ", "tell us ", "explain ",
    ];
    sentences(text).into_iter().rev().find_map(|sentence| {
        let bare = sentence.trim_end_matches(['.', '。', '!', '！']);
        let lower = bare.to_lowercase();
        let asks = sentence.ends_with(['?', '？'])
            || bare.ends_with(['嗎', '吗', '呢'])
            || OPENINGS.iter().any(|opening| lower.starts_with(opening));
        // A mark alone, or a "Right?", is not worth a word on the capsule.
        (asks && words(sentence).len() >= WORDS).then(|| sentence.to_owned())
    })
}

/// The sentences of `text`, with the marks that end them. A dot inside a number or a name ends
/// none.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next = chars.peek().map(|&(_, next)| next);
        let ends = match c {
            '。' | '？' | '！' | '\n' => true,
            '.' | '?' | '!' => next.is_none_or(char::is_whitespace),
            _ => false,
        };
        if ends {
            let end = at + c.len_utf8();
            out.push(text[start..end].trim());
            start = end;
        }
    }
    out.push(text[start..].trim());
    out.retain(|sentence| !sentence.is_empty());
    out
}

/// Puts `line` in its place in the conversation. What the microphone picked up from the speakers
/// is not the user's: it is left out, whichever of the two arrives first.
fn add(lines: &mut Vec<Line>, line: Line) {
    match line.speaker {
        Speaker::Me => {
            let them: Vec<_> = lines
                .iter()
                .filter(|other| other.speaker == Speaker::Them)
                .collect();
            if echoes(&line, &them) {
                return;
            }
        }
        Speaker::Them => {
            lines.retain(|other| other.speaker != Speaker::Me || !echoes(other, &[&line]));
        }
    }
    let place = lines.partition_point(|other| other.start <= line.start);
    lines.insert(place, line);
}

/// The words of `text`, without case and punctuation. Chinese and Japanese are not written with
/// spaces: each character counts as a word.
fn words(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    for c in text.chars() {
        if ('\u{3040}'..='\u{9fff}').contains(&c) {
            words.extend([c.to_string(), String::new()]);
        } else if c.is_whitespace() {
            words.push(String::new());
        } else if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

/// Whether the microphone's line is what the Mac played at that moment: nearly all of its words
/// are in the lines of `them` that overlap it.
fn echoes(me: &Line, them: &[&Line]) -> bool {
    const SLACK: f64 = 0.6;
    let played: Vec<String> = them
        .iter()
        .filter(|line| line.start < me.end + SLACK && line.end > me.start - SLACK)
        .flat_map(|line| words(&line.text))
        .collect();
    let mine = words(&me.text);
    let same = mine.iter().filter(|word| played.contains(word)).count();
    !played.is_empty() && same as f64 >= mine.len() as f64 * 0.7
}

/// `huss listen SECONDS`: the monitor in a terminal, to try it out.
pub fn listen(seconds: u64) -> Result<(), String> {
    let config = Config::load()?;
    let input = Input::parse(&config.input_device);
    let settings = config.monitor.clone();
    let (events, _incoming) = channel();
    let jobs = writer::spawn(config, events);
    let _ = jobs.send(Job::Warm);
    let (tx, updates) = channel();
    let start = Instant::now();
    let tell = Box::new(move |update| {
        let _ = tx.send(update);
    });
    let monitor = Monitor::start(input, settings, jobs, tell)?;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(seconds));
        monitor.finish();
    });
    for update in updates {
        let at = start.elapsed().as_secs_f64();
        match update {
            Update::Show(View::Listening) => println!("{at:6.1}  (Listening)"),
            Update::Show(View::Quiet(text) | View::Busy(text)) => println!("{at:6.1}  ({text})"),
            Update::Show(View::Answering { question, .. }) => {
                println!("{at:6.1}  (Answering: {question})");
            }
            Update::Show(View::Answer(said)) => println!("{at:6.1}  >> {}", said.text),
            Update::Heard(who, text) => println!("{at:6.1}  {who}: {text}"),
            Update::Found(place) => println!("{at:6.1}  (found in: {place})"),
            Update::Context(_) => {}
            Update::Over(result) => {
                println!("{at:6.1}  {}", result?);
                return Ok(());
            }
        }
    }
    Err("the monitor ended by itself".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(speaker: Speaker, start: f64, end: f64, text: &str) -> Line {
        Line {
            speaker,
            start,
            end,
            text: text.into(),
            fresh: true,
        }
    }

    #[test]
    fn what_the_speakers_say_is_not_taken_for_the_user() {
        let them = line(Speaker::Them, 10.0, 14.0, "So what is the latency of the new cache?");
        let echo = line(Speaker::Me, 10.2, 14.1, "so what's the latency of the new cash");
        let real = line(Speaker::Me, 13.0, 16.0, "I think it is about two milliseconds.");
        for order in [[&them, &echo, &real], [&echo, &real, &them]] {
            let mut lines = Vec::new();
            for line in order {
                add(&mut lines, line.clone());
            }
            assert_eq!(lines, [them.clone(), real.clone()]);
        }
    }

    #[test]
    fn words_leave_out_case_and_punctuation_and_split_chinese() {
        assert_eq!(words("What's  the CDN, 你好?"), ["whats", "the", "cdn", "你", "好"]);
        assert!(words(" … ").is_empty());
    }

    #[test]
    fn the_same_words_said_later_are_the_users() {
        let mut lines = Vec::new();
        add(&mut lines, line(Speaker::Them, 1.0, 2.0, "Friday at noon."));
        add(&mut lines, line(Speaker::Me, 4.0, 5.0, "Friday at noon."));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn lines_stand_in_the_order_they_were_said() {
        let mut lines = Vec::new();
        add(&mut lines, line(Speaker::Them, 5.0, 9.0, "Second."));
        add(&mut lines, line(Speaker::Me, 1.0, 2.0, "First."));
        assert_eq!(lines[0].text, "First.");
    }

    #[test]
    fn the_model_is_asked_about_the_others_and_the_users_own_questions() {
        let ask = |speaker, text| worth_asking(&[line(speaker, 0.0, 1.0, text)]);
        assert!(ask(Speaker::Them, "Tell us about sharding."));
        assert!(!ask(Speaker::Them, "Okay, sure."));
        assert!(ask(Speaker::Me, "What was that acronym?"));
        assert!(!ask(Speaker::Me, "I will send it over later today."));
        assert!(ask(Speaker::Them, "你可以介紹一下嗎"));
        assert!(ask(Speaker::Me, "那是什麼？"));
        let mut old = line(Speaker::Them, 0.0, 1.0, "Tell us about sharding.");
        old.fresh = false;
        assert!(!worth_asking(&[old]));
    }

    #[test]
    fn a_question_is_told_from_what_is_only_said() {
        let asked = |text| last_question(text);
        assert_eq!(
            asked("Okay, version 3.5 is out. What is the latency? Let me check.").as_deref(),
            Some("What is the latency?")
        );
        assert_eq!(asked("Tell us about sharding.").as_deref(), Some("Tell us about sharding."));
        assert_eq!(asked("好的。你可以介紹一下嗎").as_deref(), Some("你可以介紹一下嗎"));
        assert_eq!(asked("那是什麼時候？我忘了。").as_deref(), Some("那是什麼時候？"));
        for text in ["I had a good weekend too.", "Right?", "What a day that was.", "", "?"] {
            assert_eq!(asked(text), None, "{text}");
        }
        // Not one the model has been asked about, nor one it will not be asked about.
        let mut old = line(Speaker::Them, 0.0, 1.0, "What is a mutex?");
        assert!(question(std::slice::from_ref(&old)).is_some());
        old.fresh = false;
        assert_eq!(question(&[old]), None);
        assert_eq!(question(&[line(Speaker::Me, 0.0, 1.0, "Tell me about it.")]), None);
    }

    /// A monitor's listener without sound or a model, and what it shows.
    fn listener() -> (Listener, Receiver<Update>) {
        let (tx, shown) = channel();
        let tell = Box::new(move |update| {
            let _ = tx.send(update);
        });
        let settings = config::Monitor::default();
        let (jobs, _) = channel();
        let listener = Listener::new(settings, Shelf::default(), jobs, tell, View::Listening);
        (listener, shown)
    }

    fn hear(listener: &mut Listener, text: &str) {
        let start = listener.lines.len() as f64 * 10.0;
        listener.take_in(Heard {
            speaker: Speaker::Them,
            start,
            end: start + 1.0,
            text: Ok(Some(text.into())),
        });
        listener.refresh();
    }

    fn think(listener: &mut Listener, reply: Reply) {
        listener.consider(Ok(reply));
        listener.refresh();
    }

    fn answer(text: &str) -> Reply {
        Reply::Answer {
            at: String::new(),
            text: text.into(),
        }
    }

    fn said(question: &str, text: &str) -> Said {
        Said {
            question: Some(question.into()),
            text: text.into(),
        }
    }

    fn answering(question: &str, answer: Option<Said>) -> Option<View> {
        Some(View::Answering {
            question: question.into(),
            answer,
        })
    }

    #[test]
    fn a_question_shows_at_once_and_turns_into_its_answer() {
        let (mut l, _shown) = listener();
        hear(&mut l, "I had a good weekend too.");
        assert_eq!(l.shown, Some(View::Listening));
        l.sent();
        think(&mut l, Reply::Pass);
        hear(&mut l, "What is a mutex?");
        assert_eq!(l.shown, answering("What is a mutex?", None));
        l.sent();
        // One heard meanwhile waits for its turn, with the first answer up.
        hear(&mut l, "And what is a semaphore?");
        think(&mut l, answer("A lock."));
        assert_eq!(l.shown, answering("And what is a semaphore?", Some(said("What is a mutex?", "A lock."))));
        l.sent();
        think(&mut l, answer("A counter."));
        let counter = said("And what is a semaphore?", "A counter.");
        assert_eq!(l.shown, Some(View::Answer(counter)));
        // One that nobody asked for has no question.
        hear(&mut l, "We use sharding for that.");
        l.sent();
        think(&mut l, answer("It splits a database."));
        let Some(View::Answer(said)) = &l.shown else {
            panic!("{:?}", l.shown);
        };
        assert_eq!(said.question, None);
    }

    #[test]
    fn a_question_without_an_answer_goes_after_a_moment() {
        let (mut l, _shown) = listener();
        hear(&mut l, "What is your plan for the summer?");
        l.sent();
        think(&mut l, Reply::Pass);
        assert!(matches!(l.shown, Some(View::Answering { .. })));
        l.asked.as_mut().unwrap().since -= HOLD;
        l.refresh();
        assert_eq!(l.shown, Some(View::Listening));
        // The same when the model cannot be reached, which is said then.
        hear(&mut l, "What is your plan for the winter?");
        l.sent();
        l.consider(Err("no".into()));
        l.asked.as_mut().unwrap().since -= HOLD;
        l.refresh();
        assert!(matches!(l.shown, Some(View::Quiet(_))));
    }

    #[test]
    fn a_stalled_stream_is_filled_with_silence() {
        assert_eq!(stalled(SAMPLE_RATE * 10, 10.3), 0);
        assert_eq!(stalled(SAMPLE_RATE * 11, 10.0), 0);
        let fill = stalled(SAMPLE_RATE * 10, 12.0);
        assert_eq!(fill, SAMPLE_RATE * 7 / 4);
    }
}
