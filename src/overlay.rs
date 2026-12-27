//! The small glass pill near the bottom of the screen: a waveform while listening and writing,
//! or a short message. It unfolds when listening starts, contracts while a thin dash glides out
//! and back as it transcribes, and closes into a dot when the text has landed. It never takes focus or clicks.
//! Main thread only.

use crate::audio;
use crate::motion::{self, Line};
use crate::session::Status;
use crate::waveform::{self, WAVE_PADDING, Waveform};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBeep, NSColor, NSFont, NSPanel, NSScreen, NSStatusWindowLevel,
    NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
    NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{
    NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};
use objc2_quartz_core::{CALayer, CATransaction};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

pub(crate) const HEIGHT: f64 = 40.0;
/// Side padding around a message.
const PADDING: f64 = 22.0;
/// Distance from the bottom of the usable screen.
const BOTTOM: f64 = 48.0;
/// Width of the line around the capsule.
pub(crate) const OUTLINE: f64 = 3.0;
/// The outline colour, #181818.
const OUTLINE_RED_GREEN_BLUE: f64 = 24.0 / 255.0;
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// Seconds between waveform steps. The timer runs only while the microphone is open.
const TICK: f64 = 0.05;
/// Seconds between frames of the pill's motion.
const FRAME: f64 = 1.0 / 60.0;

/// What the overlay calls back on the main thread, where its owner can reach it.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// Message number `.0` has been up long enough: call `expire`.
    pub expire: fn(u64),
    /// Time for the next waveform step: call `tick`.
    pub tick: fn(),
    /// Time for the next motion frame: call `motion_tick`.
    pub motion: fn(),
}

/// What the pill is doing right now, and since when.
#[derive(Clone, Copy)]
enum Anim {
    /// Still: listening after its unfold, or a message.
    Still,
    /// Opening from the circle to the full capsule.
    Enter { start: Instant },
    /// Contracted to processing width with the dash gliding out and back, since the key was released.
    Process {
        start: Instant,
        /// The width the capsule had when processing began.
        from: f64,
        /// The text has landed; the exit starts once the floor has passed.
        done: bool,
    },
    /// Returning to the centre, gathering into the blob and fading away.
    Exit {
        start: Instant,
        /// Where the dash was, from the capsule's centre, when the exit began.
        offset: f64,
        /// The width the capsule had when the exit began.
        from: f64,
        /// The exit started from a text label with no dash showing yet.
        label: bool,
    },
}

pub struct Overlay {
    panel: Retained<NSPanel>,
    waveform: Waveform,
    label: Retained<NSTextField>,
    timer: Option<Retained<NSTimer>>,
    motion_timer: Option<Retained<NSTimer>>,
    line: Line,
    /// The capsule's glass and its tint, which fade at the end of a dictation.
    glass: Retained<CALayer>,
    tint_layer: Retained<CALayer>,
    hooks: Hooks,
    /// Counts status changes, so a message's timer never hides what came after it.
    shown: u64,
    anim: Anim,
    /// The bars have been hidden since they merged into the dash.
    bars_hidden: bool,
}

impl Overlay {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Overlay {
        let frame = pill_frame(waveform::WIDTH, WAVE_PADDING);
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSStatusWindowLevel);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        // The shadow would draw a hard line around the pill.
        panel.setHasShadow(false);
        panel.setIgnoresMouseEvents(true);
        panel.setHidesOnDeactivate(false);
        panel.setAppearance(
            NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
        );
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // The panel stretches its content view, and the glass its tint.
        let glass = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
        glass.setMaterial(NSVisualEffectMaterial::HUDWindow);
        glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        glass.setState(NSVisualEffectState::Active);
        round(&glass, &NSColor::clearColor());
        panel.setContentView(Some(&glass));
        let tint = NSView::initWithFrame(NSView::alloc(mtm), frame);
        tint.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        round(&tint, &NSColor::colorWithWhite_alpha(0.0, 0.62));
        outline(&tint);
        glass.addSubview(&tint);
        let waveform = Waveform::new(HEIGHT / 2.0);
        let line = Line::new();
        let tint_layer = tint
            .layer()
            .expect("the tint view draws its background in a layer");
        tint_layer.addSublayer(&waveform.layer);
        tint_layer.addSublayer(&line.layer);
        let glass = glass
            .layer()
            .expect("the glass view is told to use a layer");
        let label = NSTextField::labelWithString(&NSString::new(), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        label.setTextColor(Some(&NSColor::whiteColor()));
        tint.addSubview(&label);
        Overlay {
            panel,
            waveform,
            label,
            timer: None,
            motion_timer: None,
            line,
            glass,
            tint_layer,
            hooks,
            shown: 0,
            anim: Anim::Still,
            bars_hidden: false,
        }
    }

    /// Shows `status`. A message leaves by itself.
    pub fn show(&mut self, status: &Status) {
        self.shown += 1;
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        match status {
            Status::Idle => {
                self.cancel_motion();
                self.restore_capsule();
                self.waveform.clear();
                self.panel.orderOut(None);
            }
            Status::Done => {
                // A pill that was hidden meanwhile stays hidden.
                if !self.panel.isVisible() {
                    self.cancel_motion();
                    return;
                }
                match self.anim {
                    Anim::Process { start, from, .. } => {
                        let elapsed = start.elapsed().as_secs_f64();
                        if motion::floor_wait(elapsed) <= 0.0 {
                            self.start_exit(Instant::now());
                        } else {
                            self.anim = Anim::Process {
                                start,
                                from,
                                done: true,
                            };
                        }
                    }
                    Anim::Exit { .. } => {}
                    _ => self.start_exit(Instant::now()),
                }
            }
            Status::Listening | Status::CommandListening => {
                let command = matches!(status, Status::CommandListening);
                // Upgrading a dictation to a command keeps the unfold already under way.
                let already = self.panel.isVisible()
                    && !self.bars_hidden
                    && !self.waveform.layer.isHidden()
                    && matches!(self.anim, Anim::Enter { .. } | Anim::Still);
                self.restore_capsule();
                self.waveform.set_command(command);
                self.label.setHidden(true);
                if already {
                    self.start_timer();
                    return;
                }
                self.waveform.clear();
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                self.waveform.layer.setHidden(false);
                CATransaction::commit();
                self.panel.orderFrontRegardless();
                self.bars_hidden = false;
                let start = Instant::now();
                self.anim = Anim::Enter { start };
                self.place_capsule(motion::BLOB);
                self.waveform
                    .frame(motion::BLOB, motion::enter_reveal(0.0), true);
                self.start_motion_timer();
                self.start_timer();
            }
            Status::Progress(text) => {
                self.present_progress(text);
            }
            Status::Writing => {
                // A very short hold may still be unfolding, or a previous exit still closing:
                // carry on from the capsule's current width.
                let from = match self.anim {
                    Anim::Enter { start } => motion::enter_width(start.elapsed().as_secs_f64()),
                    Anim::Exit { start, from, .. } => {
                        motion::exit_width_from(start.elapsed().as_secs_f64(), from)
                    }
                    _ => motion::FULL,
                };
                self.restore_capsule();
                self.label.setHidden(true);
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                self.waveform.layer.setHidden(false);
                CATransaction::commit();
                self.bars_hidden = false;
                self.anim = Anim::Process {
                    start: Instant::now(),
                    from,
                    done: false,
                };
                self.motion_tick();
                self.start_motion_timer();
            }
            Status::Message { text, beep } => {
                self.cancel_motion();
                self.restore_capsule();
                self.present_message(text);
                if *beep {
                    NSBeep();
                }
                let shown = self.shown;
                let expire = self.hooks.expire;
                let when = DispatchTime::try_from(MESSAGE_TIME).unwrap_or(DispatchTime::NOW);
                let _ = DispatchQueue::main().after(when, move || expire(shown));
            }
        }
    }

    /// One frame of whatever the pill is animating. Redraws from the clock, so a late frame
    /// never stretches the motion.
    pub fn motion_tick(&mut self) {
        let now = Instant::now();
        match self.anim {
            Anim::Still => self.stop_motion_timer(),
            Anim::Enter { start } => {
                let t = start.elapsed().as_secs_f64();
                let width = motion::enter_width(t);
                let reveal = motion::enter_reveal(t);
                self.place_capsule(width);
                self.waveform.frame(width, reveal, true);
                if t >= motion::ENTER {
                    self.place_capsule(motion::FULL);
                    self.waveform.frame(motion::FULL, 1.0, true);
                    self.anim = Anim::Still;
                    self.stop_motion_timer();
                }
            }
            Anim::Process { start, from, done } => {
                let t = start.elapsed().as_secs_f64();
                let width = motion::processing_width(t, from);
                self.place_capsule(width);
                if t < motion::MERGE {
                    self.waveform
                        .collapse(width, motion::merge(t), motion::merge_alpha(t));
                    let scale = motion::line_in(t);
                    self.line.place(
                        width / 2.0,
                        HEIGHT / 2.0,
                        motion::LINE_WIDTH * scale,
                        motion::LINE_HEIGHT * scale,
                        motion::line_in_alpha(t),
                    );
                } else {
                    // Make sure not a trace of the bars outlives the merge.
                    if !self.bars_hidden {
                        self.waveform.hide();
                        self.bars_hidden = true;
                    }
                    let x = motion::line_x(t, width);
                    self.line.place(
                        x,
                        HEIGHT / 2.0,
                        motion::LINE_WIDTH,
                        motion::LINE_HEIGHT,
                        1.0,
                    );
                }
                if done && motion::floor_wait(t) <= 0.0 {
                    self.start_exit(now);
                }
            }
            Anim::Exit {
                start,
                offset,
                from,
                label,
            } => {
                let t = start.elapsed().as_secs_f64();
                let width = motion::exit_width_from(t, from);
                self.place_capsule(width);
                let home = 1.0 - motion::return_home(t);
                let scale = motion::dot_scale(t);
                self.line.place(
                    width / 2.0 + offset * home,
                    HEIGHT / 2.0,
                    motion::line_width(t) * scale,
                    motion::line_height(t) * scale,
                    motion::exit_line_alpha(t, label),
                );
                let alpha = motion::exit_alpha(t);
                motion::set_alpha(&self.glass, alpha);
                motion::set_alpha(&self.tint_layer, alpha);
                if t >= motion::EXIT {
                    self.finish_exit();
                }
            }
        }
    }

    /// Begins the exit from the contracted capsule, with the dash where its glide left it.
    fn start_exit(&mut self, now: Instant) {
        self.label.setHidden(true);
        let label = matches!(self.anim, Anim::Still);
        let (offset, from) = match self.anim {
            Anim::Process { start, from, .. } => {
                let t = start.elapsed().as_secs_f64();
                let width = motion::processing_width(t, from);
                (motion::line_x(t, width) - width / 2.0, width)
            }
            _ => {
                // A command's status label: the bars were hidden when it went up; leave them
                // hidden and gather from the width the capsule has now.
                self.waveform.collapse(motion::PROCESSING, 1.0, 0.0);
                (0.0, self.panel.frame().size.width.max(motion::BLOB))
            }
        };
        self.restore_capsule();
        self.place_capsule(from);
        self.anim = Anim::Exit {
            start: now,
            offset,
            from,
            label,
        };
        self.motion_tick();
        self.start_motion_timer();
    }

    /// Hides the pill at the end of the exit and leaves everything ready for the next status.
    fn finish_exit(&mut self) {
        self.panel.orderOut(None);
        self.stop_motion_timer();
        self.anim = Anim::Still;
        self.restore_capsule();
        self.waveform.clear();
        self.place_capsule(motion::FULL);
    }

    /// Hides the message shown as number `shown`, if it is still up.
    pub fn expire(&mut self, shown: u64) {
        if self.shown == shown {
            self.panel.orderOut(None);
        }
    }

    /// Adds the microphone's level to the waveform.
    pub fn tick(&mut self) {
        self.waveform.push(audio::level());
    }

    fn start_timer(&mut self) {
        let tick = self.hooks.tick;
        let block = RcBlock::new(move |_: NonNull<NSTimer>| tick());
        // SAFETY: scheduled on the main run loop, so the block runs on the main thread.
        self.timer = Some(unsafe {
            NSTimer::scheduledTimerWithTimeInterval_repeats_block(TICK, true, &block)
        });
    }

    fn start_motion_timer(&mut self) {
        if self.motion_timer.is_some() {
            return;
        }
        let motion = self.hooks.motion;
        let block = RcBlock::new(move |_: NonNull<NSTimer>| motion());
        // SAFETY: called on the main thread, where the run loop and its block live.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(FRAME, true, &block);
            // The common modes, so the motion also runs while a menu is held open.
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            self.motion_timer = Some(timer);
        }
    }

    fn stop_motion_timer(&mut self) {
        if let Some(timer) = self.motion_timer.take() {
            timer.invalidate();
        }
    }

    fn cancel_motion(&mut self) {
        self.stop_motion_timer();
        self.anim = Anim::Still;
    }

    /// Puts the capsule's layers back to full opacity and hides the line.
    fn restore_capsule(&self) {
        motion::unfade(&self.glass);
        motion::unfade(&self.tint_layer);
        self.line.reset();
    }

    /// Sizes and places the capsule `width` wide, centred near the bottom of the main screen.
    fn place_capsule(&self, width: f64) {
        let mut frame = NSRect::new(NSPoint::ZERO, NSSize::new(width.ceil(), HEIGHT));
        self.centre(&mut frame);
        self.panel.setFrame_display(frame, true);
    }

    /// Shows a command's status as a label in a capsule as wide as the text, until the next one.
    fn present_progress(&mut self, text: &str) {
        self.cancel_motion();
        self.restore_capsule();
        self.waveform.clear();
        self.present_message(text);
    }

    /// Brings the pill up around a message, at the message's width.
    fn present_message(&self, text: &str) {
        self.label.setHidden(false);
        self.label.setStringValue(&NSString::from_str(text));
        self.label.sizeToFit();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.waveform.layer.setHidden(true);
        CATransaction::commit();
        let size = self.label.frame().size;
        let y = (HEIGHT - size.height) / 2.0;
        self.label.setFrameOrigin(NSPoint::new(PADDING, y));
        let mut frame = pill_frame(size.width, PADDING);
        self.centre(&mut frame);
        self.panel.setFrame_display(frame, true);
        self.panel.orderFrontRegardless();
    }

    /// Centres `frame` horizontally near the bottom of the main screen. The main screen is the
    /// one with the keyboard focus.
    fn centre(&self, frame: &mut NSRect) {
        if let Some(screen) = NSScreen::mainScreen(self.panel.mtm()) {
            let area = screen.visibleFrame();
            let x = area.origin.x + (area.size.width - frame.size.width) / 2.0;
            frame.origin = NSPoint::new(x.round(), area.origin.y + BOTTOM);
        }
    }
}

/// The pill around content of `width` with `padding` on each side, at the origin.
fn pill_frame(width: f64, padding: f64) -> NSRect {
    let size = NSSize::new((width + 2.0 * padding).ceil(), HEIGHT);
    NSRect::new(NSPoint::ZERO, size)
}

/// Gives `view` a filled background with round ends.
fn round(view: &NSView, color: &NSColor) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(HEIGHT / 2.0);
        layer.setMasksToBounds(true);
        layer.setBackgroundColor(Some(&color.CGColor()));
    }
}

/// Draws the capsule's outline just inside its edge.
fn outline(view: &NSView) {
    if let Some(layer) = view.layer() {
        let rgb = OUTLINE_RED_GREEN_BLUE;
        let color = NSColor::colorWithSRGBRed_green_blue_alpha(rgb, rgb, rgb, 1.0);
        layer.setBorderWidth(OUTLINE);
        layer.setBorderColor(Some(&color.CGColor()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waveform_capsule_is_as_wide_as_before() {
        let frame = pill_frame(waveform::WIDTH, WAVE_PADDING);
        // The old layout: 31 bars over 122 px in a pill with 22 px on each side.
        let old_width = 30.0 * 4.0 + 2.0 + 2.0 * PADDING;
        assert_eq!(frame.size.width, old_width);
        assert_eq!(frame.size.height, HEIGHT);
        // A message keeps its padding.
        assert_eq!(pill_frame(40.0, PADDING).size.width, 40.0 + 2.0 * PADDING);
    }

    #[test]
    fn a_full_bar_at_each_end_stays_inside_the_round_capsule() {
        let frame = pill_frame(waveform::WIDTH, WAVE_PADDING);
        let radius = HEIGHT / 2.0;
        // The centre of the round end on each side.
        for (bar, centre) in [(0, radius), (waveform::BARS - 1, frame.size.width - radius)] {
            let left = waveform::WAVE_PADDING + bar as f64 * waveform::PITCH;
            // The bar's corner farthest from the centre: its outer top corner.
            let corner_x = if bar == 0 {
                left
            } else {
                left + waveform::BAR_WIDTH
            };
            let dx = corner_x - centre;
            let dy = waveform::MAX_HEIGHT / 2.0;
            assert!((dx * dx + dy * dy).sqrt() <= radius);
        }
    }
}
