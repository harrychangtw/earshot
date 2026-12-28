//! The messages that wait for the director, below what it does: a row with a dashed outline for
//! each, the next one first. A click on a row sends what waits at once, rather than after the turn
//! under way. Main thread only.

use crate::content::{PADDING, label, medium, regular};
use crate::motion;
use objc2::rc::Retained;
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class,
    msg_send,
};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSEvent, NSLineBreakMode, NSTextField, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSArray, NSNumber, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CAShapeLayer, CATransaction};

/// Rows on show; the last says how many more there are.
const ROWS: usize = 3;
const ROW: f64 = 28.0;
const GAP: f64 = 5.0;
const FOOT: f64 = 12.0;
/// From the capsule's side to a row. Its text is in line with the rest of the capsule's.
const SIDE: f64 = 12.0;
const RADIUS: f64 = 9.0;
const TEXT_SIZE: f64 = 12.0;
const HINT_SIZE: f64 = 11.0;

define_class!(
    // SAFETY: NSView has no subclassing requirements that this breaks, and Button does not
    // implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    /// One row, which takes a click anywhere on it.
    struct Button;

    impl Button {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _event: &NSEvent) {
            self.ivars().hint.setStringValue(&NSString::from_str("Sending…"));
            self.paint(true);
            (self.ivars().send)();
        }
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.paint(true);
        }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.paint(false);
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
        /// The labels do not take the click from the row.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, at: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: at] };
            hit.map(|_| {
                let view: &NSView = self;
                view.retain()
            })
        }
    }
);

struct Ivars {
    send: fn(),
    dash: Retained<CAShapeLayer>,
    text: Retained<NSTextField>,
    hint: Retained<NSTextField>,
}

/// Whether `view` is one of the rows that take a click.
pub fn takes_clicks(view: &NSView) -> bool {
    view.isKindOfClass(Button::class())
}

impl Button {
    /// Lights the row up for the pointer on it.
    fn paint(&self, lit: bool) {
        let ivars = self.ivars();
        let white = |alpha: f64| NSColor::colorWithWhite_alpha(1.0, alpha);
        CATransaction::begin();
        CATransaction::setAnimationDuration(0.12);
        ivars
            .dash
            .setStrokeColor(Some(&white(if lit { 0.5 } else { 0.24 }).CGColor()));
        ivars
            .dash
            .setFillColor(Some(&white(if lit { 0.08 } else { 0.0 }).CGColor()));
        CATransaction::commit();
        ivars
            .text
            .setTextColor(Some(&white(if lit { 0.95 } else { 0.6 })));
        ivars
            .hint
            .setTextColor(Some(&white(if lit { 0.85 } else { 0.38 })));
    }

    fn lay(&self, frame: NSRect) {
        self.setFrame(frame);
        let ivars = self.ivars();
        let (width, height) = (frame.size.width, frame.size.height);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        let rect = NSRect::new(
            NSPoint::new(0.5, 0.5),
            NSSize::new((width - 1.0).max(1.0), height - 1.0),
        );
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, RADIUS, RADIUS);
        ivars.dash.setPath(Some(&path.CGPath()));
        CATransaction::commit();
        let inset = PADDING - SIDE;
        let hint = ivars.hint.frame().size;
        ivars.hint.setFrameOrigin(NSPoint::new(
            width - inset - hint.width,
            ((height - hint.height) / 2.0).round(),
        ));
        let text = ivars.text.frame().size;
        ivars.text.setFrame(NSRect::new(
            NSPoint::new(inset, ((height - text.height) / 2.0).round()),
            NSSize::new(
                (width - 2.0 * inset - hint.width - 12.0).max(0.0),
                text.height,
            ),
        ));
    }
}

/// The messages waiting, oldest first, and the rows on show for them.
pub struct Queue {
    pub view: Retained<NSView>,
    items: Vec<(u64, String)>,
    rows: Vec<Retained<Button>>,
    send: fn(),
}

impl Queue {
    pub fn new(send: fn(), mtm: MainThreadMarker) -> Queue {
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
        view.setWantsLayer(true);
        view.setAlphaValue(0.0);
        view.setHidden(true);
        Queue {
            view,
            items: Vec::new(),
            rows: Vec::new(),
            send,
        }
    }

    /// Message `id` waits, and says `text`; or it waits no longer. Returns whether that changed
    /// anything.
    pub fn set(&mut self, id: u64, text: Option<&str>, mtm: MainThreadMarker) -> bool {
        let at = self.items.iter().position(|(item, _)| *item == id);
        match (at, text) {
            (None, None) => return false,
            (Some(at), None) => {
                self.items.remove(at);
            }
            (Some(at), Some(text)) if self.items[at].1 == text => return false,
            (Some(at), Some(text)) => self.items[at].1 = text.to_owned(),
            (None, Some(text)) => self.items.push((id, text.to_owned())),
        }
        for row in self.rows.drain(..) {
            row.removeFromSuperview();
        }
        for text in lines(&self.items) {
            let row = button(&text, self.send, mtm);
            self.view.addSubview(&row);
            self.rows.push(row);
        }
        true
    }

    /// How much taller the capsule is for the rows.
    pub fn room(&self) -> f64 {
        room(self.rows.len())
    }

    /// Draws the rows at the foot of a capsule `width` wide, `bottom` above its lower edge, as
    /// visible as `alpha`.
    pub fn place(&self, width: f64, bottom: f64, alpha: f64) {
        self.view.setHidden(alpha <= 0.0);
        self.view.setAlphaValue(alpha);
        let frame = NSRect::new(NSPoint::new(0.0, bottom), NSSize::new(width, self.room()));
        if self.view.frame() == frame {
            return;
        }
        self.view.setFrame(frame);
        for (index, row) in self.rows.iter().enumerate() {
            let top = self.room() - index as f64 * (ROW + GAP);
            row.lay(NSRect::new(
                NSPoint::new(SIDE, top - ROW),
                NSSize::new((width - 2.0 * SIDE).max(1.0), ROW),
            ));
        }
    }

    /// Makes the next `place` lay the rows out again.
    pub fn unlay(&self) {
        self.view.setFrame(NSRect::ZERO);
    }
}

fn room(rows: usize) -> f64 {
    if rows == 0 {
        return 0.0;
    }
    rows as f64 * (ROW + GAP) - GAP + FOOT
}

/// What the rows say for the messages `items`.
fn lines(items: &[(u64, String)]) -> Vec<String> {
    let mut lines: Vec<String> = items
        .iter()
        .take(ROWS)
        .map(|(_, text)| text.clone())
        .collect();
    let more = items.len().saturating_sub(ROWS);
    if more > 0 {
        lines[ROWS - 1] = format!("{} more messages", more + 1);
    }
    lines
}

fn button(text: &str, send: fn(), mtm: MainThreadMarker) -> Retained<Button> {
    let dash = CAShapeLayer::new();
    dash.setLineWidth(1.0);
    let pattern = [4.0, 3.0].map(NSNumber::new_f64);
    dash.setLineDashPattern(Some(&NSArray::from_retained_slice(&pattern)));
    let line = label(text, TEXT_SIZE, regular(), 0.6, mtm);
    line.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let hint = label("Send now", HINT_SIZE, medium(), 0.38, mtm);
    let row = Button::alloc(mtm).set_ivars(Ivars {
        send,
        dash,
        text: line,
        hint,
    });
    // SAFETY: NSView's designated initialiser.
    let row: Retained<Button> = unsafe { msg_send![super(row), initWithFrame: NSRect::ZERO] };
    row.setWantsLayer(true);
    if let Some(layer) = row.layer() {
        layer.addSublayer(&row.ivars().dash);
    }
    row.addSubview(&row.ivars().text);
    row.addSubview(&row.ivars().hint);
    let options = NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::ActiveAlways
        | NSTrackingAreaOptions::InVisibleRect;
    // SAFETY: the owner is the view that holds the area, and takes its messages.
    unsafe {
        let area = NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            NSRect::ZERO,
            options,
            Some(&row),
            None,
        );
        row.addTrackingArea(&area);
    }
    row.paint(false);
    row
}

/// How visible the rows are in a capsule that has opened `open` of the `room` they need.
pub fn reveal(open: f64, room: f64) -> f64 {
    if room <= 0.0 {
        0.0
    } else {
        motion::row_reveal(open / room)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_queue_says_how_many_more_there_are() {
        let items = |n: u64| (1..=n).map(|id| (id, format!("m{id}"))).collect::<Vec<_>>();
        assert!(lines(&items(0)).is_empty());
        assert_eq!(lines(&items(3)), ["m1", "m2", "m3"]);
        assert_eq!(lines(&items(5)), ["m1", "m2", "3 more messages"]);
    }

    #[test]
    fn the_capsule_makes_room_for_each_row() {
        assert_eq!(room(0), 0.0);
        assert_eq!(room(1), ROW + FOOT);
        assert_eq!(room(2) - room(1), ROW + GAP);
        assert_eq!(reveal(0.0, 0.0), 0.0);
        assert_eq!(reveal(40.0, 40.0), 1.0);
    }
}
