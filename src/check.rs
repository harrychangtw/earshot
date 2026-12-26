//! The white check that strokes itself in when a dictation has landed, and the timing of the
//! whole finish: the bars collapse, the check strokes in, the capsule holds, then fades.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::NSPanel;
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_core_graphics::CGMutablePath;
use objc2_foundation::{NSArray, NSNumber, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer};
use objc2_quartz_core::{
    CABasicAnimation, CAKeyframeAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction,
    CAShapeLayer, CATransaction, kCAAnimationLinear, kCALineCapRound, kCALineJoinRound,
    kCAMediaTimingFunctionEaseOut,
};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;

/// The bars fall into the capsule's centre.
pub const COLLAPSE: f64 = 0.12;
/// The check strokes in, with its small pop.
pub const STROKE: f64 = 0.25;
/// The check rests in the capsule.
pub const HOLD: f64 = 0.5;
/// The capsule fades out.
pub const FADE: f64 = 0.15;
/// How long the finish takes in all.
pub const TOTAL: f64 = COLLAPSE + STROKE + HOLD + FADE;

/// Stroke width of the check.
pub const LINE: f64 = 2.5;
/// The check starts small and grows to its size, a little past it at the peak.
const POP_FROM: f64 = 0.85;
const POP_PEAK: f64 = 1.05;
/// Where on the stroke the pop peaks.
const POP_PEAK_AT: f64 = 0.5;
/// The check's corners, before it is moved to the capsule's centre: the left tip, the corner
/// and the right tip. Up is positive.
pub const POINTS: [CGPoint; 3] = [
    CGPoint::new(-7.0, 1.5),
    CGPoint::new(-2.5, -5.0),
    CGPoint::new(7.0, 5.0),
];

/// A hidden check, ready to stroke in. `layer` goes above the waveform, inside the tint view.
pub struct Check {
    /// A clear layer that carries the glow, as the waveform's does. Hidden until it plays.
    pub layer: Retained<CALayer>,
    stroke: Retained<CAShapeLayer>,
}

impl Check {
    /// The check centred on `centre`.
    pub fn new(centre: CGPoint) -> Check {
        let glow = CALayer::new();
        let white = objc2_app_kit::NSColor::whiteColor().CGColor();
        glow.setShadowColor(Some(&white));
        glow.setShadowOffset(CGSize::ZERO);
        glow.setShadowRadius(3.0);
        glow.setShadowOpacity(0.45);
        glow.setHidden(true);
        let stroke = CAShapeLayer::new();
        // SAFETY: the path is a fresh, valid mutable path.
        unsafe {
            let path = CGMutablePath::new();
            CGMutablePath::move_to_point(Some(&path), std::ptr::null(), POINTS[0].x, POINTS[0].y);
            for p in &POINTS[1..] {
                CGMutablePath::add_line_to_point(Some(&path), std::ptr::null(), p.x, p.y);
            }
            stroke.setPath(Some(&path));
        }
        stroke.setFillColor(None);
        stroke.setStrokeColor(Some(&white));
        stroke.setLineWidth(LINE);
        // SAFETY: AppKit's own constants, set before anything is drawn.
        unsafe {
            stroke.setLineCap(kCALineCapRound);
            stroke.setLineJoin(kCALineJoinRound);
        }
        stroke.setStrokeEnd(0.0);
        stroke.setPosition(centre);
        glow.addSublayer(&stroke);
        Check {
            layer: glow,
            stroke,
        }
    }

    /// Strokes the check in over [`STROKE`], growing from [`POP_FROM`] to its size.
    pub fn play(&self) {
        CATransaction::begin();
        CATransaction::setAnimationDuration(STROKE);
        CATransaction::setAnimationTimingFunction(Some(&ease_out()));
        self.layer.setHidden(false);
        self.stroke.setStrokeEnd(1.0);
        let pop =
            CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("transform.scale")));
        let scales = numbers([POP_FROM, POP_PEAK, 1.0]);
        // SAFETY: `transform.scale` takes numbers; an array of them is an array of objects.
        unsafe {
            pop.setValues(Some(
                &*(&scales as &NSArray<NSNumber> as *const NSArray<NSNumber> as *const NSArray),
            ))
        };
        pop.setKeyTimes(Some(&numbers([0.0, POP_PEAK_AT, 1.0])));
        // SAFETY: AppKit's own constant.
        unsafe { pop.setCalculationMode(kCAAnimationLinear) };
        pop.setDuration(STROKE);
        self.stroke.addAnimation_forKey(&pop, None);
        CATransaction::commit();
    }

    /// Hidden and back at the start, with nothing left running.
    pub fn reset(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.stroke.removeAllAnimations();
        self.stroke.setStrokeEnd(0.0);
        self.layer.setHidden(true);
        CATransaction::commit();
    }
}

/// The finish of one dictation: its later parts, each one waiting for the one before.
pub struct Done {
    panel: Retained<NSPanel>,
    /// The capsule's glass and its tint, which fade at the end.
    glass: Retained<CALayer>,
    tint: Retained<CALayer>,
    wave: Retained<CALayer>,
    check: Rc<Check>,
    /// The number of the status shown last; a part does nothing once it has moved on.
    live: Rc<Cell<u64>>,
    shown: u64,
}

impl Done {
    pub fn new(
        panel: Retained<NSPanel>,
        glass: Retained<CALayer>,
        tint: Retained<CALayer>,
        wave: Retained<CALayer>,
        check: Rc<Check>,
        live: Rc<Cell<u64>>,
        shown: u64,
    ) -> Rc<Done> {
        Rc::new(Done {
            panel,
            glass,
            tint,
            wave,
            check,
            live,
            shown,
        })
    }

    /// Plays the check once the bars have collapsed, fades the capsule once it has been held,
    /// and hides it once it has faded.
    pub fn start(self: &Rc<Self>) {
        self.after(COLLAPSE, |done| {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            done.wave.setHidden(true);
            CATransaction::commit();
            done.check.play();
        });
        self.after(COLLAPSE + STROKE + HOLD, Done::fade);
        self.after(TOTAL, |done| {
            done.panel.orderOut(None);
            unfade(&done.glass);
            unfade(&done.tint);
        });
    }

    /// Fades the whole capsule out: glass, outline, bars and check.
    fn fade(&self) {
        fade(&self.glass);
        fade(&self.tint);
    }

    /// Each part is due from now, on the main run loop, so a late one holds up none of the next.
    fn after(self: &Rc<Self>, seconds: f64, part: fn(&Done)) {
        let done = Rc::clone(self);
        let block = RcBlock::new(move |_: NonNull<NSTimer>| {
            if done.live.get() == done.shown {
                part(&done);
            }
        });
        // SAFETY: called on the main thread, where the run loop and its block live.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(seconds, false, &block);
            // The common modes, so the finish also runs while a menu is held open.
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        }
    }
}

/// Fades `layer` out over [`FADE`]. An explicit animation, since AppKit keeps a view's layer
/// from animating by itself.
fn fade(layer: &CALayer) {
    let fade = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
    // SAFETY: numbers, which `opacity` takes.
    unsafe {
        fade.setFromValue(Some(&NSNumber::numberWithDouble(1.0)));
        fade.setToValue(Some(&NSNumber::numberWithDouble(0.0)));
    }
    fade.setDuration(FADE);
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    layer.setOpacity(0.0);
    CATransaction::commit();
    layer.addAnimation_forKey(&fade, None);
}

/// Back to full, with no fade left running.
pub fn unfade(layer: &CALayer) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    layer.removeAllAnimations();
    layer.setOpacity(1.0);
    CATransaction::commit();
}

/// Three numbers, for a keyframe's values or key times.
fn numbers(values: [f64; 3]) -> Retained<NSArray<NSNumber>> {
    let numbers: [_; 3] = values.map(NSNumber::numberWithDouble);
    NSArray::from_slice(&numbers.each_ref().map(|number| &**number))
}

fn ease_out() -> Retained<CAMediaTimingFunction> {
    // SAFETY: AppKit's own constant.
    unsafe { CAMediaTimingFunction::functionWithName(kCAMediaTimingFunctionEaseOut) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::{HEIGHT, OUTLINE};

    /// The check's corners around `centre`.
    fn around(centre: CGPoint) -> [CGPoint; 3] {
        POINTS.map(|p| CGPoint::new(p.x + centre.x, p.y + centre.y))
    }

    /// Room the stroke's round cap and its glow need beyond a corner.
    const ROOM: f64 = LINE / 2.0 + 3.0;

    #[test]
    fn the_finish_takes_about_a_second() {
        const { assert!(TOTAL <= 1.1) };
        assert!((TOTAL - 1.02).abs() < 1e-9);
    }

    #[test]
    fn the_check_stays_inside_the_capsule() {
        // The capsule's inside edge: its outline, and the check's line and glow.
        let width = crate::waveform::CAPSULE_WIDTH;
        let (x, y) = (OUTLINE + ROOM, OUTLINE + ROOM);
        for p in around(CGPoint::new(width / 2.0, HEIGHT / 2.0)) {
            assert!(p.x - x >= 0.0 && p.x + x <= width, "{p:?}");
            assert!(p.y - y >= 0.0 && p.y + y <= HEIGHT, "{p:?}");
        }
        // About 14 px wide and 10 px tall, a tick that dips and rises to the right.
        let (left, corner, right) = (POINTS[0], POINTS[1], POINTS[2]);
        assert_eq!(right.x - left.x, 14.0);
        assert_eq!(right.y - corner.y, 10.0);
        assert!(left.x < corner.x && corner.x < right.x);
        assert!(corner.y < left.y && left.y < right.y);
    }
}
