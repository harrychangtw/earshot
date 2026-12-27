//! The moving bars that show the microphone's level: newest on the right, dots when quiet.
//! A wider surface gets more bars, so the row always runs from edge to edge.
//! The bars shrink and fade toward the capsule's ends, so the row reads as curving away. In
//! command mode each bar fades from white at its centre to a light blue at its tips.

use crate::audio::rms_to_height;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSColor;
use objc2_core_foundation::CGPoint;
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CAGradientLayer, CALayer, CATransaction};
use std::cell::Cell;
use std::collections::VecDeque;

/// Bars in the dictation capsule.
pub(crate) const BARS: usize = 40;
pub(crate) const BAR_WIDTH: f64 = 2.0;
/// From one bar to the next.
pub(crate) const PITCH: f64 = 4.0;
pub(crate) const MAX_HEIGHT: f64 = 24.0;
/// Bars at each end that shrink and fade out toward the edge.
pub(crate) const FADE: usize = 6;
/// The height factor of the outermost bar: the row curves away at the ends.
pub(crate) const EDGE_SCALE: f64 = 0.35;
/// Room between the outermost bar and the end of the capsule. A full bar sits just inside the
/// capsule's round end, which clips it.
pub const WAVE_PADDING: f64 = 4.0;
/// Seconds a bar takes to reach its new height: longer than a tick, so it never stops.
const EASE: f64 = 0.12;
/// The capsule, around the bars and their padding.
pub const CAPSULE_WIDTH: f64 = WIDTH + 2.0 * WAVE_PADDING;

/// The row of bars, without its padding.
pub const WIDTH: f64 = (BARS - 1) as f64 * PITCH + BAR_WIDTH;

/// Colours from one end of a bar to the other: white in the middle, light blue at the tips in
/// command mode, and plain white in dictation.
const WHITE: (f64, f64, f64, f64) = (1.0, 1.0, 1.0, 1.0);
const COMMAND_TIP: (f64, f64, f64, f64) = (0.62, 0.82, 1.0, 1.0);

fn bar_palette(command: bool) -> [(f64, f64, f64, f64); 3] {
    if command {
        [COMMAND_TIP, WHITE, COMMAND_TIP]
    } else {
        [WHITE; 3]
    }
}

/// The gradient colours for the bars, at their evenly spaced locations: tip, centre, tip.
fn bar_colors(command: bool) -> Retained<NSArray> {
    let colors = bar_palette(command)
        .map(|(r, g, b, a)| NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a).CGColor());
    let objects = colors.each_ref().map(|color| {
        // SAFETY: CGColor is a CoreFoundation object stored in an NSArray as a bridged object.
        unsafe { &*(&**color as *const _ as *const AnyObject) }
    });
    NSArray::from_slice(&objects)
}

/// Makes `heights`, oldest first, `count` long, keeping the newest.
fn fit_heights(heights: &mut VecDeque<f64>, count: usize) {
    heights.drain(..heights.len().saturating_sub(count));
    while heights.len() < count {
        heights.push_front(0.0);
    }
}

/// Where bar `bar` rests, from the left of the capsule: on the waveform's line.
pub fn rest_x(bar: usize) -> f64 {
    WAVE_PADDING + bar as f64 * PITCH + BAR_WIDTH / 2.0
}

/// The width of the capsule that a row of `bars` bars fills.
pub fn capsule_width(bars: usize) -> f64 {
    (bars as f64 - 1.0) * PITCH + BAR_WIDTH + 2.0 * WAVE_PADDING
}

/// How many bars fill a surface `width` wide from edge to edge: never fewer than in dictation, and
/// an even number, so the row has the same middle in every one.
pub fn bars_across(width: f64) -> usize {
    let pairs = (width - capsule_width(BARS)) / (2.0 * PITCH);
    BARS + 2 * pairs.max(0.0).ceil() as usize
}

/// Where each of `bars` bars ends when the waveform collapses: the middle of the row.
pub fn collapse_x(bars: usize) -> f64 {
    capsule_width(bars) / 2.0
}

/// The distance of bar `bar` of `bars` from the nearer edge of a capsule `width` wide, the bars
/// centred in it. Negative when the capsule is too narrow to cover the bar.
pub fn edge_distance(bar: usize, bars: usize, width: f64) -> f64 {
    let x = width / 2.0 + (rest_x(bar) - capsule_width(bars) / 2.0);
    x.min(width - x)
}

/// How opaque bar `bar` of `bars` is in a capsule `width` wide: bars at each end fade over
/// [`FADE`] bars, and bars the capsule no longer covers are gone.
pub fn visible_opacity(bar: usize, bars: usize, width: f64) -> f64 {
    let band = FADE as f64 * PITCH;
    ((edge_distance(bar, bars, width) - rest_x(0)) / band).clamp(0.0, 1.0)
}

/// The factor on the height of bar `bar` of `bars` at the capsule's `width`: full height from [`FADE`] bars
/// in, tapering smoothly to [`EDGE_SCALE`] at the outermost bar.
pub fn edge_taper(bar: usize, bars: usize, width: f64) -> f64 {
    let u = visible_opacity(bar, bars, width);
    let smooth = u * u * (3.0 - 2.0 * u);
    EDGE_SCALE + (1.0 - EDGE_SCALE) * smooth
}

pub struct Waveform {
    pub layer: Retained<CALayer>,
    bars: Vec<Retained<CAGradientLayer>>,
    colors: Retained<NSArray>,
    /// The bars' line, from the top of the capsule.
    middle: f64,
    /// Heights from 0 to 1, oldest first.
    heights: VecDeque<f64>,
    /// The width of the capsule the bars are drawn in.
    span: Cell<f64>,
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
        // The layer holds the full capsule's coordinates; it is moved to stay centred in a
        // narrower capsule.
        layer.setAnchorPoint(CGPoint::new(0.5, 0.5));
        let mut waveform = Waveform {
            layer,
            bars: Vec::new(),
            colors: bar_colors(false),
            middle,
            heights: VecDeque::new(),
            span: Cell::new(CAPSULE_WIDTH),
        };
        waveform.clear(CAPSULE_WIDTH);
        waveform
    }

    /// Back to a row of dots at their places, at once, wherever a collapse left them: as many as
    /// a surface `width` wide has room for.
    pub fn clear(&mut self, width: f64) {
        self.heights.clear();
        self.lay(bars_across(width));
    }

    /// Fills a surface `width` wide with the row as it is: a longer one goes on in dots on the
    /// left, and a shorter one loses its oldest bars.
    pub fn fit(&mut self, width: f64) {
        let count = bars_across(width);
        if count != self.bars.len() {
            self.lay(count);
        }
    }

    /// Lays out `count` bars at their places, with the newest heights there are.
    fn lay(&mut self, count: usize) {
        let whole = capsule_width(count);
        self.span.set(whole);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for bar in self.bars.drain(count.min(self.bars.len())..) {
            bar.removeFromSuperlayer();
        }
        while self.bars.len() < count {
            let bar = self.bar();
            self.layer.addSublayer(&bar);
            self.bars.push(bar);
        }
        // The layer holds the whole row's coordinates; it is moved to stay centred in a
        // narrower capsule.
        self.layer.setBounds(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(whole, 2.0 * self.middle),
        ));
        self.layer
            .setPosition(NSPoint::new(whole / 2.0, self.middle));
        for (i, bar) in self.bars.iter().enumerate() {
            bar.removeAllAnimations();
            bar.setPosition(NSPoint::new(rest_x(i), self.middle));
            bar.setOpacity(visible_opacity(i, count, whole) as f32);
        }
        CATransaction::commit();
        fit_heights(&mut self.heights, count);
        self.draw(0.0);
    }

    /// A new bar in the colours of the others.
    fn bar(&self) -> Retained<CAGradientLayer> {
        let bar = CAGradientLayer::layer();
        // White at the centre, colour at both ends of the bar.
        bar.setStartPoint(CGPoint::new(0.5, 0.0));
        bar.setEndPoint(CGPoint::new(0.5, 1.0));
        // SAFETY: `colors` holds CGColors, which is what the gradient expects.
        unsafe { bar.setColors(Some(&self.colors)) };
        bar.setCornerRadius(BAR_WIDTH / 2.0);
        bar.setMasksToBounds(true);
        bar
    }

    /// The widest capsule that the row, as it is now, fills.
    pub fn reach(&self) -> f64 {
        capsule_width(self.bars.len())
    }

    /// Draws the bars in a capsule `width` wide, at `reveal` times their opacity, their heights
    /// tapering toward the capsule's ends. `live` eases height changes as listening does.
    pub fn frame(&self, width: f64, reveal: f64, live: bool) {
        self.span.set(width);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer
            .setPosition(NSPoint::new(width / 2.0, self.middle));
        for (i, bar) in self.bars.iter().enumerate() {
            bar.setPosition(NSPoint::new(rest_x(i), self.middle));
            bar.setOpacity((visible_opacity(i, self.bars.len(), width) * reveal) as f32);
        }
        CATransaction::commit();
        self.draw(if live { EASE } else { 0.0 });
    }

    /// Falls the bars toward the capsule's centre by `to_centre` (0 to 1), at `alpha` times
    /// their opacity, in a capsule `width` wide, so they slide together into the line. The
    /// heights stay as they were, tapering to the capsule's ends.
    pub fn collapse(&self, width: f64, to_centre: f64, alpha: f64) {
        self.span.set(width);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer
            .setPosition(NSPoint::new(width / 2.0, self.middle));
        let f = to_centre.clamp(0.0, 1.0);
        let centre = collapse_x(self.bars.len());
        for (i, bar) in self.bars.iter().enumerate() {
            let x = rest_x(i) + (centre - rest_x(i)) * f;
            bar.setPosition(NSPoint::new(x, self.middle));
            bar.setOpacity((visible_opacity(i, self.bars.len(), width) * alpha) as f32);
        }
        CATransaction::commit();
        self.draw(0.0);
    }

    /// Moves the bars as they are to be centred on `x`, for a capsule wider than they are.
    pub fn centre_on(&self, x: f64) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setPosition(NSPoint::new(x, self.middle));
        CATransaction::commit();
    }

    /// Makes every bar invisible at once, wherever they are, leaving their places and heights.
    pub fn hide(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for bar in &self.bars {
            bar.setOpacity(0.0);
        }
        CATransaction::commit();
    }

    /// Gives the bars their command-mode tips, or plain white ones for dictation.
    pub fn set_command(&mut self, command: bool) {
        self.colors = bar_colors(command);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for bar in &self.bars {
            // SAFETY: `colors` holds CGColors, which is what the gradient expects.
            unsafe { bar.setColors(Some(&self.colors)) };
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
        let width = self.span.get();
        CATransaction::begin();
        CATransaction::setAnimationDuration(seconds);
        CATransaction::setDisableActions(seconds == 0.0);
        for (i, (bar, height)) in self.bars.iter().zip(&self.heights).enumerate() {
            let taper = edge_taper(i, self.bars.len(), width);
            let height = BAR_WIDTH + taper * height * (MAX_HEIGHT - BAR_WIDTH);
            bar.setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(BAR_WIDTH, height)));
        }
        CATransaction::commit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_bars_are_white_at_the_centre_and_light_blue_at_the_tips() {
        let plain = bar_palette(false);
        assert_eq!(plain, [WHITE; 3]);
        let command = bar_palette(true);
        assert_eq!(command[1], WHITE);
        assert_eq!(command[0], command[2]);
        let (r, g, b, _) = command[0];
        assert!(b > g && g > r && r < 1.0);
    }

    #[test]
    fn a_row_that_changes_its_length_keeps_the_newest_levels() {
        let mut heights = VecDeque::from([0.1, 0.2, 0.3]);
        fit_heights(&mut heights, 5);
        assert_eq!(heights, [0.0, 0.0, 0.1, 0.2, 0.3]);
        fit_heights(&mut heights, 2);
        assert_eq!(heights, [0.2, 0.3]);
    }

    #[test]
    fn a_wider_surface_is_filled_from_edge_to_edge() {
        assert_eq!(capsule_width(BARS), CAPSULE_WIDTH);
        // Dictation, and anything narrower, keeps its bars.
        assert_eq!(bars_across(CAPSULE_WIDTH), BARS);
        assert_eq!(bars_across(96.0), BARS);
        for width in [168.0, 240.0, 321.0, 480.0, 520.0, 900.0] {
            let bars = bars_across(width);
            assert_eq!(bars % 2, 0);
            assert!(capsule_width(bars) >= width);
            assert!(capsule_width(bars - 2) < width);
            // The first bar that shows is as near the edge as in dictation, on both sides alike.
            let first = (0..bars).find(|&bar| visible_opacity(bar, bars, width) > 0.0);
            let first = first.expect("a visible bar");
            assert!(edge_distance(first, bars, width) <= rest_x(1));
            assert_eq!(
                visible_opacity(first, bars, width),
                visible_opacity(bars - 1 - first, bars, width)
            );
            assert_eq!(visible_opacity(bars / 2, bars, width), 1.0);
            assert_eq!(edge_taper(bars / 2, bars, width), 1.0);
        }
    }

    #[test]
    fn the_ends_fade_alike() {
        assert_eq!(
            visible_opacity(0, BARS, CAPSULE_WIDTH),
            visible_opacity(BARS - 1, BARS, CAPSULE_WIDTH)
        );
        assert_eq!(visible_opacity(0, BARS, CAPSULE_WIDTH), 0.0);
        let low = visible_opacity(FADE - 1, BARS, CAPSULE_WIDTH);
        assert!(visible_opacity(0, BARS, CAPSULE_WIDTH) < low);
        assert!(low < visible_opacity(FADE, BARS, CAPSULE_WIDTH));
        assert_eq!(visible_opacity(FADE, BARS, CAPSULE_WIDTH), 1.0);
        assert_eq!(visible_opacity(BARS / 2, BARS, CAPSULE_WIDTH), 1.0);
        // The last bar ends inside the capsule, and one more bar would not.
        let last = BARS - 1;
        let right_edge = |x: usize| rest_x(x) + BAR_WIDTH / 2.0 - WAVE_PADDING;
        assert!(right_edge(last) <= WIDTH);
        assert!(right_edge(last + 1) > WIDTH);
    }

    #[test]
    fn the_ends_taper_like_a_row_curving_away() {
        // Full height from the sixth bar in, smaller toward each end, the same on both sides.
        for bar in FADE..BARS - FADE {
            assert_eq!(edge_taper(bar, BARS, CAPSULE_WIDTH), 1.0);
        }
        assert!((edge_taper(0, BARS, CAPSULE_WIDTH) - EDGE_SCALE).abs() < 1e-9);
        assert_eq!(
            edge_taper(0, BARS, CAPSULE_WIDTH),
            edge_taper(BARS - 1, BARS, CAPSULE_WIDTH)
        );
        assert!(edge_taper(0, BARS, CAPSULE_WIDTH) < edge_taper(2, BARS, CAPSULE_WIDTH));
        assert!(edge_taper(2, BARS, CAPSULE_WIDTH) < edge_taper(4, BARS, CAPSULE_WIDTH));
        assert!(edge_taper(4, BARS, CAPSULE_WIDTH) < edge_taper(FADE, BARS, CAPSULE_WIDTH));
        assert!(edge_taper(FADE, BARS, CAPSULE_WIDTH) <= 1.0);
    }

    #[test]
    fn a_narrower_capsule_tapers_and_fades_the_bars_around_its_own_ends() {
        // At the processing width the outer bars are gone and the bars near the edge shrink.
        let width = 96.0;
        assert_eq!(visible_opacity(0, BARS, width), 0.0);
        assert_eq!(visible_opacity(BARS - 1, BARS, width), 0.0);
        assert_eq!(visible_opacity(BARS / 2, BARS, width), 1.0);
        let near = (0..BARS)
            .filter(|&bar| {
                let o = visible_opacity(bar, BARS, width);
                o > 0.0 && o < 1.0
            })
            .collect::<Vec<_>>();
        assert!(!near.is_empty());
        for &bar in &near {
            let t = edge_taper(bar, BARS, width);
            assert!((EDGE_SCALE..1.001).contains(&t));
        }
        // Both ends look the same.
        for bar in 0..BARS / 2 {
            assert_eq!(
                visible_opacity(bar, BARS, width),
                visible_opacity(BARS - 1 - bar, BARS, width)
            );
            assert_eq!(
                edge_taper(bar, BARS, width),
                edge_taper(BARS - 1 - bar, BARS, width)
            );
        }
    }

    #[test]
    fn the_bars_collapse_into_the_capsules_centre_and_return_to_their_places() {
        assert_eq!(collapse_x(BARS), CAPSULE_WIDTH / 2.0);
        // What `new` gives each bar, and `clear` gives it back: its place and its fade.
        let rest = |bar: usize| (rest_x(bar), visible_opacity(bar, BARS, CAPSULE_WIDTH));
        for bar in [0, BARS / 2, BARS - 1] {
            let (x, fade) = rest(bar);
            assert_eq!(x, WAVE_PADDING + bar as f64 * PITCH + BAR_WIDTH / 2.0);
            assert_eq!(fade, visible_opacity(bar, BARS, CAPSULE_WIDTH));
            assert_ne!((x, fade), (collapse_x(BARS), 0.0));
        }
        assert_ne!(rest(0), rest(BARS - 1));
    }
}
