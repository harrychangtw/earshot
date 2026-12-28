//! Status reports from the voice-command director: one small circle for each, in a row just below
//! the pill. The ring in a circle runs out over [`SHOWN`] and the circle leaves with it. While the
//! pointer is on a circle its ring stands still and it opens to show the report; a click
//! dismisses it, on the waiting dot of a queued command it sends that command now, and on a
//! working dot it brings that item's tmux window to the front. A lasting dot, kept under a key,
//! stays while it waits or works with quiet activity in place of the ring, and leaves on its own
//! only once done or failed. The circles never take focus. Main thread only.

use crate::ask::clip;
use crate::motion;
use crate::overlay::{FRAME, glass_panel, snap};
use crate::place::{self, BOTTOM};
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
pub(crate) const MAX_REPORT: usize = 90;
/// The most circles at once; one more sends the oldest finished one away.
const MAX_CIRCLES: usize = 6;

/// A circle's diameter, and the height of an open one.
const SIZE: f64 = 28.0;
const GAP: f64 = 8.0;
/// Below the pill, midway between it and the bottom of the usable screen.
const LIFT: f64 = (BOTTOM - SIZE) / 2.0;
const RING_RADIUS: f64 = 8.0;
const RING_WIDTH: f64 = 2.0;
const DOT: f64 = 5.0;
/// The green a completed dot is drawn in, fixed so it reads the same in light and dark on the
/// dark glass.
const GREEN: (f64, f64, f64) = (0.22, 0.84, 0.36);
const TEXT_SIZE: f64 = 12.0;
/// Room after the text of an open circle, and the widest text it shows whole.
const TEXT_END: f64 = 12.0;
const TEXT_MAX: f64 = 460.0;

/// What a lasting dot is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotState {
    /// Waiting for its turn: a queued command not taken up yet.
    Waiting,
    /// At work.
    Working,
    /// Finished well: leaves after [`SHOWN`].
    Done,
    /// Failed: leaves after [`SHOWN`].
    Failed,
    /// Needs the user: stays until clicked or changed.
    NeedsYou,
}

impl DotState {
    /// On screen for as long as it takes: never pushed out by the six-circle limit.
    fn live(self) -> bool {
        matches!(
            self,
            DotState::Waiting | DotState::Working | DotState::NeedsYou
        )
    }

    /// Runs out the ring and leaves by itself.
    pub fn counts_down(self) -> bool {
        matches!(self, DotState::Done | DotState::Failed)
    }

    /// Shows quiet activity in place of the ring.
    fn active(self) -> bool {
        matches!(self, DotState::Waiting | DotState::Working)
    }
}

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
    /// A working dot with key `.0` was clicked: bring its tmux window to the front.
    pub show: fn(&str),
    /// A waiting queued-command dot was clicked: ask the director to send it now.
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

/// How a circle answers a click.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A plain report: leaves.
    Report,
    /// A queued command's dot: a waiting one sends the command now.
    Command,
    /// A session's dot: leaves.
    Session,
}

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
    /// Its lasting key, when it is a dot kept under one.
    key: Option<String>,
    kind: Kind,
    state: DotState,
    panel: Retained<NSPanel>,
    track: Retained<CAShapeLayer>,
    ring: Retained<CAShapeLayer>,
    /// Quiet activity in place of the ring while waiting or working.
    activity: Retained<CAShapeLayer>,
    dot: Retained<CALayer>,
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
        self.place(None, DotState::Done, text);
    }

    /// Adds a circle for something that ended as `state`, and had none while it lasted.
    pub fn finish(&mut self, state: DotState, text: &str) {
        self.place(None, state, text);
    }

    /// Shows or updates the lasting dot under `key`, with `state` and its one-line text. The key
    /// is `command:<id>` for a queued command, `session:<id>` for a session and `operator:<id>`
    /// for the Mac operator. A dot already finished has nothing to end, so a terminal state
    /// updates an existing circle only and never adds a stray "finished" one.
    pub fn dot(&mut self, key: &str, state: DotState, text: &str) {
        let text = line(text).unwrap_or_else(|_| key.to_owned());
        if let Some(i) = self
            .circles
            .iter()
            .position(|c| !c.leaving && c.key.as_deref() == Some(key))
        {
            let hovered = self.hovered == Some(self.circles[i].id);
            let was_open = self.circles[i].open;
            self.circles[i].set_dot(state, &text, self.hooks, hovered);
            if hovered && (self.circles[i].open - was_open).abs() > 0.5 {
                self.arrange();
            }
            return;
        }
        if state.counts_down() {
            return;
        }
        self.place(Some(key), state, &text);
    }

    fn place(&mut self, key: Option<&str>, state: DotState, text: &str) {
        if self.circles.is_empty() {
            let Some(screen) = NSScreen::mainScreen(self.mtm) else {
                return;
            };
            self.area = screen.visibleFrame();
        }
        self.make_room();
        self.next += 1;
        let mut circle = Circle::new(self.next, key, state, text, self.hooks, self.mtm);
        circle.start_countdown(self.hooks);
        self.circles.push(circle);
        self.arrange();
    }

    /// Sends a finished circle away to make room for a new one. A live dot is never pushed out:
    /// the row may pass the limit until one of them ends.
    fn make_room(&mut self) {
        let staying = self.circles.iter().filter(|c| !c.leaving).count();
        if staying < MAX_CIRCLES {
            return;
        }
        let hovered = self.hovered;
        if let Some(oldest) = self
            .circles
            .iter_mut()
            .find(|c| !c.leaving && !c.state.live() && Some(c.id) != hovered)
        {
            oldest.leave();
        }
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
    /// it left go on. A click dismisses the circle, except on a working dot, where it asks for
    /// that item's tmux window to be brought up, and on the waiting dot of a queued command,
    /// where it asks for that command to be sent now.
    pub fn pointer(&mut self, clicked: bool) {
        let at = NSEvent::mouseLocation();
        let mut on = self
            .circles
            .iter()
            .find(|c| !c.leaving && c.holds(at))
            .map(|c| c.id);
        let mut send = false;
        let mut show = None;
        if clicked && let Some(circle) = self.circles.iter_mut().find(|c| Some(c.id) == on) {
            if let Some(key) = clicked_key(circle.state, circle.key.as_deref()) {
                show = Some(key.to_owned());
            } else if matches!(
                (circle.kind, circle.state),
                (Kind::Command, DotState::Waiting | DotState::Working)
            ) {
                send = true;
            } else {
                circle.leave();
                on = None;
            }
        }
        if let Some(key) = show {
            (self.hooks.show)(&key);
        }
        if send {
            (self.hooks.send_now)();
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
        let base = self.base();
        for circle in &mut self.circles {
            circle.draw(t, base);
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

    /// Where the row's middle and lower edge are from the middle of the screen, below the capsule.
    fn base(&self) -> NSPoint {
        let shift = place::shift(self.area);
        NSPoint::new(shift.x, self.area.origin.y + LIFT + shift.y)
    }

    /// The capsule has been moved: the row goes with it.
    pub fn follow(&mut self) {
        let (t, base) = (self.moved.elapsed().as_secs_f64(), self.base());
        for circle in &mut self.circles {
            circle.draw(t, base);
        }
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
        let base = self.base();
        for circle in &mut self.circles {
            circle.draw(0.0, base);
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
    fn new(
        id: u64,
        key: Option<&str>,
        state: DotState,
        text: &str,
        hooks: Hooks,
        mtm: MainThreadMarker,
    ) -> Circle {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(SIZE, SIZE));
        let (panel, _, tint) = glass_panel(frame, mtm);
        panel.setIgnoresMouseEvents(false);
        panel.setAlphaValue(0.0);

        let layer = tint.layer().expect("the tint view draws in a layer");
        let track = arc(0.2);
        let ring = arc(1.0);
        let activity = arc(1.0);
        layer.addSublayer(&track);
        layer.addSublayer(&ring);
        layer.addSublayer(&activity);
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
        let kind = match key {
            Some(key) if key.starts_with("command:") => Kind::Command,
            Some(_) => Kind::Session,
            None => Kind::Report,
        };
        let mut circle = Circle {
            id,
            key: key.map(str::to_owned),
            kind,
            state,
            panel,
            track,
            ring,
            activity,
            dot,
            label,
            open: snap(SIZE + width + TEXT_END),
            left: SHOWN,
            running: None,
            run: 0,
            leaving: false,
            from: pose,
            now: pose,
            to: pose,
        };
        circle.show_state();
        circle
    }

    /// Whether the point `at` on the screen is on the circle.
    fn holds(&self, at: NSPoint) -> bool {
        let frame = self.panel.frame();
        (frame.origin.x..frame.origin.x + frame.size.width).contains(&at.x)
            && (frame.origin.y..frame.origin.y + frame.size.height).contains(&at.y)
    }

    /// Changes its state and its line, keeping the countdown if it was already running.
    fn set_dot(&mut self, state: DotState, text: &str, hooks: Hooks, hovered: bool) {
        if self.state.counts_down() && !state.counts_down() {
            self.stop_countdown();
        }
        self.state = state;
        self.set_line(text);
        self.show_state();
        if state.counts_down() && !hovered {
            self.start_countdown(hooks);
        }
    }

    fn set_line(&mut self, text: &str) {
        self.label.setStringValue(&NSString::from_str(text));
        self.label.sizeToFit();
        let fit = self.label.frame().size;
        let width = fit.width.min(TEXT_MAX);
        self.label.setFrame(NSRect::new(
            NSPoint::new(SIZE, (SIZE - fit.height) / 2.0),
            NSSize::new(width, fit.height),
        ));
        self.open = snap(SIZE + width + TEXT_END);
    }

    /// Shows the ring or the quiet activity that goes with its state.
    fn show_state(&mut self) {
        let ring = self.state.counts_down() || self.state == DotState::NeedsYou;
        self.track.setHidden(!ring);
        self.ring.setHidden(!ring);
        self.activity.setHidden(!self.state.active());
        let dot_alpha = if self.state == DotState::Waiting {
            0.55
        } else {
            1.0
        };
        let (r, g, b) = dot_color(self.state);
        let dot_color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, 1.0);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.dot.setBackgroundColor(Some(&dot_color.CGColor()));
        self.dot.setOpacity(dot_alpha);
        if self.state == DotState::NeedsYou {
            self.ring.removeAllAnimations();
            self.ring.setStrokeEnd(1.0);
        }
        CATransaction::commit();
        self.animate_activity();
    }

    /// Breathes quietly in place of the ring while waiting or working; still with Reduce Motion.
    fn animate_activity(&self) {
        self.activity.removeAllAnimations();
        if !self.state.active() {
            return;
        }
        let (low, high, period) = match self.state {
            DotState::Waiting => (0.15, 0.5, 2.2),
            _ => (0.3, 0.9, 1.1),
        };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.activity.setOpacity(if motion::reduce_motion() {
            if self.state == DotState::Waiting {
                0.3
            } else {
                0.55
            }
        } else {
            high as f32
        });
        CATransaction::commit();
        if motion::reduce_motion() {
            return;
        }
        let animation = CABasicAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
        // SAFETY: a layer's opacity is a number.
        unsafe {
            animation.setFromValue(Some(&NSNumber::new_f64(low)));
            animation.setToValue(Some(&NSNumber::new_f64(high)));
        }
        animation.setDuration(period);
        animation.setAutoreverses(true);
        animation.setRepeatCount(f32::INFINITY);
        self.activity
            .addAnimation_forKey(&animation, Some(ns_string!("activity")));
    }

    /// Lets the countdown run on from the time left. The window server turns the ring.
    fn start_countdown(&mut self, hooks: Hooks) {
        if !self.state.counts_down() || self.running.is_some() || self.leaving {
            return;
        }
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
        self.set_ring(if self.state.counts_down() {
            share(self.left)
        } else {
            1.0
        });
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

    /// Draws it `t` seconds into its motion, with the row at `base`.
    fn draw(&mut self, t: f64, base: NSPoint) {
        let t = if motion::reduce_motion() {
            motion::MORPH
        } else {
            t
        };
        let step = |from, to| motion::morph(t, from, to);
        self.now = Pose {
            centre: step(self.from.centre, self.to.centre),
            width: step(self.from.width, self.to.width),
            text: step(self.from.text, self.to.text),
            alpha: step(self.from.alpha, self.to.alpha),
        };
        let width = snap(self.now.width);
        let x = (self.now.centre + base.x - width / 2.0).round();
        let frame = NSRect::new(NSPoint::new(x, base.y), NSSize::new(width, SIZE));
        self.panel.setFrame_display(frame, true);
        self.panel.setAlphaValue(self.now.alpha);
        self.label.setAlphaValue(self.now.text);
    }
}

/// The key of the tmux window a click on a dot in `state` opens: a working dot with a lasting
/// key, and no other.
fn clicked_key<'a>(state: DotState, key: Option<&'a str>) -> Option<&'a str> {
    match (state, key) {
        (DotState::Working, Some(key)) => Some(key),
        _ => None,
    }
}

/// The colour of the dot in state `state`: green once completed well, white otherwise.
fn dot_color(state: DotState) -> (f64, f64, f64) {
    if state == DotState::Done {
        GREEN
    } else {
        (1.0, 1.0, 1.0)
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

    #[test]
    fn live_dots_keep_their_place_and_only_finished_ones_count_down() {
        for live in [DotState::Waiting, DotState::Working, DotState::NeedsYou] {
            assert!(live.live(), "{live:?}");
            assert!(!live.counts_down(), "{live:?}");
        }
        for finished in [DotState::Done, DotState::Failed] {
            assert!(!finished.live(), "{finished:?}");
            assert!(finished.counts_down(), "{finished:?}");
        }
        assert!(DotState::Waiting.active() && DotState::Working.active());
        assert!(!DotState::Done.active());
        assert!(!DotState::Failed.active());
        assert!(!DotState::NeedsYou.active());
    }

    #[test]
    fn only_a_working_dot_is_clickable() {
        assert_eq!(
            clicked_key(DotState::Working, Some("session:tally-1")),
            Some("session:tally-1")
        );
        assert_eq!(clicked_key(DotState::Working, None), None);
        for state in [
            DotState::Waiting,
            DotState::Done,
            DotState::Failed,
            DotState::NeedsYou,
        ] {
            assert_eq!(clicked_key(state, Some("session:tally-1")), None, "{state:?}");
        }
    }

    #[test]
    fn only_a_completed_dot_is_green() {
        let (r, g, b) = dot_color(DotState::Done);
        assert!(g > r && g > b && g > 0.7);
        for state in [
            DotState::Waiting,
            DotState::Working,
            DotState::Failed,
            DotState::NeedsYou,
        ] {
            assert_eq!(dot_color(state), (1.0, 1.0, 1.0), "{state:?}");
        }
    }
}
