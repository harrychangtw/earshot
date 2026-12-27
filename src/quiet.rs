//! When a reply card closes by itself: after 15 seconds in which the user leaves it alone. The
//! pointer resting on the card holds it up for as long as it stays there; once it leaves, or when
//! the user scrolls the card or answers aloud, the time starts over. That the card is drawn again
//! does not: a talk key touched while typing, a question on top of it and the end of another
//! command all do that. Pure state, no macOS calls.

use std::time::{Duration, Instant};

/// How long a reply card stays up when it is left alone.
const TIME: Duration = Duration::from_secs(15);
/// A microphone open for less than this was a key touched while typing, not an answer.
const TAP: Duration = Duration::from_millis(300);

/// Where the user's attention can be seen at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// The pointer's place on the screen, and whether that is on the card.
    pub pointer: (f64, f64),
    pub on_card: bool,
    /// How far the card is scrolled.
    pub scroll: f64,
}

/// The time one reply has left.
pub struct Quiet {
    text: String,
    /// The time left when it last began to run.
    left: Duration,
    /// Since when it runs; `None` while something covers the card.
    since: Option<Instant>,
    /// Since when the microphone is open for an answer.
    listening: Option<Instant>,
    last: Option<Look>,
    /// The pointer was on the card the last time it was looked at, however it got there.
    hovering: bool,
}

impl Quiet {
    pub fn new(text: &str) -> Quiet {
        Quiet {
            text: text.to_owned(),
            left: TIME,
            since: None,
            listening: None,
            last: None,
            hovering: false,
        }
    }

    /// Whether this is the time of the reply `text`.
    pub fn is_for(&self, text: &str) -> bool {
        self.text == text
    }

    /// The card is on show, with the microphone open for an answer or not.
    pub fn show(&mut self, listening: bool, now: Instant) {
        if listening {
            self.listening.get_or_insert(now);
            self.forget_look();
        } else if let Some(opened) = self.listening.take()
            && now.saturating_duration_since(opened) >= TAP
        {
            self.start_over(now);
        }
        self.since.get_or_insert(now);
    }

    /// Something else is on top of the card: its time stands still.
    pub fn cover(&mut self, now: Instant) {
        self.left = self.left(now);
        self.since = None;
        self.listening = None;
        self.forget_look();
    }

    /// Takes in what the user is doing now. Returns whether the card's time is up.
    pub fn look(&mut self, look: Look, now: Instant) -> bool {
        if self.listening.is_some() || self.since.is_none() {
            return false;
        }
        let scrolled = self.last.is_some_and(|last| last.scroll != look.scroll);
        self.last = Some(look);
        let was_hovering = self.hovering;
        self.hovering = look.on_card;
        if look.on_card {
            // Resting on the card holds it up, even if it lay there when the card came up.
            self.start_over(now);
            return false;
        }
        if was_hovering || scrolled {
            // Leaving the card or scrolling starts the full time over.
            self.start_over(now);
        }
        self.left(now).is_zero()
    }

    fn left(&self, now: Instant) -> Duration {
        let ran = self
            .since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        self.left.saturating_sub(ran)
    }

    fn start_over(&mut self, now: Instant) {
        self.left = TIME;
        self.since = Some(now);
    }

    fn forget_look(&mut self) {
        self.last = None;
        self.hovering = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AWAY: Look = Look {
        pointer: (0.0, 0.0),
        on_card: false,
        scroll: 0.0,
    };

    fn on_card(x: f64) -> Look {
        Look {
            pointer: (x, 0.0),
            on_card: true,
            scroll: 0.0,
        }
    }

    /// A reply that has just come up, and the moment `seconds` after that.
    fn shown() -> (Quiet, impl Fn(f64) -> Instant) {
        let start = Instant::now();
        let mut quiet = Quiet::new("Done.");
        quiet.show(false, start);
        (quiet, move |seconds| {
            start + Duration::from_secs_f64(seconds)
        })
    }

    #[test]
    fn a_card_left_alone_closes_after_its_time() {
        let (mut quiet, at) = shown();
        assert!(!quiet.look(AWAY, at(0.0)));
        assert!(!quiet.look(AWAY, at(14.9)));
        assert!(quiet.look(AWAY, at(15.0)));
    }

    #[test]
    fn drawing_the_card_again_does_not_keep_it_up() {
        let (mut quiet, at) = shown();
        // Another command ends below it.
        quiet.show(false, at(5.0));
        // Right Shift for a capital opens the microphone for a moment.
        for second in [7.0, 10.0, 12.0, 14.0] {
            quiet.show(true, at(second));
            quiet.show(false, at(second + 0.07));
        }
        assert!(!quiet.look(AWAY, at(14.9)));
        assert!(quiet.look(AWAY, at(15.0)));
    }

    #[test]
    fn a_question_on_top_only_holds_the_time() {
        let (mut quiet, at) = shown();
        quiet.cover(at(10.0));
        // Its phases show it several times.
        quiet.cover(at(40.0));
        assert!(!quiet.look(AWAY, at(60.0)));
        quiet.show(false, at(60.0));
        assert!(!quiet.look(AWAY, at(64.9)));
        assert!(quiet.look(AWAY, at(65.0)));
    }

    #[test]
    fn an_answer_starts_the_time_over() {
        let (mut quiet, at) = shown();
        quiet.show(true, at(10.0));
        // It does not close while the microphone is open for an answer.
        assert!(!quiet.look(AWAY, at(30.0)));
        quiet.show(false, at(30.0));
        assert!(!quiet.look(AWAY, at(44.9)));
        assert!(quiet.look(AWAY, at(45.0)));
    }

    #[test]
    fn a_reply_shown_while_answering_times_from_the_answer() {
        let start = Instant::now();
        let at = |seconds: f64| start + Duration::from_secs_f64(seconds);
        let mut quiet = Quiet::new("Done.");
        quiet.show(true, at(0.0));
        assert!(!quiet.look(AWAY, at(60.0)));
        quiet.show(false, at(60.0));
        assert!(!quiet.look(AWAY, at(74.9)));
        assert!(quiet.look(AWAY, at(75.0)));
    }

    #[test]
    fn a_pointer_on_the_card_keeps_it_up() {
        let (mut quiet, at) = shown();
        assert!(!quiet.look(AWAY, at(1.0)));
        assert!(!quiet.look(on_card(5.0), at(10.0)));
        // It rests there past the time.
        assert!(!quiet.look(on_card(5.0), at(90.0)));
        assert!(!quiet.look(AWAY, at(90.2)));
        assert!(!quiet.look(AWAY, at(105.1)));
        assert!(quiet.look(AWAY, at(105.2)));
    }

    #[test]
    fn a_pointer_resting_on_the_card_holds_it_and_leaving_starts_the_time_over() {
        let (mut quiet, at) = shown();
        // The card opens under the pointer.
        let before = Look {
            on_card: false,
            ..on_card(5.0)
        };
        assert!(!quiet.look(before, at(0.0)));
        assert!(!quiet.look(on_card(5.0), at(0.1)));
        assert!(!quiet.look(on_card(5.0), at(15.0)));
        assert!(!quiet.look(on_card(5.0), at(100.0)));
        // It leaves: the full time starts again.
        assert!(!quiet.look(AWAY, at(100.0)));
        assert!(!quiet.look(AWAY, at(114.9)));
        assert!(quiet.look(AWAY, at(115.0)));
    }

    #[test]
    fn scrolling_the_card_starts_the_time_over() {
        let (mut quiet, at) = shown();
        assert!(!quiet.look(AWAY, at(1.0)));
        let scrolled = Look {
            scroll: 12.0,
            ..AWAY
        };
        assert!(!quiet.look(scrolled, at(10.0)));
        assert!(!quiet.look(scrolled, at(24.9)));
        assert!(quiet.look(scrolled, at(25.0)));
    }
}
