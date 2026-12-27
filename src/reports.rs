//! Status reports from the voice-command director: one small circle for each, in a row just below
//! the pill. The ring in a circle runs out over [`SHOWN`] and the circle leaves with it. While the
//! pointer is on a circle its ring stands still and it opens to show the report; a click
//! dismisses it, and on the circle of a queued command it sends that command now. The circles
//! never take focus. Main thread only.

use crate::ask::clip;
use crate::motion;
use crate::overlay::{BOTTOM, FRAME, glass_panel, snap};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBezierPath, NSColor, NSEvent, NSFont, NSLineBreakMode, NSPanel,
    NSScreen, NSTextField, NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{
    NSNumber, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
    ns_string,
};
use objc2_quartz_core::{
    CABasicAnimation, CALayer, CAMediaTiming, CAShapeLayer, CATransaction, kCALineCapRound,
};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

/// How long a report stays up, not counting the time the pointer is on it.
const SHOWN: Duration = Duration::from_secs(15);
/// The longest report, in characters.
const MAX_REPORT: usize = 90;
/// The most circles at once; one more sends the oldest away.
const MAX_CIRCLES: usize = 6;

/// A circle's diameter, and the height of an open one.
const SIZE: f64 = 28.0;
const GAP: f64 = 8.0;
/// Below the pill, midway between it and the bottom of the usable screen.
const LIFT: f64 = (BOTTOM - SIZE) / 2.0;
const RING_RADIUS: f64 = 8.0;
const RING_WIDTH: f64 = 2.0;
const DOT: f64 = 5.0;
const TEXT_SIZE: f64 = 12.0;
/// Room after the text of an open circle, and the widest text it shows whole.
const TEXT_END: f64 = 12.0;
const TEXT_MAX: f64 = 460.0;

/// What the circles call back on the main thread, where their owner can reach them.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// The countdown `.1` of circle `.0` has run out: call `expire`.
    pub expire: fn(u64, u64),
    /// The pointer entered or left a circle, or clicked it (`true`): call `pointer`, later on,
    /// since this may come from inside a call to the circles.
    pub pointer: fn(bool),
    /// Time for the next motion frame: call `motion_tick`.
    pub motion: fn(),
    /// A queued-message circle was clicked: ask the director to send it now.
    pub send_now: fn(),
}

/// `text` as the one short line a circle shows.
pub fn line(text: &str) -> Result<String, String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err("the summary is empty".into());
    }
    Ok(clip(text, MAX_REPORT))
}

define_class!(
    // SAFETY: NSView has no subclassing requirements that this breaks, and Pointer does not
    // implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = fn(bool)]
    /// A clear view over a circle that tells its owner about the pointer.
    struct Pointer;

    impl Pointer {
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            (self.ivars())(false);
        }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            (self.ivars())(false);
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            (self.ivars())(true);
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
    }
);

/// Where a circle is and how it looks at one moment.
#[derive(Clone, Copy)]
struct Pose {
    centre: f64,
    width: f64,
    /// How visible its text is, and the whole of it.
    text: f64,
    alpha: f64,
}

struct Circle {
    id: u64,
    /// Shows a command spoken while another was under way, which a click sends now.
    queued: bool,
    panel: Retained<NSPanel>,
    ring: Retained<CAShapeLayer>,
    label: Retained<NSTextField>,
    /// Its width when open.
    open: f64,
    /// The time left when the countdown last started or stopped.
    left: Duration,
    /// When the countdown started; `None` while it stands still.
    running: Option<Instant>,
    /// Counts the countdown's starts and stops, so an old timer never ends a later one.
    run: u64,
    leaving: bool,
    from: Pose,
    now: Pose,
    to: Pose,
}

pub struct Reports {
    hooks: Hooks,
    circles: Vec<Circle>,
    next: u64,
    hovered: Option<u64>,
    /// The usable screen the row is on, for as long as it has circles.
    area: NSRect,
    moved: Instant,
    timer: Option<Retained<NSTimer>>,
    mtm: MainThreadMarker,
}

impl Reports {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Reports {
        Reports {
            hooks,
            circles: Vec::new(),
            next: 0,
            hovered: None,
            area: NSRect::ZERO,
            moved: Instant::now(),
            timer: None,
            mtm,
        }
    }

    /// Adds a circle for the report `text` at the end of the row.
    pub fn add(&mut self, text: &str) {
        self.add_circle(text, false);
    }

    /// Adds a circle for a queued command, which sends it now when clicked.
    pub fn add_queued(&mut self, text: &str) {
        self.add_circle(text, true);
    }

    fn add_circle(&mut self, text: &str, queued: bool) {
        if self.circles.is_empty() {
            let Some(screen) = NSScreen::mainScreen(self.mtm) else {
                return;
            };
            self.area = screen.visibleFrame();
        }
        let staying = self.circles.iter().filter(|c| !c.leaving).count();
        if staying >= MAX_CIRCLES {
            let hovered = self.hovered;
            if let Some(oldest) = self
                .circles
                .iter_mut()
                .find(|c| !c.leaving && Some(c.id) != hovered)
            {
                oldest.leave();
            }
        }
        self.next += 1;
        let mut circle = Circle::new(self.next, text, queued, self.hooks, self.mtm);
        circle.start_countdown(self.hooks);
        self.circles.push(circle);
        self.arrange();
    }

    /// Ends circle `id` if countdown `run` is still the one it is on.
    pub fn expire(&mut self, id: u64, run: u64) {
        if let Some(circle) = self.circles.iter_mut().find(|c| c.id == id)
            && circle.run == run
            && !circle.leaving
        {
            circle.leave();
            self.arrange();
        }
    }

    /// Follows the pointer: opens the circle it is on and holds its countdown, and lets the one
    /// it left go on. A click dismisses the circle.
    pub fn pointer(&mut self, clicked: bool) {
        let at = NSEvent::mouseLocation();
        let mut on = self
            .circles
            .iter()
            .find(|c| !c.leaving && c.holds(at))
            .map(|c| c.id);
        if clicked && let Some(circle) = self.circles.iter_mut().find(|c| Some(c.id) == on) {
            if circle.queued {
                (self.hooks.send_now)();
            }
            circle.leave();
            on = None;
        }
        if on == self.hovered && !clicked {
            return;
        }
        for circle in self.circles.iter_mut().filter(|c| !c.leaving) {
            if Some(circle.id) == on {
                circle.stop_countdown();
            } else if Some(circle.id) == self.hovered {
                circle.start_countdown(self.hooks);
            }
        }
        self.hovered = on;
        self.arrange();
    }

    /// One frame of the row's motion, redrawn from the clock.
    pub fn motion_tick(&mut self) {
        let t = self.moved.elapsed().as_secs_f64();
        for circle in &mut self.circles {
            circle.draw(t, self.area.origin.y + LIFT);
        }
        if t < motion::MORPH {
            return;
        }
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        self.circles.retain(|circle| {
            if circle.leaving {
                circle.panel.orderOut(None);
            }
            !circle.leaving
        });
        // The row may have moved under a pointer that stood still.
        self.pointer(false);
    }

    /// Sends every circle to its place in the row, from where it is now.
    fn arrange(&mut self) {
        let hovered = self.hovered;
        let staying: Vec<usize> = (0..self.circles.len())
            .filter(|i| !self.circles[*i].leaving)
            .collect();
        let widths: Vec<f64> = staying
            .iter()
            .map(|i| {
                let circle = &self.circles[*i];
                if Some(circle.id) == hovered {
                    circle.open
                } else {
                    SIZE
                }
            })
            .collect();
        // An open circle grows around the place it has, so it stays under the pointer.
        let fixed = staying
            .iter()
            .position(|i| Some(self.circles[*i].id) == hovered)
            .map(|at| (at, self.circles[staying[at]].now.centre));
        let middle = self.area.origin.x + self.area.size.width / 2.0;
        let places = row(&widths, fixed, middle);
        for ((i, width), centre) in staying.into_iter().zip(widths).zip(places) {
            let circle = &mut self.circles[i];
            if circle.now.centre.is_nan() {
                // A new one appears in its place.
                circle.now.centre = centre;
            }
            circle.to = Pose {
                centre,
                width,
                text: f64::from(Some(circle.id) == hovered),
                alpha: 1.0,
            };
        }
        for circle in &mut self.circles {
            circle.from = circle.now;
        }
        self.moved = Instant::now();
        for circle in &mut self.circles {
            circle.draw(0.0, self.area.origin.y + LIFT);
            circle.panel.orderFrontRegardless();
        }
        self.start_timer();
    }

    fn start_timer(&mut self) {
        if self.timer.is_some() {
            return;
        }
        let motion = self.hooks.motion;
        let block = RcBlock::new(move |_: NonNull<NSTimer>| motion());
        // SAFETY: called on the main thread, where the run loop and its block live.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(FRAME, true, &block);
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            self.timer = Some(timer);
        }
    }
}

impl Circle {
    fn new(id: u64, text: &str, queued: bool, hooks: Hooks, mtm: MainThreadMarker) -> Circle {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(SIZE, SIZE));
        let (panel, _, tint) = glass_panel(frame, mtm);
        panel.setIgnoresMouseEvents(false);
        panel.setAlphaValue(0.0);

        let layer = tint.layer().expect("the tint view draws in a layer");
        layer.addSublayer(&arc(0.2));
        let ring = arc(1.0);
        layer.addSublayer(&ring);
        let dot = CALayer::new();
        dot.setBackgroundColor(Some(&NSColor::whiteColor().CGColor()));
        dot.setCornerRadius(DOT / 2.0);
        dot.setFrame(NSRect::new(
            NSPoint::new((SIZE - DOT) / 2.0, (SIZE - DOT) / 2.0),
            NSSize::new(DOT, DOT),
        ));
        layer.addSublayer(&dot);

        let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(TEXT_SIZE)));
        label.setTextColor(Some(&NSColor::whiteColor()));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        label.sizeToFit();
        let fit = label.frame().size;
        let width = fit.width.min(TEXT_MAX);
        label.setFrame(NSRect::new(
            NSPoint::new(SIZE, (SIZE - fit.height) / 2.0),
            NSSize::new(width, fit.height),
        ));
        label.setAlphaValue(0.0);
        tint.addSubview(&label);

        // On top, so that the text does not keep a click to itself.
        let pointer = Pointer::alloc(mtm).set_ivars(hooks.pointer);
        // SAFETY: NSView's designated initialiser.
        let pointer: Retained<Pointer> = unsafe { msg_send![super(pointer), initWithFrame: frame] };
        pointer.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        // SAFETY: the view answers the area's messages, and owns the area.
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(&pointer),
                None,
            )
        };
        pointer.addTrackingArea(&area);
        tint.addSubview(&pointer);

        let pose = Pose {
            centre: f64::NAN,
            width: SIZE,
            text: 0.0,
            alpha: 0.0,
        };
        Circle {
            id,
            queued,
            panel,
            ring,
            label,
            open: snap(SIZE + width + TEXT_END),
            left: SHOWN,
            running: None,
            run: 0,
            leaving: false,
            from: pose,
            now: pose,
            to: pose,
        }
    }

    /// Whether the point `at` on the screen is on the circle.
    fn holds(&self, at: NSPoint) -> bool {
        let frame = self.panel.frame();
        (frame.origin.x..frame.origin.x + frame.size.width).contains(&at.x)
            && (frame.origin.y..frame.origin.y + frame.size.height).contains(&at.y)
    }

    /// Lets the countdown run on from the time left. The window server turns the ring.
    fn start_countdown(&mut self, hooks: Hooks) {
        self.run += 1;
        self.running = Some(Instant::now());
        let animation = CABasicAnimation::animationWithKeyPath(Some(ns_string!("strokeEnd")));
        // SAFETY: a stroke's end is a number.
        unsafe {
            animation.setFromValue(Some(&NSNumber::new_f64(share(self.left))));
            animation.setToValue(Some(&NSNumber::new_f64(0.0)));
        }
        animation.setDuration(self.left.as_secs_f64());
        self.set_ring(0.0);
        self.ring
            .addAnimation_forKey(&animation, Some(ns_string!("countdown")));
        let (id, run, expire) = (self.id, self.run, hooks.expire);
        let when = DispatchTime::try_from(self.left).unwrap_or(DispatchTime::NOW);
        let _ = DispatchQueue::main().after(when, move || expire(id, run));
    }

    /// Holds the countdown where it is.
    fn stop_countdown(&mut self) {
        let Some(started) = self.running.take() else {
            return;
        };
        self.run += 1;
        self.left = self.left.saturating_sub(started.elapsed());
        self.ring.removeAllAnimations();
        self.set_ring(share(self.left));
    }

    fn set_ring(&self, end: f64) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.ring.setStrokeEnd(end);
        CATransaction::commit();
    }

    /// Fades it out where it is.
    fn leave(&mut self) {
        self.leaving = true;
        self.panel.setIgnoresMouseEvents(true);
        self.to = Pose {
            alpha: 0.0,
            ..self.now
        };
    }

    /// Draws it `t` seconds into its motion, `y` up the screen.
    fn draw(&mut self, t: f64, y: f64) {
        let step = |from, to| motion::morph(t, from, to);
        self.now = Pose {
            centre: step(self.from.centre, self.to.centre),
            width: step(self.from.width, self.to.width),
            text: step(self.from.text, self.to.text),
            alpha: step(self.from.alpha, self.to.alpha),
        };
        let width = snap(self.now.width);
        let x = (self.now.centre - width / 2.0).round();
        let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, SIZE));
        self.panel.setFrame_display(frame, true);
        self.panel.setAlphaValue(self.now.alpha);
        self.label.setAlphaValue(self.now.text);
    }
}

/// The share of the countdown that `left` is.
fn share(left: Duration) -> f64 {
    left.as_secs_f64() / SHOWN.as_secs_f64()
}

/// The centres of circles `widths` wide in a row around `middle`, or with the centre of one,
/// `fixed`, where it already is.
fn row(widths: &[f64], fixed: Option<(usize, f64)>, middle: f64) -> Vec<f64> {
    let mut end = 0.0;
    let centres: Vec<f64> = widths
        .iter()
        .map(|width| {
            let centre = end + width / 2.0;
            end += width + GAP;
            centre
        })
        .collect();
    let shift = match fixed {
        Some((at, centre)) => centre - centres[at],
        None => middle - (end - GAP) / 2.0,
    };
    centres.into_iter().map(|centre| centre + shift).collect()
}

/// A thin ring from the top around, white with `alpha`.
fn arc(alpha: f64) -> Retained<CAShapeLayer> {
    let path = NSBezierPath::bezierPath();
    path.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
        NSPoint::new(SIZE / 2.0, SIZE / 2.0),
        RING_RADIUS,
        90.0,
        -270.0,
        true,
    );
    let ring = CAShapeLayer::new();
    ring.setPath(Some(&path.CGPath()));
    ring.setFillColor(None);
    ring.setStrokeColor(Some(&NSColor::colorWithWhite_alpha(1.0, alpha).CGColor()));
    ring.setLineWidth(RING_WIDTH);
    // SAFETY: a constant string of QuartzCore's.
    ring.setLineCap(unsafe { kCALineCapRound });
    ring
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_centred_and_evenly_spaced() {
        assert_eq!(row(&[SIZE], None, 500.0), [500.0]);
        let two = row(&[SIZE, SIZE], None, 500.0);
        assert_eq!(two[1] - two[0], SIZE + GAP);
        assert_eq!((two[0] + two[1]) / 2.0, 500.0);
        assert!(row(&[], None, 500.0).is_empty());
    }

    #[test]
    fn an_open_circle_keeps_its_place_and_pushes_the_others_apart() {
        let closed = row(&[SIZE; 3], None, 500.0);
        let open = row(&[SIZE, 200.0, SIZE], Some((1, closed[1])), 500.0);
        assert_eq!(open[1], closed[1]);
        let reach = 100.0 + GAP + SIZE / 2.0;
        assert_eq!(open[0], closed[1] - reach);
        assert_eq!(open[2], closed[1] + reach);
    }

    #[test]
    fn a_report_is_one_short_line() {
        assert_eq!(line("  Opened\nSafari. ").unwrap(), "Opened Safari.");
        assert!(line(" \n ").is_err());
        assert_eq!(line(&"a".repeat(500)).unwrap().chars().count(), MAX_REPORT);
    }
}
