//! The running app: menu-bar item, overlay, key tap, microphone and model thread.

use crate::audio::Recording;
use crate::command;
use crate::config::Config;
use crate::ffi::{AXIsProcessTrustedWithOptions, CFTypeRef, kAXTrustedCheckOptionPrompt};
use crate::insert::{front_app, restore_now};
use crate::menu::Menu;
use crate::overlay::{Hooks, Overlay};
use crate::session::{Event, Problem, Session, Stage, Status, Task};
use crate::writer::{Job, spawn};
use crate::{microphone, model, tap};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationWillTerminateNotification,
};
use objc2_foundation::{
    NSDictionary, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNumber,
    NSString, ns_string,
};
use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const ACCESSIBILITY: &str =
    "Accessibility is off. System Settings > Privacy & Security > Accessibility: turn on Earshot";

/// When the answer is read after the Accessibility switch moves: it can lag the notification.
const SETTLE_MS: [u64; 4] = [300, 1000, 3000, 10_000];
const TRUST_RECHECK: Duration = Duration::from_secs(60);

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
    let listening = matches!(status, Status::Listening | Status::CommandListening);
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("the main queue");
        SCREEN.with_borrow_mut(|s| {
            if let Some(s) = s {
                s.menu.listening(listening, mtm);
                s.overlay.show(&status);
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

fn tick() {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.overlay.tick();
        }
    });
}

fn motion() {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.overlay.motion_tick();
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
    /// The app in front when the hold began: every part of the dictation goes there.
    target: Option<i32>,
    jobs: Sender<Job>,
    commands: Sender<command::Job>,
    events: Sender<Event>,
    /// Number of the newest recording started; commands stop once it moves on.
    latest: Arc<AtomicU64>,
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
        self.target = front_app();
        let events = self.events.clone();
        let recording = Recording::start(move || {
            let _ = events.send(Event::Chunk(id));
        });
        self.recording = Some(recording.map_err(Problem::Failed)?);
        // Only a recording that really opened may drop an older in-flight command.
        self.latest.store(id, Ordering::SeqCst);
        Ok(())
    }

    fn chunk(&mut self) -> Vec<f32> {
        self.recording.as_ref().map(|r| r.take()).unwrap_or_default()
    }

    fn close(&mut self) -> Vec<f32> {
        self.recording.take().map(|r| r.take()).unwrap_or_default()
    }

    fn transcribe(&mut self, id: u64, samples: Vec<f32>, released: Instant, task: Task) {
        let _ = self.jobs.send(Job::Write {
            id,
            samples,
            released,
            target: if task == Task::Copy { None } else { self.target },
            task,
        });
    }

    fn classify(&mut self, id: u64, text: String, target: Option<i32>, released: Instant) {
        let _ = self.commands.send(command::Job::Route(command::Request {
            id,
            text,
            target,
            released,
        }));
    }

    fn command_started(&mut self) {
        let _ = self.commands.send(command::Job::Warm);
    }

    fn show(&mut self, status: Status) {
        show(status);
    }
}

/// Runs until Quit.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("main thread");
    quit_on_signals();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    SCREEN.set(Some(Screen {
        menu: Menu::new(mtm),
        overlay: Overlay::new(
            Hooks {
                expire,
                tick,
                motion,
            },
            mtm,
        ),
    }));
    restore_at_quit();
    let trust = watch_accessibility();
    let config = Config::load().unwrap_or_else(|e| {
        warn(format!("Settings not read, using defaults: {e}"));
        Config::default()
    });
    std::thread::Builder::new()
        .name("earshot-session".into())
        .spawn(move || dictate(config, trust))
        .expect("a thread");
    app.run();
}

/// Quits the ordinary way, from any thread.
pub fn quit() {
    DispatchQueue::main().exec_async(|| {
        let mtm = MainThreadMarker::new().expect("the main queue");
        NSApplication::sharedApplication(mtm).terminate(None);
    });
}

/// Gives the clipboard back when the app quits, whichever way.
fn restore_at_quit() {
    let block = RcBlock::new(|_: NonNull<NSNotification>| restore_now());
    // SAFETY: the block runs on the posting thread, which for this notification is the main one.
    // The observer lives as long as the app.
    unsafe {
        let token = NSNotificationCenter::defaultCenter()
            .addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &block,
            );
        std::mem::forget(token);
    }
}

/// Makes `kill` and Ctrl-C quit the ordinary way. Call before any thread starts: each new thread
/// inherits the blocked signals, which leaves them to the one that waits here.
fn quit_on_signals() {
    // SAFETY: plain POSIX calls on a local, initialised set.
    let set = unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::Builder::new()
        .name("earshot-signals".into())
        .spawn(move || {
            let mut signal = 0;
            if unsafe { libc::sigwait(&set, &mut signal) } == 0 {
                quit();
            }
        })
        .expect("a thread");
}

/// Watches the Accessibility switch. Turned off while the tap runs, earshot must quit at once: a
/// tap without its grant can hold up the whole keyboard. Every change is also sent to the
/// returned channel.
fn watch_accessibility() -> Receiver<()> {
    let (changed, changes) = channel();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        for ms in SETTLE_MS {
            let changed = changed.clone();
            let when = DispatchTime::try_from(Duration::from_millis(ms));
            let _ = DispatchQueue::main().after(when.unwrap_or(DispatchTime::NOW), move || {
                if tap::running() && !tap::trusted() {
                    quit();
                }
                let _ = changed.send(());
            });
        }
    });
    // SAFETY: called on the main thread, where distributed notifications arrive. The observer
    // lives as long as the app.
    unsafe {
        let token = NSDistributedNotificationCenter::defaultCenter()
            .addObserverForName_object_queue_usingBlock(
                Some(ns_string!("com.apple.accessibility.api")),
                None,
                None,
                &block,
            );
        std::mem::forget(token);
    }
    changes
}

/// Waits for the permissions, then handles events for as long as the app runs.
fn dictate(config: Config, trust: Receiver<()>) {
    let (events, incoming) = channel();
    let latest = Arc::new(AtomicU64::new(0));
    let commands = command::spawn(config.commands.clone(), events.clone(), latest.clone());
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
            // Woken by the switch; the timeout is for a change that was not announced.
            let _ = trust.recv_timeout(TRUST_RECHECK);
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
        target: None,
        jobs,
        commands,
        events,
        latest,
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
