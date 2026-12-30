//! The running app: menu-bar item, overlay, key tap, microphone and model thread.

use crate::ask::Answer;
use crate::audio::{Input, Recording};
use crate::command;
use crate::hlog;
use crate::compose::{self, Composer, Dictation};
use crate::config::{self, Config};
use crate::director;
use crate::feed::Activity;
use crate::ffi::{AXIsProcessTrustedWithOptions, CFTypeRef, kAXTrustedCheckOptionPrompt};
use crate::grip::{self, Grip, Move};
use crate::hotkey::{AnswerKey, Command};
use crate::monitor::{self, Attached, Monitor, Update, View};
use crate::insert::{front_app, restore_now};
use crate::menu::Menu;
use crate::overlay::{self, Gesture, Hooks, Overlay};
use crate::reports::{self, Reports};
use crate::session::{Event, Finished, For, Problem, Session, Stage, Status, Task, Voice};
use crate::sessions::{self, Unshown};
use crate::tap::CardKeys;
use crate::writer::{Job, spawn};
use crate::{ipc, microphone, model, place, tap};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationWillTerminateNotification, NSScreen,
};
use objc2_foundation::{
    NSDictionary, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNumber,
    NSPoint, NSRect, NSString, ns_string,
};
use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const ACCESSIBILITY: &str =
    "Accessibility is off. System Settings > Privacy & Security > Accessibility: turn on Huss";

/// When the answer is read after the Accessibility switch moves: it can lag the notification.
const SETTLE_MS: [u64; 4] = [300, 1000, 3000, 10_000];
const TRUST_RECHECK: Duration = Duration::from_secs(60);

/// How long right Shift must be held before the listening pill unfolds. A tap, or the first of the
/// two taps that open the box to type to the director, is over before then and shows no animation.
const HOLD_REVEAL: Duration = Duration::from_millis(180);

struct Screen {
    menu: Menu,
    overlay: Overlay,
    composer: Composer,
    reports: Reports,
    grip: Grip,
    /// Where the capsule had been taken when the reports were last put below it.
    shift: NSPoint,
    /// The status of the dictation that shows in the box to type in.
    dictation: Option<Status>,
    /// The session knows that the user is in the middle of a message to the director.
    drafting: bool,
    /// What the live monitor shows while the capsule has nothing else, and the number of the run.
    monitor: Option<View>,
    monitor_run: u64,
    /// A right Shift hold waiting for its listening pill: its number.
    hold: Option<u64>,
    /// Counts the holds that waited, so an older timer knows it is no longer the one.
    holds: u64,
    /// The capsule is left out of screen shares: until when.
    private: Private,
    /// Hands overlay timers back to the session thread.
    events: Sender<Event>,
}

/// Whether the capsule is left out of screen shares: while the monitor runs, and on until the card
/// with its summary is gone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Private {
    No,
    Monitoring,
    /// The summary is on its way to its card.
    Awaited,
    /// The card with the summary is up.
    Summary,
}

/// How long the capsule takes at most to leave the screen, before it is let into screen shares.
const LEAVING: Duration = Duration::from_secs(1);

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
        Status::Question(ref view) => match view.batch {
            Some(_) => CardKeys::Batch(view.ask.options.len() as u8),
            None => CardKeys::Question(view.ask.options.len() as u8),
        },
        Status::Reply(_) => CardKeys::Reply,
        _ => CardKeys::None,
    });
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("the main queue");
        SCREEN.with_borrow_mut(|s| {
            if let Some(s) = s {
                s.menu.listening(listening, mtm);
                show_status(s, &status);
                follow_question(s, &status);
                sync(s);
            }
        });
    });
}

/// Shows `status` on the capsule. A dictation into the open box shows in the box, where its words
/// land, and the capsule goes on with what it has.
fn show_status(s: &mut Screen, status: &Status) {
    follow_privacy(s, status);
    // With nothing else to show, the capsule goes back to the monitor.
    let monitor = s.monitor.clone().map(Status::Monitor);
    let status = match (status, &monitor) {
        (Status::Idle | Status::Done, Some(monitor)) => monitor,
        _ => status,
    };
    match status {
        // A Shift press waits a moment before the pill unfolds, so a tap does not flash it.
        Status::CommandListening if s.hold.is_none() => {
            s.holds += 1;
            let hold = s.holds;
            s.hold = Some(hold);
            let when = DispatchTime::try_from(HOLD_REVEAL).unwrap_or(DispatchTime::NOW);
            let _ = DispatchQueue::main().after(when, move || {
                with_screen(|s| {
                    if s.hold == Some(hold) {
                        s.hold = None;
                        show_capsule(s, &Status::CommandListening);
                        sync(s);
                    }
                });
            });
            return;
        }
        Status::CommandListening => return,
        _ => s.hold = None,
    }
    show_capsule(s, status);
}

/// Shows `status` on the capsule itself, with its dictation in the box when it belongs there.
fn show_capsule(s: &mut Screen, status: &Status) {
    let dictation = match status {
        Status::Listening => Some(Dictation::Listening),
        Status::Writing => Some(Dictation::Writing),
        Status::Busy { voice, .. } => Some(match voice {
            Voice::Writing => Dictation::Writing,
            _ => Dictation::Listening,
        }),
        _ => None,
    }
    // One that began on the capsule before the box opened stays there.
    .filter(|_| s.composer.dictating() || s.composer.is_open() && !s.overlay.voicing());
    s.composer.dictate(dictation);
    s.dictation = dictation.map(|_| status.clone());
    match status {
        Status::Busy { text, .. } if dictation.is_some() => {
            s.overlay.show(&Status::Progress(text.clone()));
        }
        _ if dictation.is_some() => {}
        _ => s.overlay.show(status),
    }
}

/// Lets the capsule into screen shares again once the card with the monitor's summary has gone.
fn follow_privacy(s: &mut Screen, status: &Status) {
    match (s.private, status) {
        (Private::Awaited, Status::Reply(_)) => s.private = Private::Summary,
        (
            Private::Summary,
            Status::Idle | Status::Done | Status::Progress(_) | Status::Message { .. },
        ) => reveal(s),
        _ => {}
    }
}

/// Lets the capsule into screen shares, once what is on it now has left.
fn reveal(s: &mut Screen) {
    s.private = Private::No;
    let when = DispatchTime::try_from(LEAVING).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, || {
        with_screen(|s| {
            if s.private == Private::No {
                overlay::set_private(false, s.overlay.mtm());
            }
        });
    });
}

/// Monitor number `run` has something to show, or is over.
fn monitor_update(run: u64, update: Update) {
    DispatchQueue::main().exec_async(move || {
        with_screen(|s| {
            // A later one has the capsule. The summary of this one still comes.
            if s.monitor_run != run {
                return;
            }
            let idle = !s.overlay.occupied() || s.overlay.monitoring();
            match update {
                Update::Show(view) => {
                    if s.monitor.is_none() {
                        s.private = Private::Monitoring;
                        overlay::set_private(true, s.overlay.mtm());
                        s.menu.monitoring(true, s.overlay.mtm());
                    }
                    if !view.listens() {
                        end_context(s);
                    }
                    s.monitor = Some(view.clone());
                    if idle {
                        s.overlay.show(&Status::Monitor(view));
                    }
                }
                Update::Heard(..) | Update::Found(_) => {}
                Update::Context(name) => {
                    if listens(s) {
                        s.overlay.set_context(name);
                    }
                }
                Update::Over(result) => {
                    end_context(s);
                    s.monitor = None;
                    s.menu.monitoring(false, s.overlay.mtm());
                    match result {
                        // The card takes the place of the line that says so.
                        Ok(_) => s.private = Private::Awaited,
                        Err(_) => {
                            reveal(s);
                            if idle {
                                s.overlay.show(&Status::Idle);
                            }
                        }
                    }
                }
            }
            sync(s);
        });
    });
}

/// Monitor number `run` takes over from any before it, which may still be summing up.
fn begin_monitor(s: &mut Screen, run: u64) {
    s.monitor_run = run;
    s.monitor = None;
    end_context(s);
}

/// Whether the live monitor listens, so that it can be given a context.
fn listens(s: &Screen) -> bool {
    s.monitor.as_ref().is_some_and(View::listens)
}

/// The monitor no longer listens: its context goes, and so does the box for it.
fn end_context(s: &mut Screen) {
    s.overlay.set_context(None);
    if s.composer.is_for(For::Monitor) {
        close_composer(s);
    }
    s.composer.forget_context();
}

/// Starts or finishes the live monitor, from the menu.
pub fn toggle_monitor() {
    DispatchQueue::main().exec_async(|| {
        with_screen(|s| {
            let _ = s.events.send(Event::Key(Command::Monitor, Instant::now()));
        });
    });
}

/// Takes a dictation over from the box, which is closed, to the capsule.
fn take_dictation(s: &mut Screen) {
    if let Some(status) = s.dictation.take() {
        s.overlay.show(&status);
    }
}

fn expire(shown: u64) {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            match s.monitor.clone() {
                Some(view) if s.overlay.shows(shown) => s.overlay.show(&Status::Monitor(view)),
                _ => s.overlay.expire(shown),
            }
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
            let key = |key| Event::Key(Command::Answer(key), Instant::now());
            match s.overlay.scrolled((x, y), dx, dy) {
                Some(Gesture::Collapse) => {
                    let _ = s.events.send(Event::Collapse);
                }
                Some(Gesture::Expand) => {
                    let _ = s.events.send(Event::Expand);
                }
                Some(Gesture::Previous) => {
                    let _ = s.events.send(key(AnswerKey::Left));
                }
                Some(Gesture::Next) => {
                    let _ = s.events.send(key(AnswerKey::Right));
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
            sync(s);
        }
    });
}

/// A command has worked for a while: its rows may open.
fn open_feed() {
    with_overlay(Overlay::open_feed);
}

fn with_overlay(f: impl FnOnce(&mut Overlay)) {
    with_screen(|s| {
        f(&mut s.overlay);
        sync(s);
    });
}

/// Shows a director's report from any thread.
fn report(text: String) {
    DispatchQueue::main().exec_async(move || with_reports(|r| r.add(&text)));
}

/// Sends the queued command now, from the main thread when its dot is clicked.
fn send_queued_now() {
    if let Some(director) = DIRECTOR.get() {
        director.send_now();
    }
}

/// Shows or updates session `id`'s dot, from any thread.
fn set_session_dot(id: &str, state: reports::DotState, line: &str) {
    sessions::dotted(id, state);
    let key = format!("session:{id}");
    let line = line.to_owned();
    DispatchQueue::main().exec_async(move || with_reports(|r| r.dot(&key, state, &line)));
}

/// Brings the tmux window of the item a working dot stands for to the front, from the main thread
/// when the dot is clicked. A command's dot is the director's window, a session's its own pane;
/// the Mac operator works outside tmux, so its dot has none to show.
fn show_working(key: &str) {
    let key = key.to_owned();
    let _ = std::thread::Builder::new()
        .name("huss-show-dot".into())
        .spawn(move || {
            let shown = if key.starts_with("command:") {
                crate::director::show()
            } else if let Some(id) = key.strip_prefix("session:") {
                match crate::sessions::show(id) {
                    Ok(()) => Ok(()),
                    Err(Unshown::Failed(why)) => Err(why),
                    // Its dot says so, and leaves.
                    Err(Unshown::Gone) => {
                        let line = crate::sessions::gone_line(id);
                        set_session_dot(id, reports::DotState::Failed, &line);
                        Ok(())
                    }
                }
            } else {
                Ok(())
            };
            if let Err(why) = shown {
                report(why);
            }
        });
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
    show: show_working,
    send_now: send_queued_now,
};

/// Takes hold of the capsule to move it.
fn capsule_grab() {
    place::grab();
}

/// Has dragged the capsule by `(dx, dy)`: takes it along.
fn capsule_drag(dx: f64, dy: f64) {
    with_screen(|s| {
        if let Some(area) = area() {
            place::drag(dx, dy, area);
            move_capsule(s);
        }
    });
}

/// Lets go of the capsule.
fn capsule_drop() {
    place::drop();
    with_screen(move_capsule);
}

/// Sends the capsule back to its own place.
fn capsule_reset() {
    place::reset();
    with_screen(move_capsule);
}

const CAPSULE_MOVE: Move = Move {
    grab: capsule_grab,
    drag: capsule_drag,
    drop: capsule_drop,
    reset: capsule_reset,
};

const GRIP_HOOKS: grip::Hooks = grip::Hooks {
    look: || {
        with_screen(|s| {
            if let Some(capsule) = capsule(s).filter(|_| stays(s)) {
                let moving = s.overlay.dragging() || s.composer.dragging();
                let there = s.grip.look(capsule, moving);
                s.overlay.set_hovered(there);
                if place::raise(there) {
                    move_capsule(s);
                }
            }
        });
    },
    mv: CAPSULE_MOVE,
};

/// The usable part of the screen with the keyboard focus.
fn area() -> Option<NSRect> {
    NSScreen::mainScreen(MainThreadMarker::new()?).map(|screen| screen.visibleFrame())
}

/// The capsule on the screen: the pill's surface, or the box to type in by itself.
fn capsule(s: &Screen) -> Option<NSRect> {
    s.overlay.surface().or_else(|| s.composer.frame())
}

/// Whether the capsule is there for longer than it takes to leave.
fn stays(s: &Screen) -> bool {
    s.overlay.occupied() || s.composer.is_open()
}

/// Takes everything that belongs to the capsule to its place, or along on its way there.
fn move_capsule(s: &mut Screen) {
    s.overlay.follow_place();
    s.composer.follow(s.overlay.surface());
    sync(s);
}

const COMPOSE_HOOKS: compose::Hooks = compose::Hooks {
    send: || with_screen(send_typed),
    cancel: || with_screen(close_composer),
    blur: || {
        with_screen(|s| {
            if s.composer.lost_focus() {
                close_composer(s);
            }
        });
    },
    changed: || {
        with_screen(|s| {
            if s.composer.fit() {
                sync(s);
            }
        });
    },
    tick: || with_screen(|s| s.composer.tick()),
    motion: || {
        with_screen(|s| {
            s.composer.motion_tick();
            follow_capsule(s);
        });
    },
    suggest: || with_screen(|s| s.composer.suggest()),
    suggested: |id, out| with_screen(|s| s.composer.suggested(id, out)),
    accept: || with_composer(Composer::accept),
    dismiss: || with_composer(Composer::dismiss),
    click: |x, y| with_screen(|s| s.composer.click(x, y)),
    mv: CAPSULE_MOVE,
};

fn with_screen(f: impl FnOnce(&mut Screen)) {
    SCREEN.with_borrow_mut(|s| {
        if let Some(s) = s {
            f(s);
        }
    });
}

/// Calls `f` on the composer when there is one, and gives back what it says.
fn with_composer(f: impl FnOnce(&mut Composer) -> bool) -> bool {
    SCREEN.with_borrow_mut(|s| s.as_mut().is_some_and(|s| f(&mut s.composer)))
}

/// Brings the capsule and the box to type in together: one surface while the pill shows anything,
/// and the box in its own glass otherwise. Then takes the rest along, and tells the session
/// whether the user is in the middle of a message, which a question must not interrupt.
fn sync(s: &mut Screen) {
    if s.composer.is_open() {
        s.composer.set_width(s.overlay.box_width());
    }
    s.overlay.set_box(s.composer.size());
    s.composer.follow(s.overlay.surface());
    follow_capsule(s);
    let drafting = !s.composer.answers() && s.composer.begun();
    if s.drafting != drafting {
        s.drafting = drafting;
        let _ = s.events.send(Event::Drafting(drafting));
    }
}

/// Takes the tab and the reports to where the capsule is.
fn follow_capsule(s: &mut Screen) {
    let capsule = capsule(s);
    if !stays(s) {
        // It closes without its tab.
        s.grip.show(0.0);
        s.overlay.set_hovered(false);
        place::raise(false);
    }
    s.grip.follow(capsule);
    let Some(area) = area() else {
        return;
    };
    let shift = place::shift(area);
    if s.shift != shift {
        s.shift = shift;
        s.reports.follow();
    }
}

/// Turns the open box, with nothing typed in it yet, to the question that just came up, and
/// closes it when its question is gone.
fn follow_question(s: &mut Screen, status: &Status) {
    // What the user dictates goes in the box, and then the question is back.
    if !s.composer.is_open() || s.composer.begun() || s.dictation.is_some() {
        return;
    }
    match status {
        Status::Question(view) if !s.composer.is_for(For::Answer(view.ask.id)) => {
            compose(s, For::Answer(view.ask.id), None);
        }
        Status::Question(_) => {}
        _ if s.composer.answers() => close_composer(s),
        _ => {}
    }
}

/// Opens the box to type in for `to`. Closes it if it is open for that already and there is no new
/// `draft` for it.
fn compose(s: &mut Screen, to: For, draft: Option<String>) {
    // The same two taps close the director's box, opened from the menu while the monitor runs.
    let open = s.composer.is_for(to) || to == For::Monitor && s.composer.is_for(For::Director);
    if open && draft.is_none() {
        close_composer(s);
        return;
    }
    if to == For::Monitor && !listens(s) {
        // It ended between the key and here.
        return;
    }
    let from = s.overlay.give_way();
    let from = from.or(s.overlay.at_foot().map(|size| (size, 1.0)));
    s.composer.set_width(s.overlay.box_width());
    let number = match to {
        For::Answer(ask) => s.overlay.next_number(ask),
        _ => None,
    };
    s.composer.open(to, number, draft, from, s.overlay.surface());
    tap::set_composing(true);
    sync(s);
}

fn close_composer(s: &mut Screen) {
    if s.composer.is_open() {
        tap::set_composing(false);
        s.composer.close(s.overlay.room());
        take_dictation(s);
        sync(s);
    }
}

/// Sends what is in the box. The pill takes the box over when it has nothing else to show, and
/// otherwise the surface closes over its place.
fn send_typed(s: &mut Screen) {
    let Some((to, text)) = s.composer.message() else {
        return;
    };
    tap::set_composing(false);
    if to == For::Monitor {
        // The box closes down onto the line with the name, which is known before all is read.
        s.overlay.set_context(monitor::likely_name(&text));
    }
    // Before the session hears that the draft is gone, which lets the next question up.
    let _ = s.events.send(Event::Typed { to, text });
    if s.overlay.occupied() || to == For::Monitor {
        s.composer.close_sent(s.overlay.room());
    } else if let Some((view, size)) = s.composer.hand_over() {
        s.overlay.adopt(view, size);
        s.composer.release();
    }
    take_dictation(s);
    sync(s);
}

/// Opens the box to type to the director, from the menu.
pub fn message_director() {
    // Once the menu has closed and given the keyboard back.
    DispatchQueue::main().exec_async(|| {
        with_screen(|s| {
            let _ = s.events.send(Event::Message);
        });
    });
}

/// Brings up the director's window, from the menu.
pub fn show_director() {
    let _ = std::thread::Builder::new()
        .name("huss-show-director".into())
        .spawn(|| {
            // A report, so that a question on show stays.
            if let Err(why) = crate::director::show() {
                report(why);
            }
        });
}

fn warn(text: String) {
    hlog!("{text}");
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
    /// The live monitor, while it listens, its settings, and how many there have been.
    monitor: Option<Monitor>,
    monitor_settings: config::Monitor,
    monitor_run: u64,
    /// Where the folders are that its context may name.
    folders: config::Commands,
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
        monitor::mute(true);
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

    fn compose(&mut self, to: For, draft: Option<String>) {
        DispatchQueue::main().exec_async(move || with_screen(|s| compose(s, to, draft)));
    }

    fn monitoring(&self) -> bool {
        self.monitor.is_some()
    }

    fn context(&mut self, text: String) {
        let Some(monitor) = &self.monitor else {
            return;
        };
        let run = self.monitor_run;
        monitor.attach(text, &self.folders, move |name, problems| {
            monitor_update(run, Update::Context(name));
            for problem in problems {
                report(problem);
            }
        });
    }

    fn monitor(&mut self) -> Result<(), Problem> {
        if let Some(monitor) = self.monitor.take() {
            monitor.finish();
            return Ok(());
        }
        if !model::present() {
            return Err(Problem::ModelMissing);
        }
        if !microphone::granted() {
            microphone::ask();
            return Err(Problem::MicrophoneDenied);
        }
        let _ = self.jobs.send(Job::Warm);
        // For the answers that need it, so that the question does not come up in a meeting.
        std::thread::spawn(monitor::screen::ask);
        self.monitor_run += 1;
        let run = self.monitor_run;
        DispatchQueue::main().exec_async(move || with_screen(|s| begin_monitor(s, run)));
        let events = self.events.clone();
        let tell = Box::new(move |update: Update| {
            let result = match &update {
                Update::Over(result) => Some(result.clone()),
                _ => None,
            };
            monitor_update(run, update);
            match result {
                Some(Ok(summary)) => {
                    let _ = events.send(Event::Wake(Ok(Finished::Reply(summary))));
                }
                Some(Err(why)) => {
                    let _ = events.send(Event::Report(why));
                }
                None => {}
            }
        });
        let settings = self.monitor_settings.clone();
        let started = Monitor::start(self.input.clone(), settings, self.jobs.clone(), tell);
        self.monitor = Some(started.map_err(|why| Problem::Command(format!("Monitor: {why}")))?);
        Ok(())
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
        monitor::mute(false);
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

    fn command_dot(&mut self, id: u64, state: reports::DotState, line: &str) {
        let line = line.to_owned();
        DispatchQueue::main().exec_async(move || {
            with_screen(|s| {
                // A message that waits is a row in the capsule, and has no circle until it ends.
                let waits = (state == reports::DotState::Waiting)
                    .then(|| line.strip_prefix("Queued: ").unwrap_or(&line));
                s.overlay.queue(id, waits);
                if state.counts_down() {
                    s.reports.finish(state, &line);
                }
                sync(s);
            });
        });
    }

    fn session_dot(&mut self, id: &str, state: reports::DotState, line: &str) {
        set_session_dot(id, state, line);
    }

    fn operator_dot(&mut self, id: u64, state: reports::DotState, line: &str) {
        let key = format!("operator:{id}");
        let line = line.to_owned();
        DispatchQueue::main().exec_async(move || with_reports(|r| r.dot(&key, state, &line)));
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
    place::restore();
    let (events, incoming) = channel();
    set_up(events.clone(), mtm);
    restore_at_quit();
    let trust = watch_accessibility();
    let config = Config::load().unwrap_or_else(|e| {
        warn(format!("Settings not read, using defaults: {e}"));
        Config::default()
    });
    with_overlay(|o| o.feeds = config.activity_feed);
    std::thread::Builder::new()
        .name("huss-session".into())
        .spawn(move || dictate(config, trust, events, incoming))
        .expect("a thread");
    app.run();
}

/// Makes the menu, the capsule and all that goes with it. What the user does there goes to
/// `events`.
pub fn set_up(events: Sender<Event>, mtm: MainThreadMarker) {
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
                send_now: send_queued_now,
                mv: CAPSULE_MOVE,
            },
            mtm,
        ),
        composer: Composer::new(COMPOSE_HOOKS, mtm),
        reports: Reports::new(REPORT_HOOKS, mtm),
        grip: Grip::new(GRIP_HOOKS, mtm),
        shift: NSPoint::ZERO,
        dictation: None,
        drafting: false,
        monitor: None,
        monitor_run: 0,
        hold: None,
        holds: 0,
        private: Private::No,
        events,
    }));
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
        .name("huss-signals".into())
        .spawn(move || {
            let mut signal = 0;
            if unsafe { libc::sigwait(&set, &mut signal) } == 0 {
                quit();
            }
        })
        .expect("a thread");
}

/// Watches the Accessibility switch. Turned off while the tap runs, huss must quit at once: a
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
    let monitor_settings = config.monitor.clone();
    let folders = config.commands.clone();
    let (commands, director) = command::spawn(config.commands.clone(), events.clone());
    let _ = DIRECTOR.set(director.clone());
    sessions::watch(director.clone(), events.clone());
    if let Err(e) = ipc::serve(ipc::Context {
        events: events.clone(),
        commands: commands.clone(),
        director,
    }) {
        hlog!("{e}");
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
        warn("macOS refused the key tap. Quit Huss and open it again".into());
        return;
    }
    hlog!("ready");
    let mut session = Session::new(Mac {
        recording: None,
        input,
        target: None,
        jobs,
        commands,
        events,
        monitor: None,
        monitor_settings,
        monitor_run: 0,
        folders,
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

/// Shows `status` in a preview, which has no session of its own.
pub fn preview(status: Status) {
    show(status);
}

/// Opens the box to type in with `draft` in it, or with what it held before. In a preview it
/// leaves the keyboard alone.
pub fn preview_box(to: For, draft: Option<&str>) {
    with_screen(|s| {
        s.composer.mute = true;
        // An answer's text can only be put there once its box is open.
        compose(s, to, draft.map(str::to_owned));
    });
}

/// Shows the live monitor in a preview as running, with `context` attached.
pub fn preview_monitor(view: View, context: Option<Attached>) {
    with_screen(|s| {
        s.monitor = Some(view.clone());
        s.composer
            .preview_context(context.as_ref().map_or("", |it| &it.name));
        s.overlay.set_context(context);
        s.overlay.show(&Status::Monitor(view));
        sync(s);
    });
}

/// Sends what is in the box to type in of a preview. Nobody gets it.
pub fn preview_send() {
    with_screen(send_typed);
}

/// The size of the capsule in a preview now, and of the box to type in on it.
pub fn preview_sizes() -> Option<[(f64, f64); 2]> {
    let mut sizes = None;
    with_screen(|s| {
        let size = |frame: NSRect| (frame.size.width, frame.size.height);
        sizes = capsule(s).map(|frame| {
            [size(frame), s.composer.frame().map_or((0.0, 0.0), size)]
        });
    });
    sizes
}

/// Closes the box to type in of a preview.
pub fn preview_close() {
    with_screen(close_composer);
}

/// Shows `text` as ghost text in the open box of a preview.
pub fn preview_ghost(text: &str) {
    with_screen(|s| s.composer.preview_ghost(text));
}

/// Fills the capsule of a preview with the director's work and the messages that wait.
pub fn preview_work(steps: Vec<Activity>, tokens: &str, waiting: &[&str]) {
    with_overlay(|o| {
        o.tokens(tokens.to_owned());
        for step in &steps {
            o.activity(step);
        }
        for (id, text) in waiting.iter().enumerate() {
            o.queue(id as u64 + 1, Some(text));
        }
    });
}

/// Shows the capsule's tab in a preview, as if the pointer were on it.
pub fn preview_grip() {
    with_screen(|s| s.grip.pinned = true);
}

/// Where the capsule is, in the coordinates `screencapture -R` takes.
pub fn preview_region() -> Option<(f64, f64, f64, f64)> {
    let mut region = None;
    with_screen(|s| {
        region = capsule(s).zip(area_height()).map(|(c, height)| {
            let top = height - c.origin.y - c.size.height;
            (c.origin.x, top, c.size.width, c.size.height)
        });
    });
    region
}

/// The height of the first screen, from whose top `screencapture` counts.
fn area_height() -> Option<f64> {
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    screens.firstObject().map(|s| s.frame().size.height)
}
