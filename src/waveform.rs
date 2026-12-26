//! The moving bars that show the microphone's level: newest on the right, dots when quiet.

use crate::audio::rms_to_height;
use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};
use std::collections::VecDeque;

const BARS: usize = 31;
const BAR_WIDTH: f64 = 2.0;
/// From one bar to the next.
const PITCH: f64 = 4.0;
const MAX_HEIGHT: f64 = 24.0;
/// Bars at each end that fade out.
const FADE: usize = 5;
/// Seconds a bar takes to reach its new height: longer than a tick, so it never stops.
const EASE: f64 = 0.12;

pub const WIDTH: f64 = (BARS - 1) as f64 * PITCH + BAR_WIDTH;

pub struct Waveform {
    pub layer: Retained<CALayer>,
    bars: Vec<Retained<CALayer>>,
    /// Heights from 0 to 1, oldest first.
    heights: VecDeque<f64>,
}

impl Waveform {
    /// Bars centred on `middle`, starting at `left`.
    pub fn new(left: f64, middle: f64) -> Waveform {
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
                let x = left + i as f64 * PITCH + BAR_WIDTH / 2.0;
                bar.setPosition(NSPoint::new(x, middle));
                layer.addSublayer(&bar);
                bar
            })
            .collect();
        let mut waveform = Waveform {
            layer,
            bars,
            heights: VecDeque::new(),
        };
        waveform.clear();
        waveform
    }

    /// Moves the bars so the row is centred on `middle`, starting at `left`.
    pub fn place(&self, left: f64, middle: f64) {
        for (i, bar) in self.bars.iter().enumerate() {
            let x = left + i as f64 * PITCH + BAR_WIDTH / 2.0;
            bar.setPosition(NSPoint::new(x, middle));
        }
    }

    /// Back to a row of dots, at once.
    pub fn clear(&mut self) {
        self.heights = vec![0.0; BARS].into();
        self.draw(0.0);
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

/// Full in the middle, fading over the bars at each end.
fn opacity(bar: usize) -> f32 {
    let from_end = bar.min(BARS - 1 - bar);
    (0.35 + 0.65 * from_end as f32 / FADE as f32).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ends_fade_alike() {
        assert_eq!(opacity(0), opacity(BARS - 1));
        assert!(opacity(0) < opacity(2) && opacity(2) < opacity(FADE));
        assert_eq!(opacity(BARS / 2), 1.0);
    }
}
