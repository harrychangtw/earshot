//! The running app: menu-bar item, overlay, key tap, microphone and model thread.

use crate::audio::Recording;
use crate::config::Config;
use crate::ffi::{AXIsProcessTrustedWithOptions, CFTypeRef, kAXTrustedCheckOptionPrompt};
use crate::menu::Menu;
use crate::overlay::Overlay;
use crate::session::{Event, Problem, Session, Stage, Status};
use crate::writer::{Job, spawn};
use crate::{microphone, model, tap};
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use std::cell::RefCell;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

const ACCESSIBILITY: &str =
    "Accessibility is off. System Settings > Privacy & Security > Accessibility: turn on Earshot";

struct Screen {
    menu: Menu,
    overlay: Overlay,
}

thread_local! {
    /// Lives on the main thread.
    static SCREEN: RefCell<Option<Screen>> = const { RefCell::new(None) };
}

/// Shows `status` from any thread.
fn show(status: Status) {
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("the main queue");
        SCREEN.with_borrow_mut(|s| {
            if let Some(s) = s {
                s.menu.listening(status == Status::Listening, mtm);
                s.overlay.show(&status, expire);
            }
        });
    });
}

fn expire(shown: u64) {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.overlay.expire(shown);
        }
    });
}

fn warn(text: String) {
    eprintln!("earshot: {text}");
    show(Status::Message { text, beep: true });
}

/// The real microphone, model and screen.
struct Mac {
    recording: Option<Recording>,
    jobs: Sender<Job>,
    events: Sender<Event>,
}

impl Stage for Mac {
    fn open(&mut self, id: u64) -> Result<(), Problem> {
        if !microphone::granted() {
            microphone::ask();
            return Err(Problem::MicrophoneDenied);
        }
        if !model::present() {
            return Err(Problem::ModelMissing);
        }
        // Loads while the user talks, if it was freed.
        let _ = self.jobs.send(Job::Warm);
        let events = self.events.clone();
        let recording = Recording::start(move || {
            let _ = events.send(Event::Full(id));
        });
        self.recording = Some(recording.map_err(Problem::Failed)?);
        Ok(())
    }

    fn close(&mut self) -> Vec<f32> {
        self.recording.take().map(|r| r.take()).unwrap_or_default()
    }

    fn transcribe(&mut self, samples: Vec<f32>, released: Instant) {
        let _ = self.jobs.send(Job::Write { samples, released });
    }

    fn show(&mut self, status: Status) {
        show(status);
    }
}

/// Runs until Quit.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    SCREEN.set(Some(Screen {
        menu: Menu::new(mtm),
        overlay: Overlay::new(mtm),
    }));
    let config = Config::load().unwrap_or_else(|e| {
        warn(format!("Settings not read, using defaults: {e}"));
        Config::default()
    });
    std::thread::Builder::new()
        .name("earshot-session".into())
        .spawn(move || dictate(config))
        .expect("a thread");
    app.run();
}

/// Waits for the permissions, then handles events for as long as the app runs.
fn dictate(config: Config) {
    let (events, incoming) = channel();
    let jobs = spawn(config, events.clone());
    microphone::ask();
    if model::present() {
        let _ = jobs.send(Job::Warm);
    } else {
        warn(Problem::ModelMissing.message());
    }
    if !tap::trusted() {
        ask_for_accessibility();
        warn(ACCESSIBILITY.into());
        while !tap::trusted() {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    let keys = events.clone();
    let started = tap::start(Box::new(move |command, at| {
        let _ = keys.send(Event::Key(command, at));
    }));
    if !started {
        warn("macOS refused the key tap. Quit Earshot and open it again".into());
        return;
    }
    eprintln!("earshot: ready");
    let mut session = Session::new(Mac {
        recording: None,
        jobs,
        events,
    });
    for event in incoming {
        session.on(event);
    }
}

/// Shows macOS's Accessibility prompt.
fn ask_for_accessibility() {
    unsafe {
        let key = &*(kAXTrustedCheckOptionPrompt as *const NSString);
        let options = NSDictionary::from_slices(&[key], &[&*NSNumber::new_bool(true)]);
        AXIsProcessTrustedWithOptions(&raw const *options as CFTypeRef);
    }
}
