//! The small pill near the bottom of the screen: listening, writing, or a short message.
//! It never takes focus or clicks. Main thread only.

use crate::session::Status;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBeep, NSColor, NSFont, NSPanel, NSScreen, NSStatusWindowLevel,
    NSTextField, NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::time::Duration;

const HEIGHT: f64 = 32.0;
const PADDING: f64 = 14.0;
const DOT: f64 = 8.0;
const GAP: f64 = 8.0;
/// Distance from the bottom of the usable screen.
const BOTTOM: f64 = 48.0;
const MESSAGE_TIME: Duration = Duration::from_secs(4);

pub struct Overlay {
    panel: Retained<NSPanel>,
    dot: Retained<NSView>,
    label: Retained<NSTextField>,
    /// Counts status changes, so a message's timer never hides what came after it.
    shown: u64,
}

impl Overlay {
    pub fn new(mtm: MainThreadMarker) -> Overlay {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(100.0, HEIGHT));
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
        panel.setHasShadow(true);
        panel.setIgnoresMouseEvents(true);
        panel.setHidesOnDeactivate(false);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        let pill = NSView::initWithFrame(NSView::alloc(mtm), frame);
        round(
            &pill,
            HEIGHT / 2.0,
            &NSColor::colorWithWhite_alpha(0.11, 0.94),
        );
        let dot = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(
                NSPoint::new(PADDING, (HEIGHT - DOT) / 2.0),
                NSSize::new(DOT, DOT),
            ),
        );
        let label = NSTextField::labelWithString(&NSString::new(), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        label.setTextColor(Some(&NSColor::whiteColor()));
        pill.addSubview(&dot);
        pill.addSubview(&label);
        panel.setContentView(Some(&pill));
        Overlay {
            panel,
            dot,
            label,
            shown: 0,
        }
    }

    /// Shows `status`. A message leaves by itself, through `expire`.
    pub fn show(&mut self, status: &Status, expire: fn(u64)) {
        self.shown += 1;
        match status {
            Status::Idle => self.panel.orderOut(None),
            Status::Listening => self.present("Listening", &NSColor::systemRedColor()),
            Status::Writing => self.present("Writing", &NSColor::systemGrayColor()),
            Status::Message { text, beep } => {
                self.present(text, &NSColor::systemOrangeColor());
                if *beep {
                    NSBeep();
                }
                let shown = self.shown;
                let when = DispatchTime::try_from(MESSAGE_TIME).unwrap_or(DispatchTime::NOW);
                let _ = DispatchQueue::main().after(when, move || expire(shown));
            }
        }
    }

    /// Hides the message shown as number `shown`, if it is still up.
    pub fn expire(&mut self, shown: u64) {
        if self.shown == shown {
            self.panel.orderOut(None);
        }
    }

    fn present(&self, text: &str, color: &NSColor) {
        let mtm = self.panel.mtm();
        round(&self.dot, DOT / 2.0, color);
        self.label.setStringValue(&NSString::from_str(text));
        self.label.sizeToFit();
        let size = self.label.frame().size;
        let left = PADDING + DOT + GAP;
        self.label
            .setFrameOrigin(NSPoint::new(left, (HEIGHT - size.height) / 2.0));
        let width = (left + size.width + PADDING).ceil();
        // The main screen is the one with the keyboard focus.
        if let Some(screen) = NSScreen::mainScreen(mtm) {
            let area = screen.visibleFrame();
            let x = area.origin.x + (area.size.width - width) / 2.0;
            let frame = NSRect::new(
                NSPoint::new(x.round(), area.origin.y + BOTTOM),
                NSSize::new(width, HEIGHT),
            );
            self.panel.setFrame_display(frame, true);
        }
        self.panel.orderFrontRegardless();
    }
}

/// Gives `view` a filled, rounded background.
fn round(view: &NSView, radius: f64, color: &NSColor) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(radius);
        layer.setBackgroundColor(Some(&color.CGColor()));
    }
}
