//! The pill's motion across one dictation: the unfold when listening starts, the contraction
//! and the dash that glides out and back while transcribing, and the dash narrowing into the
//! dot that ends it. Every curve here is a pure function of elapsed seconds, so the overlay can
//! redraw from the clock at any moment and tests can read the choreography without a window.

use crate::overlay::HEIGHT;
use crate::waveform::CAPSULE_WIDTH;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSWorkspace};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CATransaction};
use std::f64::consts::PI;
use std::time::Instant;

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
/// A new text of work under way sweeps up into the place of the old one.
pub const SWEEP: f64 = 0.38;
/// The share of its way up after which the old text is gone.
const TEXT_GONE: f64 = 0.45;
/// A digit of the token count rolls to its new value: nearly as long as the wait for the next
/// reading, so the count hardly rests while tokens come in. Each place starts after the one to its
/// right.
pub const ROLL: f64 = 0.6;
pub const ROLL_STAGGER: f64 = 0.05;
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
/// How much longer a large card takes to close, and how far its sides then have to go.
const GATHER_MORE: f64 = 0.3;
const FAR: f64 = 600.0;
/// The share of the gathering in which a card comes down to the pill's height: a little ahead of
/// its width, so it closes as a pill and not as a column.
const LOWER: f64 = 0.85;
/// The share of the gathering after which the dash of a text or a card comes in.
const DASH_AFTER: f64 = 0.35;
/// What a pill or card held fades out as it starts to close, before its edges reach it.
const CLEAR: f64 = 0.12;
/// The dot rests, breathing once inside the circle.
pub const BLOB_HOLD: f64 = 0.08;
/// The circle and dot fade and shrink away.
pub const VANISH: f64 = 0.16;
/// The whole exit, from the dash returning to the pill gone.
pub const EXIT: f64 = GATHER + BLOB_HOLD + VANISH;

/// A typed message rises out of its box and dissolves once it is sent.
const SENT: f64 = 0.2;
const SENT_RISE: f64 = 22.0;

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

/// Slow, steady, slow: gentler in the middle than [`ease_in_out`], for something large.
pub fn ease_gently(t: f64) -> f64 {
    let t = clamp01(t);
    t * t * t * (t * (6.0 * t - 15.0) + 10.0)
}

fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

/// Capsule width, `seconds` after listening starts, opening from `from` to `to`.
pub fn enter_width(seconds: f64, from: f64, to: f64) -> f64 {
    lerp(from, to, ease_out(seconds / ENTER))
}

/// Capsule height, `seconds` after listening starts, from a card `from` tall down to the pill.
pub fn enter_height_from(seconds: f64, from: f64) -> f64 {
    lerp(from, HEIGHT, ease_out(seconds / ENTER))
}

/// A side of the capsule, `seconds` into its change from `from` to `to`: off at once, then
/// settling gently.
pub fn morph(seconds: f64, from: f64, to: f64) -> f64 {
    settle(seconds, MORPH, from, to)
}

/// `from` to `to` in `duration` seconds: off at once, then settling gently. There at once if it
/// takes no time.
pub fn settle(seconds: f64, duration: f64, from: f64, to: f64) -> f64 {
    if seconds >= duration {
        return to;
    }
    let t = clamp01(seconds / duration);
    lerp(from, to, 1.0 - (1.0 - t).powi(4))
}

/// How far above its place item `index` of a rolling strip is, with the items `pitch` apart and
/// item `position` in place: below it before its turn, and above it after.
pub fn rise(position: f64, index: usize, pitch: f64) -> f64 {
    (position - index as f64) * pitch
}

/// How visible text `index` of a sweep is while text `position` is in place: it dissolves on its
/// way up, so it is gone before it comes near the capsule's edge.
pub fn leaving_text(position: f64, index: usize) -> f64 {
    1.0 - smooth((position - index as f64) / TEXT_GONE)
}

/// How visible the content being replaced is.
pub fn leaving_alpha(seconds: f64) -> f64 {
    1.0 - ease_out(seconds / LEAVE)
}

/// How far a message has risen, `seconds` after it was sent.
pub fn sent_rise(seconds: f64) -> f64 {
    SENT_RISE * ease_out(seconds / SENT)
}

/// How visible a message is, `seconds` after it was sent: whole at first, so its rise is seen.
pub fn sent_alpha(seconds: f64) -> f64 {
    1.0 - smooth(seconds / SENT)
}

/// How visible a capsule is that closes in `duration` seconds: it holds until it is well on its
/// way in.
pub fn fade_late(seconds: f64, duration: f64) -> f64 {
    1.0 - smooth((seconds / duration - 0.25) / 0.75)
}

/// How visible the new content is: fully, by the time the capsule has its size.
pub fn arriving_alpha(seconds: f64) -> f64 {
    smooth((seconds - ARRIVE_AFTER) / (MORPH - ARRIVE_AFTER))
}

fn smooth(t: f64) -> f64 {
    let t = clamp01(t);
    t * t * (3.0 - 2.0 * t)
}

/// How visible the bars are during the unfold: they fade in as the capsule opens.
pub fn enter_reveal(seconds: f64) -> f64 {
    ease_out(seconds / ENTER)
}

/// How visible the user's voice is on a second row that is open by `share`: not at all until the
/// line above it is halfway out of the way.
pub fn row_reveal(share: f64) -> f64 {
    (2.0 * share - 1.0).clamp(0.0, 1.0)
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

/// How long a capsule of `width` and `height` takes to gather: longer from farther away.
pub fn gather_time(width: f64, height: f64) -> f64 {
    let far = (width - PROCESSING).max(0.0) + (height - HEIGHT).max(0.0);
    GATHER + GATHER_MORE * clamp01(far / FAR).sqrt()
}

/// Where in the exit's choreography a capsule that gathers in `gather` seconds is, `seconds` after
/// its exit began: only the gathering is stretched.
pub fn exit_clock(seconds: f64, gather: f64) -> f64 {
    if seconds < gather {
        seconds / gather * GATHER
    } else {
        seconds - gather + GATHER
    }
}

/// How visible the content of a capsule is, `seconds` after its exit began.
pub fn clearing_alpha(seconds: f64) -> f64 {
    1.0 - smooth(seconds / CLEAR)
}

/// Capsule width, `seconds` into the exit from a capsule `from` wide: it gathers into the blob
/// and fades away.
pub fn exit_width_from(seconds: f64, from: f64) -> f64 {
    let t = seconds.clamp(0.0, EXIT);
    let hold = GATHER + BLOB_HOLD;
    if t < GATHER {
        lerp(from, BLOB, ease_gently(t / GATHER))
    } else if t < hold {
        BLOB
    } else {
        lerp(BLOB, GONE, ease_in((t - hold) / VANISH))
    }
}

/// Capsule height, `seconds` into the exit from a capsule `from` tall: a card is down to the pill
/// by the time it is a circle.
pub fn exit_height_from(seconds: f64, from: f64) -> f64 {
    lerp(from, HEIGHT, ease_gently(seconds / (LOWER * GATHER)))
}

/// How far the dash has returned to the capsule's centre, `seconds` into the exit: 0 to 1.
pub fn return_home(seconds: f64) -> f64 {
    ease_gently(seconds / GATHER)
}

/// How far the dash has narrowed into the dot, `seconds` into the exit: its width goes from
/// the dash's to the dot's, and its height from the dash's to the dot's, so it becomes the
/// round dot rather than crossing over to it.
pub fn narrow(seconds: f64) -> f64 {
    ease_gently(seconds / GATHER)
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
/// fades in as it narrows into the dot, once the label has cleared.
pub fn exit_line_alpha(seconds: f64, from_label: bool) -> f64 {
    if from_label {
        exit_alpha(seconds) * smooth((seconds / GATHER - DASH_AFTER) / (1.0 - DASH_AFTER))
    } else {
        exit_alpha(seconds)
    }
}

/// A value on its way from one place to another, read from the clock. Sent somewhere else, it goes
/// on from where it is.
#[derive(Clone, Copy, Debug)]
pub struct Track {
    from: f64,
    to: f64,
    start: Instant,
    time: f64,
}

impl Track {
    /// At rest at `value`.
    pub fn at(value: f64) -> Track {
        Track {
            from: value,
            to: value,
            start: Instant::now(),
            time: 0.0,
        }
    }

    /// Sets off for `to`, to be there in `time` seconds. On its way there already, it carries on.
    pub fn go(&mut self, to: f64, time: f64) {
        if to != self.to {
            *self = Track {
                from: self.now(),
                to,
                start: Instant::now(),
                time,
            };
        }
    }

    pub fn now(&self) -> f64 {
        self.after(self.start.elapsed().as_secs_f64())
    }

    /// Where it is `seconds` after it set off.
    fn after(&self, seconds: f64) -> f64 {
        settle(seconds, self.time, self.from, self.to)
    }

    /// Where it is going, or is.
    pub fn end(&self) -> f64 {
        self.to
    }

    pub fn moving(&self) -> bool {
        self.from != self.to && self.start.elapsed().as_secs_f64() < self.time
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

/// Whether macOS is set to reduce motion.
pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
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
        enter_width(seconds, BLOB, FULL)
    }

    #[test]
    fn a_second_row_shows_once_there_is_room() {
        assert_eq!(row_reveal(0.0), 0.0);
        assert_eq!(row_reveal(0.5), 0.0);
        assert_eq!(row_reveal(1.0), 1.0);
        assert_eq!(row_reveal(4.0), 1.0);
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
    fn a_track_turns_around_where_it_is() {
        let mut track = Track::at(40.0);
        assert!(!track.moving());
        assert_eq!(track.now(), 40.0);
        track.go(440.0, 60.0);
        assert!(track.moving());
        assert_eq!((track.after(0.0), track.after(60.0)), (40.0, 440.0));
        let start = track.start;
        // The same place again does not start it over.
        track.go(440.0, 60.0);
        assert_eq!(track.start, start);
        track.start -= std::time::Duration::from_secs(10);
        let here = track.now();
        track.go(40.0, 60.0);
        assert!((track.from - here).abs() < 1.0 && here > 40.0);
        track.go(100.0, 0.0);
        assert_eq!(track.now(), 100.0);
    }

    #[test]
    fn a_sent_message_rises_as_it_dissolves() {
        assert_eq!((sent_rise(0.0), sent_alpha(0.0)), (0.0, 1.0));
        assert_eq!((sent_rise(SENT), sent_alpha(SENT)), (SENT_RISE, 0.0));
        // Most of the way up it can still be seen.
        assert!(sent_rise(SENT * 0.4) > SENT_RISE / 2.0 && sent_alpha(SENT * 0.4) > 0.5);
        // It is gone before the capsule has its new size.
        const { assert!(SENT < MORPH) };
        assert_eq!((fade_late(0.0, 0.2), fade_late(0.2, 0.2)), (1.0, 0.0));
    }

    #[test]
    fn a_strip_rolls_upward_with_one_item_in_place_at_a_time() {
        let pitch = 18.0;
        assert_eq!(rise(0.0, 0, pitch), 0.0);
        assert_eq!(rise(0.0, 1, pitch), -pitch);
        assert_eq!(rise(1.0, 0, pitch), pitch);
        assert_eq!(rise(1.0, 1, pitch), 0.0);
        // Every item only ever goes up, and stops exactly in its place.
        let at = |seconds: f64| settle(seconds, ROLL, 0.0, 3.0);
        let mut last = rise(at(0.0), 3, pitch);
        for step in 1..=60 {
            let now = rise(at(ROLL * step as f64 / 60.0), 3, pitch);
            assert!(now >= last && now <= 0.0);
            last = now;
        }
        assert_eq!(last, 0.0);
        assert_eq!(settle(0.0, 0.0, 1.0, 2.0), 2.0);
    }

    #[test]
    fn the_old_text_is_gone_long_before_it_is_out_of_the_way() {
        assert_eq!(leaving_text(0.0, 0), 1.0);
        assert_eq!(leaving_text(TEXT_GONE, 0), 0.0);
        assert_eq!(leaving_text(1.0, 0), 0.0);
        // The new one is whole all the way.
        assert_eq!((leaving_text(0.0, 1), leaving_text(1.0, 1)), (1.0, 1.0));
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
            .filter(|&bar| visible_opacity(bar, crate::waveform::BARS, PROCESSING) > 0.0)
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
    fn a_large_card_takes_its_time_to_close_and_dictation_does_not() {
        assert_eq!(gather_time(PROCESSING, HEIGHT), GATHER);
        let pill = gather_time(240.0, HEIGHT);
        let card = gather_time(520.0, 420.0);
        assert!(GATHER < pill && pill < card);
        assert!(card <= GATHER + GATHER_MORE);
        for gather in [GATHER, pill, card] {
            assert_eq!(exit_clock(0.0, gather), 0.0);
            assert!((exit_clock(gather, gather) - GATHER).abs() < 1e-9);
            assert!((exit_clock(gather + 0.1, gather) - GATHER - 0.1).abs() < 1e-9);
        }
    }

    #[test]
    fn a_card_closes_evenly_and_clears_before_its_edges_reach_the_text() {
        let (width, height) = (520.0, 420.0);
        let gather = gather_time(width, height);
        let size = |seconds: f64| {
            let t = exit_clock(seconds, gather);
            (exit_width_from(t, width), exit_height_from(t, height))
        };
        let mut last = size(0.0);
        assert_eq!(last, (width, height));
        for step in 1..=100 {
            let seconds = gather * step as f64 / 100.0;
            let now = size(seconds);
            // It only ever shrinks, without a lurch, and never stands taller than wide.
            assert!(now.0 <= last.0 && now.1 <= last.1);
            assert!(last.0 - now.0 < 0.03 * width && last.1 - now.1 < 0.03 * height);
            assert!(now.0 + 1e-9 >= now.1);
            // Whatever the edge has cut into has faded by half and more.
            if height - now.1 > 40.0 {
                assert!(clearing_alpha(seconds) < 0.5);
            }
            last = now;
        }
        assert_eq!(last, (BLOB, HEIGHT));
        assert_eq!((clearing_alpha(0.0), clearing_alpha(CLEAR)), (1.0, 0.0));
        // The dash waits for the text to clear.
        assert_eq!(exit_line_alpha(GATHER * DASH_AFTER, true), 0.0);
        assert!(clearing_alpha(gather * DASH_AFTER) < 0.05);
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
