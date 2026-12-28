//! Cuts a running stream of sound into utterances: a stretch of speech with the pause after it, or
//! the first part of one that goes on for long. Pure state, no macOS calls.

use crate::audio::{SAMPLE_RATE, rms};
use std::collections::VecDeque;

/// 30 ms, the frame the speech check looks at.
const FRAME: usize = SAMPLE_RATE * 30 / 1000;
/// How many frames in a row have to be loud for speech to begin: 90 ms.
const ONSET: usize = 3;
/// The pause that ends an utterance: 690 ms. Shorter and a question is cut at every breath.
const PAUSE: usize = 23;
/// Kept from before the first loud frame, so soft first sounds are not lost: 300 ms.
const LEAD: usize = 10;
/// Of the pause, how much stays with the utterance: 210 ms.
const TAIL: usize = 7;
/// Loud frames an utterance needs: 240 ms. A click or a key press is shorter.
const VOICED: usize = 8;
/// The longest utterance: 15 s. Speech that goes on is cut at its softest moment in the last
/// `SEEK` frames, so that what is said is understood while it is still being said.
const LONGEST: usize = 500;
const SEEK: usize = 66;
/// The levels the room's floor is taken from: the last 9 s.
const HISTORY: usize = 300;
/// Speech stands this far above the floor, within these bounds (RMS).
const ABOVE_FLOOR: f32 = 2.5;
const SOFTEST: f32 = 0.0025;
const LOUDEST: f32 = 0.02;

/// A stretch of speech, and where in the stream it began and ended, in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Utterance {
    pub start: f64,
    pub end: f64,
    pub samples: Vec<f32>,
}

#[derive(Default)]
pub struct Segmenter {
    /// Sound that does not fill a frame yet.
    rest: Vec<f32>,
    /// The frames of the utterance under way, or the last few before one.
    held: VecDeque<(Vec<f32>, f32)>,
    levels: VecDeque<f32>,
    speaking: bool,
    /// Loud frames in a row now, quiet ones in a row now, and loud ones in this utterance.
    loud: usize,
    quiet: usize,
    voiced: usize,
    /// Frames taken in so far.
    clock: usize,
}

impl Segmenter {
    /// Takes in the next sound of the stream, and returns the utterances that it completes.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Utterance> {
        self.rest.extend_from_slice(samples);
        let mut out = Vec::new();
        let whole = self.rest.len() / FRAME * FRAME;
        let ready: Vec<f32> = self.rest.drain(..whole).collect();
        for frame in ready.chunks_exact(FRAME) {
            out.extend(self.frame(frame));
        }
        out
    }

    /// The stream is over: returns the utterance under way, if there is one.
    pub fn finish(&mut self) -> Option<Utterance> {
        self.rest.clear();
        let last = self.speaking.then(|| self.cut(self.held.len()));
        self.reset();
        last.flatten()
    }

    /// Whether someone is speaking now.
    #[cfg(test)]
    pub fn speaking(&self) -> bool {
        self.speaking
    }

    fn reset(&mut self) {
        self.held.clear();
        self.speaking = false;
        self.loud = 0;
        self.quiet = 0;
        self.voiced = 0;
    }

    /// How loud a frame has to be to count as speech, going by the floor of the last while.
    fn threshold(&self) -> f32 {
        let mut sorted: Vec<f32> = self.levels.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        let floor = sorted.get(sorted.len() / 10).copied().unwrap_or(0.0);
        (floor * ABOVE_FLOOR).clamp(SOFTEST, LOUDEST)
    }

    fn frame(&mut self, frame: &[f32]) -> Option<Utterance> {
        let level = rms(frame);
        self.clock += 1;
        self.levels.push_back(level);
        if self.levels.len() > HISTORY {
            self.levels.pop_front();
        }
        self.held.push_back((frame.to_vec(), level));
        if level > self.threshold() {
            self.loud += 1;
            self.quiet = 0;
            self.voiced += 1;
        } else {
            self.loud = 0;
            self.quiet += 1;
        }
        if !self.speaking {
            if self.loud >= ONSET {
                self.speaking = true;
                self.voiced = self.loud;
            } else {
                while self.held.len() > LEAD {
                    self.held.pop_front();
                }
            }
            return None;
        }
        if self.quiet >= PAUSE {
            let done = self.cut(self.held.len() - (PAUSE - TAIL));
            self.reset();
            return done;
        }
        if self.held.len() >= LONGEST {
            let from = self.held.len() - SEEK;
            let softest = (from..self.held.len())
                .min_by(|&a, &b| self.held[a].1.total_cmp(&self.held[b].1))
                .unwrap_or(from);
            let done = self.cut(softest + 1);
            // The rest is the beginning of the next one, which goes on.
            self.voiced = self.held.len();
            return done;
        }
        None
    }

    /// Takes the first `count` held frames as an utterance, unless too little of it was loud.
    fn cut(&mut self, count: usize) -> Option<Utterance> {
        let first = self.clock - self.held.len();
        let samples: Vec<f32> = self.held.drain(..count).flat_map(|(f, _)| f).collect();
        let seconds = |frames: usize| (frames * FRAME) as f64 / SAMPLE_RATE as f64;
        (self.voiced >= VOICED).then(|| Utterance {
            start: seconds(first),
            end: seconds(first + count),
            samples,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f64, level: f32) -> Vec<f32> {
        (0..(seconds * SAMPLE_RATE as f64) as usize)
            .map(|i| if i % 2 == 0 { level } else { -level })
            .collect()
    }

    /// Feeds `sound` in pieces of odd sizes, as audio callbacks do.
    fn feed(s: &mut Segmenter, sound: &[f32]) -> Vec<Utterance> {
        sound.chunks(701).flat_map(|c| s.push(c)).collect()
    }

    #[test]
    fn a_pause_ends_an_utterance_and_keeps_its_first_sounds() {
        let mut s = Segmenter::default();
        let sound = [tone(2.0, 0.0), tone(1.5, 0.1), tone(1.0, 0.0)].concat();
        let got = feed(&mut s, &sound);
        assert_eq!(got.len(), 1);
        assert!((1.6..2.0).contains(&got[0].start), "{}", got[0].start);
        assert!((3.5..3.9).contains(&got[0].end), "{}", got[0].end);
        assert!(!s.speaking());
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn a_breath_does_not_split_a_sentence() {
        let mut s = Segmenter::default();
        let sound = [
            tone(1.0, 0.0),
            tone(1.0, 0.1),
            tone(0.4, 0.0),
            tone(1.0, 0.1),
            tone(1.0, 0.0),
        ]
        .concat();
        assert_eq!(feed(&mut s, &sound).len(), 1);
    }

    #[test]
    fn silence_clicks_and_a_steady_hum_are_not_speech() {
        let mut s = Segmenter::default();
        assert!(feed(&mut s, &tone(3.0, 0.0)).is_empty());
        let click = [tone(0.1, 0.3), tone(1.0, 0.0)].concat();
        assert!(feed(&mut s, &click).is_empty());
        let mut hum = Segmenter::default();
        assert!(feed(&mut hum, &tone(8.0, 0.004)).len() <= 1);
        assert!(feed(&mut hum, &tone(20.0, 0.004)).is_empty());
    }

    #[test]
    fn long_speech_is_cut_at_its_softest_moment_and_nothing_is_lost() {
        let mut s = Segmenter::default();
        let sound = [
            tone(1.0, 0.0),
            tone(13.5, 0.1),
            tone(0.09, 0.03),
            tone(6.0, 0.1),
            tone(1.0, 0.0),
        ]
        .concat();
        let got = feed(&mut s, &sound);
        assert_eq!(got.len(), 2);
        assert!((14.4..14.7).contains(&got[0].end), "{}", got[0].end);
        assert_eq!(got[0].end, got[1].start);
    }

    #[test]
    fn stopping_in_the_middle_of_a_word_keeps_it() {
        let mut s = Segmenter::default();
        assert!(feed(&mut s, &[tone(1.0, 0.0), tone(1.0, 0.1)].concat()).is_empty());
        assert!(s.speaking());
        assert!(s.finish().is_some());
        assert_eq!(s.finish(), None);
    }
}
