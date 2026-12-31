//! The box to type in, to the director or, while the live monitor runs, for its context: a glass capsule that unfolds where the pill sits when right
//! Shift is tapped twice. When the pill shows something, the box has no glass of its own: the
//! pill's surface grows a foot for it, and the box draws in that, so there is one panel with one
//! outline. An answer to a question is one more row after its options. The box takes the keyboard
//! without bringing Huss to the front, so the app the user was in stays as it is. Return sends,
//! Shift + Return starts a new line, and Esc or a click elsewhere closes it and keeps the draft.
//!
//! The box lets go of the keyboard the moment it closes: its contents leave in a second panel, or
//! in the pill itself, which takes over the box as it is and turns it into the line of work.
//! Main thread only.

use crate::audio;
use crate::config::{self, Autocomplete};
use crate::content::{
    CARD_PAD, KEYCAP, KEYCAP_GAP, PADDING, ROW, ROW_HEIGHT, ROW_LIGHT, ROW_PAD, ROW_RADIUS,
    ROW_TEXT_PAD, keycap,
};
use crate::grip::{self, Drag};
use crate::motion::{self, Line, Track, reduce_motion};
use crate::overlay::{
    FRAME, HEIGHT, RADIUS, TICK, clear_panel, float, glass, round, scroll_at, snap, stretch,
};
use crate::place::{self, PANEL};
use crate::session::For;
use crate::waveform::Waveform;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{
    ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    sel,
};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezierPath, NSBorderType, NSColor, NSEvent,
    NSEventModifierFlags, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSPanel,
    NSScreen, NSScrollView, NSScrollerStyle, NSStringDrawing, NSTextField, NSTextInputClient,
    NSTextView, NSView, NSWindowStyleMask,
};
use objc2_foundation::{
    NSDictionary, NSNotFound, NSObjectProtocol, NSPoint, NSRange, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};
use objc2_quartz_core::{
    CALayer, CAShapeLayer, CATransaction, CATransform3D, kCALineCapRound, kCALineJoinRound,
};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::time::Instant;

const TEXT_SIZE: f64 = 13.0;
/// Above and below the text, once it is more than a line.
const PAD: f64 = 10.0;
/// The tallest the text grows before it scrolls: eight lines and the edge of the next.
const TEXT_MAX: f64 = 144.0;
/// The round send button, set into the capsule's round end.
const BUTTON: f64 = 26.0;
/// Between the text and the button.
const BUTTON_GAP: f64 = 10.0;
/// Below the row of an answer: as far as it is from the card's sides.
const ROW_FOOT: f64 = CARD_PAD - ROW_PAD;

/// Where things go in the box, from its edges.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    left: f64,
    /// Above and below the text, and the least height of those three.
    pad: f64,
    least: f64,
    /// Below all that.
    foot: f64,
    /// From the right end to the button.
    right: f64,
    /// The grey the text is on: from the box's sides, from its top and foot, and its corners.
    side: f64,
    edge: f64,
    radius: f64,
}

/// Around the grey of a message, whose corners follow the capsule's.
const EDGE: f64 = 4.0;

/// A message to the director fills a capsule.
const MESSAGE: Layout = Layout {
    left: PADDING + LABEL_INSET,
    pad: PAD,
    least: HEIGHT,
    foot: 0.0,
    right: (HEIGHT - BUTTON) / 2.0,
    side: EDGE,
    edge: EDGE,
    radius: RADIUS - EDGE,
};
/// An answer is a row like a question's options, with a number of its own.
const ANSWER: Layout = Layout {
    left: CARD_PAD + KEYCAP + KEYCAP_GAP + LABEL_INSET,
    pad: ROW_TEXT_PAD,
    least: ROW_HEIGHT,
    foot: ROW_FOOT,
    right: ROW_FOOT + (ROW_HEIGHT - BUTTON) / 2.0,
    side: CARD_PAD - ROW_PAD,
    edge: 0.0,
    radius: ROW_RADIUS,
};

impl Layout {
    fn text_width(self, width: f64) -> f64 {
        width - self.left - BUTTON - self.right - BUTTON_GAP
    }

    /// The height of the box around text `text` tall, no more than fits before the text scrolls.
    fn height(self, text: f64) -> f64 {
        (text.min(TEXT_MAX) + 2.0 * self.pad).max(self.least).ceil() + self.foot
    }

    /// The send button in a box `width` wide.
    fn button(self, width: f64) -> NSRect {
        NSRect::new(
            NSPoint::new(
                width - self.right - BUTTON,
                self.foot + (self.least - BUTTON) / 2.0,
            ),
            NSSize::new(BUTTON, BUTTON),
        )
    }
}

/// A line more or less.
pub const GROW: f64 = 0.18;
/// The button lights up.
const LIGHT: f64 = 0.16;
/// The placeholder comes back into an empty box. It makes way at once for the first letter, which
/// would land on top of it.
const PROMPT: f64 = 0.16;
/// What a label keeps free before its text, so that it starts where the caret stands.
const LABEL_INSET: f64 = 2.0;
/// A dictation fades in or out.
const VOICE_FADE: f64 = 0.16;
/// Between the number of an answer and the bars.
const VOICE_GAP: f64 = 6.0;
/// The box closes with nothing sent.
const CLOSE: f64 = 0.24;
/// How small the button's light is before there is anything to send.
const LIGHT_FROM: f64 = 0.5;
/// How far the placeholder slides as it comes back.
const SLIP: f64 = 6.0;
/// Seconds without typing before a suggestion is asked for. Short enough that the ghost text
/// keeps up with typing, since a suggestion takes a little over a tenth of a second to come back.
const PAUSE: f64 = 0.07;
/// How light the ghost text is, between the text and the placeholder.
const GHOST_ALPHA: f64 = 0.42;

/// The light blue of the voice bars in command mode.
const BLUE: (f64, f64, f64) = (0.62, 0.82, 1.0);

/// What the box calls back on the main thread, once whatever it is in the middle of is over.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// Return, or the button.
    pub send: fn(),
    /// Esc.
    pub cancel: fn(),
    /// The keyboard went elsewhere: call `lost_focus`.
    pub blur: fn(),
    /// The text changed: call `fit`.
    pub changed: fn(),
    /// Time for the next motion frame: call `motion_tick`.
    pub motion: fn(),
    /// Time for the next step of the waveform: call `tick`.
    pub tick: fn(),
    /// The typing paused: call `suggest`.
    pub suggest: fn(),
    /// A suggestion came back for request `.0`: call `suggested`.
    pub suggested: fn(u64, Result<String, String>),
    /// Tab or Right arrow: call `accept`. Says whether there was ghost text to take.
    pub accept: fn() -> bool,
    /// Esc or a click in the text: call `dismiss`. Says whether there was ghost text to clear.
    pub dismiss: fn() -> bool,
    /// A click on the box at window point `(.0, .1)` that was not a drag: put the caret there.
    pub click: fn(f64, f64),
    /// What the user does to move the capsule by dragging the box.
    pub mv: grip::Move,
}

/// What a dictation into the box is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dictation {
    /// The microphone is open.
    Listening,
    /// What was said is being transcribed.
    Writing,
}

fn later(hook: fn()) {
    DispatchQueue::main().exec_async(hook);
}

define_class!(
    // SAFETY: NSPanel has no subclassing requirements that this breaks, and KeyPanel does not
    // implement Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Hooks]
    /// A borderless panel that takes the keyboard all the same.
    struct KeyPanel;

    impl KeyPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
            later(self.ivars().blur);
        }
    }
);

struct BoxIvars {
    drag: Drag,
    click: fn(f64, f64),
    /// The press that began a double click, whose release belongs to the reset.
    reset: Cell<bool>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements that this breaks, and BoxIvars does not
    // implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = BoxIvars]
    /// The box's whole surface: dragging anywhere on it moves the capsule, while the send button
    /// keeps its clicks, a plain click in the text puts the caret there, and the wheel still
    /// scrolls a long message.
    struct BoxSurface;

    impl BoxSurface {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let ivars = self.ivars();
            ivars.reset.set(event.clickCount() == 2);
            ivars.drag.down(event.clickCount());
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, _event: &NSEvent) {
            self.ivars().drag.dragged();
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let ivars = self.ivars();
            if ivars.reset.replace(false) {
                return;
            }
            let moved = ivars.drag.moved();
            ivars.drag.up();
            if !moved {
                let at = event.locationInWindow();
                (ivars.click)(at.x, at.y);
            }
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
        /// Lets a click on the send button through to it, and takes every other click itself.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, at: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: at] };
            match hit {
                Some(hit) if hit.isKindOfClass(Press::class()) => Some(hit),
                Some(_) => {
                    let view: &NSView = self;
                    Some(view.retain())
                }
                None => None,
            }
        }
        /// Hands a scroll to the scroll view under the pointer, which the hit test took the
        /// wheel away from.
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

/// What the text view keeps besides its hooks: the ghost suggestion drawn after the caret.
struct EditorIvars {
    hooks: Hooks,
    ghost: RefCell<String>,
}

define_class!(
    // SAFETY: NSTextView has no subclassing requirements that this breaks, and Editor does not
    // implement Drop.
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EditorIvars]
    /// The text, with the keys that send and close it, and the ghost suggestion after the caret.
    struct Editor;

    impl Editor {
        /// Keys arrive here once an input method has had its turn, so Return and Esc in the middle
        /// of composing a character stay with that.
        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, command: Sel) {
            let hooks = self.ivars().hooks;
            if command == sel!(insertNewline:) {
                if shift_held(self.mtm()) {
                    let _: () = unsafe {
                        msg_send![self, insertNewlineIgnoringFieldEditor: None::<&AnyObject>]
                    };
                } else {
                    later(hooks.send);
                }
            } else if command == sel!(insertTab:) || command == sel!(moveRight:) {
                // Tab or Right arrow takes the ghost suggestion, if there is one.
                if !(hooks.accept)() {
                    let _: () = unsafe { msg_send![super(self), doCommandBySelector: command] };
                }
            } else if command == sel!(cancelOperation:) || command == sel!(complete:) {
                // Esc clears the ghost suggestion first, and closes the box without one.
                if command == sel!(cancelOperation:) && (hooks.dismiss)() {
                    return;
                }
                later(hooks.cancel);
            } else {
                // Any other command, such as a deletion or moving the caret, takes the ghost
                // suggestion away; a deletion then makes it new.
                (hooks.dismiss)();
                let _: () = unsafe { msg_send![super(self), doCommandBySelector: command] };
            }
        }

        #[unsafe(method(didChangeText))]
        fn did_change(&self) {
            let _: () = unsafe { msg_send![super(self), didChangeText] };
            later(self.ivars().hooks.changed);
        }

        /// An input method shows a character it is still composing, which is no change yet.
        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked(&self, text: &AnyObject, selected: NSRange, replaced: NSRange) {
            let _: () = unsafe {
                msg_send![
                    super(self),
                    setMarkedText: text,
                    selectedRange: selected,
                    replacementRange: replaced
                ]
            };
            later(self.ivars().hooks.changed);
        }

        /// A click in the text leaves the caret where it lands, not at the end: the ghost
        /// suggestion goes.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            (self.ivars().hooks.dismiss)();
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
        }

        /// The ghost text to draw after the caret, or empty for none.
        #[unsafe(method(setGhost:))]
        fn set_ghost(&self, text: &NSString) {
            *self.ivars().ghost.borrow_mut() = text.to_string();
            self.setNeedsDisplay(true);
        }

        /// Draws the text, then the ghost suggestion after the caret when the caret is at the end.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, rect: NSRect) {
            let _: () = unsafe { msg_send![super(self), drawRect: rect] };
            let ghost = self.ivars().ghost.borrow();
            if ghost.is_empty() || self.hasMarkedText() {
                return;
            }
            let range = self.selectedRange();
            let length = self.string().length();
            if range.length != 0 || range.location != length {
                return;
            }
            // SAFETY: read on the main thread, where the view lives.
            let (Some(manager), Some(container)) =
                (unsafe { (self.layoutManager(), self.textContainer()) })
            else {
                return;
            };
            manager.ensureLayoutForTextContainer(&container);
            let origin = self.textContainerOrigin();
            let glyphs = manager.numberOfGlyphs();
            let on_extra_line = length == 0 || self.string().to_string().ends_with('\n');
            let (x, y) = if on_extra_line || glyphs == 0 {
                let extra = manager.extraLineFragmentRect();
                (origin.x + extra.origin.x, origin.y + extra.origin.y)
            } else {
                let last = glyphs - 1;
                // SAFETY: the glyph index is one of the manager's own, and no range is wanted.
                let line = unsafe {
                    manager
                        .lineFragmentRectForGlyphAtIndex_effectiveRange(last, std::ptr::null_mut())
                };
                let glyph = manager
                    .boundingRectForGlyphRange_inTextContainer(NSRange::new(last, 1), &container);
                (
                    origin.x + glyph.origin.x + glyph.size.width,
                    origin.y + line.origin.y,
                )
            };
            let font = self
                .font()
                .unwrap_or_else(|| NSFont::systemFontOfSize(TEXT_SIZE));
            let color = NSColor::colorWithWhite_alpha(1.0, GHOST_ALPHA);
            let (font, color): (&AnyObject, &AnyObject) = (&font, &color);
            // SAFETY: AppKit's own keys, each with the kind of object it takes.
            let attributes = unsafe {
                let keys = [NSFontAttributeName, NSForegroundColorAttributeName];
                NSDictionary::from_slices(&keys, &[font, color])
            };
            let width = |text: &str| -> f64 {
                // SAFETY: the same attributes are given to NSString drawing.
                unsafe {
                    NSString::from_str(text)
                        .sizeWithAttributes(Some(&attributes))
                        .width
                }
            };
            let available = self.bounds().size.width - x;
            if available < 12.0 {
                return;
            }
            // Keep the ghost inside the text column: cut it short with an ellipsis if needed.
            let mut shown = ghost.clone();
            if width(&shown) > available {
                while shown.chars().count() > 1 && width(&format!("{shown}…")) > available {
                    shown.pop();
                }
                if width(&format!("{shown}…")) <= available {
                    shown.push('…');
                }
            }
            let shown = NSString::from_str(&shown);
            // SAFETY: drawn on the main thread, in this view's own coordinates, with a font and a
            // colour for its two keys.
            unsafe {
                shown.drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attributes));
            }
        }

        /// The app has no Edit menu to give these their meaning.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let Some(shortcut) = shortcut(event) else {
                return unsafe { msg_send![super(self), performKeyEquivalent: event] };
            };
            let none = None::<&AnyObject>;
            unsafe {
                match shortcut {
                    Shortcut::Undo => {
                        if let Some(undo) = self.undoManager() {
                            undo.undo();
                        }
                    }
                    Shortcut::Redo => {
                        if let Some(undo) = self.undoManager() {
                            undo.redo();
                        }
                    }
                    Shortcut::Cut => msg_send![self, cut: none],
                    Shortcut::Copy => msg_send![self, copy: none],
                    Shortcut::Paste => msg_send![self, pasteAsPlainText: none],
                    Shortcut::SelectAll => msg_send![self, selectAll: none],
                    Shortcut::Close => later(self.ivars().hooks.cancel),
                }
            }
            true
        }
    }
);

define_class!(
    // SAFETY: NSView has no subclassing requirements that this breaks, and Press does not
    // implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Hooks]
    /// A clear view over the send button.
    struct Press;

    impl Press {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            later(self.ivars().send);
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
    }
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortcut {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Close,
}

fn shortcut(event: &NSEvent) -> Option<Shortcut> {
    let held = event.modifierFlags();
    if !held.contains(NSEventModifierFlags::Command)
        || held.intersects(NSEventModifierFlags::Control | NSEventModifierFlags::Option)
    {
        return None;
    }
    let letter = event
        .charactersIgnoringModifiers()
        .and_then(|text| text.to_string().chars().next());
    shortcut_of(
        letter,
        event.keyCode(),
        held.contains(NSEventModifierFlags::Shift),
    )
}

/// The shortcut for `letter`, or for key `code` when the keyboard writes something other than
/// Latin letters.
fn shortcut_of(letter: Option<char>, code: u16, shift: bool) -> Option<Shortcut> {
    let letter = letter
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_lowercase())
        .or(match code {
            0 => Some('a'),
            6 => Some('z'),
            7 => Some('x'),
            8 => Some('c'),
            9 => Some('v'),
            13 => Some('w'),
            _ => None,
        })?;
    match (letter, shift) {
        ('z', false) => Some(Shortcut::Undo),
        ('z', true) => Some(Shortcut::Redo),
        ('x', false) => Some(Shortcut::Cut),
        ('c', false) => Some(Shortcut::Copy),
        ('v', _) => Some(Shortcut::Paste),
        ('a', false) => Some(Shortcut::SelectAll),
        ('w', false) => Some(Shortcut::Close),
        _ => None,
    }
}

fn shift_held(mtm: MainThreadMarker) -> bool {
    NSApplication::sharedApplication(mtm)
        .currentEvent()
        .is_some_and(|event| event.modifierFlags().contains(NSEventModifierFlags::Shift))
}

/// The text to send: what was typed, without the blank around it. `None` when that is all.
fn message(typed: &str) -> Option<String> {
    let text = typed.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A dictation in the box: the bars and then the dash, on the grey where the words will land. With
/// text there already they get a row of their own below it.
struct Voice {
    waveform: Waveform,
    line: Line,
    /// What the dictation is doing, and since when; `None` once it is over.
    now: Option<(Dictation, Instant)>,
    /// The width of the bars when the transcription began.
    from: f64,
    /// There was text in the box, so the row is below it.
    below: bool,
    shown: Track,
}

impl Voice {
    fn new() -> Voice {
        Voice {
            waveform: Waveform::new(HEIGHT / 2.0),
            line: Line::new(),
            now: None,
            from: motion::FULL,
            below: false,
            shown: Track::at(0.0),
        }
    }

    /// Draws it on the grey, `width` wide.
    fn draw(&mut self, width: f64) {
        let alpha = self.shown.now();
        let centre = width / 2.0;
        match self.now {
            Some((Dictation::Writing, since)) => {
                let t = since.elapsed().as_secs_f64();
                let narrow = motion::processing_width(t, self.from);
                if t < motion::MERGE {
                    self.waveform.collapse(
                        narrow,
                        motion::merge(t),
                        motion::merge_alpha(t) * alpha,
                    );
                    self.waveform.centre_on(centre);
                } else {
                    self.waveform.hide();
                }
                let (scale, glow, x) = if t < motion::MERGE {
                    (motion::line_in(t), motion::line_in_alpha(t), centre)
                } else {
                    let x = centre - narrow / 2.0 + motion::line_x(t, narrow);
                    (1.0, 1.0, x)
                };
                self.line.place(
                    x,
                    HEIGHT / 2.0,
                    motion::LINE_WIDTH * scale,
                    motion::LINE_HEIGHT * scale,
                    glow * alpha,
                );
            }
            Some((Dictation::Listening, _)) => {
                self.waveform.fit(width);
                self.waveform.frame(width, alpha, true);
            }
            // It fades as it is.
            None => {
                self.waveform
                    .layer
                    .setOpacity(self.waveform.layer.opacity().min(alpha as f32));
                self.line
                    .layer
                    .setOpacity(self.line.layer.opacity().min(alpha as f32));
            }
        }
    }

    fn moving(&self) -> bool {
        self.shown.moving() || matches!(self.now, Some((Dictation::Writing, _)))
    }
}

/// What is in the box, as wide as the box will be and as tall as it is right now.
struct Page {
    view: Retained<NSView>,
    scroll: Retained<NSScrollView>,
    editor: Retained<Editor>,
    placeholder: Retained<NSTextField>,
    /// The button under the pointer, which takes its clicks.
    press: Retained<Press>,
    layout: Layout,
    /// The grey the text is on, the same as an option's that is picked.
    field: Retained<CALayer>,
    /// The badge with the number of an answer.
    cap: Option<Retained<NSView>>,
    /// The button's disk, its light, and its arrow over the dark and over the light.
    base: Retained<CALayer>,
    light: Retained<CALayer>,
    arrow: Retained<CAShapeLayer>,
    lit_arrow: Retained<CAShapeLayer>,
    /// What a dictation draws in, on the grey.
    voice: Retained<CALayer>,
    /// How far a dictation has taken the place of the button, and of the empty text.
    dictated: f64,
    /// The width the box is laid out for.
    width: f64,
    /// How far the button is lit, and how far the placeholder has made way.
    ready: Track,
    begun: Track,
    /// The grey suggestion shown after the caret, also kept in the editor to draw.
    ghost: Option<String>,
    /// An empty box can be sent as well: it takes something away.
    clears: bool,
}

impl Page {
    fn new(
        placeholder: &str,
        text: &str,
        width: f64,
        number: Option<usize>,
        clears: bool,
        hooks: Hooks,
        mtm: MainThreadMarker,
    ) -> Page {
        let layout = if number.is_some() { ANSWER } else { MESSAGE };
        let size = NSSize::new(width, HEIGHT);
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
        view.setWantsLayer(true);
        let layer = view.layer().expect("the view is told to use a layer");

        let field = CALayer::new();
        field.setBackgroundColor(Some(
            &NSColor::colorWithWhite_alpha(1.0, ROW_LIGHT).CGColor(),
        ));
        field.setCornerRadius(layout.radius);
        layer.addSublayer(&field);
        let voice = CALayer::new();
        layer.addSublayer(&voice);
        let cap = number.map(|number| {
            let cap = keycap(number, mtm);
            view.addSubview(&cap);
            cap
        });
        let frame = layout.button(width);
        let base = disc(frame, &NSColor::whiteColor());
        let light = disc(frame, &NSColor::whiteColor());
        let arrow = arrow_dark(frame);
        let lit_arrow = arrow_dark(frame);
        layer.addSublayer(&base);
        layer.addSublayer(&light);
        layer.addSublayer(&arrow);
        layer.addSublayer(&lit_arrow);

        let font = NSFont::systemFontOfSize(TEXT_SIZE);
        let editor = Editor::alloc(mtm).set_ivars(EditorIvars {
            hooks,
            ghost: RefCell::new(String::new()),
        });
        let column = NSRect::new(
            NSPoint::ZERO,
            NSSize::new(layout.text_width(width), HEIGHT - 2.0 * PAD),
        );
        // SAFETY: an initialiser that NSTextView documents.
        let editor: Retained<Editor> = unsafe { msg_send![super(editor), initWithFrame: column] };
        // SAFETY: read on the main thread. Asking for the layout manager also keeps the view on
        // it, which measures the text.
        if let Some(container) = unsafe { editor.layoutManager().and(editor.textContainer()) } {
            container.setLineFragmentPadding(0.0);
            container.setWidthTracksTextView(true);
        }
        editor.setTextContainerInset(NSSize::ZERO);
        editor.setMinSize(NSSize::ZERO);
        editor.setMaxSize(NSSize::new(layout.text_width(width), f64::MAX));
        editor.setVerticallyResizable(true);
        editor.setHorizontallyResizable(false);
        editor.setRichText(false);
        editor.setDrawsBackground(false);
        editor.setFont(Some(&font));
        editor.setTextColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.92)));
        editor.setInsertionPointColor(Some(&blue(1.0)));
        editor.setAllowsUndo(true);
        editor.setAutomaticQuoteSubstitutionEnabled(false);
        editor.setAutomaticDashSubstitutionEnabled(false);
        editor.setAutomaticTextReplacementEnabled(false);
        editor.setContinuousSpellCheckingEnabled(false);
        editor.setString(&NSString::from_str(text));
        editor.setSelectedRange(NSRange::new(editor.string().length(), 0));

        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), column);
        scroll.setDrawsBackground(false);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setDocumentView(Some(&editor));

        let label = NSTextField::labelWithString(&NSString::from_str(placeholder), mtm);
        label.setFont(Some(&font));
        label.setTextColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.45)));
        label.sizeToFit();

        let press = Press::alloc(mtm).set_ivars(hooks);
        // SAFETY: NSView's designated initialiser.
        let press: Retained<Press> = unsafe { msg_send![super(press), initWithFrame: frame] };
        view.addSubview(&label);
        view.addSubview(&scroll);
        view.addSubview(&press);

        let page = Page {
            view,
            scroll,
            ready: Track::at(f64::from(clears || message(text).is_some())),
            begun: Track::at(f64::from(!text.is_empty())),
            editor,
            placeholder: label,
            press,
            layout,
            field,
            voice,
            dictated: 0.0,
            cap,
            base,
            light,
            arrow,
            lit_arrow,
            width,
            ghost: None,
            clears,
        };
        page.draw(HEIGHT);
        page
    }

    /// Lays the contents out for a box `width` wide, wrapping the text to it.
    fn set_width(&mut self, width: f64) {
        if (self.width - width).abs() < 0.01 {
            return;
        }
        self.width = width;
        let tw = self.layout.text_width(width);
        let frame = self.scroll.frame();
        self.scroll.setFrame(NSRect::new(
            frame.origin,
            NSSize::new(tw, frame.size.height),
        ));
        let editor = self.editor.frame();
        self.editor
            .setFrameSize(NSSize::new(tw, editor.size.height));
        self.editor.setMaxSize(NSSize::new(tw, f64::MAX));
        if self.ghost.is_some() {
            self.editor.setNeedsDisplay(true);
        }
    }

    /// Shows `text` as ghost text after the caret, or none.
    fn set_ghost(&mut self, text: Option<String>) {
        if self.ghost == text {
            return;
        }
        self.ghost = text;
        let ns = NSString::from_str(self.ghost.as_deref().unwrap_or(""));
        let _: () = unsafe { msg_send![&*self.editor, setGhost: &*ns] };
    }

    fn text(&self) -> String {
        self.editor.string().to_string()
    }

    /// How tall the whole text is.
    fn text_height(&self) -> f64 {
        // SAFETY: read on the main thread, where the view lives.
        unsafe {
            let (Some(manager), Some(container)) =
                (self.editor.layoutManager(), self.editor.textContainer())
            else {
                return HEIGHT - 2.0 * PAD;
            };
            manager.ensureLayoutForTextContainer(&container);
            let used = manager.usedRectForTextContainer(&container).size.height;
            // An empty box is as tall as its caret.
            used.max(self.placeholder.frame().size.height).ceil()
        }
    }

    /// How tall the box is for the whole text.
    fn height(&self) -> f64 {
        self.layout.height(self.text_height())
    }

    /// Where a dictation goes on the grey, from its left end, and how wide it is there: clear of
    /// the number.
    fn voice_span(&self) -> (f64, f64) {
        let layout = self.layout;
        let left = if self.cap.is_some() {
            layout.left - VOICE_GAP
        } else {
            layout.side
        };
        (left, snap(self.width - layout.side - left))
    }

    /// Lights the button and moves the placeholder for the text as it is now.
    fn react(&mut self) {
        let text = self.text();
        let ready = self.clears || message(&text).is_some();
        self.ready.go(f64::from(ready), LIGHT);
        let begun = !text.is_empty();
        self.begun
            .go(f64::from(begun), if begun { 0.0 } else { PROMPT });
    }

    /// Draws the page for a capsule `height` tall. The text keeps to the top edge, so its lines
    /// glide with it and a new one comes up from below; the button stays put at the foot.
    fn draw(&self, height: f64) {
        let width = self.width;
        self.view.setFrameSize(NSSize::new(width, height));
        let text = self.text_height();
        let shown = text.min(TEXT_MAX);
        let layout = self.layout;
        let above = ((layout.height(text) - layout.foot - shown) / 2.0).floor();
        let frame = NSRect::new(
            NSPoint::new(layout.left, height - above - shown),
            NSSize::new(layout.text_width(width), shown),
        );
        if self.scroll.frame() != frame {
            self.scroll.setFrame(frame);
        }
        let begun = self.begun.now();
        self.placeholder.setFrameOrigin(NSPoint::new(
            layout.left - LABEL_INSET + SLIP * begun,
            frame.origin.y,
        ));
        self.placeholder
            .setAlphaValue((1.0 - begun) * (1.0 - self.dictated));

        let ready = self.ready.now();
        let scale = LIGHT_FROM + (1.0 - LIGHT_FROM) * ready;
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let bottom = layout.foot + layout.edge;
        self.field.setFrame(NSRect::new(
            NSPoint::new(layout.side, bottom),
            NSSize::new(
                width - 2.0 * layout.side,
                (height - bottom - layout.edge).max(0.0),
            ),
        ));
        if let Some(cap) = &self.cap {
            // The number stays on the first line, as the row grows down.
            cap.setFrameOrigin(NSPoint::new(
                CARD_PAD,
                height - (layout.least + KEYCAP) / 2.0,
            ));
        }
        self.voice.setPosition(NSPoint::new(
            self.voice_span().0,
            layout.foot + (layout.least - HEIGHT) / 2.0,
        ));
        let free = 1.0 - self.dictated as f32;
        self.base.setOpacity(free);
        self.press.setHidden(self.dictated > 0.5);
        let button = layout.button(width);
        self.base.setFrame(button);
        self.light.setFrame(button);
        self.arrow.setFrame(button);
        self.lit_arrow.setFrame(button);
        self.press.setFrame(button);
        self.light.setOpacity(ready as f32 * free);
        self.light
            .setTransform(CATransform3D::new_scale(scale, scale, 1.0));
        self.arrow.setOpacity((1.0 - ready as f32) * free);
        self.lit_arrow.setOpacity(ready as f32 * free);
        CATransaction::commit();
    }

    fn moving(&self) -> bool {
        self.ready.moving() || self.begun.moving()
    }
}

/// A box on its way out, in a panel that never had the keyboard.
struct Leaving {
    page: Page,
    width: Track,
    height: Track,
    start: Instant,
    /// It was sent: its text rises toward the pill.
    sent: bool,
}

pub struct Composer {
    hooks: Hooks,
    panel: Retained<KeyPanel>,
    /// Its glass, and what its contents go in, over that: the box's surface, which takes a drag
    /// across all of it.
    glass: Retained<NSView>,
    ink: Retained<BoxSurface>,
    /// What closes in the box's place once the box has let go of the keyboard.
    ghost: Retained<NSPanel>,
    ghost_glass: Retained<NSView>,
    ghost_ink: Retained<NSView>,
    /// What is in the box while it is open.
    page: Option<Page>,
    leaving: Option<Leaving>,
    /// What the open box is for.
    to: For,
    /// What was typed to the director and not sent, and to a question.
    draft: String,
    reply: Option<(u64, String)>,
    /// What was last in the box for the monitor, and what of it was sent: its context now.
    notes: String,
    attached: String,
    width: Track,
    height: Track,
    alpha: Track,
    /// The width the box is laid out for: its own, or the card's when joined to it.
    target_width: f64,
    /// The number an answer has on its question's card.
    number: Option<usize>,
    /// The pill's surface, while that holds the box: it has no glass of its own then.
    host: Option<NSRect>,
    /// Only for show: it leaves the keyboard where it is.
    pub mute: bool,
    voice: Voice,
    voice_timer: Option<Retained<NSTimer>>,
    opened: Instant,
    /// The usable screen the box is on, for as long as it is open.
    area: NSRect,
    timer: Option<Retained<NSTimer>>,
    /// Settings for inline suggestions, the timer of the pause in typing, the suggestion on its
    /// way, and which request the open box is waiting for.
    settings: Autocomplete,
    pause: Option<Retained<NSTimer>>,
    inflight: Option<crate::predict::Cancel>,
    generation: u64,
    requested: String,
}

impl Composer {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Composer {
        let settings = config::Config::load()
            .map(|config| config.autocomplete)
            .unwrap_or_default();
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(PANEL, HEIGHT));
        let panel = KeyPanel::alloc(mtm).set_ivars(hooks);
        // SAFETY: NSPanel's designated initialiser.
        let panel: Retained<KeyPanel> = unsafe {
            msg_send![
                super(panel),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        float(&panel, 1);
        panel.setIgnoresMouseEvents(false);
        let ink = BoxSurface::alloc(mtm).set_ivars(BoxIvars {
            drag: Drag::new(hooks.mv),
            click: hooks.click,
            reset: Cell::new(false),
        });
        // SAFETY: NSView's designated initialiser.
        let ink: Retained<BoxSurface> =
            unsafe { msg_send![super(ink), initWithFrame: frame] };
        ink.setAutoresizingMask(stretch());
        round(&ink, RADIUS, &NSColor::clearColor());
        let glass = fill_ink(&panel, frame, mtm, &ink);
        let ghost = clear_panel(frame, 1, mtm);
        let (ghost_glass, ghost_ink) = fill(&ghost, frame, mtm);
        Composer {
            hooks,
            panel,
            glass,
            ink,
            ghost,
            ghost_glass,
            ghost_ink,
            page: None,
            leaving: None,
            to: For::Director,
            draft: String::new(),
            reply: None,
            notes: String::new(),
            attached: String::new(),
            width: Track::at(PANEL),
            height: Track::at(HEIGHT),
            alpha: Track::at(1.0),
            target_width: PANEL,
            number: None,
            host: None,
            mute: false,
            voice: Voice::new(),
            voice_timer: None,
            opened: Instant::now(),
            area: NSRect::ZERO,
            timer: None,
            settings,
            pause: None,
            inflight: None,
            generation: 0,
            requested: String::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.page.is_some()
    }

    /// Whether the box is open for `to`.
    pub fn is_for(&self, to: For) -> bool {
        self.is_open() && self.to == to
    }

    /// Whether the open box is for the answer to a question.
    pub fn answers(&self) -> bool {
        self.is_open() && matches!(self.to, For::Answer(_))
    }

    /// Whether the open box holds something that would be lost: anything but blanks, or a context
    /// other than the one the monitor has.
    pub fn begun(&self) -> bool {
        match self.message() {
            Some((For::Monitor, text)) => text != self.attached,
            other => other.is_some(),
        }
    }

    /// The monitor that the context was for is over.
    pub fn forget_context(&mut self) {
        self.notes.clear();
        self.attached.clear();
    }

    /// The size the open box has once it is still.
    pub fn size(&self) -> Option<NSSize> {
        self.is_open()
            .then(|| NSSize::new(self.target_width, self.height.end()))
    }

    /// Where the open box is on the screen.
    pub fn frame(&self) -> Option<NSRect> {
        self.is_open().then(|| self.panel.frame())
    }

    /// Whether a drag from the box's surface is under way.
    pub fn dragging(&self) -> bool {
        self.ink.ivars().drag.moved()
    }

    /// A plain click on the box at window point `(.1, .2)`: the ghost goes, and the caret lands
    /// where the click did, as a click in the text always did.
    pub fn click(&mut self, x: f64, y: f64) {
        self.dismiss();
        let Some(page) = &self.page else {
            return;
        };
        let at = NSPoint::new(x, y);
        let in_box = self.ink.convertPoint_fromView(at, None);
        let frame = page.view.frame();
        if !(frame.origin.x..frame.origin.x + frame.size.width).contains(&in_box.x)
            || !(frame.origin.y..frame.origin.y + frame.size.height).contains(&in_box.y)
        {
            return;
        }
        let at = page.editor.convertPoint_fromView(at, None);
        let length = page.editor.string().length();
        let index = page
            .editor
            .characterIndexForInsertionAtPoint(at)
            .min(length);
        page.editor.setSelectedRange(NSRange::new(index, 0));
        self.panel.makeFirstResponder(Some(&page.editor));
    }

    /// Whether a dictation is on show in the box.
    pub fn dictating(&self) -> bool {
        self.is_open() && self.voice.now.is_some()
    }

    /// Shows in the open box what a dictation into it is doing, or that it is over.
    pub fn dictate(&mut self, dictation: Option<Dictation>) {
        if dictation.is_some() {
            self.dismiss();
        }
        let Some(page) = &self.page else {
            self.end_dictation();
            return;
        };
        if self.voice.now.map(|(now, _)| now) == dictation {
            return;
        }
        let Some(dictation) = dictation else {
            self.end_dictation();
            self.fit_height();
            return;
        };
        let width = page.voice_span().1;
        if self.voice.now.is_none() {
            self.voice.below = !page.text().is_empty();
            self.voice.shown = Track::at(0.0);
            self.voice.shown.go(1.0, VOICE_FADE);
            self.voice.waveform.clear(width);
            self.voice.line.reset();
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            self.voice.waveform.layer.setOpacity(1.0);
            CATransaction::commit();
        }
        self.voice.from = width;
        self.voice.now = Some((dictation, Instant::now()));
        self.stop_voice_timer();
        if dictation == Dictation::Listening {
            self.voice_timer = Some(repeat(TICK, self.hooks.tick));
        }
        self.fit_height();
    }

    fn end_dictation(&mut self) {
        self.stop_voice_timer();
        if self.voice.now.take().is_some() {
            self.voice.below = false;
            self.voice.shown.go(0.0, VOICE_FADE);
        }
    }

    fn stop_voice_timer(&mut self) {
        if let Some(timer) = self.voice_timer.take() {
            timer.invalidate();
        }
    }

    /// Adds the microphone's level to the waveform.
    pub fn tick(&mut self) {
        self.voice.waveform.push(audio::metered_height());
    }

    /// The height of the box for its text and a dictation below that.
    fn wanted_height(&self, page: &Page) -> f64 {
        page.height() + if self.voice.below { ROW } else { 0.0 }
    }

    /// Brings the box to the height of what is in it.
    fn fit_height(&mut self) {
        if let Some(page) = &self.page {
            let time = if reduce_motion() { 0.0 } else { GROW };
            self.height.go(self.wanted_height(page), time);
            self.motion_tick();
            self.start_timer();
        }
    }

    /// Makes the box `width` wide, and wraps its text to that.
    pub fn set_width(&mut self, width: f64) {
        if self.target_width == width {
            return;
        }
        self.target_width = width;
        if let Some(page) = self.page.as_mut() {
            page.set_width(width);
            let below = if self.voice.below { ROW } else { 0.0 };
            let height = page.height() + below;
            let still = reduce_motion();
            let time = |time| if still { 0.0 } else { time };
            self.width.go(width, time(motion::MORPH));
            self.height.go(height, time(GROW));
            self.motion_tick();
            self.start_timer();
        }
    }

    /// Follows the pill's surface at `host`, which holds the box, or stands by itself in its own
    /// glass.
    pub fn follow(&mut self, host: Option<NSRect>) {
        if self.host.is_some() != host.is_some() {
            self.glass.setHidden(host.is_some());
        }
        self.host = host;
        if self.page.is_some() || self.leaving.is_some() {
            self.motion_tick();
            self.start_timer();
        }
    }

    /// Opens the box with the keyboard in it, or turns an open one to something else. It unfolds
    /// from `from`, the size and opacity of the pill it takes over, or from the circle. On the
    /// pill's surface `host` it only fades in, as that makes room for it, from the room it has
    /// already. An answer is row `number` of its question's card.
    pub fn open(
        &mut self,
        to: For,
        number: Option<usize>,
        draft: Option<String>,
        from: Option<(NSSize, f64)>,
        host: Option<NSRect>,
    ) {
        let mtm = self.panel.mtm();
        self.halt_suggest();
        self.requested.clear();
        // Read where the user is while they start to type, so the first suggestion has context.
        // The reading runs in the background and nothing waits for it.
        if self.settings.enabled {
            crate::locate::prewarm();
        }
        self.keep_draft();
        if let Some(draft) = draft {
            self.keep(to, draft);
        }
        let text = match (to, &self.reply) {
            (For::Director, _) => self.draft.clone(),
            (For::Monitor, _) => self.notes.clone(),
            (For::Answer(ask), Some((id, text))) if ask == *id => text.clone(),
            _ => String::new(),
        };
        let placeholder = match to {
            For::Answer(_) => "Type your answer",
            For::Director => "Message the director",
            For::Monitor => "Add context: a folder, file or note",
        };
        let attached = to == For::Monitor && !self.attached.is_empty();
        let was_open = self.is_open();
        if let Some(old) = self.page.take() {
            old.view.removeFromSuperview();
        }
        self.to = to;
        self.number = number;
        let page = Page::new(
            placeholder,
            &text,
            self.target_width,
            number,
            attached,
            self.hooks,
            mtm,
        );
        let height = page.height();
        if !was_open {
            if let Some(screen) = NSScreen::mainScreen(mtm) {
                self.area = screen.visibleFrame();
            }
            // Opened again while it closes, it turns around where it is.
            let from = self.take_ghost().or(from);
            self.glass.setHidden(host.is_some());
            self.host = host;
            let (size, alpha) = match host {
                Some(_) => (
                    NSSize::new(self.target_width, from.map_or(0.0, |(size, _)| size.height)),
                    1.0,
                ),
                None => from.unwrap_or((NSSize::new(motion::BLOB, HEIGHT), 0.0)),
            };
            let still = reduce_motion();
            self.width = Track::at(if still { self.target_width } else { size.width });
            self.height = Track::at(if still { height } else { size.height });
            self.alpha = Track::at(alpha);
            self.width.go(self.target_width, motion::MORPH);
            self.alpha.go(1.0, motion::ENTER);
            self.opened = Instant::now();
            page.view.setAlphaValue(0.0);
        }
        self.height.go(height, motion::MORPH);
        self.ink.addSubview(&page.view);
        page.voice.addSublayer(&self.voice.waveform.layer);
        page.voice.addSublayer(&self.voice.line.layer);
        let editor = page.editor.clone();
        self.page = Some(page);
        self.motion_tick();
        if self.mute {
            self.panel.orderFrontRegardless();
        } else {
            self.panel.makeKeyAndOrderFront(None);
            self.panel.makeFirstResponder(Some(&editor));
        }
        if attached && text.trim() == self.attached {
            // The context there is, picked whole: typing puts another in its place, and Right arrow
            // or a click goes on from it.
            editor.setSelectedRange(NSRange::new(0, editor.string().length()));
        }
        editor.scrollRangeToVisible(editor.selectedRange());
        self.start_timer();
    }

    /// Follows the text after a change. Returns whether the box is open.
    pub fn fit(&mut self) -> bool {
        let Some(page) = self.page.as_mut() else {
            return false;
        };
        page.react();
        let empty = page.text().is_empty();
        match self.voice.now {
            // The words are there.
            Some((Dictation::Writing, _)) => self.end_dictation(),
            Some((Dictation::Listening, _)) => self.voice.below = !empty,
            None => {}
        }
        self.fit_height();
        self.schedule();
        true
    }

    fn stop_pause(&mut self) {
        if let Some(timer) = self.pause.take() {
            timer.invalidate();
        }
    }

    /// Stops the pause in typing and kills any suggestion on its way, so a superseded request does
    /// not keep running while the user types on.
    fn halt_suggest(&mut self) {
        self.stop_pause();
        if let Some(cancel) = self.inflight.take() {
            cancel.cancel();
        }
        self.generation += 1;
    }

    /// Clears the ghost text and, after a pause in typing, asks the model for a new one.
    fn schedule(&mut self) {
        self.halt_suggest();
        self.requested.clear();
        let text = {
            let Some(page) = self.page.as_mut() else {
                return;
            };
            page.set_ghost(None);
            if !self.settings.enabled || self.to != For::Director || self.voice.now.is_some() {
                return;
            }
            let text = page.editor.string().to_string();
            if text.trim().is_empty() {
                return;
            }
            let range = page.editor.selectedRange();
            if range.length != 0 || range.location != page.editor.string().length() {
                return;
            }
            if page.editor.hasMarkedText() {
                return;
            }
            text
        };
        self.requested = text;
        self.pause = Some(once(PAUSE, self.hooks.suggest));
    }

    /// The pause in typing is over: asks the model for the next few words, off the main thread.
    pub fn suggest(&mut self) {
        self.pause = None;
        if !self.settings.enabled || self.to != For::Director || self.voice.now.is_some() {
            return;
        }
        let Some(page) = self.page.as_ref() else {
            return;
        };
        let text = page.editor.string().to_string();
        if text.trim().is_empty() || text != self.requested {
            return;
        }
        let range = page.editor.selectedRange();
        if range.length != 0 || range.location != page.editor.string().length() {
            return;
        }
        let generation = self.generation;
        let settings = self.settings.clone();
        let hooks = self.hooks;
        let cancel = crate::predict::Cancel::new();
        self.inflight = Some(cancel.clone());
        let _ = std::thread::Builder::new()
            .name("huss-suggest".into())
            .spawn(move || {
                // The last place read, never a new reading: a slow app must not hold up a suggestion.
                let place = crate::locate::recent();
                let out = crate::predict::suggest(&settings, &text, place.as_ref(), &cancel);
                DispatchQueue::main().exec_async(move || (hooks.suggested)(generation, out));
            });
    }

    /// A suggestion came back for request `id`: shows it if the box still waits for it.
    pub fn suggested(&mut self, id: u64, out: Result<String, String>) {
        if id == self.generation {
            self.inflight = None;
        }
        if id != self.generation
            || !self.settings.enabled
            || self.to != For::Director
            || self.voice.now.is_some()
        {
            return;
        }
        let Some(page) = self.page.as_mut() else {
            return;
        };
        let text = page.editor.string().to_string();
        if text != self.requested {
            return;
        }
        let range = page.editor.selectedRange();
        if range.length != 0 || range.location != page.editor.string().length() {
            return;
        }
        if let Ok(raw) = out
            && let Some(ghost) = crate::predict::ghost(&raw, &text)
        {
            page.set_ghost(Some(ghost));
        }
    }

    /// Takes the ghost text into the box, as Tab or Right arrow does. Says whether there was any.
    pub fn accept(&mut self) -> bool {
        let Some(page) = self.page.as_mut() else {
            return false;
        };
        let Some(ghost) = page.ghost.clone() else {
            return false;
        };
        page.set_ghost(None);
        let editor = page.editor.clone();
        self.halt_suggest();
        let text = NSString::from_str(&ghost);
        let object: &AnyObject = &text;
        // SAFETY: a text view takes a string as its input system would give it; no range is
        // replaced, so it lands at the caret, which is at the end.
        unsafe { editor.insertText_replacementRange(object, NSRange::new(NSNotFound as usize, 0)) };
        true
    }

    /// Clears the ghost text, as Esc or a click in the text does. Says whether there was any.
    pub fn dismiss(&mut self) -> bool {
        self.halt_suggest();
        let Some(page) = self.page.as_mut() else {
            return false;
        };
        let had = page.ghost.is_some();
        page.set_ghost(None);
        had
    }

    /// Only for show: the monitor has `text` as its context.
    pub fn preview_context(&mut self, text: &str) {
        self.attached = text.to_owned();
        self.notes = text.to_owned();
    }

    /// Only for show: sets the ghost text in the open box.
    pub fn preview_ghost(&mut self, text: &str) {
        if let Some(page) = self.page.as_mut() {
            page.set_ghost((!text.is_empty()).then(|| text.to_owned()));
        }
    }

    /// The keyboard may have gone elsewhere. Returns whether the open box has lost it.
    pub fn lost_focus(&self) -> bool {
        self.is_open() && !self.mute && !self.panel.isKeyWindow()
    }

    /// The message in the box and what it is for, if there is one to send.
    pub fn message(&self) -> Option<(For, String)> {
        let page = self.page.as_ref()?;
        let text = message(&page.text()).or(page.clears.then(String::new))?;
        Some((self.to, text))
    }

    /// Keeps what is in the box for the next time it opens.
    fn keep_draft(&mut self) {
        let Some(page) = &self.page else {
            return;
        };
        self.keep(self.to, page.text());
    }

    /// Keeps `text` for the next time the box opens for `to`.
    fn keep(&mut self, to: For, text: String) {
        match to {
            For::Answer(ask) => self.reply = Some((ask, text)),
            For::Director => self.draft = text,
            For::Monitor => self.notes = text,
        }
    }

    /// Closes the box, keeping what was typed. It lets go of the keyboard at once. On the pill's
    /// surface it goes down with the room that leaves, to `room`.
    pub fn close(&mut self, room: f64) {
        self.keep_draft();
        self.leave(false, room);
    }

    /// Closes the box after its message was sent, with the pill already at work above it.
    pub fn close_sent(&mut self, room: f64) {
        self.forget_draft();
        self.leave(true, room);
    }

    /// Hands over the contents of the box, just sent, for the pill to carry on with: a view and
    /// its size. The box is gone once `release` is called.
    pub fn hand_over(&mut self) -> Option<(Retained<NSView>, NSSize)> {
        self.halt_suggest();
        self.requested.clear();
        self.forget_draft();
        let mut page = self.page.take()?;
        page.set_ghost(None);
        page.editor.setEditable(false);
        page.view.setAlphaValue(1.0);
        Some((page.view.clone(), page.view.frame().size))
    }

    /// Takes the empty box off the screen, once the pill has its place.
    pub fn release(&mut self) {
        self.panel.orderOut(None);
        self.stop_timer_if_still();
    }

    fn forget_draft(&mut self) {
        match self.to {
            For::Answer(_) => self.reply = None,
            For::Director => self.draft.clear(),
            // It stays the monitor's, to be read again and changed.
            For::Monitor => {
                self.attached = self.message().map(|(_, text)| text).unwrap_or_default();
                self.notes = self.attached.clone();
            }
        }
    }

    fn leave(&mut self, sent: bool, room: f64) {
        self.halt_suggest();
        self.requested.clear();
        let Some(mut page) = self.page.take() else {
            return;
        };
        page.set_ghost(None);
        self.take_ghost();
        self.end_dictation();
        page.editor.setEditable(false);
        let size = self.panel.frame().size;
        page.draw(self.height.now().round());
        let hosted = self.host.is_some();
        let mut leaving = Leaving {
            page,
            width: Track::at(size.width),
            height: Track::at(self.height.now()),
            start: Instant::now(),
            sent: sent && !hosted,
        };
        if hosted {
            // The surface takes its room back, and the box goes down with that.
            leaving.height.go(room, motion::MORPH);
        } else if !reduce_motion() {
            leaving.width.go(motion::BLOB, CLOSE);
            leaving.height.go(HEIGHT, CLOSE);
        }
        self.ghost_glass.setHidden(hosted);
        self.ghost_ink.addSubview(&leaving.page.view);
        self.ghost.setFrame_display(self.panel.frame(), true);
        self.ghost_glass.setAlphaValue(self.alpha.now());
        self.leaving = Some(leaving);
        // The one behind goes only once the other is there, so the glass never blinks.
        self.ghost.orderFrontRegardless();
        self.panel.orderOut(None);
        self.motion_tick();
        self.start_timer();
    }

    /// Drops the box that is closing, and returns the size and opacity it had.
    fn take_ghost(&mut self) -> Option<(NSSize, f64)> {
        let leaving = self.leaving.take()?;
        leaving.page.view.removeFromSuperview();
        self.ghost.orderOut(None);
        Some((self.ghost.frame().size, self.ghost_glass.alphaValue()))
    }

    /// One frame of whatever moves, redrawn from the clock.
    pub fn motion_tick(&mut self) {
        let mut moving = false;
        if let Some(page) = self.page.as_mut() {
            page.dictated = self.voice.shown.now();
            self.voice.draw(page.voice_span().1);
            moving |= self.voice.moving();
        }
        if let Some(page) = &self.page {
            let (width, height) = (self.within(self.width.now()), self.height.now().round());
            self.panel.setFrame_display(self.place(width, height), true);
            self.glass.setAlphaValue(self.alpha.now());
            page.draw(height);
            page.view
                .setFrameOrigin(NSPoint::new((width - page.width) / 2.0, 0.0));
            let shown = motion::arriving_alpha(self.opened.elapsed().as_secs_f64());
            page.view.setAlphaValue(shown.max(page.view.alphaValue()));
            moving |= self.width.moving()
                || self.height.moving()
                || self.alpha.moving()
                || page.moving()
                || shown < 1.0
                || place::moving();
        }
        if let Some(leaving) = &self.leaving {
            let t = leaving.start.elapsed().as_secs_f64();
            let (width, height) = (self.within(leaving.width.now()), leaving.height.now().round());
            self.ghost.setFrame_display(self.place(width, height), true);
            let rise = if leaving.sent && !reduce_motion() {
                motion::sent_rise(t)
            } else {
                0.0
            };
            let view = &leaving.page.view;
            view.setFrameOrigin(NSPoint::new((width - leaving.page.width) / 2.0, rise));
            let fade = if leaving.sent {
                motion::sent_alpha(t)
            } else {
                motion::leaving_alpha(t)
            };
            view.setAlphaValue(fade.min(view.alphaValue()));
            let gone = motion::fade_late(t, CLOSE);
            self.ghost_glass
                .setAlphaValue(gone.min(self.ghost_glass.alphaValue()));
            if t >= CLOSE {
                self.take_ghost();
            } else {
                moving = true;
            }
        }
        if !moving {
            self.stop_timer();
        }
    }

    /// `width`, or as much of it as the pill's surface has while it widens or narrows: the box never
    /// sticks out of it.
    fn within(&self, width: f64) -> f64 {
        snap(self.host.map_or(width, |host| width.min(host.size.width)))
    }

    /// The capsule at `width` and `height`, standing where the pill stands, or on the foot of the
    /// surface that holds it.
    fn place(&self, width: f64, height: f64) -> NSRect {
        let size = NSSize::new(width, height.max(1.0));
        match self.host {
            Some(host) => NSRect::new(
                NSPoint::new(
                    host.origin.x + ((host.size.width - width) / 2.0).round(),
                    host.origin.y,
                ),
                size,
            ),
            None => place::frame(self.area, NSSize::new(width, size.height + place::crown())),
        }
    }

    fn start_timer(&mut self) {
        if self.timer.is_some() {
            return;
        }
        self.timer = Some(repeat(FRAME, self.hooks.motion));
    }

    fn stop_timer_if_still(&mut self) {
        if self.page.is_none() && self.leaving.is_none() {
            self.stop_timer();
        }
    }

    fn stop_timer(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
    }
}

/// Calls `hook` on the main thread every `seconds`, until the timer is invalidated.
fn repeat(seconds: f64, hook: fn()) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| hook());
    // SAFETY: called on the main thread, where the run loop and its block live.
    unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(seconds, true, &block);
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        timer
    }
}

/// Calls `hook` on the main thread once after `seconds`.
fn once(seconds: f64, hook: fn()) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| hook());
    // SAFETY: called on the main thread, where the run loop and its block live.
    unsafe {
        let timer = NSTimer::timerWithTimeInterval_repeats_block(seconds, false, &block);
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        timer
    }
}

/// Fills `panel` with the capsule's glass and, over that, a clear view of the same shape: the
/// glass can go without what is drawn in the other.
fn fill(
    panel: &NSPanel,
    frame: NSRect,
    mtm: MainThreadMarker,
) -> (Retained<NSView>, Retained<NSView>) {
    let ink = NSView::initWithFrame(NSView::alloc(mtm), frame);
    round(&ink, RADIUS, &NSColor::clearColor());
    let glass = fill_ink(panel, frame, mtm, &ink);
    (glass, ink)
}

/// Fills `panel` with the capsule's glass under `ink`, which is the view that takes its pointer,
/// and gives back the glass.
fn fill_ink(
    panel: &NSPanel,
    frame: NSRect,
    mtm: MainThreadMarker,
    ink: &NSView,
) -> Retained<NSView> {
    let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
    root.setWantsLayer(true);
    let (glass, _) = glass(frame, mtm);
    for view in [&*glass as &NSView, ink] {
        view.setAutoresizingMask(stretch());
        root.addSubview(view);
    }
    panel.setContentView(Some(&root));
    Retained::into_super(glass)
}

fn blue(alpha: f64) -> Retained<NSColor> {
    let (red, green, blue) = BLUE;
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, alpha)
}

fn disc(frame: NSRect, color: &NSColor) -> Retained<CALayer> {
    let disc = CALayer::new();
    disc.setFrame(frame);
    disc.setCornerRadius(BUTTON / 2.0);
    disc.setBackgroundColor(Some(&color.CGColor()));
    disc
}

fn arrow_dark(frame: NSRect) -> Retained<CAShapeLayer> {
    arrow(
        frame,
        &NSColor::colorWithSRGBRed_green_blue_alpha(0.06, 0.10, 0.16, 1.0),
    )
}

/// An arrow pointing up in the middle of the button at `frame`.
fn arrow(frame: NSRect, color: &NSColor) -> Retained<CAShapeLayer> {
    let middle = BUTTON / 2.0;
    let (reach, head) = (5.0, 4.25);
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(middle, middle - reach));
    path.lineToPoint(NSPoint::new(middle, middle + reach));
    path.moveToPoint(NSPoint::new(middle - head, middle + reach - head));
    path.lineToPoint(NSPoint::new(middle, middle + reach));
    path.lineToPoint(NSPoint::new(middle + head, middle + reach - head));
    let arrow = CAShapeLayer::new();
    arrow.setFrame(frame);
    arrow.setPath(Some(&path.CGPath()));
    arrow.setFillColor(None);
    arrow.setStrokeColor(Some(&color.CGColor()));
    arrow.setLineWidth(1.8);
    // SAFETY: constant strings of QuartzCore's.
    unsafe {
        arrow.setLineCap(kCALineCapRound);
        arrow.setLineJoin(kCALineJoinRound);
    }
    arrow
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_box_is_the_pills_height_for_a_line_and_stops_growing() {
        assert_eq!(MESSAGE.height(17.0), HEIGHT);
        // A taller script on the line does not make the box jump.
        assert_eq!(MESSAGE.height(20.0), HEIGHT);
        assert_eq!(MESSAGE.height(34.0), 54.0);
        assert_eq!(MESSAGE.height(5000.0), TEXT_MAX + 2.0 * PAD);
    }

    #[test]
    fn an_answer_is_a_row_like_the_options() {
        assert_eq!(ANSWER.height(17.0), ROW_HEIGHT + ROW_FOOT);
        assert_eq!(ANSWER.height(34.0), 34.0 + 2.0 * ROW_TEXT_PAD + ROW_FOOT);
        // The button is inside the row, and the text stops before it.
        let button = ANSWER.button(PANEL);
        assert!(button.origin.y > ROW_FOOT);
        assert!(button.origin.x + BUTTON < PANEL - ROW_FOOT);
        assert!(ANSWER.left + ANSWER.text_width(PANEL) < button.origin.x);
    }

    #[test]
    fn only_words_are_sent() {
        assert_eq!(message(""), None);
        assert_eq!(message(" \n "), None);
        assert_eq!(
            message(" open\nthe app \n").as_deref(),
            Some("open\nthe app")
        );
    }

    #[test]
    fn shortcuts_work_by_letter_and_by_key_on_other_scripts() {
        assert_eq!(shortcut_of(Some('v'), 9, false), Some(Shortcut::Paste));
        assert_eq!(shortcut_of(Some('ㄒ'), 9, false), Some(Shortcut::Paste));
        assert_eq!(shortcut_of(Some('Z'), 6, true), Some(Shortcut::Redo));
        assert_eq!(shortcut_of(Some('z'), 6, false), Some(Shortcut::Undo));
        // On another Latin layout the letter counts, not where it is.
        assert_eq!(shortcut_of(Some('k'), 9, false), None);
        assert_eq!(shortcut_of(None, 40, false), None);
    }
}
