//! The running app: menu-bar item, overlay, key tap, microphone and model thread.

use crate::ask::Answer;
use crate::audio::{Input, Recording};
use crate::command;
use crate::config::Config;
use crate::director;
use crate::feed::Activity;
use crate::ffi::{AXIsProcessTrustedWithOptions, CFTypeRef, kAXTrustedCheckOptionPrompt};
use crate::insert::{front_app, restore_now};
use crate::menu::Menu;
use crate::overlay::{Fold, Hooks, Overlay};
use crate::reports::{self, Reports};
use crate::session::{Event, Problem, Session, Stage, Status, Task, Voice};
use crate::tap::CardKeys;
use crate::writer::{Job, spawn};
use crate::{ipc, microphone, model, tap};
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
use std::sync::OnceLock;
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
    reports: Reports,
    /// Hands overlay timers back to the session thread.
    events: Sender<Event>,
}

thread_local! {
    /// Lives on the main thread.
    static SCREEN: RefCell<Option<Screen>> = const { RefCell::new(None) };
}

/// The director of the running app, once its worker has started.
static DIRECTOR: OnceLock<director::Link> = OnceLock::new();

/// Shows `status` from any thread.
fn show(status: Status) {
    let listening = match &status {
        Status::Listening | Status::CommandListening => true,
        Status::Busy { voice, .. } => *voice != Voice::Writing,
        Status::Reply(reply) => reply.listening,
        _ => false,
    };
    tap::set_card_keys(match status {
        Status::Question(_) => CardKeys::Question,
        Status::Reply(_) => CardKeys::Reply,
        _ => CardKeys::None,
    });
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

/// Lets the session close the reply card once the user has left it alone for long enough.
fn look_at_reply() {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s
            && s.overlay.reply_due()
        {
            let _ = s.events.send(Event::ReplyExpired);
        }
    });
}

/// A vertical scroll over the pill: folds an expanded reply card or the director's rows, or opens
/// a folded reply card again. Does nothing when the screen is borrowed by whatever produced the
/// event.
fn scroll_over_pill(x: f64, y: f64, dx: f64, dy: f64) {
    let _ = SCREEN.try_with(|screen| {
        let Ok(mut screen) = screen.try_borrow_mut() else {
            return;
        };
        if let Some(s) = screen.as_mut() {
            match s.overlay.scrolled((x, y), dx, dy) {
                Some(Fold::Collapse) => {
                    let _ = s.events.send(Event::Collapse);
                }
                Some(Fold::Expand) => {
                    let _ = s.events.send(Event::Expand);
                }
                None => {}
            }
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

/// A command has worked for a while: its rows may open.
fn open_feed() {
    with_overlay(Overlay::open_feed);
}

fn with_overlay(f: impl FnOnce(&mut Overlay)) {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            f(&mut s.overlay);
        }
    });
}

/// Shows a director's report from any thread.
fn report(text: String) {
    DispatchQueue::main().exec_async(move || with_reports(|r| r.add(&text)));
}

/// Shows the dot of a queued command from any thread.
fn queued(text: String) {
    DispatchQueue::main()
        .exec_async(move || with_reports(|r| r.add_queued(&format!("Queued: {text}"))));
}

/// Sends the queued command now, from the main thread when its dot is clicked.
fn send_queued_now() {
    if let Some(director) = DIRECTOR.get() {
        director.send_now();
    }
}

fn with_reports(f: impl FnOnce(&mut Reports)) {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            f(&mut s.reports);
        }
    });
}

const REPORT_HOOKS: reports::Hooks = reports::Hooks {
    expire: |id, run| with_reports(|r| r.expire(id, run)),
    // Moving a circle can itself report the pointer, while the screen is borrowed.
    pointer: |clicked| {
        DispatchQueue::main().exec_async(move || with_reports(|r| r.pointer(clicked)));
    },
    motion: || with_reports(Reports::motion_tick),
    send_now: send_queued_now,
};

/// Brings up the director's window, from the menu.
pub fn show_director() {
    let _ = std::thread::Builder::new()
        .name("earshot-show-director".into())
        .spawn(|| {
            if let Err(why) = crate::director::show() {
                show(Status::Message {
                    text: why,
                    beep: false,
                });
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
    /// Which microphone to open, from the `input_device` setting.
    input: Input,
    /// The app in front when the hold began: every part of the dictation goes there.
    target: Option<i32>,
    jobs: Sender<Job>,
    commands: Sender<command::Job>,
    events: Sender<Event>,
}

impl Mac {
    /// Opens the microphone for recording `id`. What is said goes to the app in front now, unless
    /// it is an answer (`typed` is false).
    fn open_mic(&mut self, id: u64, typed: bool) -> Result<(), Problem> {
        if !microphone::granted() {
            microphone::ask();
            return Err(Problem::MicrophoneDenied);
        }
        if !model::present() {
            return Err(Problem::ModelMissing);
        }
        // Loads while the user talks, if it was freed.
        let _ = self.jobs.send(Job::Warm);
        if typed {
            self.target = front_app();
        }
        let events = self.events.clone();
        let recording = Recording::start(&self.input, move || {
            let _ = events.send(Event::Chunk(id));
        });
        self.recording = Some(recording.map_err(Problem::Failed)?);
        Ok(())
    }
}

impl Stage for Mac {
    fn open(&mut self, id: u64) -> Result<(), Problem> {
        self.open_mic(id, true)
    }

    fn open_answer(&mut self, id: u64) -> Result<(), Problem> {
        self.open_mic(id, false)
    }

    fn answer(&mut self, ask_id: u64, answer: Answer) {
        crate::ask::resolve(ask_id, answer);
    }

    fn chunk(&mut self) -> Vec<f32> {
        self.recording
            .as_ref()
            .map(|r| r.take())
            .unwrap_or_default()
    }

    fn close(&mut self) -> Vec<f32> {
        self.recording.take().map(|r| r.take()).unwrap_or_default()
    }

    fn transcribe(&mut self, id: u64, samples: Vec<f32>, released: Instant, task: Task) {
        let _ = self.jobs.send(Job::Write {
            id,
            samples,
            released,
            target: if task == Task::Copy {
                None
            } else {
                self.target
            },
            task,
        });
    }

    fn classify(&mut self, id: u64, text: String, released: Instant) {
        let _ = self
            .commands
            .send(command::Job::Route(command::Request { id, text, released }));
    }

    fn command_started(&mut self) {
        let _ = self.commands.send(command::Job::Warm);
    }

    fn show(&mut self, status: Status) {
        show(status);
    }

    fn report(&mut self, text: String) {
        report(text);
    }

    fn queued(&mut self, text: &str) {
        queued(text.to_owned());
    }

    fn tokens(&mut self, tokens: String) {
        DispatchQueue::main().exec_async(move || with_overlay(|o| o.tokens(tokens)));
    }

    fn activity(&mut self, activity: Activity) {
        DispatchQueue::main().exec_async(move || with_overlay(|o| o.activity(&activity)));
    }

    fn next_command(&mut self) {
        DispatchQueue::main().exec_async(|| with_overlay(Overlay::next_command));
    }
}

/// Runs until Quit.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("main thread");
    quit_on_signals();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let (events, incoming) = channel();
    SCREEN.set(Some(Screen {
        menu: Menu::new(mtm),
        overlay: Overlay::new(
            Hooks {
                expire,
                reply: look_at_reply,
                tick,
                motion,
                feed: open_feed,
                scroll: scroll_over_pill,
            },
            mtm,
        ),
        reports: Reports::new(REPORT_HOOKS, mtm),
        events: events.clone(),
    }));
    restore_at_quit();
    let trust = watch_accessibility();
    let config = Config::load().unwrap_or_else(|e| {
        warn(format!("Settings not read, using defaults: {e}"));
        Config::default()
    });
    with_overlay(|o| o.feeds = config.activity_feed);
    std::thread::Builder::new()
        .name("earshot-session".into())
        .spawn(move || dictate(config, trust, events, incoming))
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
fn dictate(config: Config, trust: Receiver<()>, events: Sender<Event>, incoming: Receiver<Event>) {
    let input = Input::parse(&config.input_device);
    let (commands, director) = command::spawn(config.commands.clone(), events.clone());
    let _ = DIRECTOR.set(director.clone());
    if let Err(e) = ipc::serve(ipc::Context {
        events: events.clone(),
        commands: commands.clone(),
        director,
    }) {
        eprintln!("earshot: {e}");
    }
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
        input,
        target: None,
        jobs,
        commands,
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
