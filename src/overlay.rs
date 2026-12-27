//! The small glass pill near the bottom of the screen: a waveform while listening and writing,
//! or a short message. It unfolds when listening starts, contracts while a thin dash glides out
//! and back as it transcribes, and closes into a dot when the text has landed. A status or a
//! question or a reply morphs it from whatever size it has. It never takes focus, and takes the
//! pointer only for a reply too long to show at once, which scrolls.
//! Main thread only.

use crate::audio;
use crate::content::Content;
use crate::motion::{self, Line};
use crate::session::{AskPhase, Status};
use crate::waveform::{self, WAVE_PADDING, Waveform};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBeep, NSColor, NSPanel, NSScreen, NSStatusWindowLevel, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSTimer};
use objc2_quartz_core::{CALayer, CATransaction};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

pub(crate) const HEIGHT: f64 = 40.0;
/// Distance from the bottom of the usable screen.
pub(crate) const BOTTOM: f64 = 48.0;
/// Width of the line around the capsule.
pub(crate) const OUTLINE: f64 = 2.0;
/// The outline colour, #181818.
const OUTLINE_RED_GREEN_BLUE: f64 = 24.0 / 255.0;
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// How long a full reply card stays up before folding into one compact line.
const REPLY_TIME: Duration = Duration::from_secs(30);
/// Seconds between waveform steps. The timer runs only while the microphone is open.
const TICK: f64 = 0.05;
/// Seconds between frames of the pill's motion: every refresh of a 120 Hz screen. The timer runs
/// only while something moves.
pub(crate) const FRAME: f64 = 1.0 / 120.0;

/// What the overlay calls back on the main thread, where its owner can reach it.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// Message number `.0` has been up long enough: call `expire`.
    pub expire: fn(u64),
    /// Reply number `.0` has been up long enough: call `expire_reply`.
    pub expire_reply: fn(u64),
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
    /// Opening to the full capsule, from the circle or from what was showing.
    Enter { start: Instant, from: NSSize },
    /// Changing from one size to the size of the content, which fades in.
    Morph { start: Instant, from: NSSize },
    /// Fading away as it is.
    Fade { start: Instant },
    /// Contracted to processing width with the dash gliding out and back, since the key was
    /// released. On a question card the card stays and the bars at its foot contract instead.
    Process {
        start: Instant,
        /// The width the capsule had when processing began.
        from: f64,
        /// The text has landed; the exit starts once the floor has passed.
        done: bool,
        card: bool,
    },
    /// Returning to the centre, gathering into the blob and fading away.
    Exit {
        start: Instant,
        /// Where the dash was, from the capsule's centre, when the exit began.
        offset: f64,
        /// The size the capsule had when the exit began.
        from: NSSize,
        /// The exit started from a text label with no dash showing yet.
        label: bool,
    },
}

impl Anim {
    /// When the motion began; `None` when nothing moves.
    fn start(&self) -> Option<Instant> {
        match *self {
            Anim::Still => None,
            Anim::Enter { start, .. }
            | Anim::Morph { start, .. }
            | Anim::Fade { start }
            | Anim::Process { start, .. }
            | Anim::Exit { start, .. } => Some(start),
        }
    }
}

pub struct Overlay {
    panel: Retained<NSPanel>,
    waveform: Waveform,
    /// The view the content goes in.
    tint: Retained<NSView>,
    /// The text or card on show, and the one before it while it fades out.
    content: Option<Content>,
    outgoing: Option<Content>,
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
    /// The tokens written for the command under way, shown beside its progress.
    tokens: Option<String>,
}

impl Overlay {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Overlay {
        let frame = pill_frame(waveform::WIDTH, WAVE_PADDING);
        let (panel, glass, tint) = glass_panel(frame, mtm);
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
        Overlay {
            panel,
            waveform,
            tint,
            content: None,
            outgoing: None,
            timer: None,
            motion_timer: None,
            line,
            glass,
            tint_layer,
            hooks,
            shown: 0,
            anim: Anim::Still,
            bars_hidden: false,
            tokens: None,
        }
    }

    /// Counts the tokens written so far beside the progress on show. Only the number changes: the
    /// text and its light stay as they are.
    pub fn tokens(&mut self, tokens: String) {
        if let Some(content) = self.content.as_mut()
            && content.count(&tokens, self.panel.mtm())
            && self.staying()
        {
            match self.anim {
                // Under way to the old size: it ends at the new one.
                Anim::Morph { .. } => {}
                _ => {
                    self.anim = Anim::Morph {
                        start: Instant::now(),
                        from: self.panel.frame().size,
                    };
                }
            }
            self.motion_tick();
            self.start_motion_timer();
        }
        self.tokens = Some(tokens);
    }

    /// Shows `status`. A message leaves by itself.
    pub fn show(&mut self, status: &Status) {
        self.change(status);
        let scrolls = self.staying() && self.content.as_ref().is_some_and(|c| c.scrolls);
        self.panel.setIgnoresMouseEvents(!scrolls);
    }

    fn change(&mut self, status: &Status) {
        self.shown += 1;
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        // A question only comes in between.
        if !matches!(status, Status::Progress(_) | Status::Question(_)) {
            self.tokens = None;
        }
        match status {
            Status::Idle => {
                self.fade_out();
            }
            Status::Done => {
                // A pill that was hidden meanwhile stays hidden.
                if !self.panel.isVisible() {
                    self.cancel_motion();
                    return;
                }
                match self.anim {
                    Anim::Process {
                        start, from, card, ..
                    } => {
                        let elapsed = start.elapsed().as_secs_f64();
                        if motion::floor_wait(elapsed) <= 0.0 {
                            self.start_exit(Instant::now());
                        } else {
                            self.anim = Anim::Process {
                                start,
                                from,
                                done: true,
                                card,
                            };
                        }
                    }
                    Anim::Exit { .. } | Anim::Fade { .. } => {}
                    _ => self.start_exit(Instant::now()),
                }
            }
            Status::Listening | Status::CommandListening => {
                let command = matches!(status, Status::CommandListening);
                // Upgrading a dictation to a command keeps the unfold already under way.
                let already = self.panel.isVisible()
                    && self.content.is_none()
                    && !self.bars_hidden
                    && !self.waveform.layer.isHidden()
                    && matches!(self.anim, Anim::Enter { .. } | Anim::Still);
                self.restore_capsule();
                self.waveform.set_command(command);
                if already {
                    self.start_timer();
                    return;
                }
                let from = self.shown_size();
                self.waveform.clear();
                self.show_waveform();
                self.retire_content();
                self.anim = Anim::Enter {
                    start: Instant::now(),
                    from,
                };
                self.motion_tick();
                self.panel.orderFrontRegardless();
                self.start_motion_timer();
                self.start_timer();
            }
            Status::Progress(text) => {
                let mut content = Content::text(text, true, self.panel.mtm());
                if let Some(tokens) = &self.tokens {
                    content.count(tokens, self.panel.mtm());
                }
                self.present(content);
            }
            Status::Writing => {
                // A very short hold may still be unfolding, or a previous exit still closing:
                // carry on from the capsule's current width.
                let from = if self.panel.isVisible() {
                    self.panel.frame().size.width
                } else {
                    motion::FULL
                };
                self.restore_capsule();
                self.retire_content();
                self.show_waveform();
                self.anim = Anim::Process {
                    start: Instant::now(),
                    from,
                    done: false,
                    card: false,
                };
                self.motion_tick();
                self.start_motion_timer();
            }
            Status::Message { text, beep } => {
                let content = Content::text(text, false, self.panel.mtm());
                self.present(content);
                if *beep {
                    NSBeep();
                }
                let shown = self.shown;
                let expire = self.hooks.expire;
                let when = DispatchTime::try_from(MESSAGE_TIME).unwrap_or(DispatchTime::NOW);
                let _ = DispatchQueue::main().after(when, move || expire(shown));
            }
            Status::Reply(view) => {
                // The card stays as it is, scrolled where it was, when only the microphone opens
                // or closes.
                if self.staying() && self.content.as_mut().is_some_and(|c| c.relisten(view)) {
                    self.anim = Anim::Morph {
                        start: Instant::now(),
                        from: self.panel.frame().size,
                    };
                    self.start_motion_timer();
                } else {
                    let content = Content::reply(view, self.panel.mtm());
                    self.present(content);
                }
                if view.listening {
                    self.waveform.set_command(true);
                    self.waveform.clear();
                    self.show_waveform();
                    self.motion_tick();
                    self.start_timer();
                }
                // A full card folds after half a minute; a collapsed one has no timer left.
                if !view.collapsed && !view.listening {
                    let shown = self.shown;
                    let expire_reply = self.hooks.expire_reply;
                    let when = DispatchTime::try_from(REPLY_TIME).unwrap_or(DispatchTime::NOW);
                    let _ = DispatchQueue::main().after(when, move || expire_reply(shown));
                }
            }
            Status::Question(view) => {
                if let Some(content) = self.content.as_mut()
                    && content.reselect(view)
                {
                    return;
                }
                let content = Content::question(view, self.panel.mtm());
                self.present(content);
                match view.phase {
                    AskPhase::Idle => {}
                    // A spoken answer looks just like dictation, at the foot of the card.
                    AskPhase::Listening => {
                        self.waveform.set_command(false);
                        self.waveform.clear();
                        self.show_waveform();
                        self.motion_tick();
                        self.start_timer();
                    }
                    AskPhase::Writing => {
                        self.show_waveform();
                        self.anim = Anim::Process {
                            start: Instant::now(),
                            from: motion::FULL,
                            done: false,
                            card: true,
                        };
                        self.motion_tick();
                    }
                }
            }
        }
    }

    /// Brings up `content`, morphing the capsule from the size it has to the content's. A pill
    /// that was hidden opens from the circle.
    fn present(&mut self, content: Content) {
        let from = self.shown_size();
        if self.bars_hidden || !self.staying() {
            self.hide_waveform();
        }
        self.restore_capsule();
        // The same question in another phase changes in place.
        let asked = content.asked();
        let same = asked.is_some() && self.content.as_ref().and_then(Content::asked) == asked;
        self.retire_content();
        if same && let Some(old) = self.outgoing.take() {
            old.view.removeFromSuperview();
        }
        content.view.setAlphaValue(if same { 1.0 } else { 0.0 });
        self.tint.addSubview(&content.view);
        self.content = Some(content);
        self.anim = Anim::Morph {
            start: Instant::now(),
            from,
        };
        self.motion_tick();
        self.panel.orderFrontRegardless();
        self.start_motion_timer();
    }

    /// The capsule's size now, or the circle it opens from when it is hidden or on its way out.
    fn shown_size(&self) -> NSSize {
        if self.staying() {
            self.panel.frame().size
        } else {
            NSSize::new(motion::BLOB, HEIGHT)
        }
    }

    /// Whether the pill is up and not already leaving.
    fn staying(&self) -> bool {
        self.panel.isVisible() && !matches!(self.anim, Anim::Exit { .. } | Anim::Fade { .. })
    }

    /// Starts the content on show fading out, dropping one that was still doing so. What a hidden
    /// or leaving pill holds is dropped at once, so it does not flash back up.
    fn retire_content(&mut self) {
        if !self.staying() {
            self.drop_content();
            return;
        }
        if let Some(content) = self.content.take()
            && let Some(old) = self.outgoing.replace(content)
        {
            old.view.removeFromSuperview();
        }
    }

    /// Removes every text and card at once.
    fn drop_content(&mut self) {
        for content in self.content.take().into_iter().chain(self.outgoing.take()) {
            content.view.removeFromSuperview();
        }
    }

    /// Fades the outgoing content, `t` seconds into a motion.
    fn fade_outgoing(&mut self, t: f64) {
        let alpha = motion::leaving_alpha(t);
        if alpha > 0.0 {
            if let Some(content) = &self.outgoing {
                content.view.setAlphaValue(alpha);
            }
        } else if let Some(content) = self.outgoing.take() {
            content.view.removeFromSuperview();
        }
    }

    /// Shows the bars again after a text, a card or a merge hid them.
    fn show_waveform(&mut self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.waveform.layer.setHidden(false);
        CATransaction::commit();
        self.bars_hidden = false;
    }

    /// Hides the bars, and leaves them at rest for the next recording.
    fn hide_waveform(&mut self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.waveform.layer.setHidden(true);
        CATransaction::commit();
    }

    /// Fades the pill away as it is.
    fn fade_out(&mut self) {
        if !self.panel.isVisible() || matches!(self.anim, Anim::Fade { .. } | Anim::Exit { .. }) {
            return;
        }
        self.anim = Anim::Fade {
            start: Instant::now(),
        };
        self.start_motion_timer();
    }

    /// One frame of whatever the pill is animating. Redraws from the clock, so a late frame
    /// never stretches the motion.
    pub fn motion_tick(&mut self) {
        let now = Instant::now();
        if let Some(start) = self.anim.start() {
            self.fade_outgoing(start.elapsed().as_secs_f64());
        }
        match self.anim {
            Anim::Still => self.stop_motion_timer(),
            Anim::Enter { start, from } => {
                let t = start.elapsed().as_secs_f64();
                let width = snap(motion::enter_width_from(t, from.width));
                self.place(width, motion::enter_height_from(t, from.height));
                self.waveform.frame(width, motion::enter_reveal(t), true);
                if t >= motion::ENTER {
                    self.anim = Anim::Still;
                    self.stop_motion_timer();
                }
            }
            Anim::Morph { start, from } => {
                let t = start.elapsed().as_secs_f64();
                let Some(content) = &self.content else {
                    self.anim = Anim::Still;
                    return;
                };
                let to = content.size;
                if content.view.alphaValue() < 1.0 {
                    content.view.setAlphaValue(motion::arriving_alpha(t));
                }
                let width = snap(motion::morph(t, from.width, to.width));
                self.place(width, motion::morph(t, from.height, to.height));
                if !self.waveform.layer.isHidden() {
                    // The bars of a recording that just ended leave with the old content.
                    let listening = content.listening();
                    let alpha = if listening {
                        motion::enter_reveal(t)
                    } else {
                        motion::leaving_alpha(t)
                    };
                    self.waveform
                        .frame(width.min(motion::FULL), alpha, listening);
                    self.waveform.centre_on(width / 2.0);
                    if !listening && alpha <= 0.0 {
                        self.hide_waveform();
                    }
                }
                if t >= motion::MORPH {
                    self.anim = Anim::Still;
                    self.stop_motion_timer();
                }
            }
            Anim::Fade { start } => {
                let t = start.elapsed().as_secs_f64();
                let alpha = motion::leaving_alpha(t);
                motion::set_alpha(&self.glass, alpha);
                motion::set_alpha(&self.tint_layer, alpha);
                if alpha <= 0.0 {
                    self.finish_exit();
                }
            }
            Anim::Process {
                start,
                from,
                done,
                card,
            } => {
                let t = start.elapsed().as_secs_f64();
                let width = snap(motion::processing_width(t, from));
                let size = match &self.content {
                    Some(content) if card => content.size,
                    _ => NSSize::new(width, HEIGHT),
                };
                self.place(size.width, size.height);
                let centre = snap(size.width) / 2.0;
                if t < motion::MERGE {
                    self.waveform
                        .collapse(width, motion::merge(t), motion::merge_alpha(t));
                    self.waveform.centre_on(centre);
                    let scale = motion::line_in(t);
                    self.line.place(
                        centre,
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
                    let x = centre - width / 2.0 + motion::line_x(t, width);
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
                let width = snap(motion::exit_width_from(t, from.width));
                self.place(width, motion::exit_height_from(t, from.height));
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
        let label = !matches!(self.anim, Anim::Process { .. });
        let size = self.panel.frame().size;
        self.retire_content();
        let (offset, from) = match self.anim {
            Anim::Process { start, from, .. } => {
                let t = start.elapsed().as_secs_f64();
                let width = motion::processing_width(t, from);
                (motion::line_x(t, width) - width / 2.0, size)
            }
            _ => {
                // A command's status label: the bars were hidden when it went up; leave them
                // hidden and gather from the width the capsule has now.
                self.waveform.collapse(motion::PROCESSING, 1.0, 0.0);
                (0.0, size)
            }
        };
        self.restore_capsule();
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
        self.drop_content();
        self.restore_capsule();
        self.waveform.clear();
        self.place(motion::FULL, HEIGHT);
    }

    /// Hides the message shown as number `shown`, if it is still up.
    pub fn expire(&mut self, shown: u64) {
        if self.shown == shown {
            self.fade_out();
        }
    }

    /// Whether status number `shown` is still the one on screen.
    pub fn showing(&self, shown: u64) -> bool {
        self.shown == shown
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

    /// Sizes and places the capsule, centred near the bottom of the main screen, and keeps what
    /// it holds in its middle.
    fn place(&self, width: f64, height: f64) {
        let mut frame = NSRect::new(NSPoint::ZERO, NSSize::new(snap(width), height.round()));
        self.centre(&mut frame);
        self.panel.setFrame_display(frame, true);
        for content in self.content.iter().chain(&self.outgoing) {
            content.centre(frame.size.width);
        }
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

/// A clear panel at `frame` that floats over every app and takes no focus, filled by dark glass
/// with round ends and the capsule's outline: the panel, its glass, and the tint to draw in.
pub(crate) fn glass_panel(
    frame: NSRect,
    mtm: MainThreadMarker,
) -> (
    Retained<NSPanel>,
    Retained<NSVisualEffectView>,
    Retained<NSView>,
) {
    let radius = frame.size.height / 2.0;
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
    round(&glass, radius, &NSColor::clearColor());
    panel.setContentView(Some(&glass));
    let tint = NSView::initWithFrame(NSView::alloc(mtm), frame);
    tint.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    round(&tint, radius, &NSColor::colorWithWhite_alpha(0.0, 0.62));
    outline(&tint);
    glass.addSubview(&tint);
    (panel, glass, tint)
}

/// The pill around content of `width` with `padding` on each side, at the origin.
fn pill_frame(width: f64, padding: f64) -> NSRect {
    let size = NSSize::new((width + 2.0 * padding).ceil(), HEIGHT);
    NSRect::new(NSPoint::ZERO, size)
}

/// The nearest even width. The capsule then grows by a whole point on each side at a time, so its
/// centre never shifts while it moves.
pub(crate) fn snap(width: f64) -> f64 {
    (width / 2.0).round() * 2.0
}

/// Gives `view` a filled background with round ends.
fn round(view: &NSView, radius: f64, color: &NSColor) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(radius);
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
    use crate::content::PADDING;

    #[test]
    fn widths_snap_to_whole_points_on_each_side() {
        assert_eq!(snap(motion::FULL), motion::FULL);
        assert_eq!(snap(101.2), 102.0);
        assert_eq!(snap(100.9), 100.0);
    }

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
