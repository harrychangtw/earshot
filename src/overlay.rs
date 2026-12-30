//! The small glass pill near the bottom of the screen: a waveform while listening and writing,
//! or a short message. It unfolds when listening starts, contracts while a thin dash glides out
//! and back as it transcribes, and closes into a dot when the text has landed or a reply has been
//! up long enough. When the user talks while a command is under way, the pill grows a second row:
//! the work on the first, the voice below it. A command that takes a while opens rows of what the
//! director does there instead (see [`crate::feed`]). A status or a question or a reply morphs it from whatever size it has. It never
//! takes focus, and takes the pointer while the pointer is on it, so a drag anywhere on its surface
//! moves it; rows that wait and a reply's text keep their clicks (the text to select it, which
//! copies what is selected, and to open links), and long content keeps its scroll.
//! A downward scroll over an expanded card or the director's rows folds it back, and an upward
//! scroll over the compact pill opens it again. A question card is never changed by a vertical
//! scroll, but a horizontal swipe over a question in a batch moves to the previous or next one.
//! Main thread only.

use crate::audio;
use crate::caption::{self, Caption};
use crate::compose;
use crate::content::{self, Content, ROW};
use crate::feed::{self, Activity, Feed};
use crate::grip::{self, Drag};
use crate::monitor::{Attached, View};
use crate::motion::{self, Line, Track, reduce_motion};
use crate::place::{self, PANEL};
use crate::queue::{self, Queue};
use crate::quiet::{Look, Quiet};
use crate::session::{AskPhase, Status, Voice};
use crate::waveform::{self, WAVE_PADDING, Waveform};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSApplication, NSAppearanceNameDarkAqua,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBeep, NSColor, NSEvent, NSEventMask,
    NSEventPhase, NSPanel, NSScreen, NSScrollView, NSStatusWindowLevel, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSTimer};
use objc2_quartz_core::{CALayer, CATransaction};
use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) const HEIGHT: f64 = 40.0;
/// How round the corners are, of the pill and of the cards.
pub(crate) const RADIUS: f64 = HEIGHT / 2.0;
/// Width of the line around the capsule.
const OUTLINE: f64 = 2.0;
/// The live monitor's red dot, how far it stands from the capsule's left end, and the room it takes
/// from the bars.
const DOT: f64 = 7.0;
const DOT_LEFT: f64 = content::EDGE;
const DOT_ROOM: f64 = 28.0;
/// The room right of those bars. The outermost ones have faded away, so what is seen of them ends
/// where the text above does.
const TAIL: f64 = 16.0;
/// The width of the capsule while the live monitor only listens.
const WATCH: f64 = motion::FULL + DOT_ROOM + TAIL;
/// The outline colour, #181818.
const OUTLINE_RED_GREEN_BLUE: f64 = 24.0 / 255.0;
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// Seconds between looks at whether the user is busy with a reply card, and whether its time is up.
const LOOK: f64 = 0.25;
/// Seconds between waveform steps. The timer runs only while the microphone is open.
pub(crate) const TICK: f64 = 0.05;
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
    /// A message that waits was clicked: send what waits now.
    pub send_now: fn(),
    /// What the user does to move the capsule by dragging its surface.
    pub mv: grip::Move,
}

/// What the session is asked to do for a gesture over the pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    /// Fold an expanded reply card into its compact line.
    Collapse,
    /// Open a folded reply card back to its full size.
    Expand,
    /// Go back to the previous question of a batch.
    Previous,
    /// Go forward to the next question of a batch, or its submit step.
    Next,
}

/// Whether the live monitor has the pill, listening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hears {
    No,
    /// With nothing to say but that it does.
    Quietly,
    /// With a question or an answer up, which the user may be reading.
    Answering,
}

impl Hears {
    fn of(status: &Status) -> Hears {
        match status {
            Status::Monitor(View::Listening | View::Quiet(_)) => Hears::Quietly,
            Status::Monitor(View::Answering { .. } | View::Answer(_)) => Hears::Answering,
            _ => Hears::No,
        }
    }
}

/// What the line at the foot says: the question `asked` under an earlier answer, what is attached to
/// the monitor, or how to attach something while
/// the pointer is on the pill, which an answer is not disturbed for.
fn line(
    hears: Hears,
    hovered: bool,
    context: Option<&Attached>,
    asked: Option<&str>,
) -> Option<caption::Line> {
    match (hears, context) {
        (Hears::No, _) => None,
        (Hears::Answering, _) if asked.is_some() => {
            asked.map(|question| caption::Line::Answering(question.to_owned()))
        }
        (Hears::Quietly, _) if hovered => Some(caption::Line::Hint {
            change: context.is_some(),
        }),
        (_, context) => context.map(|name| caption::Line::Context(name.clone())),
    }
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
    /// Closing down onto the box to type in, which stays.
    Fold { start: Instant, from: f64 },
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
            | Anim::Fold { start, .. }
            | Anim::Process { start, .. }
            | Anim::Exit { start, .. } => Some(start),
        }
    }
}

define_class!(
    // SAFETY: NSView has no subclassing requirements that this breaks, and Drag does not
    // implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Drag]
    /// The capsule's whole surface: dragging anywhere on it moves the capsule, while the rows
    /// that wait and scrollable content keep working.
    struct Surface;

    impl Surface {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().down(event.clickCount());
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, _event: &NSEvent) {
            self.ivars().dragged();
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            self.ivars().up();
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
        /// Lets a click on a row that waits or on a reply's text through to it, and takes every
        /// other click itself.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, at: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: at] };
            match hit {
                Some(hit) if queue::takes_clicks(&hit) || content::takes_clicks(&hit) => Some(hit),
                Some(_) => {
                    let view: &NSView = self;
                    Some(view.retain())
                }
                None => None,
            }
        }
        /// Hands a scroll to the scrollable content under the pointer, which the hit test took
        /// the wheel away from.
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let view: &NSView = self;
            let at = view.convertPoint_fromView(event.locationInWindow(), None);
            if let Some(scroll) = scroll_at(view, at) {
                let _: () = unsafe { msg_send![&*scroll, scrollWheel: event] };
            } else {
                let _: () = unsafe { msg_send![super(self), scrollWheel: event] };
            }
        }
    }
);

/// The scroll view under `at`, in the coordinates of `root`, if there is one.
pub(crate) fn scroll_at(root: &NSView, at: NSPoint) -> Option<Retained<NSView>> {
    for view in root.subviews().iter() {
        if view.isHidden() {
            continue;
        }
        let point = view.convertPoint_fromView(at, Some(root));
        let size = view.bounds().size;
        if !(0.0..size.width).contains(&point.x) || !(0.0..size.height).contains(&point.y) {
            continue;
        }
        if view.isKindOfClass(NSScrollView::class()) {
            return Some(view.retain());
        }
        if let Some(found) = scroll_at(&view, point) {
            return Some(found);
        }
    }
    None
}

pub struct Overlay {
    panel: Retained<NSPanel>,
    waveform: Waveform,
    /// The capsule's surface, which takes a drag across all of it.
    surface: Retained<Surface>,
    /// The pointer is on the capsule, so its surface takes the pointer to be dragged.
    hovered: Cell<bool>,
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
    /// The bars are the live monitor's.
    watching: bool,
    /// Room for the monitor's red dot, left of the bars on show.
    lead: f64,
    dot: Retained<CALayer>,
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
    fold_pending: Option<Gesture>,
    /// Horizontal travel of the swipe over a batch question so far.
    swipe: Swipe,
    /// The director's rows were folded by a downward scroll, until the next command.
    feed_folded: bool,
    /// The capsule's own size, without the room for the box below it.
    body: Cell<NSSize>,
    /// The size of the box to type in, while it is joined to the capsule's foot.
    boxed: Option<NSSize>,
    /// The live monitor has the pill, what is attached to it, and the least width that needs.
    hears: Hears,
    context: Option<Attached>,
    context_width: f64,
    /// The question that is being answered while an earlier answer is up.
    asked: Option<String>,
    /// The line at the foot that says so, where the box to type in goes when it opens.
    caption: Caption,
    /// The room for that box or that line, and the least width the box leaves the capsule.
    foot: Track,
    span: Track,
    /// What the bars and the dash are drawn in: it stands on the box.
    stage: Retained<CALayer>,
    /// What the director's rows are drawn in: it stands on the messages that wait.
    rows: Retained<CALayer>,
    /// The messages that wait for the director, and how far their rows have faded in.
    queue: Queue,
    queued: Track,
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
        let (stage, rows) = (CALayer::new(), CALayer::new());
        stage.addSublayer(&waveform.layer);
        stage.addSublayer(&line.layer);
        let dot = CALayer::new();
        dot.setFrame(NSRect::new(
            NSPoint::new(DOT_LEFT, (HEIGHT - DOT) / 2.0),
            NSSize::new(DOT, DOT),
        ));
        dot.setCornerRadius(DOT / 2.0);
        dot.setBackgroundColor(Some(&NSColor::systemRedColor().CGColor()));
        dot.setHidden(true);
        stage.addSublayer(&dot);
        rows.addSublayer(&feed.layer);
        tint_layer.addSublayer(&stage);
        tint_layer.addSublayer(&rows);
        let surface = Surface::alloc(mtm).set_ivars(Drag::new(hooks.mv));
        // SAFETY: NSView's designated initialiser.
        let surface: Retained<Surface> =
            unsafe { msg_send![super(surface), initWithFrame: frame] };
        surface.setAutoresizingMask(stretch());
        let queue = Queue::new(hooks.send_now, mtm);
        surface.addSubview(&queue.view);
        let caption = Caption::new(mtm);
        surface.addSubview(&caption.view);
        tint.addSubview(&surface);
        let glass = glass
            .layer()
            .expect("the glass view is told to use a layer");
        Overlay {
            panel,
            waveform,
            surface,
            hovered: Cell::new(false),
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
            watching: false,
            lead: 0.0,
            dot,
            shown: 0,
            anim: Anim::Still,
            bars_hidden: false,
            revealed: Instant::now(),
            resize: None,
            dash: None,
            tokens: None,
            scroll_monitors: Vec::new(),
            fold_pending: None,
            swipe: Swipe::default(),
            feed_folded: false,
            body: Cell::new(frame.size),
            boxed: None,
            hears: Hears::No,
            context: None,
            context_width: 0.0,
            asked: None,
            caption,
            foot: Track::at(0.0),
            span: Track::at(0.0),
            stage,
            rows,
            queue,
            queued: Track::at(0.0),
        }
    }

    /// The width the box to type in has to be to join what is on show.
    pub fn box_width(&self) -> f64 {
        self.content
            .as_ref()
            .filter(|_| self.staying())
            .map_or(PANEL, |content| content.natural_width().max(PANEL))
    }

    /// Joins the box to type in, `size` large, to the foot of the capsule, or lets go of it with
    /// `None`. The capsule is one surface around both: it makes room for the box, which draws
    /// itself on top, and takes its width.
    pub fn set_box(&mut self, size: Option<NSSize>) {
        if self.boxed == size {
            return;
        }
        let before = self.boxed;
        self.boxed = size;
        if size.is_none() && matches!(self.anim, Anim::Fold { .. }) {
            self.finish_exit();
        }
        let up = self.panel.isVisible();
        let time = match (up && !reduce_motion(), before.is_some() && size.is_some()) {
            (false, _) => 0.0,
            (true, true) => compose::GROW,
            (true, false) => motion::MORPH,
        };
        self.fit_foot(time);
        let wide = self.surface_width();
        match size {
            Some(size) => {
                if before.is_none() {
                    self.span = Track::at(if up { wide } else { size.width });
                }
                self.span.go(size.width, time);
            }
            // The content takes over the width it had, and brings it to its own.
            None if self.content.is_some() || self.waving() => {
                self.body.set(NSSize::new(wide, self.body.get().height));
                self.span = Track::at(0.0);
            }
            None => self.span.go(self.body.get().width, time),
        }
        if let Some(content) = self.content.as_mut() {
            content.set_box(size.map(|size| size.width), time > 0.0);
        }
        self.fit_wave();
        if self.staying() {
            self.follow_content();
        } else if up {
            self.motion_tick();
            self.start_motion_timer();
        }
    }

    /// Takes the bars of a recording, when they are all there is, to the width there is for them
    /// now. They go on meanwhile.
    fn fit_wave(&mut self) {
        let (from, to) = (self.body.get(), self.wave_width());
        if self.waving() && from.width != to {
            self.anim = Anim::Enter {
                start: Instant::now(),
                from,
                to,
            };
        }
    }

    /// Makes room at the foot for what goes there now: the box to type in, or else the line about
    /// the monitor's context. One turns into the other without the capsule closing in between.
    fn fit_foot(&mut self, time: f64) {
        let line = match self.boxed {
            Some(_) => None,
            None => self.line(),
        };
        let room = if line.is_some() { caption::ROOM } else { 0.0 };
        self.caption.say(line, time > 0.0);
        self.foot
            .go(self.boxed.map_or(room, |size| size.height), time);
    }

    /// The room left at the foot once the box to type in is gone.
    pub fn room(&self) -> f64 {
        if self.line().is_some() { caption::ROOM } else { 0.0 }
    }

    fn line(&self) -> Option<caption::Line> {
        line(
            self.hears,
            self.hovered.get(),
            self.context.as_ref(),
            self.asked.as_deref(),
        )
    }

    /// The size of what is at the foot now, for the box to type in to open from.
    pub fn at_foot(&self) -> Option<NSSize> {
        let foot = self.foot.now();
        (self.staying() && foot > 0.0).then(|| NSSize::new(self.surface_width(), foot))
    }

    /// The live monitor has been given `name` as its context, or has none.
    pub fn set_context(&mut self, name: Option<Attached>) {
        if self.context == name {
            return;
        }
        self.context_width = name
            .as_ref()
            .map_or(0.0, |name| caption::width(name, WATCH, self.panel.mtm()));
        self.context = name;
        self.refit_foot();
    }

    /// Changes the line at the foot in the capsule as it is on show.
    fn refit_foot(&mut self) {
        let up = self.staying();
        self.fit_foot(if up && !reduce_motion() { motion::MORPH } else { 0.0 });
        if up {
            self.fit_wave();
            self.follow_content();
        }
    }

    /// The least width of what is on show, for what is at its foot. A hint takes no more than the
    /// name in whose place it is, so the capsule never slips away from under the pointer.
    fn least(&self) -> f64 {
        match self.boxed {
            Some(size) => size.width,
            None if self.hears != Hears::No => self.context_width,
            None => 0.0,
        }
    }

    /// The width of a recording with nothing else on show: it spans what is at the foot.
    fn wave_width(&self) -> f64 {
        let own = if self.watching { WATCH } else { motion::FULL };
        self.least().max(own)
    }

    /// Whether a dictation is on show here.
    pub fn voicing(&self) -> bool {
        self.staying()
            && match &self.content {
                Some(content) => content.voice().is_some(),
                None => !self.watching,
            }
    }

    /// Whether the bars of a recording are all there is on show.
    fn waving(&self) -> bool {
        self.content.is_none() && self.bars_live()
    }

    /// The capsule on the screen, while it is up.
    pub fn surface(&self) -> Option<NSRect> {
        self.panel.isVisible().then(|| self.panel.frame())
    }

    /// The number that an answer typed to question `ask` has on its card.
    pub fn next_number(&self, ask: u64) -> Option<usize> {
        self.content.as_ref()?.next_number(ask)
    }

    /// The size content `content` takes on show: its own, widened to the box when one is joined
    /// to it, without what the box covers.
    fn target(&self, content: &Content) -> NSSize {
        NSSize::new(
            content.size.width.max(self.least()),
            content.size.height - content.trim(),
        )
    }

    /// The width of the whole surface: the capsule's own, or the box's when that is wider.
    fn surface_width(&self) -> f64 {
        self.body.get().width.max(snap(self.span.now()))
    }

    /// The capsule has been moved: it goes with its place, which may still be on its way.
    pub fn follow_place(&mut self) {
        if self.panel.isVisible() {
            self.motion_tick();
            self.start_motion_timer();
        }
    }

    /// Message `id` waits for the director and says `text`, or waits no longer.
    pub fn queue(&mut self, id: u64, text: Option<&str>) {
        if self.queue.set(id, text, self.panel.mtm()) {
            self.queue.unlay();
            if self.staying() && self.fit_feed() {
                self.follow_content();
            }
            self.sync_mouse();
        }
    }

    /// Takes the pointer while it hovers over the capsule to be dragged, or where there is
    /// something to scroll or to click.
    fn sync_mouse(&self) {
        let wants = self.staying()
            && (self.hovered.get()
                || self.dragging()
                || self
                    .content
                    .as_ref()
                    .is_some_and(|c| c.scrolls || c.queueing()));
        self.panel.setIgnoresMouseEvents(!wants);
    }

    /// Whether a drag from the capsule's surface is under way.
    pub fn dragging(&self) -> bool {
        self.surface.ivars().moved()
    }

    /// The pointer is on the capsule, or has left it: while it is on, the whole surface drags
    /// the capsule.
    pub fn set_hovered(&mut self, on: bool) {
        if self.hovered.replace(on) != on {
            self.sync_mouse();
            if self.hears != Hears::No {
                self.refit_foot();
            }
        }
    }

    /// Takes a pill that is on its way out off the screen, for the box to unfold from: its size
    /// and opacity. `None` when it is gone already, or stays.
    pub fn give_way(&mut self) -> Option<(NSSize, f64)> {
        if !self.panel.isVisible() || self.staying() {
            return None;
        }
        let mut size = self.panel.frame().size;
        size.height -= place::crown();
        let alpha = f64::from(self.glass.opacity());
        self.finish_exit();
        Some((size, alpha))
    }

    /// Whether something is on show that a sent message must not replace.
    pub fn occupied(&self) -> bool {
        self.staying()
    }

    /// Takes the place of the box a message was typed in, looking just like it: `view`, `size`
    /// large. The next status morphs the pill from there, and the message rises out of it.
    pub fn adopt(&mut self, view: Retained<NSView>, size: NSSize) {
        self.cancel_motion();
        self.drop_content();
        self.restore_capsule();
        self.hide_waveform();
        self.resize = None;
        self.dash = None;
        self.boxed = None;
        self.hears = Hears::No;
        self.caption.clear();
        self.foot = Track::at(0.0);
        self.span = Track::at(0.0);
        let content = Content::sent(view, size);
        self.add(&content);
        self.content = Some(content);
        self.place(size.width, size.height);
        self.panel.orderFrontRegardless();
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
        let before = content.size;
        content.set_rows(due, self.queue.room());
        content.size != before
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
        let from = self.body.get();
        if self
            .content
            .as_ref()
            .is_some_and(|c| self.target(c) != from)
        {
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
        // One that only leaves takes its line along as it is.
        if *status != Status::Idle || self.boxed.is_some() {
            self.hears = Hears::of(status);
            self.asked = match status {
                Status::Monitor(View::Answering {
                    question,
                    answer: Some(_),
                }) => Some(question.clone()),
                _ => None,
            };
            let up = self.panel.isVisible() && !reduce_motion();
            self.fit_foot(if up { motion::MORPH } else { 0.0 });
        }
        self.change(status);
        if self.foot.moving() && self.panel.isVisible() {
            self.start_motion_timer();
        }
        self.time_reply(status);
        self.sync_mouse();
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

    /// Whether the pill holds a question in a batch that Left/Right or a swipe can move through.
    fn steppable(&self) -> bool {
        self.staying() && self.content.as_ref().is_some_and(Content::steppable)
    }

    /// Takes in a gesture by `(dx, dy)` with the pointer at `at` on the screen. Returns what the
    /// session should do with the card. A long reply that can still scroll keeps a downward
    /// scroll for itself until it reaches its top; the director's rows fold and open right here.
    /// On a question card, a horizontal swipe moves to the previous or next question of a batch;
    /// a vertical scroll never folds or dismisses it.
    pub fn scrolled(&mut self, at: (f64, f64), dx: f64, dy: f64) -> Option<Gesture> {
        if self.fold_pending.is_some() || !holds(self.body_frame(), at) {
            return None;
        }
        if self.steppable() {
            if let Some(forward) = self.swipe.step(dx, dy, Instant::now()) {
                return Some(if forward {
                    Gesture::Next
                } else {
                    Gesture::Previous
                });
            }
        } else if self.swipe.traveling() {
            self.swipe = Swipe::default();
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
            self.fold_pending = Some(Gesture::Collapse);
            self.sync_scroll_monitor();
            return Some(Gesture::Collapse);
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
        self.fold_pending = Some(Gesture::Expand);
        self.sync_scroll_monitor();
        Some(Gesture::Expand)
    }

    /// Keeps the scroll monitors running only while something can be folded, opened or moved
    /// through.
    fn sync_scroll_monitor(&mut self) {
        let want = self.fold_pending.is_none()
            && (self.collapsible() || self.expandable() || self.rows_folded() || self.steppable());
        if want && self.scroll_monitors.is_empty() {
            self.start_scroll_monitors();
        } else if !want && !self.scroll_monitors.is_empty() {
            self.stop_scroll_monitors();
            self.swipe = Swipe::default();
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
        let watched = self.watching;
        self.watching = matches!(
            status,
            Status::Monitor(View::Listening | View::Answering { .. } | View::Answer(_))
        );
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
                    Anim::Exit { .. } | Anim::Fade { .. } | Anim::Fold { .. } => {}
                    _ => self.start_exit(Instant::now()),
                }
            }
            Status::Listening
            | Status::CommandListening
            | Status::Monitor(View::Listening) => {
                let command = matches!(status, Status::CommandListening);
                // Upgrading a dictation to a command keeps the unfold already under way.
                let already = watched == self.watching
                    && self.panel.isVisible()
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
                let mut from = self.shown_size();
                // The command it was said over is done: only the second row stays, as it is.
                let to = match &self.content {
                    Some(content) if self.staying() && content.working() => {
                        content.size.width.max(self.wave_width())
                    }
                    _ => self.wave_width(),
                };
                if self.boxed.is_some() && !self.staying() {
                    // They rise out of the box, which keeps its width.
                    from.width = to;
                }
                let lead = if self.watching { DOT_ROOM } else { 0.0 };
                // Those there are go on, and follow the width as it changes.
                if !self.bars_live() {
                    self.waveform.clear(to - if self.watching { DOT_ROOM + TAIL } else { 0.0 });
                    self.show_waveform();
                }
                self.set_lead(lead);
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
                    self.body.get().width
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
            Status::Monitor(view) => {
                // An answer that stays, or one question after another, goes on in its place.
                let mtm = self.panel.mtm();
                if self.staying() && self.content.as_mut().is_some_and(|c| c.rehear(view, mtm)) {
                    self.follow_content();
                    self.start_timer();
                    return;
                }
                let content = Content::monitor(view, self.panel.mtm());
                let live = watched && self.bars_live();
                self.present(content);
                if self.watching {
                    // The bars there are go on; they are not a new recording.
                    let to = self.content_width() - DOT_ROOM - TAIL;
                    self.waveform.set_command(false);
                    if !live {
                        self.waveform.clear(to);
                        self.show_waveform();
                    }
                    self.set_lead(DOT_ROOM);
                    self.motion_tick();
                    self.start_timer();
                }
            }
            Status::Reply(view) => {
                // The card stays as it is, scrolled where it was, when only the microphone opens
                // or closes.
                if self.staying() && self.content.as_mut().is_some_and(|c| c.relisten(view)) {
                    self.anim = Anim::Morph {
                        start: Instant::now(),
                        from: self.body.get(),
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
                // The same question in another phase changes in place.
                if self.staying() && self.content.as_mut().is_some_and(|c| c.rephase(view)) {
                    self.leave_glide();
                    self.anim = Anim::Morph {
                        start: Instant::now(),
                        from: self.body.get(),
                    };
                    self.motion_tick();
                    self.start_motion_timer();
                } else {
                    let content = Content::question(view, self.panel.mtm());
                    self.present(content);
                }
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
            self.resize = Some((start, self.body.get()));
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
        self.resize = Some((Instant::now(), self.body.get()));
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
            from: self.body.get(),
        };
    }

    /// Brings up `content`, morphing the capsule from the size it has to the content's. A pill
    /// that was hidden opens from the circle.
    fn present(&mut self, mut content: Content) {
        let from = self.shown_size();
        if self.bars_hidden || !self.staying() {
            self.hide_waveform();
        }
        self.dash = None;
        self.restore_capsule();
        self.retire_content();
        content.set_box(self.boxed.map(|size| size.width), false);
        content.view.setAlphaValue(0.0);
        self.add(&content);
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
            .map_or(motion::FULL, |content| self.target(content).width)
    }

    /// Puts `content` in the capsule, below what takes clicks.
    fn add(&self, content: &Content) {
        self.surface.addSubview_positioned_relativeTo(
            &content.view,
            NSWindowOrderingMode::Below,
            Some(&self.queue.view),
        );
    }

    /// The capsule on the screen, without the box below it.
    fn body_frame(&self) -> NSRect {
        let mut frame = self.panel.frame();
        let foot = self.foot.now().min(frame.size.height);
        frame.origin.y += foot;
        frame.size.height -= foot;
        frame
    }

    /// The capsule's size now, or the circle it opens from when it is hidden or on its way out.
    /// With the box to type in open it opens from that.
    fn shown_size(&self) -> NSSize {
        if self.staying() || matches!(self.anim, Anim::Fold { .. }) {
            self.body.get()
        } else if let Some(size) = self.boxed {
            NSSize::new(size.width, 0.0)
        } else {
            NSSize::new(motion::BLOB, HEIGHT)
        }
    }

    /// Whether the pill is up and not already leaving.
    fn staying(&self) -> bool {
        self.panel.isVisible()
            && !matches!(
                self.anim,
                Anim::Exit { .. } | Anim::Fade { .. } | Anim::Fold { .. }
            )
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
        let sent = self.outgoing.as_mut().and_then(|content| content.rise(t));
        let alpha = match self.anim {
            _ if sent.is_some() => sent.unwrap_or_default(),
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
        self.set_lead(0.0);
    }

    /// How much of a capsule `width` wide the bars have.
    fn for_bars(&self, width: f64) -> f64 {
        let tail = if self.lead > 0.0 { TAIL } else { 0.0 };
        (width - self.lead - tail).max(0.0)
    }

    /// Makes room for the monitor's dot left of the bars, or takes the dot away with 0.
    fn set_lead(&mut self, lead: f64) {
        self.lead = lead;
        without_actions(|| self.dot.setHidden(lead == 0.0));
    }

    /// Hides the bars, and leaves them at rest for the next recording.
    fn hide_waveform(&mut self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.waveform.layer.setHidden(true);
        self.dot.setHidden(true);
        CATransaction::commit();
    }

    /// Fades the pill away as it is.
    fn fade_out(&mut self) {
        if !self.staying() {
            return;
        }
        if self.boxed.is_some() {
            self.fold();
            return;
        }
        self.anim = Anim::Fade {
            start: Instant::now(),
        };
        self.start_motion_timer();
        self.sync_scroll_monitor();
    }

    /// Closes the capsule down onto the box to type in.
    fn fold(&mut self) {
        self.leave_glide();
        self.retire_content();
        self.anim = Anim::Fold {
            start: Instant::now(),
            from: self.body.get().height,
        };
        self.motion_tick();
        self.start_motion_timer();
        self.sync_scroll_monitor();
        self.sync_mouse();
    }

    /// Draws a dash that fades out where it was in a capsule `width` wide.
    fn draw_dash(&mut self, t: f64, width: f64) {
        let Some(offset) = self.dash else {
            return;
        };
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
        let mut moving = self.foot.moving() || self.span.moving() || place::moving();
        moving |= self.caption.tick();
        if self.boxed.is_none() && !self.span.moving() && self.span.end() > 0.0 {
            // Without the box the capsule goes on to its own width.
            let width = self.body.get().width;
            if self.span.end() > width {
                self.span.go(width, motion::MORPH);
                moving = true;
            } else {
                self.span = Track::at(0.0);
            }
        }
        for content in self.content.iter_mut().chain(&mut self.outgoing) {
            moving |= content.tick();
        }
        let feeding = self.content.as_ref().is_some_and(Content::feeding);
        self.feed.show(feeding);
        let queueing = self.content.as_ref().is_some_and(Content::queueing);
        self.queued.go(f64::from(u8::from(queueing)), motion::MERGE);
        moving |= self.queued.moving();
        moving |= self.draw_feed();
        match self.anim {
            Anim::Still => {
                let size = self.body.get();
                self.place(size.width, size.height);
                if !moving {
                    self.stop_motion_timer();
                }
            }
            Anim::Fold { start, from } => {
                let t = start.elapsed().as_secs_f64();
                let width = self.body.get().width;
                self.place(width, motion::morph(t, from, 0.0));
                if !self.waveform.layer.isHidden() {
                    self.waveform.frame(
                        width.min(self.waveform.reach()),
                        motion::leaving_alpha(t),
                        false,
                    );
                }
                self.draw_dash(t, width);
                if t >= motion::MORPH {
                    self.finish_exit();
                }
            }
            Anim::Enter { start, from, to } => {
                let t = start.elapsed().as_secs_f64();
                let width = snap(motion::enter_width(t, from.width, to));
                self.place(width, motion::enter_height_from(t, from.height));
                let reveal = motion::enter_reveal(self.revealed.elapsed().as_secs_f64());
                // The newest bars stay at the edge, as it moves.
                self.waveform.fit(self.for_bars(width));
                self.waveform.frame(
                    self.for_bars(width).min(self.waveform.reach()),
                    reveal,
                    true,
                );
                self.waveform.centre_on(self.lead + self.for_bars(width) / 2.0);
                motion::set_alpha(&self.dot, reveal);
                if t >= motion::ENTER {
                    self.anim = Anim::Still;
                    if !moving {
                        self.stop_motion_timer();
                    }
                }
            }
            Anim::Morph { start, from } => {
                let t = start.elapsed().as_secs_f64();
                let Some(content) = &self.content else {
                    self.anim = Anim::Still;
                    return;
                };
                let to = self.target(content);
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
                        // The newest bars stay at the edge, as it moves.
                        self.waveform.fit(self.for_bars(width));
                        motion::enter_reveal(self.revealed.elapsed().as_secs_f64())
                    } else {
                        motion::leaving_alpha(t)
                    };
                    let alpha = if content.voice() == Some(true) {
                        // None shows before the line of work has made room.
                        alpha * motion::row_reveal((height - HEIGHT) / ROW)
                    } else {
                        alpha
                    };
                    self.waveform
                        .frame(
                            self.for_bars(width).min(self.waveform.reach()),
                            alpha,
                            listening,
                        );
                    self.waveform.centre_on(self.lead + self.for_bars(width) / 2.0);
                    motion::set_alpha(&self.dot, alpha);
                    if !listening && alpha <= 0.0 {
                        self.hide_waveform();
                    }
                }
                self.draw_dash(t, width);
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
                let size = self.body.get();
                self.place(size.width, size.height);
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
                    Some(content) if card => self.target(content),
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

    /// Draws the director's rows, and the messages that wait below them, in the capsule as it is
    /// now. Returns whether the rows still move.
    fn draw_feed(&mut self) -> bool {
        let (width, foot) = (self.surface_width(), self.foot.now());
        let open = self.body.get().height - HEIGHT;
        let feeding = self.content.as_ref().is_some_and(Content::feeding);
        let below = if feeding { open - feed::HEIGHT } else { open };
        let room = self.queue.room();
        self.queue.place(
            width,
            foot + (below - room).min(0.0),
            queue::reveal(below, room) * self.queued.now(),
        );
        without_actions(|| {
            self.rows
                .setPosition(NSPoint::new(0.0, foot + below.clamp(0.0, room)));
        });
        self.feed
            .tick(width, motion::row_reveal(open / feed::HEIGHT))
    }

    /// Begins the exit from the contracted capsule, with the dash where its glide left it.
    fn start_exit(&mut self, now: Instant) {
        if self.boxed.is_some() || reduce_motion() {
            self.fade_out();
            return;
        }
        let label = !matches!(self.anim, Anim::Process { .. });
        // The whole surface gathers, with what a box just gone has left of its width.
        let size = NSSize::new(self.surface_width(), self.body.get().height);
        self.span = Track::at(0.0);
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
        self.sync_mouse();
    }

    /// Hides the pill at the end of the exit and leaves everything ready for the next status.
    fn finish_exit(&mut self) {
        self.panel.orderOut(None);
        self.stop_motion_timer();
        self.anim = Anim::Still;
        self.dash = None;
        self.drop_content();
        self.restore_capsule();
        self.hide_waveform();
        self.waveform.clear(motion::FULL);
        self.hears = Hears::No;
        self.caption.clear();
        if self.boxed.is_none() {
            self.foot = Track::at(0.0);
        }
        self.place(motion::FULL, HEIGHT);
        self.sync_scroll_monitor();
    }

    /// Hides the message shown as number `shown`, if it is still up.
    pub fn mtm(&self) -> MainThreadMarker {
        self.panel.mtm()
    }

    /// Whether what is on show is the live monitor's.
    pub fn monitoring(&self) -> bool {
        self.staying() && self.content.as_ref().map_or(self.watching, |c| c.monitor)
    }

    /// Whether message number `shown` is still the one on show.
    pub fn shows(&self, shown: u64) -> bool {
        self.shown == shown
    }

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
                && (frame.origin.y..frame.origin.y + frame.size.height).contains(&at.y)
                // A box open below the card is as good as a pointer on it.
                || self.boxed.is_some(),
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

    /// Adds the microphone's level, auto-gained for the bars, to the waveform.
    pub fn tick(&mut self) {
        self.waveform.push(if self.watching {
            audio::monitor_height()
        } else {
            audio::metered_height()
        });
    }

    fn start_timer(&mut self) {
        let tick = self.hooks.tick;
        let block = RcBlock::new(move |_: NonNull<NSTimer>| tick());
        // SAFETY: called on the main thread, where the run loop and its block live.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(TICK, true, &block);
            // The common modes, so the bars keep moving while a menu is held open.
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            self.timer = Some(timer);
        }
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

    /// Sizes the capsule and puts it in its place on the main screen, the one with the keyboard
    /// focus, with room for the box below it. What it holds keeps to its middle.
    fn place(&self, width: f64, height: f64) {
        // Rounded together, so the top edge does not tremble while one grows and the other shrinks.
        let foot = self.foot.now();
        let whole = (height + foot).round();
        let foot = foot.round();
        let body = NSSize::new(snap(width), whole - foot);
        self.body.set(body);
        let wide = self.surface_width();
        let size = NSSize::new(wide, (body.height + foot + place::crown()).max(1.0));
        let frame = match NSScreen::mainScreen(self.panel.mtm()) {
            Some(screen) => place::frame(screen.visibleFrame(), size),
            None => NSRect::new(self.panel.frame().origin, size),
        };
        self.panel.setFrame_display(frame, true);
        without_actions(|| {
            self.stage
                .setPosition(NSPoint::new((wide - body.width) / 2.0, foot));
        });
        for content in self.content.iter().chain(&self.outgoing) {
            content.centre(NSSize::new(wide, body.height), foot);
        }
        self.caption.fit(wide);
    }
}

/// Changes layers at once, without Core Animation's own easing.
fn without_actions(change: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    change();
    CATransaction::commit();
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
    let panel = clear_panel(frame, 0, mtm);
    let (glass, tint) = glass(frame, mtm);
    panel.setContentView(Some(&glass));
    (panel, glass, tint)
}

/// A clear panel at `frame` that floats `above` levels over the capsule and holds nothing yet.
pub(crate) fn clear_panel(frame: NSRect, above: isize, mtm: MainThreadMarker) -> Retained<NSPanel> {
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    float(&panel, above);
    panel
}

/// Huss's panels are left out of screen shares and recordings.
static PRIVATE: AtomicBool = AtomicBool::new(false);

fn sharing() -> NSWindowSharingType {
    if PRIVATE.load(Ordering::Relaxed) {
        NSWindowSharingType::None
    } else {
        NSWindowSharingType::ReadOnly
    }
}

/// Leaves everything that belongs to the capsule out of screen shares, or lets it in again.
pub fn set_private(private: bool, mtm: MainThreadMarker) {
    PRIVATE.store(private, Ordering::Relaxed);
    for window in NSApplication::sharedApplication(mtm).windows() {
        // Not the menu-bar item, which is the system's.
        if window.isKindOfClass(NSPanel::class()) {
            window.setSharingType(sharing());
        }
    }
}

/// Makes a borderless `panel` float over every app, `above` levels over the capsule.
pub(crate) fn float(panel: &NSPanel, above: isize) {
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSStatusWindowLevel + above);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    // The shadow would draw a hard line around the pill.
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    panel.setHidesOnDeactivate(false);
    panel.setSharingType(sharing());
    // Huss moves them itself. The system would blur one away on its own over that.
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setAppearance(
        NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
    );
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
}

/// The capsule's dark glass at `frame`, with round ends and its outline: the glass, and the tint
/// to draw in. The glass stretches its tint.
pub(crate) fn glass(
    frame: NSRect,
    mtm: MainThreadMarker,
) -> (Retained<NSVisualEffectView>, Retained<NSView>) {
    let glass = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    glass.setMaterial(NSVisualEffectMaterial::HUDWindow);
    glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    glass.setState(NSVisualEffectState::Active);
    round(&glass, RADIUS, &NSColor::clearColor());
    let tint = NSView::initWithFrame(NSView::alloc(mtm), frame);
    tint.setAutoresizingMask(stretch());
    round(&tint, RADIUS, &NSColor::colorWithWhite_alpha(0.0, 0.62));
    outline(&tint);
    glass.addSubview(&tint);
    (glass, tint)
}

/// Keeps a view as large as the one it is in.
pub(crate) fn stretch() -> NSAutoresizingMaskOptions {
    NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable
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
/// The horizontal travel that adds up to one swipe between questions, in points.
const SWIPE_STEP: f64 = 24.0;
/// How long the rest of one swipe's events still belong to it, after a step was taken.
const SWIPE_REST: Duration = Duration::from_millis(350);

/// Turns the stream of horizontal scroll deltas of a trackpad swipe into one step. The travel
/// adds up until it reaches [`SWIPE_STEP`]; the rest of that gesture is then ignored, and the
/// next swipe counts once the deltas have rested for [`SWIPE_REST`].
#[derive(Debug, Default)]
struct Swipe {
    travel: f64,
    fired: Option<Instant>,
}

impl Swipe {
    /// Whether a swipe is under way without having reached a step yet.
    fn traveling(&self) -> bool {
        self.travel != 0.0
    }

    /// Takes `(dx, dy)` at `now`. Returns `Some(true)` for a swipe left (forward), `Some(false)`
    /// for a swipe right (back), and `None` while the gesture has not travelled far enough.
    fn step(&mut self, dx: f64, dy: f64, now: Instant) -> Option<bool> {
        if dx.abs() < SCROLL_STEP || dx.abs() <= dy.abs() {
            return None;
        }
        if let Some(at) = self.fired {
            if now.duration_since(at) < SWIPE_REST {
                // Still the same gesture: keep resting even if the fingers go on moving.
                self.fired = Some(now);
                return None;
            }
            self.fired = None;
            self.travel = 0.0;
        }
        if self.travel * dx < 0.0 {
            self.travel = 0.0;
        }
        self.travel += dx;
        if self.travel.abs() < SWIPE_STEP {
            return None;
        }
        // AppKit's inverted deltas under natural scrolling are positive for a swipe left, which
        // moves forward, as they are positive downward for a downward scroll.
        let forward = self.travel > 0.0;
        self.travel = 0.0;
        self.fired = Some(now);
        Some(forward)
    }
}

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
pub(crate) fn round(view: &NSView, radius: f64, color: &NSColor) {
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

    #[test]
    fn the_line_at_the_foot_is_the_context_and_a_hint_under_the_pointer() {
        let earshot = Attached {
            kind: crate::monitor::Kind::Folder,
            name: "earshot".into(),
        };
        let name = || Some(caption::Line::Context(earshot.clone()));
        let hint = |change| Some(caption::Line::Hint { change });
        let context = Some(&earshot);
        let line = |hears, hovered, context| super::line(hears, hovered, context, None);
        assert_eq!(line(Hears::Quietly, false, None), None);
        assert_eq!(line(Hears::Quietly, true, None), hint(false));
        assert_eq!(line(Hears::Quietly, false, context), name());
        assert_eq!(line(Hears::Quietly, true, context), hint(true));
        // An answer that is being read stays as it is.
        assert_eq!(line(Hears::Answering, true, None), None);
        assert_eq!(line(Hears::Answering, true, context), name());
        // The next question shows below it, before the context.
        assert_eq!(
            super::line(Hears::Answering, true, context, Some("Why?")),
            Some(caption::Line::Answering("Why?".into()))
        );
        // Without the monitor, or once it only sums up, there is no line.
        for status in [Status::Listening, Status::Monitor(View::Busy("…".into()))] {
            assert_eq!(line(Hears::of(&status), true, context), None);
        }
    }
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
    fn a_swipe_left_moves_forward_once_and_a_swipe_right_back() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut swipe = Swipe::default();
        // A trackpad swipe arrives in many small deltas, which add up until they reach a step.
        for ms in [0, 10, 20] {
            assert_eq!(swipe.step(6.0, 0.2, at(ms)), None);
        }
        assert!(swipe.traveling());
        // A swipe left (positive) reaches the step and moves forward.
        assert_eq!(swipe.step(8.0, 0.0, at(30)), Some(true));
        assert!(!swipe.traveling());
        // The rest of that same gesture does not step again, however long it goes on.
        for ms in [40, 100, 200, 300] {
            assert_eq!(swipe.step(20.0, 0.0, at(ms)), None);
        }
        // Once the deltas rest, a swipe right (negative) goes back.
        for (ms, expected) in [(700, None), (710, None), (720, Some(false))] {
            assert_eq!(swipe.step(-10.0, 0.0, at(ms)), expected, "at {ms}ms");
        }
    }

    #[test]
    fn a_vertical_scroll_and_tiny_horizontal_jitter_are_not_swipes() {
        let start = Instant::now();
        let mut swipe = Swipe::default();
        // Sideways-dominant only: a vertical scroll never counts.
        for (dx, dy) in [(10.0, 40.0), (40.0, -40.0), (0.0, 10.0)] {
            assert_eq!(swipe.step(dx, dy, start), None);
        }
        // Faint horizontal jitter below one scroll step never adds up.
        for ms in 0..50 {
            assert_eq!(swipe.step(0.1, 0.0, start + Duration::from_millis(ms)), None);
        }
        assert!(!swipe.traveling());
        // Reversing before reaching a step clears the travel.
        assert_eq!(swipe.step(12.0, 0.0, start), None);
        assert_eq!(swipe.step(-12.0, 0.0, start), None);
        assert_eq!(swipe.travel, -12.0);
        assert_eq!(swipe.step(-12.0, 0.0, start), Some(false));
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
        let old_width = 30.0 * 4.0 + 2.0 + 2.0 * 22.0;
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
