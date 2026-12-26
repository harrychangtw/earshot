//! The moving bars that show the microphone's level: newest on the right, dots when quiet.

use crate::audio::rms_to_height;
use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{
    CALayer, CAMediaTimingFunction, CATransaction, kCAMediaTimingFunctionEaseIn,
};
use std::collections::VecDeque;

pub(crate) const BARS: usize = 40;
pub(crate) const BAR_WIDTH: f64 = 2.0;
/// From one bar to the next.
pub(crate) const PITCH: f64 = 4.0;
pub(crate) const MAX_HEIGHT: f64 = 24.0;
/// Bars at each end that fade out to nothing.
const FADE: usize = 6;
/// Room between the outermost bar and the end of the capsule. A full bar sits just inside the
/// capsule's round end, which clips it.
pub const WAVE_PADDING: f64 = 4.0;
/// Seconds a bar takes to reach its new height: longer than a tick, so it never stops.
const EASE: f64 = 0.12;
/// The capsule, around the bars and their padding.
pub const CAPSULE_WIDTH: f64 = WIDTH + 2.0 * WAVE_PADDING;
/// Layer animations a finished dictation leaves on a bar.
const MOVED: &str = "position";
const FADED: &str = "opacity";

/// The row of bars, without its padding.
pub const WIDTH: f64 = (BARS - 1) as f64 * PITCH + BAR_WIDTH;

/// Where bar `bar` rests, from the left of the capsule: on the waveform's line.
pub fn rest_x(bar: usize) -> f64 {
    WAVE_PADDING + bar as f64 * PITCH + BAR_WIDTH / 2.0
}

/// Where every bar ends when the waveform collapses: the capsule's centre.
pub fn collapse_x() -> f64 {
    CAPSULE_WIDTH / 2.0
}

pub struct Waveform {
    pub layer: Retained<CALayer>,
    bars: Vec<Retained<CALayer>>,
    /// The bars' line, from the top of the capsule.
    middle: f64,
    /// Heights from 0 to 1, oldest first.
    heights: VecDeque<f64>,
}

impl Waveform {
    /// Bars centred on `middle`, spanning the capsule's width.
    pub fn new(middle: f64) -> Waveform {
        let layer = CALayer::new();
        let white = NSColor::whiteColor().CGColor();
        layer.setShadowColor(Some(&white));
        layer.setShadowOffset(NSSize::ZERO);
        layer.setShadowRadius(3.0);
        layer.setShadowOpacity(0.45);
        let bars = (0..BARS)
            .map(|i| {
                let bar = CALayer::new();
                bar.setBackgroundColor(Some(&white));
                bar.setCornerRadius(BAR_WIDTH / 2.0);
                bar.setOpacity(opacity(i));
                bar.setPosition(NSPoint::new(rest_x(i), middle));
                layer.addSublayer(&bar);
                bar
            })
            .collect();
        let mut waveform = Waveform {
            layer,
            bars,
            middle,
            heights: VecDeque::new(),
        };
        waveform.clear();
        waveform
    }

    /// Back to a row of dots at their places, at once, wherever a collapse left them.
    pub fn clear(&mut self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for (i, bar) in self.bars.iter().enumerate() {
            bar.removeAnimationForKey(&NSString::from_str(MOVED));
            bar.removeAnimationForKey(&NSString::from_str(FADED));
            bar.setPosition(NSPoint::new(rest_x(i), self.middle));
            bar.setOpacity(opacity(i));
        }
        CATransaction::commit();
        self.heights = vec![0.0; BARS].into();
        self.draw(0.0);
    }

    /// Moves every bar to the capsule's centre and fades it out over `seconds`, easing in.
    pub fn collapse(&self, seconds: f64) {
        CATransaction::begin();
        CATransaction::setAnimationDuration(seconds);
        // SAFETY: AppKit's own constant.
        let ease_in =
            unsafe { CAMediaTimingFunction::functionWithName(kCAMediaTimingFunctionEaseIn) };
        CATransaction::setAnimationTimingFunction(Some(&ease_in));
        for bar in &self.bars {
            bar.setPosition(NSPoint::new(collapse_x(), self.middle));
            bar.setOpacity(0.0);
        }
        CATransaction::commit();
    }

    /// Moves everything one bar to the left and adds the level `rms`.
    pub fn push(&mut self, rms: f32) {
        self.heights.pop_front();
        self.heights.push_back(rms_to_height(rms));
        self.draw(EASE);
    }

    fn draw(&self, seconds: f64) {
        CATransaction::begin();
        CATransaction::setAnimationDuration(seconds);
        CATransaction::setDisableActions(seconds == 0.0);
        for (bar, height) in self.bars.iter().zip(&self.heights) {
            let height = BAR_WIDTH + height * (MAX_HEIGHT - BAR_WIDTH);
            bar.setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(BAR_WIDTH, height)));
        }
        CATransaction::commit();
    }
}

/// Full in the middle, fading out to nothing over the bars at each end.
fn opacity(bar: usize) -> f32 {
    let from_end = bar.min(BARS - 1 - bar);
    (from_end as f32 / FADE as f32).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ends_fade_alike() {
        assert_eq!(opacity(0), opacity(BARS - 1));
        assert_eq!(opacity(0), 0.0);
        assert!(opacity(0) < opacity(FADE - 1) && opacity(FADE - 1) < opacity(FADE));
        assert_eq!(opacity(FADE), 1.0);
        assert_eq!(opacity(BARS / 2), 1.0);
        // The last bar ends inside the capsule, and one more bar would not.
        let last = BARS - 1;
        let right_edge = |x: usize| rest_x(x) + BAR_WIDTH / 2.0 - WAVE_PADDING;
        assert!(right_edge(last) <= WIDTH);
        assert!(right_edge(last + 1) > WIDTH);
    }

    #[test]
    fn the_bars_collapse_into_the_capsules_centre_and_return_to_their_places() {
        assert_eq!(collapse_x(), CAPSULE_WIDTH / 2.0);
        // What `new` gives each bar, and `clear` gives it back: its place and its fade.
        let rest = |bar: usize| (rest_x(bar), opacity(bar));
        for bar in [0, BARS / 2, BARS - 1] {
            let (x, fade) = rest(bar);
            assert_eq!(x, WAVE_PADDING + bar as f64 * PITCH + BAR_WIDTH / 2.0);
            assert_eq!(fade, opacity(bar));
            assert_ne!((x, fade), (collapse_x(), 0.0));
        }
        assert_ne!(rest(0), rest(BARS - 1));
    }
}
