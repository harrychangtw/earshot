//! The small glass pill near the bottom of the screen: a waveform while listening and writing,
//! or a short message. It unfolds when listening starts, contracts while a thin dash glides out
//! and back as it transcribes, and closes into a dot when the text has landed or a reply has been
//! up long enough. When the user talks while a command is under way, the pill grows a second row:
//! the work on the first, the voice below it. A command that takes a while opens rows of what the
//! director does there instead (see [`crate::feed`]). A status or a question or a reply morphs it from whatever size it has. It never
//! takes focus, and takes the pointer only for a reply too long to show at once, which scrolls.
//! A downward scroll over an expanded card or the director's rows folds it back, and an upward
//! scroll over the compact pill opens it again. A question card is never changed by a scroll.
//! Main thread only.

use crate::audio;
use crate::content::{Content, ROW};
use crate::feed::{self, Activity, Feed};
use crate::motion::{self, Line, reduce_motion};
use crate::quiet::{Look, Quiet};
use crate::session::{AskPhase, Status, Voice};
use crate::waveform::{self, WAVE_PADDING, Waveform};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSBeep, NSColor, NSEvent, NSEventMask, NSEventPhase, NSPanel, NSScreen,
    NSStatusWindowLevel, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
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
/// Seconds between looks at whether the user is busy with a reply card, and whether its time is up.
const LOOK: f64 = 0.25;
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
    /// Time to look at the reply card: call `reply_due`.
    pub reply: fn(),
    /// Time for the next waveform step: call `tick`.
    pub tick: fn(),
    /// Time for the next motion frame: call `motion_tick`.
    pub motion: fn(),
    /// A command has worked for a while: call `open_feed`.
    pub feed: fn(),
    /// A vertical scroll over the pill at pointer `(.0, .1)`, by `(.2, .3)` points: fold what is
    /// expanded, or open a folded reply card again.
    pub scroll: fn(f64, f64, f64, f64),
}

/// What the session is asked to do for a scroll over the pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    /// Fold an expanded reply card into its compact line.
    Collapse,
    /// Open a folded reply card back to its full size.
    Expand,
}

/// What the pill is doing right now, and since when.
#[derive(Clone, Copy)]
enum Anim {
    /// Still: listening after its unfold, or a message.
    Still,
    /// Opening to the full capsule, from the circle or from what was showing.
    Enter {
        start: Instant,
        from: NSSize,
        /// The width it opens to.
        to: f64,
    },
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
    /// How long the reply still has, also while a question covers it. Its timer runs only while
    /// the card is on show.
    quiet: Option<Quiet>,
    reply_timer: Option<Retained<NSTimer>>,
    motion_timer: Option<Retained<NSTimer>>,
    line: Line,
    feed: Feed,
    /// Whether the director's rows may open.
    pub feeds: bool,
    /// The capsule's glass and its tint, which fade at the end of a dictation.
    glass: Retained<CALayer>,
    tint_layer: Retained<CALayer>,
    hooks: Hooks,
    /// Counts status changes, so a message's timer never hides what came after it.
    shown: u64,
    anim: Anim,
    /// The bars have been hidden since they merged into the dash.
    bars_hidden: bool,
    /// When the bars last began to appear.
    revealed: Instant,
    /// The capsule changes size while the dash glides: since when, and from what size.
    resize: Option<(Instant, NSSize)>,
    /// Where a dash that is fading out was, from the capsule's centre.
    dash: Option<f64>,
    /// The tokens written for the command under way, shown beside its progress.
    tokens: Option<String>,
    /// Scroll-wheel monitors while expanded content is on show: a local one for events delivered
    /// to the pill, and a global one for scrolls that pass through to the app behind.
    scroll_monitors: Vec<Retained<AnyObject>>,
    /// The session has been asked to fold or open the reply card and has not shown the result
    /// yet.
    fold_pending: Option<Fold>,
    /// The director's rows were folded by a downward scroll, until the next command.
    feed_folded: bool,
}

impl Overlay {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Overlay {
        let frame = pill_frame(waveform::WIDTH, WAVE_PADDING);
        let (panel, glass, tint) = glass_panel(frame, mtm);
        let waveform = Waveform::new(HEIGHT / 2.0);
        let line = Line::new();
        let feed = Feed::new();
        let tint_layer = tint
            .layer()
            .expect("the tint view draws its background in a layer");
        tint_layer.addSublayer(&waveform.layer);
        tint_layer.addSublayer(&line.layer);
        tint_layer.addSublayer(&feed.layer);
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
            quiet: None,
            reply_timer: None,
            motion_timer: None,
            line,
            feed,
            feeds: true,
            glass,
            tint_layer,
            hooks,
            shown: 0,
            anim: Anim::Still,
            bars_hidden: false,
            revealed: Instant::now(),
            resize: None,
            dash: None,
            tokens: None,
            scroll_monitors: Vec::new(),
            fold_pending: None,
            feed_folded: false,
        }
    }

    /// Counts the tokens written so far beside the progress on show. Only the number changes: the
    /// text and its light stay as they are.
    pub fn tokens(&mut self, tokens: String) {
        let mtm = self.panel.mtm();
        if self.content.as_mut().is_some_and(|c| c.count(&tokens, mtm)) && self.staying() {
            self.follow_content();
        }
        self.tokens = Some(tokens).filter(|tokens| !tokens.is_empty());
    }

    /// Adds to the rows of what the director does.
    pub fn activity(&mut self, activity: &Activity) {
        let first = self.feed.add(activity, self.panel.mtm());
        if first && self.feeds {
            let when = DispatchTime::try_from(feed::AFTER).unwrap_or(DispatchTime::NOW);
            let open = self.hooks.feed;
            let _ = DispatchQueue::main().after(when, open);
        }
        if self.staying() && self.content.as_ref().is_some_and(Content::feeding) {
            self.motion_tick();
            self.start_motion_timer();
        }
    }

    /// Opens the director's rows, if a command has worked for long enough and is on show.
    pub fn open_feed(&mut self) {
        if self.staying() && self.fit_feed() {
            self.follow_content();
        }
    }

    /// Makes room for the director's rows once they are due. Returns whether that changed the pill.
    fn fit_feed(&mut self) -> bool {
        let due = self.feeds && self.feed.due() && !self.feed_folded;
        let Some(content) = self.content.as_mut() else {
            return false;
        };
        let before = content.feeding();
        content.set_feed(due);
        content.feeding() != before
    }

    /// Another command is under way: its count and its rows start from nothing.
    pub fn next_command(&mut self) {
        self.feed.clear();
        self.feed_folded = false;
        self.tokens(String::new());
        if self.staying() && self.fit_feed() {
            self.follow_content();
        }
    }

    /// Brings the capsule to the size of content that changed in place, and plays its motion.
    fn follow_content(&mut self) {
        let from = self.panel.frame().size;
        if self.content.as_ref().is_some_and(|c| c.size != from) {
            let start = Instant::now();
            if matches!(self.anim, Anim::Process { .. }) {
                self.resize = Some((start, from));
            } else {
                self.anim = Anim::Morph { start, from };
            }
        }
        self.motion_tick();
        self.start_motion_timer();
        self.sync_scroll_monitor();
    }

    /// Shows `status`. A message leaves by itself.
    pub fn show(&mut self, status: &Status) {
        self.fold_pending = None;
        self.change(status);
        self.time_reply(status);
        let scrolls = self.staying() && self.content.as_ref().is_some_and(|c| c.scrolls);
        self.panel.setIgnoresMouseEvents(!scrolls);
        self.sync_scroll_monitor();
    }

    /// Whether the pill holds expanded content that a downward scroll folds back, and the user is
    /// not speaking an answer or the next command.
    fn collapsible(&self) -> bool {
        self.staying()
            && self
                .content
                .as_ref()
                .is_some_and(|c| c.collapsible() && !c.listening())
    }

    /// Whether the pill holds a folded reply card that an upward scroll opens again, and the user
    /// is not speaking an answer or the next command.
    fn expandable(&self) -> bool {
        self.staying()
            && self
                .content
                .as_ref()
                .is_some_and(|c| c.collapsed() && !c.listening())
    }

    /// Whether the director's rows were folded by a scroll and can come back with another.
    fn rows_folded(&self) -> bool {
        self.staying()
            && self.feed_folded
            && self.feeds
            && self.feed.due()
            && self.content.as_ref().is_some_and(Content::working)
    }

    /// Takes in a scroll by `(dx, dy)` with the pointer at `at` on the screen. Returns what the
    /// session should do with the reply card. A long reply that can still scroll keeps a downward
    /// scroll for itself until it reaches its top; the director's rows fold and open right here.
    /// A question card is never folded or dismissed.
    pub fn scrolled(&mut self, at: (f64, f64), dx: f64, dy: f64) -> Option<Fold> {
        if self.fold_pending.is_some() || !holds(self.panel.frame(), at) {
            return None;
        }
        if scrolls_down(dx, dy) {
            if !self.collapsible() {
                return None;
            }
            let content = self.content.as_ref()?;
            if content.scrolls && !content.at_top() {
                return None;
            }
            if content.feeding() {
                self.feed_folded = true;
                if self.fit_feed() {
                    self.follow_content();
                }
                self.sync_scroll_monitor();
                return None;
            }
            self.fold_pending = Some(Fold::Collapse);
            self.sync_scroll_monitor();
            return Some(Fold::Collapse);
        }
        if !scrolls_up(dx, dy) {
            return None;
        }
        if self.rows_folded() {
            self.feed_folded = false;
            if self.fit_feed() {
                self.follow_content();
            }
            self.sync_scroll_monitor();
            return None;
        }
        if !self.expandable() {
            return None;
        }
        self.fold_pending = Some(Fold::Expand);
        self.sync_scroll_monitor();
        Some(Fold::Expand)
    }

    /// Keeps the scroll monitors running only while something can be folded or opened.
    fn sync_scroll_monitor(&mut self) {
        let want = self.fold_pending.is_none()
            && (self.collapsible() || self.expandable() || self.rows_folded());
        if want && self.scroll_monitors.is_empty() {
            self.start_scroll_monitors();
        } else if !want && !self.scroll_monitors.is_empty() {
            self.stop_scroll_monitors();
        }
    }

    /// Installs the local and global scroll-wheel monitors. The local one runs before the event
    /// reaches AppKit, so the card's scroll position is still where it was; the global one sees
    /// scrolls that pass through the pill to the app behind.
    fn start_scroll_monitors(&mut self) {
        let scroll = self.hooks.scroll;
        let global = RcBlock::new(move |event: NonNull<NSEvent>| {
            let event = unsafe { event.as_ref() };
            if event.momentumPhase() != NSEventPhase::None {
                return;
            }
            let (dx, dy) = (event.scrollingDeltaX(), event.scrollingDeltaY());
            if scrolls_down(dx, dy) || scrolls_up(dx, dy) {
                let at = event.locationInWindow();
                DispatchQueue::main().exec_async(move || scroll(at.x, at.y, dx, dy));
            }
        });
        if let Some(monitor) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::ScrollWheel,
            &global,
        ) {
            self.scroll_monitors.push(monitor);
        }
        let local = RcBlock::new(move |raw: NonNull<NSEvent>| -> *mut NSEvent {
            let event = unsafe { raw.as_ref() };
            if event.momentumPhase() == NSEventPhase::None {
                let (dx, dy) = (event.scrollingDeltaX(), event.scrollingDeltaY());
                if scrolls_down(dx, dy) || scrolls_up(dx, dy) {
                    let at = NSEvent::mouseLocation();
                    scroll(at.x, at.y, dx, dy);
                }
            }
            // Hand the same event on unchanged, so a long reply still scrolls under the pointer.
            raw.as_ptr()
        });
        // SAFETY: the event returned is the same one, handed on unchanged; the block lives here.
        if let Some(monitor) = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::ScrollWheel, &local)
        } {
            self.scroll_monitors.push(monitor);
        }
    }

    fn stop_scroll_monitors(&mut self) {
        for monitor in self.scroll_monitors.drain(..) {
            // SAFETY: each monitor came from one of the add calls above and is still installed.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
    }

    fn change(&mut self, status: &Status) {
        self.shown += 1;
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        // A question only comes in between.
        if !matches!(
            status,
            Status::Progress(_) | Status::Busy { .. } | Status::Question(_)
        ) {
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
                // The command it was said over is done: only the second row stays, as it is.
                let to = match &self.content {
                    Some(content) if self.staying() && content.working() => {
                        content.size.width.max(motion::FULL)
                    }
                    _ => motion::FULL,
                };
                if self.bars_live() {
                    self.waveform.fit(to);
                } else {
                    self.waveform.clear(to);
                    self.show_waveform();
                }
                self.retire_content();
                self.anim = Anim::Enter {
                    start: Instant::now(),
                    from,
                    to,
                };
                self.motion_tick();
                self.panel.orderFrontRegardless();
                self.start_motion_timer();
                self.start_timer();
            }
            Status::Progress(text) => {
                let mtm = self.panel.mtm();
                if self.staying() && self.content.as_mut().is_some_and(|c| c.say(text, mtm)) {
                    self.close_voice();
                    self.fit_feed();
                    self.follow_content();
                } else {
                    let content = Content::progress(text, self.tokens.as_deref(), mtm);
                    self.present(content);
                    self.fit_feed();
                }
            }
            Status::Busy { text, voice } => self.show_busy(text, *voice),
            Status::Writing => {
                if self.finish_voice() {
                    return;
                }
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
                self.resize = None;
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
                let content = Content::text(text, self.panel.mtm());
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
                    self.waveform.clear(self.content_width());
                    self.show_waveform();
                    self.motion_tick();
                    self.start_timer();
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
                        self.waveform.clear(self.content_width());
                        self.show_waveform();
                        self.motion_tick();
                        self.start_timer();
                    }
                    AskPhase::Writing => {
                        self.show_waveform();
                        self.resize = None;
                        self.anim = Anim::Process {
                            start: Instant::now(),
                            from: self.content_width(),
                            done: false,
                            card: true,
                        };
                        self.motion_tick();
                    }
                }
            }
        }
    }

    /// Shows what the command under way is doing on the first row, and the user's voice below it.
    fn show_busy(&mut self, text: &str, voice: Voice) {
        let mtm = self.panel.mtm();
        let bars = self.bars_live();
        let gliding = matches!(self.anim, Anim::Process { card: true, .. });
        let same = self.staying() && self.content.as_mut().is_some_and(|c| c.say(text, mtm));
        if !same {
            let content = Content::progress(text, self.tokens.as_deref(), mtm);
            self.present(content);
        }
        let live = voice != Voice::Writing;
        if live && same {
            self.leave_glide();
        }
        if let Some(content) = self.content.as_mut() {
            content.speak(Some(live));
        }
        if live {
            self.waveform.set_command(voice == Voice::CommandListening);
            if !bars {
                self.waveform.clear(self.content_width());
                self.show_waveform();
            }
            self.start_timer();
        } else if !(same && gliding) {
            // The bars there are merge into the dash; without any it just appears.
            self.bars_hidden = !bars;
            let start = Instant::now();
            self.resize = Some((start, self.panel.frame().size));
            self.anim = Anim::Process {
                start,
                from: self.content_width(),
                done: false,
                card: true,
            };
        }
        self.follow_content();
    }

    /// Whether the bars of an open microphone are on show.
    fn bars_live(&self) -> bool {
        self.staying()
            && !self.bars_hidden
            && !self.waveform.layer.isHidden()
            && match &self.content {
                Some(content) => content.listening(),
                None => matches!(self.anim, Anim::Enter { .. } | Anim::Still),
            }
    }

    /// Closes the second row of the line of work on show.
    fn close_voice(&mut self) {
        if let Some(content) = self.content.as_mut().filter(|c| c.voice().is_some()) {
            content.speak(None);
            self.leave_glide();
        }
    }

    /// The command that the user spoke over is done, and the transcript is not: the first row goes,
    /// and the dash glides on. Returns whether that is how things are.
    fn finish_voice(&mut self) -> bool {
        let Anim::Process {
            start,
            from,
            card: true,
            ..
        } = self.anim
        else {
            return false;
        };
        if !self.content.as_ref().is_some_and(Content::working) {
            return false;
        }
        self.resize = Some((Instant::now(), self.panel.frame().size));
        self.retire_content();
        self.anim = Anim::Process {
            start,
            from,
            done: false,
            card: false,
        };
        self.motion_tick();
        true
    }

    /// Ends the dash's glide: it fades out where it is, while the capsule morphs.
    fn leave_glide(&mut self) {
        let Anim::Process { start, from, .. } = self.anim else {
            return;
        };
        let t = start.elapsed().as_secs_f64();
        let width = motion::processing_width(t, from);
        self.dash = (t >= motion::MERGE).then(|| motion::line_x(t, width) - width / 2.0);
        self.hide_waveform();
        self.line.reset();
        self.anim = Anim::Morph {
            start: Instant::now(),
            from: self.panel.frame().size,
        };
    }

    /// Brings up `content`, morphing the capsule from the size it has to the content's. A pill
    /// that was hidden opens from the circle.
    fn present(&mut self, content: Content) {
        let from = self.shown_size();
        if self.bars_hidden || !self.staying() {
            self.hide_waveform();
        }
        self.dash = None;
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

    /// The width the content on show has once the capsule is still.
    fn content_width(&self) -> f64 {
        self.content
            .as_ref()
            .map_or(motion::FULL, |content| content.size.width)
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
        let alpha = match self.anim {
            Anim::Exit { .. } => motion::clearing_alpha(t),
            _ => motion::leaving_alpha(t),
        };
        if alpha > 0.0 {
            // A motion that starts over does not bring it back.
            if let Some(content) = &self.outgoing {
                content
                    .view
                    .setAlphaValue(alpha.min(content.view.alphaValue()));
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
        self.revealed = Instant::now();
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
        self.sync_scroll_monitor();
    }

    /// One frame of whatever the pill is animating. Redraws from the clock, so a late frame
    /// never stretches the motion.
    pub fn motion_tick(&mut self) {
        let now = Instant::now();
        let changed = match (self.anim, self.resize) {
            (Anim::Process { .. }, Some((start, _))) => Some(start),
            _ => self.anim.start(),
        };
        if let Some(start) = changed {
            self.fade_outgoing(start.elapsed().as_secs_f64());
        }
        let mut moving = false;
        for content in self.content.iter_mut().chain(&mut self.outgoing) {
            moving |= content.tick();
        }
        let feeding = self.content.as_ref().is_some_and(Content::feeding);
        self.feed.show(feeding);
        moving |= self.draw_feed();
        match self.anim {
            Anim::Still if moving => {}
            Anim::Still => self.stop_motion_timer(),
            Anim::Enter { start, from, to } => {
                let t = start.elapsed().as_secs_f64();
                let width = snap(motion::enter_width(t, from.width, to));
                self.place(width, motion::enter_height_from(t, from.height));
                self.waveform.frame(
                    width.min(self.waveform.reach()),
                    motion::enter_reveal(self.revealed.elapsed().as_secs_f64()),
                    true,
                );
                self.waveform.centre_on(width / 2.0);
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
                let alpha = content.view.alphaValue();
                if alpha < 1.0 {
                    content
                        .view
                        .setAlphaValue(motion::arriving_alpha(t).max(alpha));
                }
                let width = snap(motion::morph(t, from.width, to.width));
                let height = motion::morph(t, from.height, to.height);
                self.place(width, height);
                if !self.waveform.layer.isHidden() {
                    // The bars of a recording that just ended leave with the old content.
                    let listening = content.listening();
                    let alpha = if listening {
                        motion::enter_reveal(self.revealed.elapsed().as_secs_f64())
                    } else {
                        motion::leaving_alpha(t)
                    };
                    let alpha = if content.voice() == Some(true) {
                        // The newest bars stay at the edge while the pill widens, and none shows
                        // before the line of work has made room.
                        self.waveform.fit(width);
                        alpha * motion::row_reveal((height - HEIGHT) / ROW)
                    } else {
                        alpha
                    };
                    self.waveform
                        .frame(width.min(self.waveform.reach()), alpha, listening);
                    self.waveform.centre_on(width / 2.0);
                    if !listening && alpha <= 0.0 {
                        self.hide_waveform();
                    }
                }
                if let Some(offset) = self.dash {
                    let alpha = motion::leaving_alpha(t);
                    self.line.place(
                        width / 2.0 + offset,
                        HEIGHT / 2.0,
                        motion::LINE_WIDTH,
                        motion::LINE_HEIGHT,
                        alpha,
                    );
                    if alpha <= 0.0 {
                        self.dash = None;
                    }
                }
                if t >= motion::MORPH {
                    self.anim = Anim::Still;
                    if !moving {
                        self.stop_motion_timer();
                    }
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
                let size = match self.resize {
                    Some((start, from)) => {
                        let t = start.elapsed().as_secs_f64();
                        if let Some(content) = &self.content {
                            let alpha = content.view.alphaValue();
                            content
                                .view
                                .setAlphaValue(motion::arriving_alpha(t).max(alpha));
                        }
                        NSSize::new(
                            snap(motion::morph(t, from.width, size.width)),
                            motion::morph(t, from.height, size.height),
                        )
                    }
                    None => size,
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
                let gather = motion::gather_time(from.width, from.height);
                let t = motion::exit_clock(start.elapsed().as_secs_f64(), gather);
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
        // Once more, now that the capsule has its size.
        self.draw_feed();
    }

    /// Draws the director's rows in the capsule as it is now. Returns whether they still move.
    fn draw_feed(&mut self) -> bool {
        let size = self.panel.frame().size;
        let open = (size.height - HEIGHT) / feed::HEIGHT;
        self.feed.tick(size.width, motion::row_reveal(open))
    }

    /// Begins the exit from the contracted capsule, with the dash where its glide left it.
    fn start_exit(&mut self, now: Instant) {
        if reduce_motion() {
            self.fade_out();
            return;
        }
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
        self.sync_scroll_monitor();
    }

    /// Hides the pill at the end of the exit and leaves everything ready for the next status.
    fn finish_exit(&mut self) {
        self.panel.orderOut(None);
        self.stop_motion_timer();
        self.anim = Anim::Still;
        self.drop_content();
        self.restore_capsule();
        self.waveform.clear(motion::FULL);
        self.place(motion::FULL, HEIGHT);
        self.sync_scroll_monitor();
    }

    /// Hides the message shown as number `shown`, if it is still up.
    pub fn expire(&mut self, shown: u64) {
        if self.shown == shown {
            self.fade_out();
        }
    }

    /// Keeps the time of the reply that `status` shows, covers or ends.
    fn time_reply(&mut self, status: &Status) {
        let now = Instant::now();
        self.stop_reply_timer();
        match status {
            Status::Reply(view) => {
                let quiet = match self.quiet.take() {
                    Some(quiet) if quiet.is_for(&view.text) => quiet,
                    _ => Quiet::new(&view.text),
                };
                self.quiet.insert(quiet).show(view.listening, now);
                if !view.listening {
                    self.start_reply_timer();
                }
            }
            // The reply comes back after it.
            Status::Question(_) => {
                if let Some(quiet) = self.quiet.as_mut() {
                    quiet.cover(now);
                }
            }
            _ => self.quiet = None,
        }
    }

    /// Looks at what the user does with the reply card. Returns whether it is time to close it.
    pub fn reply_due(&mut self) -> bool {
        let Some(quiet) = self.quiet.as_mut() else {
            return false;
        };
        let at = NSEvent::mouseLocation();
        let frame = self.panel.frame();
        let look = Look {
            pointer: (at.x, at.y),
            on_card: (frame.origin.x..frame.origin.x + frame.size.width).contains(&at.x)
                && (frame.origin.y..frame.origin.y + frame.size.height).contains(&at.y),
            scroll: self.content.as_ref().map_or(0.0, Content::scrolled),
        };
        let due = quiet.look(look, Instant::now());
        if due {
            self.stop_reply_timer();
        }
        due
    }

    fn start_reply_timer(&mut self) {
        let look = self.hooks.reply;
        let block = RcBlock::new(move |_: NonNull<NSTimer>| look());
        // SAFETY: called on the main thread, where the run loop and its block live.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(LOOK, true, &block);
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            self.reply_timer = Some(timer);
        }
    }

    fn stop_reply_timer(&mut self) {
        if let Some(timer) = self.reply_timer.take() {
            timer.invalidate();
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

    /// Sizes and places the capsule, centred near the bottom of the main screen, and keeps what
    /// it holds in its middle.
    fn place(&self, width: f64, height: f64) {
        let mut frame = NSRect::new(NSPoint::ZERO, NSSize::new(snap(width), height.round()));
        self.centre(&mut frame);
        self.panel.setFrame_display(frame, true);
        for content in self.content.iter().chain(&self.outgoing) {
            content.centre(frame.size);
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

/// The least downward scroll that counts as a gesture, so a resting trackpad's faint jitter does
/// not fold a card. One click of a mouse wheel is a whole line.
const SCROLL_STEP: f64 = 0.5;

/// Whether scroll deltas `(dx, dy)` are a downward vertical scroll: mostly down, and far enough to
/// be a gesture. AppKit's inverted deltas are positive downward, so two fingers pulled down on the
/// trackpad and a wheel rolled down with natural scrolling both give a positive `dy`.
fn scrolls_down(dx: f64, dy: f64) -> bool {
    dy >= SCROLL_STEP && dy > dx.abs()
}

/// Whether scroll deltas `(dx, dy)` are an upward vertical scroll, the reverse of [`scrolls_down`].
fn scrolls_up(dx: f64, dy: f64) -> bool {
    -dy >= SCROLL_STEP && -dy > dx.abs()
}

/// Whether the screen point `at` is on `frame`, its edges included.
fn holds(frame: NSRect, at: (f64, f64)) -> bool {
    let (x, y) = at;
    (frame.origin.x..frame.origin.x + frame.size.width).contains(&x)
        && (frame.origin.y..frame.origin.y + frame.size.height).contains(&y)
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
    fn only_a_downward_vertical_scroll_folds_the_pill() {
        // Downward vertical scrolls, from a mouse wheel line or a trackpad's points.
        assert!(scrolls_down(0.0, 1.0));
        assert!(scrolls_down(0.0, SCROLL_STEP));
        assert!(scrolls_down(0.4, 3.0));
        // Upward, horizontal, sideways-dominant, still or tiny scrolls do nothing.
        assert!(!scrolls_down(0.0, -1.0));
        assert!(!scrolls_down(4.0, 0.0));
        assert!(!scrolls_down(-4.0, 0.0));
        assert!(!scrolls_down(4.0, 2.0));
        assert!(!scrolls_down(0.0, 0.0));
        assert!(!scrolls_down(0.0, SCROLL_STEP / 2.0));
    }

    #[test]
    fn only_an_upward_vertical_scroll_unfolds_the_pill() {
        // Upward vertical scrolls, the reverse of the folding gesture.
        assert!(scrolls_up(0.0, -1.0));
        assert!(scrolls_up(0.0, -SCROLL_STEP));
        assert!(scrolls_up(-0.4, -3.0));
        // Downward, horizontal, sideways-dominant, still or tiny scrolls do nothing.
        assert!(!scrolls_up(0.0, 1.0));
        assert!(!scrolls_up(0.0, 0.0));
        assert!(!scrolls_up(4.0, 0.0));
        assert!(!scrolls_up(-4.0, 0.0));
        assert!(!scrolls_up(4.0, -2.0));
        assert!(!scrolls_up(0.0, -SCROLL_STEP / 2.0));
        for (dx, dy) in [(0.0, 2.0), (0.0, -2.0), (3.0, 0.0)] {
            assert!(!(scrolls_down(dx, dy) && scrolls_up(dx, dy)));
        }
    }

    #[test]
    fn the_scroll_folds_only_over_the_pill() {
        let frame = NSRect::new(NSPoint::new(100.0, 48.0), NSSize::new(300.0, 40.0));
        assert!(holds(frame, (100.0, 48.0)));
        assert!(holds(frame, (250.0, 70.0)));
        assert!(holds(frame, (399.5, 87.5)));
        assert!(!holds(frame, (99.0, 70.0)));
        assert!(!holds(frame, (250.0, 88.0)));
        assert!(!holds(frame, (250.0, 47.9)));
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
