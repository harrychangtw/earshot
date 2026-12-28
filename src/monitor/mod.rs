//! The live monitor: listens to what the Mac plays and to the microphone until it is told to
//! finish, has each utterance transcribed here, asks the model after each whether there is
//! something the user could use, and sums everything up at the end. Sound and transcript stay in
//! memory and go with the monitor; only the transcript is sent, and a picture of the screen when
//! an answer needs it.

mod brain;
mod resample;
pub mod screen;
mod segment;
mod system;

use crate::audio::{Input, Recording, SAMPLE_RATE};
use crate::config::{self, Config};
use crate::writer::{self, Job};
use brain::{Brain, Line, Reply, Speaker};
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
    /// Something the user can use now.
    Answer(String),
}

/// What the monitor tells whoever started it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Show(View),
    /// Something was said: who, and what. Only the terminal shows it.
    Heard(&'static str, String),
    /// It is over, with the summary, or a word on why there is none.
    Over(Result<String, String>),
}

pub type Tell = Box<dyn Fn(Update) + Send>;

/// The running monitor.
pub struct Monitor {
    stop: Arc<AtomicBool>,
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
                eprintln!("huss: monitor cannot hear the Mac: {why}");
                View::Quiet("Listening to the microphone only".into())
            }
            (Err(why), Ok(_)) => {
                eprintln!("huss: monitor has no microphone: {why}");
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
        std::thread::Builder::new()
            .name("huss-monitor".into())
            .spawn(move || Listener::new(settings, jobs, tell, state).run(ears, &stopped))
            .map_err(|e| e.to_string())?;
        Ok(Monitor { stop })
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

struct Listener {
    brain: Brain,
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
    /// When the answer on show goes away.
    until: Option<Instant>,
    shown: Option<View>,
    /// Why the model did not answer the last time.
    trouble: bool,
}

impl Listener {
    fn new(
        settings: config::Monitor,
        jobs: Sender<Job>,
        tell: Tell,
        state: View,
    ) -> Listener {
        Listener {
            brain: Brain::new(settings),
            jobs,
            tell,
            state,
            lines: Vec::new(),
            said: Vec::new(),
            pending: 0,
            heard: channel(),
            asking: false,
            thoughts: channel(),
            until: None,
            shown: None,
            trouble: false,
        }
    }

    fn run(mut self, mut ears: Ears, stop: &AtomicBool) {
        let start = Instant::now();
        self.rest();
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
            if self.until.is_some_and(|until| Instant::now() >= until) {
                self.rest();
            }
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
        self.brain.recap(&self.lines).or_else(|why| {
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
            Err(why) => eprintln!("huss: monitor: {why}"),
        }
    }

    /// Asks the model about what is new, on a thread of its own.
    fn ask(&mut self) {
        self.asking = true;
        let (brain, said) = (self.brain.clone(), self.said.clone());
        let (lines, back) = (self.lines.clone(), self.thoughts.0.clone());
        for line in &mut self.lines {
            line.fresh = false;
        }
        std::thread::spawn(move || {
            let reply = match brain.live(&lines, &said, None) {
                Ok(Reply::Screen) => {
                    let start = Instant::now();
                    let picture = screen::picture();
                    eprintln!(
                        "huss: monitor looked at the screen in {} ms, {} KB",
                        start.elapsed().as_millis(),
                        picture.as_ref().map_or(0, |p| p.len() / 1024)
                    );
                    if let Err(why) = &picture {
                        eprintln!("huss: monitor cannot see the screen: {why}");
                    }
                    brain.live(&lines, &said, Some(picture))
                }
                reply => reply,
            };
            let _ = back.send(reply);
        });
    }

    fn consider(&mut self, thought: Result<Reply, String>) {
        self.asking = false;
        let failed = thought.is_err();
        match thought {
            Ok(Reply::Answer(text)) => {
                let words = text.split_whitespace().count() as u32;
                self.until = Some(Instant::now() + ANSWER + PER_WORD * words);
                self.said.push(text.clone());
                self.show(View::Answer(text));
            }
            Ok(Reply::Pass | Reply::Screen) => {}
            Err(why) => eprintln!("huss: monitor: no answer from the model: {why}"),
        }
        if std::mem::replace(&mut self.trouble, failed) != failed && self.until.is_none() {
            self.rest();
        }
    }

    /// Goes back to saying only that it listens.
    fn rest(&mut self) {
        self.until = None;
        let state = if self.trouble {
            View::Quiet("Listening · no answer from the model".into())
        } else {
            self.state.clone()
        };
        self.show(state);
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
    lines
        .iter()
        .filter(|line| line.fresh)
        .any(|line| match line.speaker {
            Speaker::Them => words(&line.text).len() >= WORDS,
            Speaker::Me => line.text.ends_with(['?', '？']),
        })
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
            Update::Show(View::Answer(text)) => println!("{at:6.1}  >> {text}"),
            Update::Heard(who, text) => println!("{at:6.1}  {who}: {text}"),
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
    fn a_stalled_stream_is_filled_with_silence() {
        assert_eq!(stalled(SAMPLE_RATE * 10, 10.3), 0);
        assert_eq!(stalled(SAMPLE_RATE * 11, 10.0), 0);
        let fill = stalled(SAMPLE_RATE * 10, 12.0);
        assert_eq!(fill, SAMPLE_RATE * 7 / 4);
    }
}
