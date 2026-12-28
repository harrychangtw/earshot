//! `huss bench`: times release to inserted text, into a window of its own.

use crate::audio::read_wav;
use crate::config::Config;
use crate::insert::{front_app, insert, restore_now};
use crate::model::Model;
use crate::text;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEventMask, NSMenu,
    NSMenuItem, NSTextView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString, ns_string,
};
use std::time::{Duration, Instant};

/// Longest wait for the bench window to get the keyboard.
const FOCUS_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for a paste to arrive.
const PASTE_TIMEOUT: Duration = Duration::from_secs(2);
/// Between runs, for the window to settle.
const PAUSE: Duration = Duration::from_millis(500);

/// Transcribes `wav` and pastes the text `runs` times, printing each time, the median and the
/// 90th percentile.
pub fn run(wav: &str, runs: usize) -> Result<(), String> {
    let done = measure(wav, runs);
    // The process ends before the clipboard would come back by itself.
    restore_now();
    done
}

fn measure(wav: &str, runs: usize) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let config = Config::load()?;
    let samples = read_wav(wav)?;
    let prompt = config.prompt();
    let mut model = Model::load(prompt.clone())?;
    let replacements: Vec<_> = config.replacements.into_iter().collect();
    let app = NSApplication::sharedApplication(mtm);
    let (window, view) = window(&app, mtm);
    // macOS may take a moment to hand the keyboard over.
    pump(&app, FOCUS_TIMEOUT, || window.isKeyWindow());
    let mut times = Vec::new();
    for n in 1..=runs {
        if !window.isKeyWindow() {
            return Err("the bench window lost the keyboard; run again hands off".into());
        }
        view.setString(ns_string!(""));
        let released = Instant::now();
        let raw = model.transcribe(&samples)?;
        let text =
            text::finish(&raw, &replacements, prompt.as_deref()).ok_or("no speech in the file")?;
        let transcribed = released.elapsed();
        insert(&text, front_app(), mtm).map_err(|p| p.message())?;
        if !pump(&app, PASTE_TIMEOUT, || view.string().length() > 0) {
            return Err("the paste did not arrive".into());
        }
        let took = released.elapsed();
        println!(
            "{n}\t{:.0} ms\t(text ready {:.0} ms)",
            took.as_secs_f64() * 1e3,
            transcribed.as_secs_f64() * 1e3
        );
        times.push(took);
        pump(&app, PAUSE, || false);
    }
    times.sort();
    println!(
        "{runs} runs, {:.1} s of sound: median {:.0} ms, p90 {:.0} ms",
        samples.len() as f64 / crate::audio::SAMPLE_RATE as f64,
        percentile(&times, 50).as_secs_f64() * 1e3,
        percentile(&times, 90).as_secs_f64() * 1e3
    );
    Ok(())
}

/// The nearest-rank percentile of sorted `times`.
fn percentile(times: &[Duration], p: usize) -> Duration {
    let rank = (times.len() * p).div_ceil(100).max(1);
    times.get(rank - 1).copied().unwrap_or_default()
}

/// Handles events until `done` or `limit`. Returns whether it was done.
fn pump(app: &NSApplication, limit: Duration, done: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() >= limit {
            return false;
        }
        let until = NSDate::dateWithTimeIntervalSinceNow(0.002);
        let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&until),
            unsafe { NSDefaultRunLoopMode },
            true,
        );
        if let Some(event) = event {
            app.sendEvent(&event);
        }
    }
    true
}

/// A focused window with an empty text view, and an Edit menu that knows Cmd+V.
fn window(
    app: &NSApplication,
    mtm: MainThreadMarker,
) -> (Retained<NSWindow>, Retained<NSTextView>) {
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let edit = NSMenu::new(mtm);
    let paste = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            ns_string!("Paste"),
            Some(objc2::sel!(paste:)),
            ns_string!("v"),
        )
    };
    edit.addItem(&paste);
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&edit));
    let bar = NSMenu::new(mtm);
    bar.addItem(&holder);
    app.setMainMenu(Some(&bar));
    let frame = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(600.0, 200.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Huss bench, hands off"));
    let view = NSTextView::initWithFrame(NSTextView::alloc(mtm), frame);
    window.setContentView(Some(&view));
    app.finishLaunching();
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    (window, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_nearest_rank() {
        let ms = |n| Duration::from_millis(n);
        let times: Vec<_> = (1..=20).map(ms).collect();
        assert_eq!(percentile(&times, 50), ms(10));
        assert_eq!(percentile(&times, 90), ms(18));
        assert_eq!(percentile(&times[..1], 90), ms(1));
        assert_eq!(percentile(&[], 50), Duration::ZERO);
    }
}
