//! The capsule's tab: while the pointer is on the capsule its top edge rises a little, and a short
//! bar shows in the room that makes. Dragging the capsule's surface or this tab moves it, and a
//! double click sends it back to its own place. It has a panel of its own, since the capsule lets
//! clicks through to the app behind while the pointer is away. Main thread only.

use crate::motion::{self, Track};
use crate::overlay::clear_panel;
use crate::place;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSColor, NSEvent, NSPanel, NSView};
use objc2_foundation::{NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSTimer};
use objc2_quartz_core::{CALayer, CATransaction};
use std::cell::Cell;
use std::ptr::NonNull;

/// Where the tab takes the pointer, and the bar drawn in it.
const SIZE: NSSize = NSSize::new(72.0, place::CROWN);
const BAR: NSSize = NSSize::new(32.0, 4.0);
/// From the capsule's top edge to the bar.
const TOP: f64 = 5.0;
/// How far around the capsule the pointer still counts as on it.
const NEAR: f64 = 4.0;
/// Seconds between looks at the pointer while the capsule is up.
const LOOK: f64 = 0.1;
const FADE: f64 = 0.16;
const REST: f64 = 0.32;
const HELD: f64 = 0.7;

/// What the tab calls back on the main thread, where its owner can reach it.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// Time to look where the pointer is: call `look`.
    pub look: fn(),
    /// What the user does to move the capsule.
    pub mv: Move,
}

/// What the capsule calls back when the user takes hold of it, drags it, lets go of it, or
/// clicks it twice. Shared by the tab and the capsule's own surface.
#[derive(Clone, Copy)]
pub struct Move {
    /// The user took hold of the capsule.
    pub grab: fn(),
    /// They have dragged it this far since, to the right and up.
    pub drag: fn(f64, f64),
    /// They let go of it.
    pub drop: fn(),
    /// They clicked it twice.
    pub reset: fn(),
}

/// A drag in progress on a view: where on the screen the pointer took hold, and whether it has
/// moved far enough to count as a drag.
pub struct Drag {
    mv: Move,
    from: Cell<NSPoint>,
    moved: Cell<bool>,
}

impl Drag {
    pub fn new(mv: Move) -> Drag {
        Drag {
            mv,
            from: Cell::new(NSPoint::ZERO),
            moved: Cell::new(false),
        }
    }

    /// The pointer went down on the view, `click_count` clicks in all.
    pub fn down(&self, click_count: isize) {
        self.moved.set(false);
        if click_count == 2 {
            (self.mv.reset)();
            return;
        }
        self.from.set(NSEvent::mouseLocation());
        (self.mv.grab)();
    }

    /// The pointer moved while held down.
    pub fn dragged(&self) {
        let (from, at) = (self.from.get(), NSEvent::mouseLocation());
        let (dx, dy) = (at.x - from.x, at.y - from.y);
        // A click that shakes a little is no drag.
        if self.moved.get() || dx.hypot(dy) > 3.0 {
            self.moved.set(true);
            (self.mv.drag)(dx, dy);
        }
    }

    /// The pointer came up.
    pub fn up(&self) {
        if self.moved.take() {
            (self.mv.drop)();
        }
    }

    /// Whether the pointer has dragged the view.
    pub fn moved(&self) -> bool {
        self.moved.get()
    }
}

struct Ivars {
    drag: Drag,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements that this breaks, and Handle does not
    // implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    /// A clear view over the bar that takes the pointer.
    struct Handle;

    impl Handle {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.ivars().drag.down(event.clickCount());
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, _event: &NSEvent) {
            self.ivars().drag.dragged();
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            self.ivars().drag.up();
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
    }
);

pub struct Grip {
    panel: Retained<NSPanel>,
    handle: Retained<Handle>,
    bar: Retained<CALayer>,
    hooks: Hooks,
    alpha: Track,
    timer: Option<Retained<NSTimer>>,
    /// Shows it wherever the pointer is, for a preview.
    pub pinned: bool,
}

impl Grip {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Grip {
        let frame = NSRect::new(NSPoint::ZERO, SIZE);
        let panel = clear_panel(frame, 2, mtm);
        let handle = Handle::alloc(mtm).set_ivars(Ivars {
            drag: Drag::new(hooks.mv),
        });
        // SAFETY: NSView's designated initialiser.
        let handle: Retained<Handle> = unsafe { msg_send![super(handle), initWithFrame: frame] };
        handle.setWantsLayer(true);
        let bar = CALayer::new();
        bar.setCornerRadius(BAR.height / 2.0);
        bar.setBackgroundColor(Some(&NSColor::whiteColor().CGColor()));
        bar.setFrame(NSRect::new(
            NSPoint::new(
                (SIZE.width - BAR.width) / 2.0,
                SIZE.height - TOP - BAR.height,
            ),
            BAR,
        ));
        bar.setOpacity(0.0);
        if let Some(layer) = handle.layer() {
            layer.addSublayer(&bar);
        }
        panel.setContentView(Some(&handle));
        Grip {
            panel,
            handle,
            bar,
            hooks,
            alpha: Track::at(0.0),
            timer: None,
            pinned: false,
        }
    }

    /// Follows the capsule, which is at `capsule` on the screen, or away. Starts looking for the
    /// pointer once it is up.
    pub fn follow(&mut self, capsule: Option<NSRect>) {
        let Some(capsule) = capsule else {
            if let Some(timer) = self.timer.take() {
                timer.invalidate();
                self.alpha = Track::at(0.0);
                self.panel.orderOut(None);
            }
            return;
        };
        let origin = NSPoint::new(
            (capsule.origin.x + (capsule.size.width - SIZE.width) / 2.0).round(),
            capsule.origin.y + capsule.size.height - SIZE.height,
        );
        self.panel.setFrameOrigin(origin);
        if self.timer.is_none() {
            let look = self.hooks.look;
            let block = RcBlock::new(move |_: NonNull<NSTimer>| look());
            // SAFETY: called on the main thread, where the run loop and its block live.
            unsafe {
                let timer = NSTimer::timerWithTimeInterval_repeats_block(LOOK, true, &block);
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                self.timer = Some(timer);
            }
        }
    }

    /// Shows the tab while the pointer is on the capsule at `capsule`, or holds the tab while
    /// `moving` is true or its own tab is being dragged. Returns whether it is there.
    pub fn look(&mut self, capsule: NSRect, moving: bool) -> bool {
        let at = NSEvent::mouseLocation();
        let held = moving || self.handle.ivars().drag.moved();
        let near = self.pinned || near(capsule, at);
        let to = match (held, near) {
            (true, _) => HELD,
            (_, true) => REST,
            _ => 0.0,
        };
        self.show(to);
        to > 0.0
    }

    /// Fades the tab to `to`.
    pub fn show(&mut self, to: f64) {
        if to == self.alpha.end() {
            return;
        }
        self.alpha.go(to, FADE);
        CATransaction::begin();
        CATransaction::setAnimationDuration(if motion::reduce_motion() { 0.0 } else { FADE });
        self.bar.setOpacity(to as f32);
        CATransaction::commit();
        self.panel.setIgnoresMouseEvents(to == 0.0);
        if to > 0.0 {
            self.panel.orderFrontRegardless();
        }
    }
}

/// Whether the point `at` is on `capsule` or right beside it.
fn near(capsule: NSRect, at: NSPoint) -> bool {
    let (left, bottom) = (capsule.origin.x - NEAR, capsule.origin.y - NEAR);
    (left..=left + capsule.size.width + 2.0 * NEAR).contains(&at.x)
        && (bottom..=bottom + capsule.size.height + 2.0 * NEAR).contains(&at.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tab_shows_for_a_pointer_on_the_capsule_only() {
        let capsule = NSRect::new(NSPoint::new(100.0, 48.0), NSSize::new(164.0, 40.0));
        assert!(near(capsule, NSPoint::new(180.0, 60.0)));
        assert!(near(capsule, NSPoint::new(180.0, 88.0 + NEAR)));
        assert!(!near(capsule, NSPoint::new(180.0, 88.0 + 2.0 * NEAR)));
        assert!(!near(capsule, NSPoint::new(90.0, 60.0)));
    }
}
