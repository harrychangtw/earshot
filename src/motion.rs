//! The pill's motion across one dictation: the unfold when listening starts, the contraction
//! and the dash that glides out and back while transcribing, and the dash narrowing into the
//! dot that ends it. Every curve here is a pure function of elapsed seconds, so the overlay can
//! redraw from the clock at any moment and tests can read the choreography without a window.

use crate::overlay::HEIGHT;
use crate::waveform::CAPSULE_WIDTH;
use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};
use std::f64::consts::PI;

/// Capsule width while listening, the full waveform around its bars.
pub const FULL: f64 = CAPSULE_WIDTH;
/// Capsule width while transcribing.
pub const PROCESSING: f64 = 96.0;
/// The circle the capsule closes into when a dictation has landed.
pub const BLOB: f64 = 40.0;
/// Width of the circle as it finishes fading.
const GONE: f64 = 30.0;

/// The unfold from the circle to the full capsule.
pub const ENTER: f64 = 0.18;
/// The change from one text or card to the next.
pub const MORPH: f64 = 0.26;
/// The old content fades out, and the new one fades in after a short wait.
const LEAVE: f64 = 0.12;
const ARRIVE_AFTER: f64 = 0.06;
/// The contraction to the processing width.
pub const SHRINK: f64 = 0.16;
/// The bars slide together into the dash at the centre.
pub const MERGE: f64 = 0.10;
/// One glide of the dash: centre to one side and back to the centre.
pub const GLIDE: f64 = 0.35;
/// The shortest time the processing look stays up after the key is released: the merge and
/// one whole glide, so the gesture always finishes before the exit.
pub const FLOOR: f64 = MERGE + GLIDE;
/// The dash glides back to the centre and narrows into the dot as the capsule closes.
pub const GATHER: f64 = 0.16;
/// The dot rests, breathing once inside the circle.
pub const BLOB_HOLD: f64 = 0.08;
/// The circle and dot fade and shrink away.
pub const VANISH: f64 = 0.16;
/// The whole exit, from the dash returning to the pill gone.
pub const EXIT: f64 = GATHER + BLOB_HOLD + VANISH;

/// The dash's size while processing: a short thin horizontal line.
pub const LINE_WIDTH: f64 = 12.0;
pub const LINE_HEIGHT: f64 = 3.0;
/// The dot the dash narrows into.
pub const DOT_SIZE: f64 = 5.0;
/// Room between the dash's centre and the capsule's ends at the turn of a glide.
const LINE_MARGIN: f64 = 16.0;
/// How small the dash is when it first appears at the centre.
const LINE_FROM: f64 = 0.35;
/// How much the dot's breath swells during the hold.
const DOT_BREATH: f64 = 0.08;

fn clamp01(t: f64) -> f64 {
    t.clamp(0.0, 1.0)
}

/// Slow start, fast finish.
pub fn ease_in(t: f64) -> f64 {
    let t = clamp01(t);
    t * t * t
}

/// Fast start, slow finish.
pub fn ease_out(t: f64) -> f64 {
    let t = clamp01(t);
    1.0 - (1.0 - t).powi(3)
}

/// Slow, quick, slow.
pub fn ease_in_out(t: f64) -> f64 {
    let t = clamp01(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

/// Capsule width, `seconds` after listening starts, opening from `from` to the full capsule.
pub fn enter_width_from(seconds: f64, from: f64) -> f64 {
    lerp(from, FULL, ease_out(seconds / ENTER))
}

/// Capsule height, `seconds` after listening starts, from a card `from` tall down to the pill.
pub fn enter_height_from(seconds: f64, from: f64) -> f64 {
    lerp(from, HEIGHT, ease_out(seconds / ENTER))
}

/// A side of the capsule, `seconds` into its change from `from` to `to`: off at once, then
/// settling gently.
pub fn morph(seconds: f64, from: f64, to: f64) -> f64 {
    let t = clamp01(seconds / MORPH);
    lerp(from, to, 1.0 - (1.0 - t).powi(4))
}

/// How visible the content being replaced is.
pub fn leaving_alpha(seconds: f64) -> f64 {
    1.0 - ease_out(seconds / LEAVE)
}

/// How visible the new content is: fully, by the time the capsule has its size.
pub fn arriving_alpha(seconds: f64) -> f64 {
    let t = clamp01((seconds - ARRIVE_AFTER) / (MORPH - ARRIVE_AFTER));
    t * t * (3.0 - 2.0 * t)
}

/// How visible the bars are during the unfold: they fade in as the capsule opens.
pub fn enter_reveal(seconds: f64) -> f64 {
    ease_out(seconds / ENTER)
}

/// Capsule width, `seconds` after the key is released, starting from `from`.
pub fn processing_width(seconds: f64, from: f64) -> f64 {
    lerp(from, PROCESSING, ease_in_out(seconds / SHRINK))
}

/// How far the bars have slid together into the dash, `seconds` after the key is released.
pub fn merge(seconds: f64) -> f64 {
    ease_in_out(seconds / MERGE)
}

/// How visible the bars are while they slide together: gone as the dash takes over.
pub fn merge_alpha(seconds: f64) -> f64 {
    1.0 - ease_in(seconds / MERGE)
}

/// The dash's scale as it appears out of the gathering bars.
pub fn line_in(seconds: f64) -> f64 {
    lerp(LINE_FROM, 1.0, ease_out(seconds / MERGE))
}

/// The dash's opacity as it appears.
pub fn line_in_alpha(seconds: f64) -> f64 {
    ease_out(seconds / MERGE)
}

/// Where the dash is, `seconds` after the key is released, in a capsule `width` wide: at the
/// centre until the bars have merged, then one smooth glide to one side and back to the centre,
/// repeating to the other side if the text is still on its way.
pub fn line_x(seconds: f64, width: f64) -> f64 {
    let centre = width / 2.0;
    if seconds < MERGE {
        return centre;
    }
    let amplitude = (centre - LINE_MARGIN).max(0.0);
    centre + amplitude * (PI * (seconds - MERGE) / GLIDE).sin()
}

/// How long after the key was released the exit may start, `since_release` seconds on.
pub fn floor_wait(since_release: f64) -> f64 {
    (FLOOR - since_release).max(0.0)
}

/// Capsule width, `seconds` into the exit from a capsule `from` wide: it gathers into the blob
/// and fades away.
pub fn exit_width_from(seconds: f64, from: f64) -> f64 {
    let t = seconds.clamp(0.0, EXIT);
    let hold = GATHER + BLOB_HOLD;
    if t < GATHER {
        lerp(from, BLOB, ease_in_out(t / GATHER))
    } else if t < hold {
        BLOB
    } else {
        lerp(BLOB, GONE, ease_in((t - hold) / VANISH))
    }
}

/// Capsule height, `seconds` into the exit from a capsule `from` tall: a card is down to the pill
/// by the time it is a circle.
pub fn exit_height_from(seconds: f64, from: f64) -> f64 {
    lerp(from, HEIGHT, ease_in_out(seconds / GATHER))
}

/// How far the dash has returned to the capsule's centre, `seconds` into the exit: 0 to 1.
pub fn return_home(seconds: f64) -> f64 {
    ease_in_out(seconds / GATHER)
}

/// How far the dash has narrowed into the dot, `seconds` into the exit: its width goes from
/// the dash's to the dot's, and its height from the dash's to the dot's, so it becomes the
/// round dot rather than crossing over to it.
pub fn narrow(seconds: f64) -> f64 {
    ease_in_out(seconds / GATHER)
}

/// The dash's width, `seconds` into the exit: from the line's width down to the dot's.
pub fn line_width(seconds: f64) -> f64 {
    lerp(LINE_WIDTH, DOT_SIZE, narrow(seconds))
}

/// The dash's height, `seconds` into the exit: from the line's height up to the dot's.
pub fn line_height(seconds: f64) -> f64 {
    lerp(LINE_HEIGHT, DOT_SIZE, narrow(seconds))
}

/// The dot's scale, `seconds` into the exit: it breathes once in the blob, then shrinks away.
pub fn dot_scale(seconds: f64) -> f64 {
    let t = seconds.clamp(0.0, EXIT);
    let hold = GATHER + BLOB_HOLD;
    if t < GATHER {
        1.0
    } else if t < hold {
        1.0 + DOT_BREATH * (PI * (t - GATHER) / BLOB_HOLD).sin()
    } else {
        lerp(1.0, 0.55, ease_in((t - hold) / VANISH))
    }
}

/// The capsule's opacity, `seconds` into the exit: held through the blob, then faded away.
pub fn exit_alpha(seconds: f64) -> f64 {
    let t = seconds.clamp(0.0, EXIT);
    let hold = GATHER + BLOB_HOLD;
    if t < hold {
        1.0
    } else {
        1.0 - ease_in((t - hold) / VANISH)
    }
}

/// The dash's opacity during the exit. A command's label has no dash on screen yet, so the dash
/// fades in as it narrows into the dot instead of popping up at full size.
pub fn exit_line_alpha(seconds: f64, from_label: bool) -> f64 {
    if from_label {
        exit_alpha(seconds) * ease_out(seconds / GATHER)
    } else {
        exit_alpha(seconds)
    }
}

/// The short glowing dash that glides across the capsule while transcribing and narrows into
/// the dot at the end.
pub struct Line {
    pub layer: Retained<CALayer>,
}

impl Line {
    pub fn new() -> Line {
        let layer = CALayer::new();
        let white = NSColor::whiteColor().CGColor();
        layer.setBackgroundColor(Some(&white));
        layer.setCornerRadius(LINE_HEIGHT / 2.0);
        layer.setBounds(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(LINE_WIDTH, LINE_HEIGHT),
        ));
        layer.setShadowColor(Some(&white));
        layer.setShadowOffset(CGSize::ZERO);
        layer.setShadowRadius(4.0);
        layer.setShadowOpacity(0.55);
        layer.setOpacity(0.0);
        layer.setHidden(true);
        Line { layer }
    }

    /// Centres the line on `(x, y)`, `width` wide and `height` tall, with round ends, at `alpha`.
    pub fn place(&self, x: f64, y: f64, width: f64, height: f64, alpha: f64) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setHidden(alpha <= 0.0);
        self.layer
            .setBounds(NSRect::new(NSPoint::ZERO, NSSize::new(width, height)));
        self.layer.setCornerRadius(height.min(width) / 2.0);
        self.layer.setPosition(NSPoint::new(x, y));
        self.layer.setOpacity(alpha as f32);
        CATransaction::commit();
    }

    /// Hidden and back at its size, with nothing left showing.
    pub fn reset(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setHidden(true);
        self.layer.setOpacity(0.0);
        self.layer.setBounds(NSRect::new(
            NSPoint::ZERO,
            NSSize::new(LINE_WIDTH, LINE_HEIGHT),
        ));
        self.layer.setCornerRadius(LINE_HEIGHT / 2.0);
        CATransaction::commit();
    }
}

/// Back to full opacity, with no fade left running.
pub fn unfade(layer: &CALayer) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    layer.removeAllAnimations();
    layer.setOpacity(1.0);
    CATransaction::commit();
}

/// Sets a view's layer to `alpha` without an implicit animation.
pub fn set_alpha(layer: &CALayer, alpha: f64) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    layer.setOpacity(alpha as f32);
    CATransaction::commit();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::waveform::visible_opacity;

    fn enter_width_from_blob(seconds: f64) -> f64 {
        enter_width_from(seconds, BLOB)
    }

    #[test]
    fn a_morph_starts_and_ends_at_its_sizes_and_never_overshoots() {
        for (from, to) in [(166.0, 420.0), (420.0, 120.0)] {
            assert_eq!(morph(0.0, from, to), from);
            assert_eq!(morph(MORPH, from, to), to);
            assert_eq!(morph(MORPH * 3.0, from, to), to);
            let mut last = from;
            for step in 1..=50 {
                let now = morph(MORPH * step as f64 / 50.0, from, to);
                assert!((to - now).abs() <= (to - last).abs());
                last = now;
            }
        }
        assert_eq!((leaving_alpha(0.0), leaving_alpha(MORPH)), (1.0, 0.0));
        assert_eq!((arriving_alpha(0.0), arriving_alpha(MORPH)), (0.0, 1.0));
    }

    #[test]
    fn the_widths_go_from_a_circle_to_the_full_capsule_and_back() {
        const { assert!(BLOB < PROCESSING && PROCESSING < FULL) };
        assert_eq!(enter_width_from_blob(0.0), BLOB);
        assert_eq!(enter_width_from_blob(ENTER), FULL);
        assert_eq!(enter_reveal(0.0), 0.0);
        assert_eq!(enter_reveal(ENTER), 1.0);
        assert_eq!(processing_width(0.0, FULL), FULL);
        assert_eq!(processing_width(SHRINK, FULL), PROCESSING);
        // A release halfway through the unfold carries on from where the capsule is.
        assert!((processing_width(0.0, 120.0) - 120.0).abs() < 1e-9);
        assert!((processing_width(SHRINK, 120.0) - PROCESSING).abs() < 1e-9);
    }

    #[test]
    fn the_unfold_and_contraction_move_one_way_and_are_smooth() {
        let mut last = enter_width_from_blob(0.0);
        for step in 1..=40 {
            let width = enter_width_from_blob(ENTER * step as f64 / 40.0);
            assert!(width + 1e-9 >= last);
            assert!(width <= FULL + 1e-9);
            last = width;
        }
        let mut last = processing_width(0.0, FULL);
        for step in 1..=40 {
            let width = processing_width(SHRINK * step as f64 / 40.0, FULL);
            assert!(width <= last + 1e-9);
            assert!(width >= PROCESSING - 1e-9);
            last = width;
        }
        assert_eq!(ease_in_out(0.0), 0.0);
        assert_eq!(ease_in_out(1.0), 1.0);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn the_bars_merge_into_a_dash_that_glides_out_and_back() {
        // Before the merge the line sits at the centre, and the bars slide into it.
        assert_eq!(line_x(0.0, PROCESSING), PROCESSING / 2.0);
        assert_eq!(line_x(MERGE * 0.5, PROCESSING), PROCESSING / 2.0);
        assert_eq!(merge(0.0), 0.0);
        assert_eq!(merge(MERGE), 1.0);
        assert_eq!(merge_alpha(0.0), 1.0);
        assert!(merge_alpha(MERGE).abs() < 1e-9);
        assert!(line_in(0.0) < 1.0 && (line_in(MERGE) - 1.0).abs() < 1e-9);
        assert!(line_in_alpha(0.0).abs() < 1e-9);
        assert_eq!(line_in_alpha(MERGE), 1.0);
        // From the merge on it glides: centre to one side and back, turning smoothly, staying
        // inside the capsule with the whole dash covered.
        let local = |seconds: f64| line_x(MERGE + seconds, PROCESSING);
        assert!((local(0.0) - PROCESSING / 2.0).abs() < 1e-9);
        let right = local(GLIDE / 2.0);
        let back = local(GLIDE);
        let left = local(1.5 * GLIDE);
        assert!(right > PROCESSING / 2.0);
        assert!((back - PROCESSING / 2.0).abs() < 1e-9);
        assert!(left < PROCESSING / 2.0);
        assert!((right - left).abs() - (PROCESSING - 2.0 * LINE_MARGIN) < 1e-9);
        let half = LINE_WIDTH / 2.0;
        for step in 0..=400 {
            let x = local(GLIDE * step as f64 / 100.0);
            assert!(x - half >= 1.0);
            assert!(x + half <= PROCESSING - 1.0);
        }
        // A turn: the line slows down rather than snapping.
        for step in 1..400 {
            let before = local(GLIDE * (step as f64 - 0.5) / 100.0);
            let x = local(GLIDE * step as f64 / 100.0);
            let after = local(GLIDE * (step as f64 + 0.5) / 100.0);
            assert!(((after - x) - (x - before)).abs() < 0.35);
        }
        // One glide is one out and back; the next goes to the other side.
        assert!((local(GLIDE) - PROCESSING / 2.0).abs() < 1e-9);
        assert!(local(1.5 * GLIDE) < PROCESSING / 2.0);
        assert!((local(2.0 * GLIDE) - PROCESSING / 2.0).abs() < 1e-9);
        const { assert!(LINE_WIDTH > LINE_HEIGHT) };
        // The processing capsule still leaves bars visible in its middle.
        let visible = (0..crate::waveform::BARS)
            .filter(|&bar| visible_opacity(bar, PROCESSING) > 0.0)
            .count();
        assert!(visible > 0 && visible < crate::waveform::BARS);
    }

    #[test]
    fn processing_has_a_floor_that_fits_one_whole_glide() {
        // The merge and one out-and-back glide finish inside the floor; total 0.45 s.
        assert!((FLOOR - 0.45).abs() < 1e-9);
        const { assert!(FLOOR >= MERGE + GLIDE - 1e-9) };
        assert_eq!(floor_wait(0.0), FLOOR);
        assert_eq!(floor_wait(0.1), FLOOR - 0.1);
        assert_eq!(floor_wait(FLOOR), 0.0);
        assert_eq!(floor_wait(2.0), 0.0);
        const { assert!(FLOOR > SHRINK && FLOOR > MERGE) };
    }

    #[test]
    fn the_exit_narrows_the_dash_into_the_dot_and_fades_in_four_tenths() {
        assert!((EXIT - 0.4).abs() < 1e-9);
        const { assert!(GATHER > 0.0 && BLOB_HOLD > 0.0 && VANISH > 0.0) };
        assert_eq!(exit_width_from(0.0, PROCESSING), PROCESSING);
        assert_eq!(exit_width_from(GATHER, PROCESSING), BLOB);
        // A command's status pill is as wide as its text and gathers from there.
        assert_eq!(exit_width_from(0.0, 220.0), 220.0);
        assert_eq!(exit_width_from(GATHER, 220.0), BLOB);
        assert_eq!(
            exit_width_from(EXIT, 220.0),
            exit_width_from(EXIT, PROCESSING)
        );
        assert_eq!(exit_width_from(GATHER + BLOB_HOLD, PROCESSING), BLOB);
        assert!(exit_width_from(EXIT, PROCESSING) < BLOB);
        // The dash returns home and narrows: its width shrinks from the line's to the dot's,
        // its height grows to the dot's, so at the end of the gather it is the round dot.
        assert_eq!(return_home(0.0), 0.0);
        assert_eq!(return_home(GATHER), 1.0);
        assert_eq!(line_width(0.0), LINE_WIDTH);
        assert_eq!(line_width(GATHER), DOT_SIZE);
        assert_eq!(line_height(0.0), LINE_HEIGHT);
        assert_eq!(line_height(GATHER), DOT_SIZE);
        let mut last = line_width(0.0);
        for step in 1..=40 {
            let width = line_width(GATHER * step as f64 / 40.0);
            assert!(width <= last + 1e-9);
            assert!(width >= DOT_SIZE - 1e-9);
            last = width;
        }
        // The dot is the same round shape at the handoff, breathes once, then shrinks and fades.
        assert_eq!(line_height(GATHER), DOT_SIZE);
        assert_eq!(line_width(GATHER), line_height(GATHER));
        assert_eq!(dot_scale(0.0), 1.0);
        assert_eq!(dot_scale(GATHER), 1.0);
        let breath = (0..=20)
            .map(|i| dot_scale(GATHER + BLOB_HOLD * i as f64 / 20.0))
            .fold(1.0_f64, f64::max);
        assert!(breath > 1.0 && breath <= 1.0 + DOT_BREATH + 1e-9);
        assert!(dot_scale(EXIT) < 1.0);
        // The circle's opacity is steady through the blob, gone at the end.
        assert_eq!(exit_alpha(0.0), 1.0);
        assert_eq!(exit_alpha(GATHER + BLOB_HOLD), 1.0);
        assert!(exit_alpha(EXIT).abs() < 1e-9);
        // A label's exit has no dash on screen at first; it fades in as it narrows.
        assert_eq!(exit_line_alpha(0.0, false), 1.0);
        assert_eq!(exit_line_alpha(0.0, true), 0.0);
        assert!((exit_line_alpha(GATHER, true) - 1.0).abs() < 1e-9);
    }
}
