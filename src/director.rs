//! The voice-command director: one interactive Claude session in a tmux window of its own. Each
//! command is typed into it, so it remembers the ones before, and the user can open the window,
//! read everything and type there too. A command spoken while another is under way is typed at once:
//! Claude queues it, and takes it up at its next step or as its next turn. It starts afresh once it has been quiet for [`REST`].
//!
//! Claude tells Earshot what it is doing through its hooks, which run `earshot hook` (see `ipc`).

use crate::command::{
    LAUNCH_TIMEOUT, Request, augmented_path, clip, ghostty_running, launch_ghostty, one_line,
    resolve_program, shell_quote, tmux_path_env, tmux_session_exists, tmux_session_name,
    tool_status, wait_quiet,
};
use crate::config::Commands;
use crate::feed::{self, Activity};
use crate::session::{Event, Finished, Problem};
use crate::sessions::asks;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// A session this long without a command or a typed prompt starts afresh at the next command.
const REST: Duration = Duration::from_secs(30 * 60);
/// How often a running command is looked after.
const POLL: Duration = Duration::from_millis(100);
/// How often the pane itself is looked at.
const LOOK: Duration = Duration::from_millis(700);
/// How long a running session may take to accept a command, and a new one to start and accept it.
const ACCEPT: Duration = Duration::from_secs(6);
const START: Duration = Duration::from_secs(45);
/// Claude sends a request that failed again and again, for minutes. The pill says so from the
/// first of these tries on. With no way to the server, the command ends at the second when this
/// Mac is offline, and at the third, after some ten seconds, when it is not.
const RETRY_SHOWN: u32 = 2;
const RETRY_OFFLINE: u32 = 3;
const RETRY_LAST: u32 = 5;
/// How long a command may show no sign of life while this Mac is offline. A request that was under
/// way when the connection went can hang without a word.
const STALL: Duration = Duration::from_secs(20);
/// A reply this short needs no card, unless it asks something.
const SHORT_REPLY: usize = 90;

/// The turn id of a notice Earshot woke the director for: no spoken command owns it.
const WAKE: u64 = 0;

/// The tmux option that marks the director's pane.
const MARK: &str = "@earshot_director";
/// The environment variable that tells `earshot mcp` and `earshot hook` they serve the director.
pub const TOKEN: &str = "EARSHOT_DIRECTOR";
/// What Claude writes in its transcript when the user presses Esc in the session.
const INTERRUPTED: &str = "[Request interrupted by user";
/// The event `earshot mcp` adds to Claude's own: the session has Earshot's tools.
pub const READY: &str = "EarshotReady";
/// How much of the transcript's end is searched for it.
const TAIL: u64 = 256 * 1024;
/// The keys of Claude Code's `chat:sendNow` binding, which sends queued messages at once. Its
/// defaults are `ctrl+x ctrl+s` and `ctrl+enter`; these two asks for no Enter, which would pick an
/// answer if a question is showing.
const SEND_NOW_KEYS: [&str; 2] = ["C-x", "C-s"];
/// What DeepSeek writes around a tool call. In a reply it is a call that Claude did not recognise.
const RAW_CALL: &str = "｜DSML｜";
/// Goes before a command that is sent again after such an answer. Without it the model takes the
/// call for done.
const AGAIN: &str = "Your last tool call came out as text, so nothing was done. Call the tool now. \
                     The command was: ";

enum Message {
    /// Carry out a command. `prompt` is the system prompt for a session that has to start.
    Command(Request, String),
    /// Claude reported an event of its own.
    Hook(Value),
    /// An action the director called was carried out.
    Acted,
    /// The user clicked the dot of a queued command: send it without waiting.
    SendNow,
    /// A session Earshot watches has finished, failed or needs the user: the notice to take up.
    Wake(String),
}

/// What the rest of Earshot reaches the director through.
#[derive(Clone)]
pub struct Link {
    tx: Sender<Message>,
    /// The voice command under way, or 0.
    current: Arc<AtomicU64>,
    /// Known only to the session this run of Earshot started.
    token: Arc<str>,
}

impl Link {
    pub fn command(&self, request: Request, prompt: String) {
        let _ = self.tx.send(Message::Command(request, prompt));
    }

    pub fn hook(&self, token: &str, event: Value) {
        if self.is(token) {
            let _ = self.tx.send(Message::Hook(event));
        }
    }

    pub fn acted(&self) {
        let _ = self.tx.send(Message::Acted);
    }

    pub fn send_now(&self) {
        let _ = self.tx.send(Message::SendNow);
    }

    /// Wakes the director with a notice about a session it started, once it is free to take it.
    pub fn wake(&self, note: String) {
        let _ = self.tx.send(Message::Wake(note));
    }

    /// Whether `token` is the running director's.
    pub fn is(&self, token: &str) -> bool {
        !token.is_empty() && *self.token == *token
    }

    /// The voice command under way, which owns what the director asks.
    pub fn current(&self) -> Option<u64> {
        Some(self.current.load(Ordering::SeqCst)).filter(|id| *id != 0)
    }

    #[cfg(test)]
    pub fn idle(token: &str) -> Link {
        Link {
            tx: channel().0,
            current: Arc::new(AtomicU64::new(0)),
            token: token.into(),
        }
    }
}

/// The session's terminal.
trait Pane {
    /// Starts a fresh session with `prompt` as its instructions.
    fn start(&mut self, prompt: &str) -> Result<(), String>;
    /// Types `text` into the running session and sends it.
    fn send(&mut self, text: &str) -> Result<(), String>;
    /// Stops what the session is doing, and leaves it ready for the next message. The `queued`
    /// messages that wait in it are dropped: they would go out as soon as it stops.
    fn interrupt(&mut self, queued: usize);
    /// Asks Claude to send the messages it has queued now, rather than after the turn.
    fn send_now(&mut self);
    /// Ends the session.
    fn stop(&mut self);
    fn alive(&mut self) -> bool;
    /// What the window shows.
    fn screen(&mut self) -> Option<String>;
    /// Whether this Mac has a network connection.
    fn online(&mut self) -> bool;
    /// Answers what Claude asks about the director's own folder before it starts.
    fn answer_trust(&mut self);
}

/// A command spoken while another is under way.
struct Next {
    request: Request,
    prompt: String,
    /// It has been typed into the session, where Claude queues it.
    typed: bool,
}

/// The command under way.
struct Run {
    id: u64,
    text: String,
    /// The last message of its turn: itself, or the last command that went along.
    last: String,
    prompt: String,
    released: Instant,
    /// When it was sent, and how long it may take to be accepted.
    sent: Instant,
    limit: Duration,
    /// It went to a fresh session, so there is no use in trying another.
    fresh: bool,
    /// The session is still starting. A command sent before Claude has Earshot's tools would be
    /// answered without them.
    waiting: bool,
    /// Claude has accepted it.
    accepted: bool,
    /// It was sent a second time.
    repeated: bool,
    /// An action was carried out for it.
    acted: bool,
    /// Queued commands that Claude took up together with it, as one turn.
    along: Vec<u64>,
    /// The transcript, and Claude's id for this turn in it: empty until it is known.
    transcript: Option<(PathBuf, String)>,
    looked: Instant,
    /// The token count last passed on.
    tokens: Option<String>,
    /// The pill says that Claude is trying a failed request again.
    retrying: bool,
    /// Tools at work now. One may take its time without a sign of life.
    tools: usize,
    /// When there last was a sign of life, or a connection.
    moved: Instant,
}

impl Run {
    fn new(request: Request, prompt: String, now: Instant) -> Run {
        Run::make(
            request.id,
            message(&request.text),
            prompt,
            request.released,
            now,
        )
    }

    /// A turn Earshot woke the director for on its own: a notice about a session. No spoken
    /// command owns it; `prompt` is still the instructions a fresh session would need.
    fn wake(note: &str, prompt: String, now: Instant) -> Run {
        Run::make(WAKE, message(note), prompt, now, now)
    }

    fn make(id: u64, text: String, prompt: String, released: Instant, now: Instant) -> Run {
        Run {
            id,
            last: text.clone(),
            text,
            prompt,
            released,
            sent: now,
            limit: ACCEPT,
            fresh: false,
            waiting: false,
            accepted: false,
            repeated: false,
            acted: false,
            along: Vec::new(),
            transcript: None,
            looked: now,
            tokens: None,
            retrying: false,
            tools: 0,
            moved: now,
        }
    }
}

struct Director<P> {
    pane: P,
    events: Sender<Event>,
    current: Arc<AtomicU64>,
    run: Option<Run>,
    /// The commands spoken since, oldest first.
    queue: VecDeque<Next>,
    /// When the session was last used; `None` when this run of Earshot has not started one.
    used: Option<Instant>,
    /// Send the queued commands now as soon as they are typed.
    force_now: bool,
    /// The instructions for a fresh session, from the last command or the last run of Earshot.
    prompt: Option<String>,
    /// Notices from sessions Earshot watches, oldest first, waiting for their turn.
    notes: VecDeque<String>,
    /// When the notices were last looked at.
    notes_looked: Instant,
    /// When a question in the director's window first kept the notices out, until it goes.
    notes_blocked: Option<Instant>,
    /// Whether notices wake the director.
    watch: bool,
}

impl<P: Pane> Director<P> {
    fn on(&mut self, message: Message, now: Instant) {
        match message {
            Message::Command(request, prompt) => {
                self.prompt = Some(prompt.clone());
                self.command(request, prompt, now);
            }
            Message::Hook(event) => self.hook(&event, now),
            Message::Acted => {
                if let Some(run) = self.run.as_mut() {
                    run.acted = true;
                }
            }
            Message::SendNow => self.send_now(),
            Message::Wake(note) => self.wake(note, now),
        }
    }

    /// Wakes the director for a `note` about a session Earshot watches. It is taken up as the
    /// next turn, or as soon as the command under way and the commands after it are over.
    fn wake(&mut self, note: String, now: Instant) {
        if !self.watch {
            return;
        }
        self.notes.push_back(note);
        self.start_wake(now);
    }

    /// Gives the notices waiting to the director as one turn. A session at hand gets them typed
    /// in; one that has rested, is gone or shows a question is replaced by a fresh one, as for a
    /// command.
    fn start_wake(&mut self, now: Instant) {
        if self.run.is_some() || self.notes.is_empty() {
            return;
        }
        self.notes_looked = now;
        let prompt = self.prompt.clone();
        let rested = self
            .used
            .is_none_or(|used| now.saturating_duration_since(used) >= REST);
        if !rested && self.pane.alive() {
            if self.pane.screen().is_some_and(|screen| asks(&screen)) {
                // A question in the window would take Enter for its answer: it has a moment to go
                // away, then a fresh session, which has none, takes the notice.
                let since = *self.notes_blocked.get_or_insert(now);
                if now.saturating_duration_since(since) < ACCEPT {
                    return;
                }
            } else {
                self.notes_blocked = None;
                let text = self.notes.drain(..).collect::<Vec<_>>().join(" ");
                let wake = Run::wake(&text, prompt.clone().unwrap_or_default(), now);
                if self.pane.send(&wake.text).is_ok() {
                    self.used = Some(now);
                    self.run = Some(wake);
                    return;
                }
                // The window could not take it: start a fresh session.
                self.notes.push_front(text);
            }
        }
        self.notes_blocked = None;
        let Some(prompt) = prompt else {
            eprintln!(
                "earshot: no instructions for the director; {} session notices dropped",
                self.notes.len()
            );
            self.notes.clear();
            return;
        };
        let text = self.notes.drain(..).collect::<Vec<_>>().join(" ");
        let wake = Run::wake(&text, prompt, now);
        self.start(wake, now);
    }

    /// The user clicked the dot of a queued command. Send it now if it is already in Claude's
    /// queue; otherwise ask as soon as typing it has put it there.
    fn send_now(&mut self) {
        if self.run.is_none() || self.queue.is_empty() {
            return;
        }
        if self.queue.iter().any(|next| next.typed) {
            self.pane.send_now();
        }
        if self.queue.iter().any(|next| !next.typed) {
            self.force_now = true;
        }
    }

    fn command(&mut self, request: Request, prompt: String, now: Instant) {
        if self.run.is_none() {
            self.begin(request, prompt, now);
        } else if stops(&request.text) {
            self.stop(request.id);
        } else {
            self.queue.push_back(Next {
                request,
                prompt,
                typed: false,
            });
            self.type_queued();
        }
    }

    /// Sends a command to the session, which has nothing else to do.
    fn begin(&mut self, request: Request, prompt: String, now: Instant) {
        let run = Run::new(request, prompt, now);
        let rested = self
            .used
            .is_none_or(|used| now.saturating_duration_since(used) >= REST);
        self.current.store(run.id, Ordering::SeqCst);
        if rested || !self.pane.alive() || self.pane.send(&run.text).is_err() {
            self.start(run, now);
        } else {
            self.used = Some(now);
            self.run = Some(run);
        }
    }

    /// Types the waiting commands into the session once Claude is at work on the one before. In a
    /// question on its screen the Enter would pick an answer, so they wait for that to go.
    fn type_queued(&mut self) {
        if !self.run.as_ref().is_some_and(|run| run.accepted)
            || self.queue.iter().all(|next| next.typed)
            || self.pane.screen().is_some_and(|screen| asks(&screen))
        {
            return;
        }
        let mut typed = false;
        for next in self.queue.iter_mut().filter(|next| !next.typed) {
            // One that fails is tried again; a window that is gone ends them all.
            next.typed = self.pane.send(&message(&next.request.text)).is_ok();
            typed |= next.typed;
        }
        if typed && std::mem::take(&mut self.force_now) {
            self.pane.send_now();
        }
    }

    /// Gives `run` to a fresh session.
    fn start(&mut self, mut run: Run, now: Instant) {
        let started = self.pane.start(&run.prompt);
        run.sent = now;
        run.limit = START;
        run.fresh = true;
        run.waiting = true;
        self.run = Some(run);
        match started {
            Ok(()) => self.used = Some(now),
            Err(why) => self.fail(why),
        }
    }

    fn hook(&mut self, event: &Value, now: Instant) {
        let field = |key: &str| event.get(key).and_then(Value::as_str);
        // Whatever the user types there keeps the session going too.
        if self.used.is_some() {
            self.used = Some(now);
        }
        let Some(run) = self.run.as_mut() else {
            return;
        };
        run.moved = now;
        match field("hook_event_name") {
            Some(READY) if run.waiting => {
                run.waiting = false;
                if let Err(why) = self.pane.send(&run.text) {
                    self.fail(why);
                }
            }
            Some("UserPromptSubmit") if !run.accepted && !run.waiting => {
                run.accepted = true;
                run.transcript = field("transcript_path")
                    .zip(field("prompt_id"))
                    .map(|(path, prompt)| (path.into(), prompt.to_owned()));
                self.type_queued();
            }
            // The end of whatever came before this command.
            _ if !run.accepted => {}
            Some(kind @ ("PostToolUse" | "PostToolUseFailure")) => {
                run.tools = run.tools.saturating_sub(1);
                let _ = self.events.send(Event::Activity {
                    id: run.id,
                    activity: Activity::Ended {
                        id: field("tool_use_id").unwrap_or_default().to_owned(),
                        ok: kind == "PostToolUse",
                    },
                });
            }
            Some("PreToolUse") => {
                run.tools += 1;
                let name = field("tool_name").unwrap_or_default();
                let input = event.get("tool_input").unwrap_or(&Value::Null);
                // A report has a place of its own; the pill goes on as it was.
                if !name.ends_with("report_status") {
                    run.retrying = false;
                    let _ = self.events.send(Event::Progress {
                        id: run.id,
                        text: tool_status(name, input),
                    });
                }
                let call = field("tool_use_id").unwrap_or_default();
                if let Some(step) = feed::step(call, name, input) {
                    let _ = self.events.send(Event::Activity {
                        id: run.id,
                        activity: Activity::Began(step),
                    });
                }
            }
            Some("Stop") => {
                let reply = field("last_assistant_message").unwrap_or_default().trim();
                if !reply.contains(RAW_CALL) {
                    let finished = finished(reply, run.acted);
                    self.finish(Ok(finished), now);
                } else if !run.acted
                    && !run.repeated
                    && self.queue.is_empty()
                    && self.pane.send(&format!("{AGAIN}{}", run.text)).is_ok()
                {
                    run.repeated = true;
                    run.accepted = false;
                    run.sent = now;
                } else {
                    let why = "the model's answer came out garbled. Say it again".into();
                    self.finish(Err(Problem::Command(why)), now);
                }
            }
            Some("StopFailure") => {
                let why = one_line(
                    field("error_details")
                        .or(field("error"))
                        .unwrap_or_default(),
                );
                self.fail(if why.is_empty() {
                    "Claude could not answer".into()
                } else {
                    clip(&why, SHORT_REPLY)
                });
            }
            _ => {}
        }
    }

    /// Looks after the command under way between messages, and gives waiting notices their turn
    /// once it is over.
    fn tick(&mut self, now: Instant) {
        if self.run.is_none() {
            if !self.notes.is_empty() && now.saturating_duration_since(self.notes_looked) >= LOOK {
                self.start_wake(now);
            }
            return;
        }
        let Some(run) = self.run.as_mut() else {
            return;
        };
        if now.saturating_duration_since(run.looked) < LOOK {
            return;
        }
        run.looked = now;
        if run.accepted {
            if let Some((path, prompt)) = run.transcript.as_mut().filter(|(_, p)| p.is_empty()) {
                *prompt = prompt_of(path, &run.last).unwrap_or_default();
            }
            if run.transcript.as_ref().is_some_and(interrupted) {
                // The user stopped it in its window, and has it in front of them.
                self.finish(Ok(Finished::Acted), now);
            } else if !self.pane.alive() {
                self.fail("the director's window was closed".into());
            } else {
                self.type_queued();
                self.look(now);
            }
            return;
        }
        let late = now.saturating_duration_since(run.sent) >= run.limit;
        if run.fresh {
            if run.waiting {
                self.pane.answer_trust();
            }
            if late {
                self.fail("the director did not start. Its tmux window says why".into());
            }
        } else if late && let Some(run) = self.run.take() {
            // Something is in the way there, a dialog for one: a fresh session has none.
            if run.prompt.is_empty() {
                self.fail("the director did not answer. Its tmux window says why".into());
            } else {
                self.start(run, now);
            }
        }
    }

    /// Reads from the window how the accepted command is doing, and ends it when Claude cannot
    /// reach its server: no hook tells of that until minutes of trying are over.
    fn look(&mut self, now: Instant) {
        let screen = self.pane.screen().unwrap_or_default();
        let online = self.pane.online();
        let Some(run) = self.run.as_mut() else {
            return;
        };
        let tokens = written(&screen);
        if tokens.is_some() && run.tokens != tokens {
            run.tokens = tokens.clone();
            run.moved = now;
            let _ = self.events.send(Event::Tokens {
                id: run.id,
                tokens: tokens.unwrap_or_default(),
            });
        }
        if online || run.tools > 0 {
            run.moved = now;
        }
        let retry = retry(&screen);
        let lost = retry.as_ref().is_some_and(|retry| {
            retry.unreachable && retry.attempt >= if online { RETRY_LAST } else { RETRY_OFFLINE }
        });
        if lost || now.saturating_duration_since(run.moved) >= STALL {
            let why = if online {
                "could not reach Claude's server. Try again in a moment"
            } else {
                "this Mac is offline. Connect and say it again"
            };
            // Claude would carry the commands out later, when nobody expects it any more.
            self.halt();
            self.finish(Err(Problem::Command(why.into())), now);
            return;
        }
        let retry = retry.filter(|retry| retry.attempt >= RETRY_SHOWN);
        if retry.is_some() != run.retrying {
            run.retrying = retry.is_some();
            let text = match retry {
                Some(retry) if retry.unreachable => "No connection, trying again…",
                Some(_) => "Claude's server failed, trying again…",
                None => "Thinking…",
            };
            let _ = self.events.send(Event::Progress {
                id: run.id,
                text: text.into(),
            });
        }
    }

    /// The user said stop, as command `id`: ends the command under way and drops the queued ones.
    fn stop(&mut self, id: u64) {
        self.halt();
        self.done(id, Ok(Finished::Acted));
        self.end(Ok(Finished::Nothing("Stopped".into())));
    }

    /// Stops the session, and drops the queued commands with what it does.
    fn halt(&mut self) {
        if self.run.as_ref().is_some_and(|run| run.accepted) {
            let queued = self.queue.iter().filter(|next| next.typed).count();
            self.pane.interrupt(queued);
        } else {
            // It may still be starting, and would go on to carry the command out.
            self.pane.stop();
            self.used = None;
        }
        self.force_now = false;
        for next in std::mem::take(&mut self.queue) {
            self.done(next.request.id, Ok(Finished::Acted));
        }
    }

    /// Ends every command, with a session that is of no more use.
    fn fail(&mut self, why: String) {
        if !self.queue.is_empty() {
            self.halt();
        }
        self.used = None;
        self.end(Err(Problem::Command(why)));
    }

    /// The turn is over. What was queued and did not go into it is the next one: Claude takes all
    /// of that up together, by itself.
    fn finish(&mut self, outcome: Result<Finished, Problem>, now: Instant) {
        let transcript = self.run.as_ref().and_then(|run| run.transcript.clone());
        let (typed, held): (Vec<_>, Vec<_>) = std::mem::take(&mut self.queue)
            .into_iter()
            .partition(|next| next.typed);
        let (joined, next): (Vec<_>, Vec<_>) = typed.into_iter().partition(|next| {
            let text = message(&next.request.text);
            transcript
                .as_ref()
                .is_some_and(|(path, prompt)| joined_turn(path, prompt, &text))
        });
        self.queue = held.into();
        if self.queue.is_empty() {
            self.force_now = false;
        }
        for next in joined {
            self.done(next.request.id, Ok(Finished::Acted));
        }
        self.end(outcome);

        let mut next = next.into_iter();
        if let Some(first) = next.next() {
            let mut run = Run::new(first.request, first.prompt, now);
            run.accepted = true;
            run.transcript = transcript.map(|(path, _)| (path, String::new()));
            for other in next {
                run.last = message(&other.request.text);
                run.along.push(other.request.id);
            }
            self.current.store(run.id, Ordering::SeqCst);
            self.run = Some(run);
        } else if let Some(first) = self.queue.pop_front() {
            self.begin(first.request, first.prompt, now);
        } else if !self.notes.is_empty() {
            self.start_wake(now);
        }
    }

    /// Reports how the command under way ended, and the ones that went along with it.
    fn end(&mut self, outcome: Result<Finished, Problem>) {
        let Some(run) = self.run.take() else {
            return;
        };
        self.current.store(0, Ordering::SeqCst);
        if run.id != WAKE {
            eprintln!(
                "earshot: command {} {} ms after release",
                if outcome.is_ok() { "done" } else { "failed" },
                run.released.elapsed().as_millis()
            );
        }
        for id in run.along {
            self.done(id, Ok(Finished::Acted));
        }
        self.done(run.id, outcome);
    }

    fn done(&self, id: u64, outcome: Result<Finished, Problem>) {
        let event = if id == WAKE {
            Event::Wake(outcome)
        } else {
            Event::CommandDone { id, outcome }
        };
        let _ = self.events.send(event);
    }
}

/// Whether a command only says to stop the one under way.
pub fn stops(text: &str) -> bool {
    let words: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = words.strip_prefix("please ").unwrap_or(&words);
    let words = words.strip_suffix(" please").unwrap_or(words);
    matches!(
        words,
        "stop"
            | "stop it"
            | "stop that"
            | "cancel"
            | "cancel it"
            | "cancel that"
            | "never mind"
            | "nevermind"
    )
}

/// How a command that ended with `reply` finished. A line that only repeats what the reports have
/// said is dropped, another short one passes as a note, and the rest stays up on a card.
fn finished(reply: &str, acted: bool) -> Finished {
    let short = !reply.contains('\n') && reply.chars().count() <= SHORT_REPLY;
    if reply.is_empty() || (acted && short) {
        Finished::Acted
    } else if short && !reply.ends_with('?') {
        Finished::Nothing(reply.to_owned())
    } else {
        Finished::Reply(reply.to_owned())
    }
}

/// The transcript as a message to type: without a start that Claude would read as a command, a
/// shell line or an option.
fn message(text: &str) -> String {
    let text = one_line(text);
    text.trim_start_matches(['/', '!', '#', '-', ' '])
        .to_owned()
}

/// The end of the transcript at `path`.
fn tail(path: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(TAIL)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        Ok(tail)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// Whether the user interrupted Claude in the transcript while it answered `prompt`. The entry for
/// an interrupt can be written late, after the next prompt has gone in, so its place says nothing.
fn interrupted((path, prompt): &(PathBuf, String)) -> bool {
    // As its own message, which a tool result quoting the words is not.
    tail(path).lines().any(|line| {
        line.contains(INTERRUPTED)
            && serde_json::from_str::<Value>(line).is_ok_and(|entry| {
                let content = &entry["message"]["content"];
                entry["promptId"] == **prompt
                    && content
                        .as_str()
                        .or_else(|| content[0]["text"].as_str())
                        .is_some_and(|text| text.starts_with(INTERRUPTED))
            })
    })
}

/// Whether the transcript in `log` says that the queued message `text` went into the turn under
/// way. One that waits for the next turn is noted as `dequeue` instead, without its text.
fn joined(log: &str, text: &str) -> bool {
    log.lines()
        .filter(|line| line.contains("queue-operation"))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|entry| entry["operation"] == "remove" && entry["content"] == *text)
}

/// Whether the transcript at `path` says that the queued message `text` went into the turn that
/// began with `prompt`. Its queue note is looked for from the prompt on, however long the turn
/// ran: a turn of many tool calls can leave it megabytes before the transcript's end.
fn joined_turn(path: &Path, prompt: &str, text: &str) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut in_turn = prompt.is_empty();
    let mut started = in_turn;
    let mut anywhere = false;
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if line.contains("queue-operation") {
            if joined(&line, text) {
                if in_turn {
                    return true;
                }
                anywhere = true;
            }
        } else if !in_turn
            && !prompt.is_empty()
            && line.contains(prompt)
            && serde_json::from_str::<Value>(&line).is_ok_and(|entry| {
                entry["type"] == "user" && entry["promptId"].as_str() == Some(prompt)
            })
        {
            in_turn = true;
            started = true;
        }
    }
    // A transcript that never shows the prompt line still counts what it notes anywhere.
    !started && anywhere
}

/// Claude's id for the turn that began with the message `text`, in the transcript at `path`.
fn prompt_of(path: &Path, text: &str) -> Option<String> {
    tail(path).lines().rev().find_map(|line| {
        let entry = serde_json::from_str::<Value>(line).ok()?;
        let content = &entry["message"]["content"];
        let said = content.as_str().or_else(|| content[0]["text"].as_str())?;
        (entry["type"] == "user" && said == text)
            .then(|| entry["promptId"].as_str().map(str::to_owned))?
    })
}

/// Starts the director's thread. Claude itself starts with the first command. `tools` says which
/// optional MCP servers the director's config also serves.
pub fn spawn(config: &Commands, mcp: &Path, tools: Tools, events: Sender<Event>) -> Link {
    let token: Arc<str> = new_token().into();
    let data = crate::config::data_dir();
    // The instructions the last session was given, in case a notice wakes a fresh director
    // before any command has been routed in this run of Earshot.
    let prompt = std::fs::read_to_string(data.join("director-prompt.md"))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    let pane = Tmux {
        config: config.clone(),
        data,
        mcp: mcp.to_owned(),
        tools,
        token: token.clone(),
        pane: None,
    };
    run(pane, events, token, prompt, config.watch_sessions)
}

fn run(
    pane: impl Pane + Send + 'static,
    events: Sender<Event>,
    token: Arc<str>,
    prompt: Option<String>,
    watch: bool,
) -> Link {
    let (tx, rx) = channel();
    let current = Arc::new(AtomicU64::new(0));
    let link = Link {
        tx,
        current: current.clone(),
        token,
    };
    std::thread::Builder::new()
        .name("earshot-director".into())
        .spawn(move || {
            let mut director = Director {
                pane,
                events,
                current,
                run: None,
                queue: VecDeque::new(),
                used: None,
                force_now: false,
                prompt,
                notes: VecDeque::new(),
                notes_looked: Instant::now(),
                notes_blocked: None,
                watch,
            };
            loop {
                // Nothing to look after between commands: sleep until a message comes, unless
                // notices wait for the director to be free.
                let message = if director.run.is_some() || !director.notes.is_empty() {
                    rx.recv_timeout(POLL)
                } else {
                    rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                match message {
                    Ok(message) => director.on(message, Instant::now()),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                director.tick(Instant::now());
            }
        })
        .expect("a thread");
    link
}

fn new_token() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}-{}", std::process::id(), now.as_nanos())
}

/// The director's pane in the tmux session that also holds the Claude sessions it starts.
struct Tmux {
    config: Commands,
    data: PathBuf,
    mcp: PathBuf,
    /// Which optional MCP servers are part of the director's session.
    tools: Tools,
    token: Arc<str>,
    pane: Option<String>,
}

impl Tmux {
    /// An empty folder of its own: no project's files or instructions are read into it.
    fn folder(&self) -> PathBuf {
        self.data.join("director")
    }

    /// The program and its arguments for a fresh session.
    fn command_line(&self) -> Result<Vec<String>, String> {
        let Some((program, configured)) = self.config.director().split_first() else {
            return Err("no command is configured".into());
        };
        let program = resolve_program(program)?;
        let mut line = vec![program.display().to_string()];
        line.extend(director_args(
            configured,
            &self.mcp,
            &self.data.join("director-prompt.md"),
            &self.data.join("director-settings.json"),
            self.tools,
        ));
        Ok(line)
    }

    fn try_start(&mut self, prompt: &str) -> Result<(), String> {
        let folder = self.folder();
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        // Files, because tmux takes no command longer than 16 KB.
        std::fs::write(self.data.join("director-prompt.md"), prompt).map_err(|e| e.to_string())?;
        std::fs::write(
            self.data.join("director-settings.json"),
            hook_settings(&exe).to_string(),
        )
        .map_err(|e| e.to_string())?;
        let line = self.command_line()?;
        let tmux = resolve_program("tmux")?;
        let session = tmux_session_name(&self.config.tmux_session);
        let place = if let Some(pane) = find(&tmux) {
            vec!["respawn-pane".into(), "-k".into(), "-t".into(), pane]
        } else if tmux_session_exists(&tmux, &session) {
            // Out of sight until the user goes there.
            ["new-window", "-d", "-n", "director", "-t"]
                .map(String::from)
                .into_iter()
                .chain([format!("={session}:")])
                .collect()
        } else {
            ["new-session", "-d", "-n", "director", "-s"]
                .map(String::from)
                .into_iter()
                .chain([session])
                .collect::<Vec<String>>()
        };
        let mut command = Process::new(&tmux);
        command.env("PATH", augmented_path()).args(&place);
        if place[0] != "respawn-pane" {
            command.args(["-P", "-F", "#{pane_id}"]);
        }
        command
            .arg("-c")
            .arg(&folder)
            .arg("-e")
            .arg(tmux_path_env())
            // Not with tmux's -e, which a new session passes on to every later pane.
            .args(["--", "/usr/bin/env"])
            .arg(format!("{TOKEN}={}", self.token))
            .args(&line);
        let said = output(command).ok_or("tmux did not open its window")?;
        let pane = match place[0].as_str() {
            "respawn-pane" => place[3].clone(),
            _ => said.trim().to_owned(),
        };
        let mut mark = Process::new(&tmux);
        mark.args(["set-option", "-p", "-t", &pane, MARK, "1"]);
        let _ = output(mark);
        self.pane = Some(pane);
        Ok(())
    }

    /// Runs one tmux command on the director's pane.
    fn tell(&self, arguments: &[&str]) -> Option<String> {
        let pane = self.pane.as_deref()?;
        let mut command = Process::new(resolve_program("tmux").ok()?);
        command.args(&arguments[..1]).args(["-t", pane]);
        command.args(&arguments[1..]);
        output(command)
    }

    fn keys(&self, keys: &str) {
        if let (Some(pane), Ok(tmux)) = (self.pane.as_deref(), resolve_program("tmux")) {
            let mut command = Process::new(tmux);
            command.args(["send-keys", "-t", pane, keys]);
            let _ = output(command);
        }
    }
}

impl Pane for Tmux {
    fn start(&mut self, prompt: &str) -> Result<(), String> {
        self.pane = None;
        self.try_start(prompt)
            .map_err(|why| format!("could not start the director: {why}"))
    }

    fn send(&mut self, text: &str) -> Result<(), String> {
        let pane = self
            .pane
            .as_deref()
            .ok_or("the director's window is gone")?;
        type_into(&resolve_program("tmux")?, pane, text)
    }

    fn interrupt(&mut self, queued: usize) {
        if queued > 0 {
            // Brings the queued messages back into the input line, to be cleared there.
            self.keys("Up");
            for _ in 0..=queued * 2 {
                std::thread::sleep(Duration::from_millis(100));
                self.keys("C-u");
            }
        }
        self.keys("Escape");
        // Esc and a key right after it would read as one key.
        std::thread::sleep(Duration::from_millis(300));
    }

    fn send_now(&mut self) {
        if let (Some(pane), Ok(tmux)) = (self.pane.as_deref(), resolve_program("tmux")) {
            send_now(&tmux, pane);
        }
    }

    fn stop(&mut self) {
        let _ = self.tell(&["kill-pane"]);
        self.pane = None;
    }

    fn alive(&mut self) -> bool {
        self.tell(&["display-message", "-p", "#{pane_dead}"])
            .is_some_and(|said| said.trim() == "0")
    }

    fn screen(&mut self) -> Option<String> {
        self.tell(&["capture-pane", "-p"])
    }

    fn online(&mut self) -> bool {
        online()
    }

    fn answer_trust(&mut self) {
        if let (Some(pane), Ok(tmux)) = (self.pane.as_deref(), resolve_program("tmux")) {
            answer_trust(&tmux, pane, &self.folder());
        }
    }
}

/// Types `text` into the Claude session in `pane` and sends it.
pub fn type_into(tmux: &Path, pane: &str, text: &str) -> Result<(), String> {
    let gone = || "its window is gone".to_owned();
    let tell = |arguments: &[&str]| {
        let mut command = Process::new(tmux);
        command.args(&arguments[..1]).args(["-t", pane]);
        command.args(&arguments[1..]);
        output(command)
    };
    // Reading back through the window would keep the text from its input.
    if tell(&["display-message", "-p", "#{pane_in_mode}"])
        .ok_or_else(gone)?
        .trim()
        != "0"
    {
        let _ = tell(&["send-keys", "-X", "cancel"]);
    }
    // Clears a half-typed line, or the message that an interrupt put back.
    press(tmux, pane, "C-u");
    // A buffer for each pane: the director and its session tools may type at the same time.
    let buffer = format!("earshot-{}", pane.trim_start_matches('%'));
    let mut fill = Process::new(tmux);
    fill.args(["set-buffer", "-b", &buffer, "--", text]);
    output(fill).ok_or_else(gone)?;
    tell(&["paste-buffer", "-d", "-p", "-b", &buffer]).ok_or_else(gone)?;
    // Enter in the same breath would count as part of the paste.
    std::thread::sleep(Duration::from_millis(150));
    press(tmux, pane, "Enter");
    Ok(())
}

/// Presses one key in `pane`.
pub fn press(tmux: &Path, pane: &str, key: &str) {
    let mut command = Process::new(tmux);
    command.args(["send-keys", "-t", pane, key]);
    let _ = output(command);
}

/// Asks Claude in `pane` to send its queued messages now, with its Ctrl+X then Ctrl+S shortcut.
pub fn send_now(tmux: &Path, pane: &str) {
    // A scrollback view would take the keys for itself.
    let mut mode = Process::new(tmux);
    mode.args(["display-message", "-p", "-t", pane, "#{pane_in_mode}"]);
    if output(mode).is_some_and(|said| said.trim() != "0") {
        let mut cancel = Process::new(tmux);
        cancel.args(["send-keys", "-t", pane, "-X", "cancel"]);
        let _ = output(cancel);
    }
    // One key at a time, as with a keyboard: Claude reads the two as one chord.
    press(tmux, pane, SEND_NOW_KEYS[0]);
    std::thread::sleep(Duration::from_millis(50));
    press(tmux, pane, SEND_NOW_KEYS[1]);
}

/// The token count in the line where Claude says it is at work, as in
/// `✻ Hatching… (4s · ↓ 1.2k tokens · thinking)`. Subagents have counts of their own in lines
/// without the ellipsis and bracket.
fn written(screen: &str) -> Option<String> {
    screen.lines().rev().find_map(|line| {
        let (_, status) = line.split_once("… (")?;
        let (before, _) = status.split_once(" tokens")?;
        let count = before.rsplit(' ').next()?;
        let number = count.trim_end_matches(['k', 'm', 'M']);
        (before.contains(['↓', '↑']) && number.parse::<f64>().is_ok()).then(|| count.to_owned())
    })
}

/// A request that failed and that Claude is about to send again.
#[derive(Debug, PartialEq)]
struct Retry {
    /// It never got to the server, as opposed to an error from there.
    unreachable: bool,
    attempt: u32,
}

/// Reads the line where Claude says that it is trying again, as in
/// `✻ Can't reach the API server — check your internet or DNS (ENOTFOUND) · retrying in 3s ·
/// attempt 3/10`. A narrow window wraps it, with the rest indented.
fn retry(screen: &str) -> Option<Retry> {
    let lines: Vec<_> = screen.lines().collect();
    (0..lines.len()).rev().find_map(|first| {
        let start = lines[first].chars().next()?;
        // Not what was typed or answered, which may quote such a line.
        if start.is_alphanumeric() || start.is_whitespace() || "❯⏺".contains(start) {
            return None;
        }
        let rest = lines[first + 1..]
            .iter()
            .take_while(|line| line.starts_with("  ") && !line.trim().is_empty());
        let words = std::iter::once(&lines[first])
            .chain(rest)
            .flat_map(|line| line.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        let (why, when) = words.split_once(" · retrying in ")?;
        let (_, count) = when.split_once("attempt ")?;
        let why = why.to_lowercase();
        Some(Retry {
            unreachable: ["reach", "connect", "internet", "network", "timed out"]
                .iter()
                .any(|sign| why.contains(sign)),
            attempt: count.split_once('/')?.0.parse().ok()?,
        })
    })
}

/// Whether this Mac has a way out to the internet. Nothing is sent: a datagram socket only looks
/// up the route when it is connected.
fn online() -> bool {
    [
        ("0.0.0.0:0", "1.1.1.1:53"),
        ("[::]:0", "[2606:4700:4700::1111]:53"),
    ]
    .iter()
    .any(|(from, to)| {
        std::net::UdpSocket::bind(from).is_ok_and(|socket| socket.connect(to).is_ok())
    })
}

/// The director's pane in any tmux session, also one from an earlier run of Earshot.
fn find(tmux: &Path) -> Option<String> {
    let mut command = Process::new(tmux);
    command.args([
        "list-panes",
        "-a",
        "-F",
        &format!("#{{pane_id}} #{{{MARK}}}"),
    ]);
    marked(&output(command)?)
}

fn marked(panes: &str) -> Option<String> {
    panes
        .lines()
        .find_map(|line| line.strip_suffix(" 1"))
        .map(str::to_owned)
}

/// Whether the window that `session` shows now is the director's.
pub fn in_front(tmux: &Path, session: &str) -> bool {
    let mut command = Process::new(tmux);
    command
        .args(["list-panes", "-t", &format!("={session}:")])
        .args(["-F", &format!("#{{pane_id}} #{{{MARK}}}")]);
    output(command).is_some_and(|panes| marked(&panes).is_some())
}

/// Brings the director's window up in a terminal, or says why not.
pub fn show() -> Result<(), String> {
    let tmux = resolve_program("tmux")?;
    let pane = find(&tmux).ok_or("The director starts with your first voice command")?;
    let ask = |arguments: &[&str]| {
        let mut command = Process::new(&tmux);
        command.args(&arguments[..1]).args(["-t", &pane]);
        command.args(&arguments[1..]);
        output(command)
    };
    let failure = "could not open the director's window";
    let session = ask(&["display-message", "-p", "#{session_name}"]).ok_or(failure)?;
    ask(&["select-window"]).ok_or(failure)?;
    let target = format!("={}", session.trim());
    let mut clients = Process::new(&tmux);
    clients.args(["list-clients", "-t", &target]);
    if ghostty_running() && output(clients).is_some_and(|said| !said.trim().is_empty()) {
        let mut open = Process::new("/usr/bin/open");
        open.args(["-a", "Ghostty"]);
        return output(open).map(drop).ok_or_else(|| failure.into());
    }
    let attach = ["attach".to_owned(), "-t".to_owned(), target];
    launch_ghostty(&tmux, &attach, None, failure)
}

/// Runs a quick command and returns what it said, or `None` if it failed or hung.
pub fn output(mut command: Process) -> Option<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    match wait_quiet(child, LAUNCH_TIMEOUT * 2) {
        Ok(true) => {
            let mut said = String::new();
            stdout.read_to_string(&mut said).ok()?;
            Some(said)
        }
        _ => None,
    }
}

/// Answers Claude's question whether to trust `folder`, if `pane` is asking about exactly that
/// folder. Returns whether it did. The answer it rests on is "No, exit", so it is moved first.
pub fn answer_trust(tmux: &Path, pane: &str, folder: &Path) -> bool {
    let screen = || {
        let mut command = Process::new(tmux);
        command.args(["capture-pane", "-p", "-J", "-t", pane]);
        output(command).unwrap_or_default()
    };
    let press = |key: &str| press(tmux, pane, key);
    for _ in 0..3 {
        match trust_step(&screen(), folder) {
            None => return false,
            Some("Enter") => {
                press("Enter");
                return true;
            }
            Some(key) => press(key),
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    false
}

/// The key that answers the trust question on `screen` with yes, or `None` when it is not asked
/// about `folder`.
fn trust_step(screen: &str, folder: &Path) -> Option<&'static str> {
    let asks = screen.contains("trust this folder") || screen.contains("Trust this folder");
    let folder = folder.to_string_lossy();
    if !asks || !screen.lines().any(|line| line.trim() == folder) {
        return None;
    }
    let chosen = screen.lines().find(|line| line.trim().starts_with('❯'))?;
    Some(if chosen.contains("Yes") {
        "Enter"
    } else {
        "Down"
    })
}

/// A hook that runs `earshot hook` and is not waited for long.
pub fn hook_command(exe: &Path) -> Value {
    hook_for(exe, 5)
}

/// The hook that asks the user for a permission on the capsule, and waits for the answer.
pub fn permission_hook(exe: &Path) -> Value {
    hook_for(exe, 60 * 60)
}

fn hook_for(exe: &Path, seconds: u64) -> Value {
    let command = format!("{} hook", shell_quote(&exe.to_string_lossy()));
    json!([{ "hooks": [{ "type": "command", "command": command, "timeout": seconds }] }])
}

/// The hooks that tell Earshot what the session is doing.
fn hook_settings(exe: &Path) -> Value {
    let hook = hook_command(exe);
    json!({
        // Earshot keeps the director's memory.
        "autoMemoryEnabled": false,
        // What finishes after the director has answered would have nobody to tell.
        "env": { "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1" },
        "hooks": {
            "PermissionRequest": permission_hook(exe),
            "UserPromptSubmit": hook,
            "PreToolUse": hook,
            "PostToolUse": hook,
            "PostToolUseFailure": hook,
            "Stop": hook,
            "StopFailure": hook
        }
    })
}

/// Earshot's own tools, which the director may call without asking.
pub const TOOLS: [&str; 14] = [
    "ask_user",
    "report_status",
    "remember",
    "forget",
    "open_app",
    "open_url",
    "full_screen",
    "open_tmux_session",
    "search_ai_mode",
    "run_raycast_script",
    "start_claude_session",
    "list_sessions",
    "read_session",
    "message_session",
];

/// Claude's own way to ask, which would wait in a window that may be out of sight. `ask_user`
/// asks on the capsule instead.
pub const ASKS_IN_WINDOW: &str = "AskUserQuestion";

/// Which optional MCP servers the director's config has. Each is allowed and described to the
/// director only when its server entry was written, which happens only when it is installed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tools {
    /// Pageboy's browser tools, which drive Chrome and read pages.
    pub chrome: bool,
    /// cue's computer-use tools, which read and drive the front window of any app.
    pub cue: bool,
}

/// The pattern that allows every tool of the Pageboy server, which drives Chrome and reads pages.
pub const CHROME_TOOLS: &str = "mcp__pageboy__*";

/// The pattern that allows every tool of the cue server, which drives the front window of any app.
pub const CUE_TOOLS: &str = "mcp__cue__*";

/// The arguments that say how freely Claude acts. With one of them in the configured command, the
/// director does not add its own.
const FREEDOM: [&str; 2] = ["--dangerously-skip-permissions", "--permission-mode"];

/// The arguments for a fresh director: a full Claude session, with the user's own settings and MCP
/// servers, that also has Earshot's tools and the optional servers in `tools`.
fn director_args(
    configured: &[String],
    mcp: &Path,
    prompt: &Path,
    settings: &Path,
    tools: Tools,
) -> Vec<String> {
    let mut allowed_tools: Vec<String> = TOOLS.map(|tool| format!("mcp__earshot__{tool}")).into();
    if tools.chrome {
        allowed_tools.push(CHROME_TOOLS.into());
    }
    if tools.cue {
        allowed_tools.push(CUE_TOOLS.into());
    }
    let allowed = allowed_tools.join(",");
    let mut args = configured.to_vec();
    let chosen = |arg: &String| FREEDOM.contains(&arg.split('=').next().unwrap_or_default());
    if !configured.iter().any(chosen) {
        args.extend(["--permission-mode", "auto"].map(str::to_owned));
    }
    args.extend(
        [
            "--disallowedTools",
            &format!("{ASKS_IN_WINDOW},EnterPlanMode,ExitPlanMode"),
            "--mcp-config",
            &mcp.to_string_lossy(),
            "--allowedTools",
            &allowed,
            "--settings",
            &settings.to_string_lossy(),
            "--append-system-prompt-file",
            &prompt.to_string_lossy(),
        ]
        .map(str::to_owned),
    );
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    #[derive(Default)]
    struct Fake {
        did: Vec<String>,
        /// The instructions each fresh session was started with.
        started: Vec<String>,
        dead: bool,
        screen: String,
        offline: bool,
    }

    impl Pane for Fake {
        fn start(&mut self, prompt: &str) -> Result<(), String> {
            self.dead = false;
            self.did.push("start".into());
            self.started.push(prompt.into());
            Ok(())
        }
        fn send(&mut self, text: &str) -> Result<(), String> {
            self.did.push(format!("send {text}"));
            Ok(())
        }
        fn interrupt(&mut self, queued: usize) {
            self.did.push(format!("interrupt {queued}"));
        }
        fn send_now(&mut self) {
            self.did.push("send now".into());
        }
        fn stop(&mut self) {
            self.did.push("stop".into());
        }
        fn alive(&mut self) -> bool {
            !self.dead
        }
        fn screen(&mut self) -> Option<String> {
            Some(self.screen.clone())
        }
        fn online(&mut self) -> bool {
            !self.offline
        }
        fn answer_trust(&mut self) {
            self.did.push("trust".into());
        }
    }

    fn director() -> (Director<Fake>, Receiver<Event>) {
        let (events, incoming) = channel();
        let director = Director {
            pane: Fake::default(),
            events,
            current: Arc::new(AtomicU64::new(0)),
            run: None,
            queue: VecDeque::new(),
            used: None,
            force_now: false,
            prompt: None,
            notes: VecDeque::new(),
            notes_looked: Instant::now(),
            notes_blocked: None,
            watch: true,
        };
        (director, incoming)
    }

    fn say(d: &mut Director<Fake>, id: u64, text: &str, at: Instant) {
        let request = Request {
            id,
            text: text.into(),
            released: at,
        };
        d.on(Message::Command(request, "be helpful".into()), at);
    }

    fn hook(d: &mut Director<Fake>, event: Value, at: Instant) {
        d.on(Message::Hook(event), at);
    }

    fn ready(d: &mut Director<Fake>, at: Instant) {
        hook(d, json!({ "hook_event_name": READY }), at);
    }

    fn submit() -> Value {
        json!({ "hook_event_name": "UserPromptSubmit" })
    }

    fn stop(reply: &str) -> Value {
        json!({ "hook_event_name": "Stop", "last_assistant_message": reply })
    }

    #[test]
    fn a_session_notice_wakes_the_director_and_its_reply_is_no_command() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "start claude in earshot", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        hook(&mut d, stop("Started earshot-15."), t);
        assert!(matches!(
            incoming.try_iter().last(),
            Some(Event::CommandDone { id: 1, .. })
        ));
        let note = "[Earshot notice, not a spoken command] Session earshot-15 (earshot) finished its turn.";
        let now = t + Duration::from_secs(60);
        d.on(Message::Wake(note.into()), now);
        assert_eq!(
            d.pane.did,
            [
                "start".to_owned(),
                "send start claude in earshot".to_owned(),
                format!("send {note}")
            ]
        );
        assert_eq!(
            d.current.load(Ordering::SeqCst),
            0,
            "no voice command owns it"
        );
        hook(&mut d, submit(), now);
        let reply = "earshot-15 finished: tests pass.\nAll good.";
        hook(&mut d, stop(reply), now + Duration::from_secs(5));
        assert_eq!(
            incoming.try_iter().last(),
            Some(Event::Wake(Ok(Finished::Reply(reply.into()))))
        );
        assert!(d.run.is_none());
    }

    #[test]
    fn a_notice_waits_for_the_command_under_way() {
        let (mut d, incoming, t) = accepted();
        let now = t + Duration::from_secs(1);
        d.on(Message::Wake("note".into()), now);
        assert_eq!(d.pane.did, ["start", "send a"], "nothing typed mid-command");
        let t3 = now + Duration::from_secs(2);
        hook(&mut d, stop("A long answer.\nIn two lines."), t3);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [Event::CommandDone {
                id: 1,
                outcome: Ok(Finished::Reply("A long answer.\nIn two lines.".into()))
            }]
        );
        assert_eq!(d.pane.did, ["start", "send a", "send note"]);
        hook(&mut d, submit(), t3);
        hook(&mut d, stop("earshot-15 finished: fixed."), t3 + LOOK);
        assert_eq!(
            incoming.try_iter().last(),
            Some(Event::Wake(Ok(Finished::Nothing(
                "earshot-15 finished: fixed.".into()
            ))))
        );
    }

    #[test]
    fn a_rested_director_is_started_fresh_for_a_notice() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        hook(&mut d, stop(""), t);
        let later = t + REST;
        let note = "[Earshot notice, not a spoken command] Session earshot-15 (earshot) stopped: overloaded.";
        d.on(Message::Wake(note.into()), later);
        assert_eq!(d.pane.did, ["start", "send a", "start"]);
        assert_eq!(
            d.pane.started.last().map(String::as_str),
            Some("be helpful")
        );
        d.tick(later + LOOK);
        assert_eq!(d.pane.did.last().map(String::as_str), Some("trust"));
        ready(&mut d, later + LOOK);
        assert_eq!(d.pane.did.last().unwrap(), &format!("send {note}"));
    }

    #[test]
    fn notices_while_the_director_asks_something_wait_then_go_in_together() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        d.pane.screen = "Do you want to proceed?\n ❯ 1. Yes\n   2. No".into();
        hook(&mut d, stop(""), t);
        let now = t + Duration::from_secs(1);
        d.on(Message::Wake("note one".into()), now);
        d.on(Message::Wake("note two".into()), now);
        assert_eq!(d.pane.did, ["start", "send a"], "not typed over a question");
        d.tick(now + LOOK);
        assert_eq!(d.pane.did, ["start", "send a"]);
        d.pane.screen.clear();
        d.tick(now + 2 * LOOK);
        assert_eq!(
            d.pane.did.last().map(String::as_str),
            Some("send note one note two")
        );
    }

    #[test]
    fn a_question_that_stays_gets_a_fresh_director_for_the_notice() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        d.pane.screen = "❯ 1. Yes\n  2. No".into();
        hook(&mut d, stop(""), t);
        let now = t + Duration::from_secs(1);
        d.on(Message::Wake("note".into()), now);
        d.tick(now + ACCEPT);
        assert_eq!(d.pane.did, ["start", "send a", "start"]);
        assert_eq!(
            d.pane.started.last().map(String::as_str),
            Some("be helpful")
        );
    }

    #[test]
    fn a_notice_the_session_never_takes_goes_to_a_fresh_one() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        hook(&mut d, stop(""), t);
        let now = t + Duration::from_secs(1);
        d.on(Message::Wake("note".into()), now);
        assert_eq!(d.pane.did, ["start", "send a", "send note"]);
        d.tick(now + ACCEPT);
        assert_eq!(d.pane.did, ["start", "send a", "send note", "start"]);
    }

    #[test]
    fn no_notice_wakes_the_director_when_watching_is_off() {
        let (mut d, incoming) = director();
        d.watch = false;
        d.prompt = Some("be helpful".into());
        let t = Instant::now();
        d.on(Message::Wake("note".into()), t);
        d.tick(t + LOOK);
        assert!(d.pane.did.is_empty());
        assert!(d.notes.is_empty());
        assert_eq!(incoming.try_iter().count(), 0);
    }

    #[test]
    fn a_notice_with_no_instructions_for_a_fresh_director_is_dropped() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        d.on(Message::Wake("note".into()), t);
        assert!(d.pane.did.is_empty());
        assert!(d.notes.is_empty());
        assert_eq!(incoming.try_iter().count(), 0);
    }

    #[test]
    fn commands_go_to_one_session_until_it_has_rested() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "open safari", t);
        ready(&mut d, t);
        assert_eq!(d.current.load(Ordering::SeqCst), 1);
        hook(&mut d, submit(), t);
        hook(&mut d, stop("Which site?"), t);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [Event::CommandDone {
                id: 1,
                outcome: Ok(Finished::Reply("Which site?".into()))
            }]
        );
        assert_eq!(d.current.load(Ordering::SeqCst), 0);
        let t = t + REST - Duration::from_secs(1);
        say(&mut d, 2, "flock", t);
        hook(&mut d, submit(), t);
        hook(&mut d, stop(""), t);
        say(&mut d, 3, "hello", t + REST);
        assert_eq!(
            d.pane.did,
            ["start", "send open safari", "send flock", "start"]
        );
    }

    #[test]
    fn what_the_user_types_there_keeps_the_session_and_shows_nothing() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        hook(&mut d, stop(""), t);
        let _ = incoming.try_iter().count();
        let typed = t + REST / 2;
        hook(&mut d, submit(), typed);
        hook(&mut d, stop("A long answer.\nIn two lines."), typed);
        assert_eq!(incoming.try_iter().count(), 0);
        say(&mut d, 2, "b", typed + REST / 2);
        assert_eq!(d.pane.did, ["start", "send a", "send b"]);
    }

    #[test]
    fn progress_and_the_end_belong_to_the_accepted_command() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        // The end of what came before.
        hook(&mut d, stop("old"), t);
        assert_eq!(incoming.try_iter().count(), 0);
        hook(&mut d, submit(), t);
        let tool = |name: &str| {
            json!({ "hook_event_name": "PreToolUse", "tool_name": name,
                    "tool_input": { "app": "Safari" } })
        };
        hook(&mut d, tool("mcp__earshot__open_app"), t);
        d.on(Message::Acted, t);
        hook(&mut d, tool("mcp__earshot__report_status"), t);
        hook(&mut d, stop("Safari is open."), t);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [
                Event::Progress {
                    id: 1,
                    text: "Opening Safari…".into()
                },
                Event::Activity {
                    id: 1,
                    activity: Activity::Began(
                        feed::step("", "mcp__earshot__open_app", &json!({ "app": "Safari" }))
                            .unwrap()
                    ),
                },
                Event::CommandDone {
                    id: 1,
                    outcome: Ok(Finished::Acted)
                }
            ]
        );
    }

    #[test]
    fn tool_calls_are_told_as_they_begin_and_end() {
        let (mut d, incoming, t) = accepted();
        let call = |event: &str, id: &str| {
            json!({ "hook_event_name": event, "tool_name": "Bash", "tool_use_id": id,
                "tool_input": { "command": "git status" } })
        };
        hook(&mut d, call("PreToolUse", "a"), t);
        hook(&mut d, call("PreToolUse", "b"), t);
        hook(&mut d, call("PostToolUseFailure", "b"), t);
        hook(&mut d, call("PostToolUse", "a"), t);
        let told: Vec<_> = incoming
            .try_iter()
            .filter_map(|event| match event {
                Event::Activity { id: 1, activity } => Some(activity),
                _ => None,
            })
            .map(|activity| match activity {
                Activity::Began(step) => format!("{} {} {}", step.id, step.name, step.target),
                Activity::Ended { id, ok } => format!("{id} {ok}"),
            })
            .collect();
        assert_eq!(
            told,
            [
                "a Bash git status",
                "b Bash git status",
                "b false",
                "a true"
            ]
        );
    }

    #[test]
    fn a_fresh_session_gets_its_command_once_it_has_its_tools() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        d.tick(t + LOOK);
        assert_eq!(d.pane.did, ["start", "trust"]);
        ready(&mut d, t + LOOK);
        ready(&mut d, t + LOOK);
        d.tick(t + 2 * LOOK);
        assert_eq!(d.pane.did, ["start", "trust", "send a"]);
    }

    /// The end of command `id`.
    fn done(id: u64, outcome: Finished) -> Event {
        Event::CommandDone {
            id,
            outcome: Ok(outcome),
        }
    }

    #[test]
    fn a_command_during_another_is_typed_at_once_and_claude_queues_it() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        // The session is still starting: it would lose what is typed.
        say(&mut d, 2, "b", t);
        ready(&mut d, t);
        assert_eq!(d.pane.did, ["start", "send a"]);
        hook(&mut d, submit(), t);
        say(&mut d, 3, "c", t);
        assert_eq!(d.pane.did[2..], ["send b", "send c"]);
        assert_eq!(incoming.try_iter().count(), 0);
        // Without a word of them in the transcript, they are the next turn, both of them.
        hook(&mut d, stop("One."), t);
        assert_eq!(d.current.load(Ordering::SeqCst), 2);
        hook(&mut d, stop("Two."), t);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [
                done(1, Finished::Nothing("One.".into())),
                done(3, Finished::Acted),
                done(2, Finished::Nothing("Two.".into())),
            ]
        );
        assert!(d.run.is_none() && d.queue.is_empty());
    }

    #[test]
    fn clicking_the_queued_dot_sends_the_queued_message_now() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        say(&mut d, 2, "b", t);
        assert_eq!(d.pane.did, ["start", "send a", "send b"]);
        d.on(Message::SendNow, t);
        assert_eq!(d.pane.did.last().map(String::as_str), Some("send now"));
        // The click is not a command of its own.
        assert_eq!(incoming.try_iter().count(), 0);
        assert_eq!(d.queue.len(), 1);
    }

    #[test]
    fn a_click_before_the_queued_message_is_typed_sends_it_once_typed() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        say(&mut d, 2, "b", t);
        d.on(Message::SendNow, t);
        assert_eq!(d.pane.did, ["start"]);
        ready(&mut d, t);
        assert_eq!(d.pane.did, ["start", "send a"]);
        hook(&mut d, submit(), t);
        assert_eq!(d.pane.did, ["start", "send a", "send b", "send now"]);
    }

    #[test]
    fn a_click_with_nothing_queued_does_nothing() {
        let (mut d, _incoming) = director();
        let t = Instant::now();
        d.on(Message::SendNow, t);
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        d.on(Message::SendNow, t);
        assert_eq!(d.pane.did, ["start", "send a"]);
    }

    #[test]
    fn claude_sends_queued_messages_now_with_ctrl_x_ctrl_s() {
        assert_eq!(SEND_NOW_KEYS, ["C-x", "C-s"]);
    }

    #[test]
    fn a_queued_command_that_joined_the_turn_ends_with_it() {
        let path = std::env::temp_dir().join(format!("earshot-queue-{}", std::process::id()));
        let note = |operation: &str, content: Option<&str>| {
            json!({ "type": "queue-operation", "operation": operation, "content": content })
                .to_string()
                + "\n"
        };
        let log =
            note("enqueue", Some("b")) + &note("remove", Some("b")) + &note("enqueue", Some("c"));
        let prompt = json!({ "type": "user", "promptId": "p1", "message": { "content": "a" } });
        let user = json!({ "type": "user", "promptId": "p2", "message": { "content": "c" } });
        std::fs::write(&path, format!("{prompt}\n{log}{user}\n")).unwrap();
        assert!(joined(&log, "b") && !joined(&log, "c"));
        assert_eq!(prompt_of(&path, "c").as_deref(), Some("p2"));
        assert_eq!(prompt_of(&path, "b"), None);

        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        let mut accepted = submit();
        accepted["transcript_path"] = json!(path);
        accepted["prompt_id"] = json!("p1");
        hook(&mut d, accepted, t);
        say(&mut d, 2, "b", t);
        say(&mut d, 3, "c", t);
        hook(&mut d, stop("Both."), t);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [
                done(2, Finished::Acted),
                done(1, Finished::Nothing("Both.".into()))
            ]
        );
        // The other one is under way now, under an id of its own.
        d.tick(t + LOOK);
        let run = d.run.as_ref().unwrap();
        assert_eq!((run.id, &*run.transcript.as_ref().unwrap().1), (3, "p2"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_queue_note_from_an_earlier_turn_does_not_count_as_joined() {
        let path = std::env::temp_dir().join(format!("earshot-turns-{}", std::process::id()));
        let line = |value: Value| value.to_string() + "\n";
        let user = |prompt: &str, text: &str| {
            line(json!({ "type": "user", "promptId": prompt, "message": { "content": text } }))
        };
        let note = |operation: &str, text: &str| {
            line(json!({ "type": "queue-operation", "operation": operation, "content": text }))
        };
        let log = user("p1", "a")
            + &note("enqueue", "b")
            + &note("remove", "b")
            + &user("p2", "a")
            + &note("enqueue", "b");
        std::fs::write(&path, log).unwrap();
        assert!(joined_turn(&path, "p1", "b"));
        assert!(!joined_turn(&path, "p2", "b"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_queued_command_that_joined_a_long_turn_ends_with_it() {
        let path = std::env::temp_dir().join(format!("earshot-long-turn-{}", std::process::id()));
        let note = |operation: &str, content: Option<&str>| {
            json!({ "type": "queue-operation", "operation": operation, "content": content })
                .to_string()
                + "\n"
        };
        let user = |prompt: &str, content: &str| {
            json!({ "type": "user", "promptId": prompt, "message": { "content": content } })
                .to_string()
                + "\n"
        };
        // The queued command joined at the start of the turn, and the turn then wrote far more
        // than the end of the transcript that is read for a running one.
        let filler = format!("{}\n", "x".repeat(TAIL as usize + 1024));
        let log =
            user("p1", "a") + &note("enqueue", Some("b")) + &note("remove", Some("b")) + &filler;
        std::fs::write(&path, log).unwrap();
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        let mut accepted = submit();
        accepted["transcript_path"] = json!(path);
        accepted["prompt_id"] = json!("p1");
        hook(&mut d, accepted, t);
        say(&mut d, 2, "b", t);
        hook(&mut d, stop("Both."), t);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [
                done(2, Finished::Acted),
                done(1, Finished::Nothing("Both.".into()))
            ]
        );
        assert!(d.run.is_none(), "nothing is left showing as at work");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_queued_command_waits_while_the_window_asks_something() {
        let (mut d, _incoming, t) = accepted();
        d.pane.screen = "Do you want to proceed?\n ❯ 1. Yes\n   2. No".into();
        say(&mut d, 2, "b", t);
        d.tick(t + LOOK);
        assert_eq!(d.pane.did, ["start", "send a"]);
        d.pane.screen = String::new();
        d.tick(t + 2 * LOOK);
        assert_eq!(d.pane.did, ["start", "send a", "send b"]);
    }

    #[test]
    fn one_that_was_never_typed_goes_out_after_the_turn() {
        let (mut d, _incoming, t) = accepted();
        d.pane.screen = "❯ 1. Yes".into();
        say(&mut d, 2, "b", t);
        hook(&mut d, stop(""), t);
        assert_eq!(d.pane.did, ["start", "send a", "send b"]);
        assert!(!d.run.as_ref().unwrap().accepted);
    }

    #[test]
    fn saying_stop_ends_the_command_and_the_queue() {
        let (mut d, incoming, t) = accepted();
        say(&mut d, 2, "b", t);
        say(&mut d, 3, "Stop.", t);
        assert_eq!(d.pane.did, ["start", "send a", "send b", "interrupt 1"]);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [
                done(2, Finished::Acted),
                done(3, Finished::Acted),
                done(1, Finished::Nothing("Stopped".into())),
            ]
        );
        // One that is not accepted yet might still be carried out: its session ends.
        say(&mut d, 4, "d", t);
        say(&mut d, 5, "never mind", t);
        assert_eq!(d.pane.did[4..], ["send d", "stop"]);
        say(&mut d, 6, "e", t);
        assert_eq!(d.pane.did.last().unwrap(), "start");
    }

    #[test]
    fn only_a_bare_stop_stops() {
        for text in ["Stop.", "stop it", "Cancel that, please.", "Never mind!"] {
            assert!(stops(text), "{text}");
        }
        for text in ["stop the music", "cancel my meeting", "", "don't stop"] {
            assert!(!stops(text), "{text}");
        }
    }

    #[test]
    fn a_session_that_does_not_answer_is_replaced_once() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        hook(&mut d, stop(""), t);
        let _ = incoming.try_iter().count();
        say(&mut d, 2, "b", t);
        d.tick(t + ACCEPT);
        assert_eq!(d.pane.did, ["start", "send a", "send b", "start"]);
        d.tick(t + ACCEPT + START);
        assert_eq!(d.pane.did.last().unwrap(), "trust");
        assert!(matches!(
            incoming.try_iter().last(),
            Some(Event::CommandDone {
                id: 2,
                outcome: Err(Problem::Command(_))
            })
        ));
        assert!(d.run.is_none());
    }

    #[test]
    fn a_garbled_answer_is_asked_again_once_and_never_shown() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        let garbled = stop("<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"Read\">");
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        hook(&mut d, garbled.clone(), t);
        assert_eq!(incoming.try_iter().count(), 0);
        hook(&mut d, submit(), t);
        hook(&mut d, garbled.clone(), t);
        assert!(matches!(
            incoming.try_recv(),
            Ok(Event::CommandDone {
                outcome: Err(Problem::Command(_)),
                ..
            })
        ));
        // What has been done is not done twice.
        say(&mut d, 2, "b", t);
        hook(&mut d, submit(), t);
        d.on(Message::Acted, t);
        hook(&mut d, garbled, t);
        assert_eq!(
            d.pane.did,
            ["start", "send a", &format!("send {AGAIN}a"), "send b"]
        );
    }

    #[test]
    fn a_closed_window_ends_its_command() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        d.pane.dead = true;
        d.tick(t + LOOK);
        assert!(matches!(
            incoming.try_recv(),
            Ok(Event::CommandDone {
                id: 1,
                outcome: Err(_)
            })
        ));
        say(&mut d, 2, "b", t + LOOK);
        assert_eq!(d.pane.did, ["start", "send a", "start"]);
    }

    #[test]
    fn an_interrupt_in_the_window_is_read_from_the_transcript() {
        let path = std::env::temp_dir().join(format!("earshot-transcript-{}", std::process::id()));
        let entry = |prompt: &str, text: &str| {
            let message = json!({ "content": [{ "type": "text", "text": text }] });
            json!({ "type": "user", "promptId": prompt, "message": message }).to_string() + "\n"
        };
        let is = |prompt: &str| interrupted(&(path.clone(), prompt.to_owned()));
        // The interrupt of the one before, written after the new prompt.
        let late = entry("b", "hello") + &entry("a", "[Request interrupted by user]");
        let quoted = entry("b", "It says [Request interrupted by user] there");
        std::fs::write(&path, late.clone() + &quoted).unwrap();
        assert!(is("a") && !is("b"));
        let tool = entry("b", "[Request interrupted by user for tool use]");
        std::fs::write(&path, late + &quoted + &tool).unwrap();
        assert!(is("b"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_reply_shows_unless_it_only_repeats_the_report() {
        assert_eq!(finished("", false), Finished::Acted);
        assert_eq!(finished("Opened Safari.", true), Finished::Acted);
        assert_eq!(
            finished("No such project.", false),
            Finished::Nothing("No such project.".into())
        );
        for (reply, acted) in [
            ("What site?", false),
            ("One.\nTwo.", true),
            (&*"long ".repeat(40), true),
        ] {
            assert_eq!(finished(reply, acted), Finished::Reply(reply.into()));
        }
    }

    #[test]
    fn a_spoken_command_is_never_a_slash_command_or_an_option() {
        assert_eq!(message(" /clear  it\nnow "), "clear it now");
        assert_eq!(message("--help"), "help");
        assert_eq!(message("open and/or close"), "open and/or close");
    }

    #[test]
    fn only_the_question_about_this_folder_is_answered() {
        let folder = Path::new("/Users/x/dev/repo");
        let screen = |path: &str, no: &str, yes: &str| {
            format!(
                " Accessing workspace:\n {path}\n {no} No, exit\n {yes} Yes, I trust this folder\n"
            )
        };
        let asked = screen("/Users/x/dev/repo", "❯", " ");
        assert_eq!(trust_step(&asked, folder), Some("Down"));
        let moved = screen("/Users/x/dev/repo", " ", "❯");
        assert_eq!(trust_step(&moved, folder), Some("Enter"));
        assert_eq!(trust_step(&screen("/Users/x/dev", " ", "❯"), folder), None);
        assert_eq!(trust_step("❯ Yes, delete /Users/x/dev/repo", folder), None);
    }

    #[test]
    fn the_director_is_a_full_session_with_earshots_tools_and_pageboy_when_installed() {
        let path = Path::new;
        let args = director_args(
            &["--model".into(), "glm-5.4".into()],
            path("/d/mcp.json"),
            path("/d/prompt.md"),
            path("/d/settings.json"),
            Tools::default(),
        );
        let after = |flag: &str| &args[args.iter().position(|a| a == flag).unwrap() + 1];
        assert_eq!(args[..2], ["--model", "glm-5.4"]);
        assert_eq!(after("--permission-mode"), "auto");
        assert!(after("--disallowedTools").contains("AskUserQuestion"));
        assert_eq!(after("--mcp-config"), "/d/mcp.json");
        assert_eq!(after("--append-system-prompt-file"), "/d/prompt.md");
        assert_eq!(after("--settings"), "/d/settings.json");
        for limit in ["--tools", "--strict-mcp-config"] {
            assert!(!args.contains(&limit.to_owned()), "{limit}");
        }
        for tool in TOOLS {
            assert!(after("--allowedTools").contains(&format!("mcp__earshot__{tool}")));
        }
        assert!(!after("--allowedTools").contains("mcp__pageboy__"));
        assert!(!after("--allowedTools").contains("mcp__cue__"));
        let args = director_args(
            &[],
            path("/d/mcp.json"),
            path("/d/prompt.md"),
            path("/d/settings.json"),
            Tools {
                chrome: true,
                cue: false,
            },
        );
        let allowed = &args[args.iter().position(|a| a == "--allowedTools").unwrap() + 1];
        assert!(allowed.split(',').any(|tool| tool == CHROME_TOOLS));
        assert!(!allowed.contains("mcp__cue__"));
        let args = director_args(
            &[],
            path("/d/mcp.json"),
            path("/d/prompt.md"),
            path("/d/settings.json"),
            Tools {
                chrome: false,
                cue: true,
            },
        );
        let allowed = &args[args.iter().position(|a| a == "--allowedTools").unwrap() + 1];
        assert!(allowed.split(',').any(|tool| tool == CUE_TOOLS));
        assert!(!allowed.contains("mcp__pageboy__"));
    }

    #[test]
    fn the_configured_command_may_choose_how_freely_the_director_acts() {
        let args = |configured: &str| {
            let path = Path::new("/d/x");
            director_args(&[configured.into()], path, path, path, Tools::default())
        };
        for configured in ["--dangerously-skip-permissions", "--permission-mode=plan"] {
            let args = args(configured);
            assert_eq!(args[0], configured);
            assert!(!args.contains(&"auto".to_owned()));
        }
        assert!(args("--verbose").contains(&"auto".to_owned()));
    }

    #[test]
    fn the_hooks_run_this_program() {
        let settings = hook_settings(Path::new("/Apps/It's/earshot"));
        for event in [
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "Stop",
            "StopFailure",
        ] {
            assert_eq!(
                settings["hooks"][event][0]["hooks"][0]["command"],
                "'/Apps/It'\\''s/earshot' hook"
            );
        }
    }

    #[test]
    fn the_token_count_is_read_from_the_line_at_work() {
        let screen = "⏺ Explore(Count files)\n  ⎿  Done (6 tool uses · 16.4k tokens · 17s)\n\
                      ✻ Hatching… (31s · ↓ 4.6k tokens · thought for 3s)\n\
                      ❯ \n  ◯ Explore  Count files in /etc    17s · ↓ 16.0k tokens";
        assert_eq!(written(screen).as_deref(), Some("4.6k"));
        assert_eq!(
            written("✢ Hatching… (1s · ↓ 139 tokens · thinking)").as_deref(),
            Some("139")
        );
        for idle in ["✽ Hatching… (0s)", "⎿  Done (2 tool uses · 9k tokens)", ""] {
            assert_eq!(written(idle), None, "{idle}");
        }
    }

    #[test]
    fn a_new_token_count_is_passed_on_once() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        d.pane.screen = "✢ Hatching… (1s · ↓ 139 tokens · thinking)".into();
        d.tick(t + LOOK);
        assert_eq!(incoming.try_iter().count(), 0, "not accepted yet");
        hook(&mut d, submit(), t);
        d.tick(t + 2 * LOOK);
        d.tick(t + 3 * LOOK);
        d.pane.screen = String::new();
        d.tick(t + 4 * LOOK);
        d.pane.screen = "✢ Hatching… (9s · ↓ 1.2k tokens)".into();
        d.tick(t + 5 * LOOK);
        let tokens = |tokens: &str| Event::Tokens {
            id: 1,
            tokens: tokens.into(),
        };
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [tokens("139"), tokens("1.2k")]
        );
    }

    fn retrying(why: &str, attempt: u32) -> String {
        format!("❯ say hi\n\n✻ {why} · retrying in 3s · attempt {attempt}/10\n\n────\n❯ \n")
    }

    const UNREACHABLE: &str = "Can't reach the API server — check your internet or DNS (ENOTFOUND)";

    #[test]
    fn a_retry_is_read_from_the_window_also_when_it_wraps() {
        let read = |screen: &str| retry(screen).map(|retry| (retry.unreachable, retry.attempt));
        assert_eq!(read(&retrying(UNREACHABLE, 3)), Some((true, 3)));
        let refused = "Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED)";
        assert_eq!(read(&retrying(refused, 10)), Some((true, 10)));
        assert_eq!(read(&retrying("API error", 2)), Some((false, 2)));
        let wrapped = format!("✻ {UNREACHABLE} · retrying\n  in 1s · attempt 2/10\n────\n❯ \n");
        assert_eq!(read(&wrapped), Some((true, 2)));
        for other in [
            "✻ Hatching… (31s · ↓ 4.6k tokens)",
            "⏺ It said: no connection · retrying in 3s · attempt 3/10",
            "❯ no connection · retrying in 3s · attempt 3/10",
            "",
        ] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    /// A director whose first command Claude has accepted.
    fn accepted() -> (Director<Fake>, Receiver<Event>, Instant) {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        (d, incoming, t)
    }

    fn progress(text: &str) -> Event {
        Event::Progress {
            id: 1,
            text: text.into(),
        }
    }

    fn failure(incoming: &Receiver<Event>) -> Option<String> {
        match incoming.try_iter().last()? {
            Event::CommandDone {
                outcome: Err(Problem::Command(why)),
                ..
            } => Some(why),
            _ => None,
        }
    }

    #[test]
    fn a_command_that_cannot_reach_the_server_says_so_and_ends() {
        let (mut d, incoming, t) = accepted();
        d.pane.screen = retrying(UNREACHABLE, 1);
        d.tick(t + LOOK);
        assert_eq!(incoming.try_iter().count(), 0, "a blip");
        d.pane.screen = retrying(UNREACHABLE, 2);
        d.tick(t + 2 * LOOK);
        d.pane.screen = retrying(UNREACHABLE, 4);
        d.tick(t + 3 * LOOK);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [progress("No connection, trying again…")]
        );
        d.pane.screen = retrying(UNREACHABLE, RETRY_LAST);
        d.tick(t + 4 * LOOK);
        assert!(failure(&incoming).unwrap().contains("server"));
        assert!(d.run.is_none());
        // Claude stops trying, and its session takes the next command.
        assert_eq!(d.pane.did, ["start", "send a", "interrupt 0"]);
        d.pane.screen = String::new();
        say(&mut d, 2, "b", t + 5 * LOOK);
        assert_eq!(d.pane.did.last().unwrap(), "send b");
    }

    #[test]
    fn without_a_network_a_command_ends_sooner() {
        let (mut d, incoming, t) = accepted();
        d.pane.offline = true;
        d.pane.screen = retrying(UNREACHABLE, RETRY_OFFLINE);
        d.tick(t + LOOK);
        assert!(failure(&incoming).unwrap().contains("offline"));
    }

    #[test]
    fn a_retry_that_works_or_a_busy_server_does_not_end_the_command() {
        let (mut d, incoming, t) = accepted();
        d.pane.screen = retrying("API error", 9);
        d.tick(t + LOOK);
        d.pane.screen = "✻ Hatching… (31s)".into();
        d.tick(t + 2 * LOOK);
        assert_eq!(
            incoming.try_iter().collect::<Vec<_>>(),
            [
                progress("Claude's server failed, trying again…"),
                progress("Thinking…")
            ]
        );
        assert!(d.run.is_some());
    }

    #[test]
    fn a_request_that_hangs_offline_ends_but_a_tool_at_work_does_not() {
        let (mut d, incoming, t) = accepted();
        d.pane.screen = "✻ Hatching… (31s)".into();
        // Slow, but connected.
        let t = t + 10 * STALL;
        d.tick(t);
        d.pane.offline = true;
        let tool = |name: &str| json!({ "hook_event_name": name, "tool_name": "Bash" });
        hook(&mut d, tool("PreToolUse"), t);
        let t = t + 2 * STALL;
        d.tick(t);
        assert!(d.run.is_some());
        hook(&mut d, tool("PostToolUse"), t);
        d.tick(t + STALL - LOOK);
        assert!(d.run.is_some());
        d.tick(t + STALL);
        assert!(failure(&incoming).unwrap().contains("offline"));
    }

    #[test]
    fn the_marked_pane_is_the_directors() {
        assert_eq!(marked("%1 \n%12 1\n%3 \n"), Some("%12".into()));
        assert_eq!(marked("%1 \n%11 \n"), None);
    }

    #[test]
    fn only_the_running_session_is_the_director() {
        let link = Link::idle("a");
        assert!(link.is("a") && !link.is("b") && !Link::idle("").is(""));
        assert_eq!(link.current(), None);
    }
}
