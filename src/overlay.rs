//! Where dictation shows: a black shape that grows out of the Dynamic Island on a screen that has
//! one, elsewhere a small glass pill near the bottom. A waveform while listening and writing, or
//! a short message. It never takes focus or clicks. Main thread only.

use crate::audio;
use crate::session::Status;
use crate::waveform::{self, Waveform};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAnimationContext, NSAppearance, NSAppearanceCustomization, NSAppearanceNameDarkAqua,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBeep, NSColor, NSFont, NSPanel, NSScreen,
    NSStatusWindowLevel, NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSTimer};
use objc2_quartz_core::CATransaction;
use std::ptr::NonNull;
use std::time::Duration;

const HEIGHT: f64 = 40.0;
const PADDING: f64 = 22.0;
/// Distance from the bottom of the usable screen.
const BOTTOM: f64 = 48.0;
const MESSAGE_TIME: Duration = Duration::from_secs(4);
/// Seconds between waveform steps. The timer runs only while the microphone is open.
const TICK: f64 = 0.05;

/// Below the point, the drawn island is a little wider and taller than the area the screen
/// reports. Measured on the built-in screen of a 16-inch MacBook Pro, whose top safe area is
/// 47.5 pt, and scaled by that value elsewhere.
const ISLAND_HEIGHT: f64 = 74.0;
/// Width of the shape before any message text.
const ISLAND_WIDTH: f64 = 180.0;
/// Its height before it grows: the island as the screen draws it.
const ISLAND_CLOSED: f64 = 50.0;
/// Depth at which the bars and a message sit, from the top edge.
const ISLAND_MIDDLE: f64 = 62.0;
const ISLAND_RADIUS: f64 = 20.0;
const REFERENCE_SAFE_TOP: f64 = 47.5;
/// Seconds the shape takes to grow or shrink.
const GROW: f64 = 0.18;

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
    glass: Retained<NSVisualEffectView>,
    tint: Retained<NSView>,
    waveform: Waveform,
    label: Retained<NSTextField>,
    timer: Option<Retained<NSTimer>>,
    hooks: Hooks,
    /// Set while the shape is on a screen with an island.
    island: bool,
    /// Counts status changes, so a message's timer never hides what came after it.
    shown: u64,
}

impl Overlay {
    pub fn new(hooks: Hooks, mtm: MainThreadMarker) -> Overlay {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(waveform::WIDTH, HEIGHT));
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
        glass.setWantsLayer(true);
        panel.setContentView(Some(&glass));
        let tint = NSView::initWithFrame(NSView::alloc(mtm), frame);
        tint.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        tint.setWantsLayer(true);
        glass.addSubview(&tint);
        let waveform = Waveform::new(PADDING, HEIGHT / 2.0);
        if let Some(layer) = tint.layer() {
            layer.addSublayer(&waveform.layer);
        }
        let label = NSTextField::labelWithString(&NSString::new(), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        label.setTextColor(Some(&NSColor::whiteColor()));
        tint.addSubview(&label);
        Overlay {
            panel,
            glass,
            tint,
            waveform,
            label,
            timer: None,
            island: false,
            hooks,
            shown: 0,
        }
    }

    /// Shows `status`. A message leaves by itself.
    pub fn show(&mut self, status: &Status) {
        self.shown += 1;
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        match status {
            Status::Idle => self.hide(),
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

    /// Lets the island shape shrink back into the island, or hides the pill at once.
    fn hide(&self) {
        let screen = NSScreen::mainScreen(self.panel.mtm());
        let Some(Place::Island { closed, .. }) = self
            .island
            .then(|| {
                screen
                    .as_deref()
                    .map(|s| place(&ScreenValues::read(s), 0.0))
            })
            .flatten()
        else {
            return self.panel.orderOut(None);
        };
        if reduce_motion() {
            return self.panel.orderOut(None);
        }
        let closer = self.panel.clone();
        let close = RcBlock::new(move |context: NonNull<NSAnimationContext>| unsafe {
            context.as_ref().setDuration(GROW);
            closer.setFrame_display(closed, false);
        });
        let panel = self.panel.clone();
        let done = RcBlock::new(move || panel.orderOut(None));
        NSAnimationContext::runAnimationGroup_completionHandler(&close, Some(&done));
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

    /// Shows the shape around `text`, or around the waveform, on the screen with the keyboard focus.
    fn present(&mut self, text: Option<&str>) {
        let Some(screen) = NSScreen::mainScreen(self.panel.mtm()) else {
            return;
        };
        let mut width = waveform::WIDTH;
        if let Some(text) = text {
            self.label.setStringValue(&NSString::from_str(text));
            self.label.sizeToFit();
            width = self.label.frame().size.width;
        }
        let shown = self.panel.isVisible();
        match place(&ScreenValues::read(&screen), width) {
            Place::Island { frame, closed } => {
                self.island = true;
                self.label.setHidden(text.is_none());
                self.waveform.layer.setHidden(text.is_some());
                let unit = frame_scale(frame);
                let x = (frame.size.width - width) / 2.0;
                let y = frame.size.height - ISLAND_MIDDLE * unit;
                let size = self.label.frame().size;
                self.label
                    .setFrameOrigin(NSPoint::new(x.round(), (y - size.height / 2.0).round()));
                self.waveform.place(
                    ((frame.size.width - waveform::WIDTH) / 2.0).round(),
                    frame.size.height - ISLAND_MIDDLE * unit,
                );
                self.shape(ISLAND_RADIUS * unit, true);
                if shown {
                    self.panel.setFrame_display(frame, true);
                } else {
                    self.panel
                        .setFrame_display(if reduce_motion() { frame } else { closed }, false);
                    self.panel.orderFrontRegardless();
                    if !reduce_motion() {
                        let panel = &self.panel;
                        let grow =
                            RcBlock::new(move |context: NonNull<NSAnimationContext>| unsafe {
                                context.as_ref().setDuration(GROW);
                                panel.setFrame_display(frame, true);
                            });
                        NSAnimationContext::runAnimationGroup(&grow);
                    }
                }
            }
            Place::Bottom(mut frame) => {
                self.island = false;
                self.label.setHidden(text.is_none());
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                self.waveform.layer.setHidden(text.is_some());
                CATransaction::commit();
                self.label.setFrameOrigin(NSPoint::new(
                    PADDING,
                    (HEIGHT - self.label.frame().size.height) / 2.0,
                ));
                self.waveform.place(PADDING, HEIGHT / 2.0);
                self.shape(HEIGHT / 2.0, false);
                // The main screen is the one with the keyboard focus.
                let area = screen.visibleFrame();
                let x = area.origin.x + (area.size.width - frame.size.width) / 2.0;
                frame.origin = NSPoint::new(x.round(), area.origin.y + BOTTOM);
                self.panel.setFrame_display(frame, true);
                self.panel.orderFrontRegardless();
            }
        }
    }

    /// Round corners of `radius`; black and square-ended on the island, glass at the bottom.
    fn shape(&self, radius: f64, black: bool) {
        if let Some(layer) = self.glass.layer() {
            layer.setCornerRadius(radius);
        }
        if let Some(layer) = self.tint.layer() {
            layer.setCornerRadius(radius);
            let color = if black {
                NSColor::blackColor()
            } else {
                NSColor::colorWithWhite_alpha(0.0, 0.62)
            };
            layer.setBackgroundColor(Some(&color.CGColor()));
        }
    }
}

/// The screen values that place the overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenValues {
    frame: NSRect,
    safe_top: f64,
    auxiliary: Option<(f64, f64)>,
}

impl ScreenValues {
    fn read(screen: &NSScreen) -> ScreenValues {
        let left = screen.auxiliaryTopLeftArea();
        let right = screen.auxiliaryTopRightArea();
        let auxiliary = (left.size.width > 0.0 && right.size.width > 0.0)
            .then_some((left.origin.x + left.size.width, right.origin.x));
        ScreenValues {
            frame: screen.frame(),
            safe_top: screen.safeAreaInsets().top,
            auxiliary,
        }
    }

    /// A screen keeps an area clear beside the island and reports a top safe area only when it has one.
    fn has_island(&self) -> bool {
        self.safe_top > 0.0 && self.auxiliary.is_some()
    }
}

/// Where the overlay goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// Grown to `frame` from `closed`, both hanging from the top edge.
    Island { frame: NSRect, closed: NSRect },
    /// The pill's frame.
    Bottom(NSRect),
}

/// The overlay's frames on a screen, around content of `width`.
pub fn place(values: &ScreenValues, width: f64) -> Place {
    if !values.has_island() {
        let size = NSSize::new((width + 2.0 * PADDING).ceil(), HEIGHT);
        return Place::Bottom(NSRect::new(NSPoint::ZERO, size));
    }
    let (from, to) = values.auxiliary.unwrap();
    let unit = values.safe_top / REFERENCE_SAFE_TOP;
    let width = (width + 2.0 * PADDING).max(ISLAND_WIDTH * unit).ceil();
    // Whole points keep the edges sharp.
    let x = ((from + to - width) / 2.0).round();
    let top = values.frame.origin.y + values.frame.size.height;
    let grown = NSRect::new(
        NSPoint::new(x, top - ISLAND_HEIGHT * unit),
        NSSize::new(width, ISLAND_HEIGHT * unit),
    );
    let closed = NSRect::new(
        NSPoint::new(x, top - ISLAND_CLOSED * unit),
        NSSize::new(width, ISLAND_CLOSED * unit),
    );
    Place::Island {
        frame: grown,
        closed,
    }
}

/// Points per measured point of the reference screen.
fn frame_scale(frame: NSRect) -> f64 {
    frame.size.height / ISLAND_HEIGHT
}

fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Harry's built-in screen, points, origin at the bottom left.
    fn island_screen() -> ScreenValues {
        ScreenValues {
            frame: NSRect::new(NSPoint::ZERO, NSSize::new(2064.0, 1347.0)),
            safe_top: 47.5,
            auxiliary: Some((997.0, 1067.0)),
        }
    }

    #[test]
    fn the_shape_grows_down_from_the_island() {
        let Place::Island { frame, closed } = place(&island_screen(), waveform::WIDTH) else {
            panic!("an island screen needs the island shape");
        };
        // 180 wide, wider than the island as the screen draws it with a microphone open,
        // centred on the 70 pt gap at x 1032.
        assert_eq!(frame.size.width, 180.0);
        assert_eq!(frame.origin.x, 942.0);
        assert_eq!(frame.origin.x + frame.size.width, 1122.0);
        // Hanging from the top edge: 74 pt grown, 50 pt closed.
        assert_eq!(frame.origin.y, 1347.0 - 74.0);
        assert_eq!(closed.origin.y, 1347.0 - 50.0);
        assert_eq!(closed.size.height, 50.0);
        assert_eq!(closed.origin.x, frame.origin.x);
    }

    #[test]
    fn a_long_message_widens_the_shape() {
        let Place::Island { frame, .. } = place(&island_screen(), 200.0) else {
            panic!()
        };
        assert_eq!(frame.size.width, 244.0);
        let Place::Island { frame, .. } = place(&island_screen(), 1000.0) else {
            panic!()
        };
        assert!(frame.origin.x > 0.0 && frame.origin.x + frame.size.width < 2064.0);
    }

    #[test]
    fn the_same_screen_shifted_right_keeps_its_shape() {
        let mut values = island_screen();
        values.frame.origin = NSPoint::new(2064.0, 0.0);
        values.auxiliary = Some((2064.0 + 997.0, 2064.0 + 1067.0));
        let Place::Island { frame, closed } = place(&values, waveform::WIDTH) else {
            panic!()
        };
        assert_eq!(frame.origin.x, 942.0 + 2064.0);
        assert_eq!(frame.size.width, closed.size.width);
        assert_eq!(frame.origin.y, 1273.0);
    }

    #[test]
    fn a_screen_without_an_island_keeps_the_bottom_pill() {
        let plain = ScreenValues {
            frame: NSRect::new(NSPoint::new(-1920.0, 200.0), NSSize::new(1920.0, 1080.0)),
            safe_top: 0.0,
            auxiliary: None,
        };
        assert!(!plain.has_island());
        assert_eq!(
            place(&plain, waveform::WIDTH),
            Place::Bottom(NSRect::new(NSPoint::ZERO, NSSize::new(166.0, HEIGHT)))
        );
        // A top safe area alone is not enough, nor are the two areas alone.
        let mut safe_only = plain;
        safe_only.safe_top = 47.5;
        assert_eq!(
            place(&safe_only, 0.0),
            Place::Bottom(NSRect::new(NSPoint::ZERO, NSSize::new(44.0, HEIGHT)))
        );
        let mut areas_only = plain;
        areas_only.auxiliary = Some((997.0, 1067.0));
        assert!(matches!(place(&areas_only, 0.0), Place::Bottom(_)));
    }

    #[test]
    fn another_scaling_scales_the_shape() {
        let mut values = island_screen();
        values.safe_top = 37.5;
        let Place::Island { frame, closed } = place(&values, waveform::WIDTH) else {
            panic!()
        };
        let unit = 37.5 / REFERENCE_SAFE_TOP;
        assert!((frame.size.height - 74.0 * unit).abs() < 1e-9);
        assert!((closed.size.height - 50.0 * unit).abs() < 1e-9);
    }
}
