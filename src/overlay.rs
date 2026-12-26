//! The small glass pill near the bottom of the screen: a waveform while listening and writing, or
//! a short message, and a check when a dictation has landed. It never takes focus or clicks.
//! Main thread only.

use crate::audio;
use crate::check::Done;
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
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSTimer};
use objc2_quartz_core::{CALayer, CATransaction};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Duration;

pub(crate) const HEIGHT: f64 = 40.0;
/// Side padding around a message.
const PADDING: f64 = 22.0;
/// Distance from the bottom of the usable screen.
const BOTTOM: f64 = 48.0;
/// Width of the line around the capsule.
pub(crate) const OUTLINE: f64 = 2.0;
/// The outline colour, #181818.
const OUTLINE_RED_GREEN_BLUE: f64 = 24.0 / 255.0;
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// Seconds between waveform steps. The timer runs only while the microphone is open.
const TICK: f64 = 0.05;

/// What the overlay calls back on the main thread, where its owner can reach it.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// Message number `.0` has been up long enough: call `expire`.
    pub expire: fn(u64),
    /// Time for the next waveform step: call `tick`.
    pub tick: fn(),
}

pub struct Overlay {
    panel: Retained<NSPanel>,
    waveform: Waveform,
    label: Retained<NSTextField>,
    timer: Option<Retained<NSTimer>>,
    check: Rc<crate::check::Check>,
    /// The capsule's glass and its tint, which fade at the end of a dictation.
    glass: Retained<CALayer>,
    tint_layer: Retained<CALayer>,
    /// The number of the status shown last, shared with the finishes still to come.
    live: Rc<Cell<u64>>,
    hooks: Hooks,
    /// Counts status changes, so a message's timer never hides what came after it.
    shown: u64,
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
        if let Some(layer) = tint.layer() {
            layer.addSublayer(&waveform.layer);
        }
        let check = Rc::new(crate::check::Check::new(NSPoint::new(
            frame.size.width / 2.0,
            HEIGHT / 2.0,
        )));
        let tint_layer = tint
            .layer()
            .expect("the tint view draws its background in a layer");
        tint_layer.addSublayer(&check.layer);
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
            check,
            glass,
            tint_layer,
            live: Rc::new(Cell::new(0)),
            timer: None,
            hooks,
            shown: 0,
        }
    }

    /// Shows `status`. A message leaves by itself.
    pub fn show(&mut self, status: &Status) {
        self.shown += 1;
        self.live.set(self.shown);
        // Whatever a finish in flight left behind is undone before anything else is shown.
        if !matches!(status, Status::Done) {
            self.check.reset();
            crate::check::unfade(&self.glass);
            crate::check::unfade(&self.tint_layer);
        }
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        match status {
            Status::Idle => self.panel.orderOut(None),
            Status::Done => {
                // A pill that was hidden meanwhile stays hidden.
                if !self.panel.isVisible() {
                    return;
                }
                // A fade still running from the finish before ends here, not over this one.
                crate::check::unfade(&self.glass);
                crate::check::unfade(&self.tint_layer);
                self.waveform.clear();
                self.present(None);
                self.waveform.collapse(crate::check::COLLAPSE);
                Done::new(
                    Retained::clone(&self.panel),
                    Retained::clone(&self.glass),
                    Retained::clone(&self.tint_layer),
                    Retained::clone(&self.waveform.layer),
                    Rc::clone(&self.check),
                    Rc::clone(&self.live),
                    self.shown,
                )
                .start();
            }
            Status::Listening => {
                self.waveform.clear();
                self.present(None);
                self.start_timer();
            }
            // The last sound stays up for the moment it takes.
            Status::Writing => self.present(None),
            Status::Message { text, beep } => {
                self.present(Some(text));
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

    /// Brings the pill up around `text`, or around the waveform.
    fn present(&self, text: Option<&str>) {
        self.label.setHidden(text.is_none());
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.waveform.layer.setHidden(text.is_some());
        CATransaction::commit();
        let (mut width, mut padding) = (waveform::WIDTH, WAVE_PADDING);
        if let Some(text) = text {
            self.label.setStringValue(&NSString::from_str(text));
            self.label.sizeToFit();
            let size = self.label.frame().size;
            let y = (HEIGHT - size.height) / 2.0;
            self.label.setFrameOrigin(NSPoint::new(PADDING, y));
            width = size.width;
            padding = PADDING;
        }
        let mut frame = pill_frame(width, padding);
        // The main screen is the one with the keyboard focus.
        if let Some(screen) = NSScreen::mainScreen(self.panel.mtm()) {
            let area = screen.visibleFrame();
            let x = area.origin.x + (area.size.width - frame.size.width) / 2.0;
            frame.origin = NSPoint::new(x.round(), area.origin.y + BOTTOM);
            self.panel.setFrame_display(frame, true);
        }
        self.panel.orderFrontRegardless();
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
