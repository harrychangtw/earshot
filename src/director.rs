//! The voice-command director: one interactive Claude session in a tmux window of its own. Each
//! command is typed into it, so it remembers the ones before, and the user can open the window,
//! read everything and type there too. It starts afresh once it has been quiet for [`REST`].
//!
//! Claude tells Earshot what it is doing through its hooks, which run `earshot hook` (see `ipc`).

use crate::command::{
    LAUNCH_TIMEOUT, Request, augmented_path, clip, ghostty_running, launch_ghostty, one_line,
    resolve_program, shell_quote, tmux_path_env, tmux_session_exists, tmux_session_name,
    tool_status, wait_quiet,
};
use crate::config::Commands;
use crate::session::{Event, Finished, Problem};
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// A session this long without a command or a typed prompt starts afresh at the next command.
const REST: Duration = Duration::from_secs(30 * 60);
/// How often a running command is checked for a newer recording.
const POLL: Duration = Duration::from_millis(100);
/// How often the pane itself is looked at.
const LOOK: Duration = Duration::from_millis(700);
/// How long a running session may take to accept a command, and a new one to start and accept it.
const ACCEPT: Duration = Duration::from_secs(6);
const START: Duration = Duration::from_secs(45);
/// A reply this short needs no card, unless it asks something.
const SHORT_REPLY: usize = 90;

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
    /// Stops what the session is doing, and leaves it ready for the next message.
    fn interrupt(&mut self);
    /// Ends the session.
    fn stop(&mut self);
    fn alive(&mut self) -> bool;
    /// How many tokens Claude says it has written for the message under way, such as `1.2k`.
    fn tokens(&mut self) -> Option<String>;
    /// Answers what Claude asks about the director's own folder before it starts.
    fn answer_trust(&mut self);
}

/// The command under way.
struct Run {
    id: u64,
    text: String,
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
    /// The transcript, and Claude's id for this command in it.
    transcript: Option<(PathBuf, String)>,
    looked: Instant,
    /// The token count last passed on.
    tokens: Option<String>,
}

struct Director<P> {
    pane: P,
    events: Sender<Event>,
    latest: Arc<AtomicU64>,
    current: Arc<AtomicU64>,
    run: Option<Run>,
    /// When the session was last used; `None` when this run of Earshot has not started one.
    used: Option<Instant>,
}

impl<P: Pane> Director<P> {
    fn on(&mut self, message: Message, now: Instant) {
        match message {
            Message::Command(request, prompt) => self.command(request, prompt, now),
            Message::Hook(event) => self.hook(&event, now),
            Message::Acted => {
                if let Some(run) = self.run.as_mut() {
                    run.acted = true;
                }
            }
        }
    }

    fn command(&mut self, request: Request, prompt: String, now: Instant) {
        self.supersede();
        if self.latest.load(Ordering::SeqCst) != request.id {
            return;
        }
        let run = Run {
            id: request.id,
            text: message(&request.text),
            prompt,
            released: request.released,
            sent: now,
            limit: ACCEPT,
            fresh: false,
            waiting: false,
            accepted: false,
            repeated: false,
            acted: false,
            transcript: None,
            looked: now,
            tokens: None,
        };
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
            }
            // The end of whatever came before this command.
            _ if !run.accepted => {}
            Some("PreToolUse") => {
                let name = field("tool_name").unwrap_or_default();
                let input = event.get("tool_input").unwrap_or(&Value::Null);
                // A report has a place of its own; the pill goes on as it was.
                if !name.ends_with("report_status") {
                    let _ = self.events.send(Event::Progress {
                        id: run.id,
                        text: tool_status(name, input),
                    });
                }
            }
            Some("Stop") => {
                let reply = field("last_assistant_message").unwrap_or_default().trim();
                if !reply.contains(RAW_CALL) {
                    let finished = finished(reply, run.acted);
                    self.finish(Ok(finished));
                } else if !run.acted
                    && !run.repeated
                    && self.pane.send(&format!("{AGAIN}{}", run.text)).is_ok()
                {
                    run.repeated = true;
                    run.accepted = false;
                    run.sent = now;
                } else {
                    let why = "the model's answer came out garbled. Say it again".into();
                    self.finish(Err(Problem::Command(why)));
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

    /// Looks after the command under way between messages.
    fn tick(&mut self, now: Instant) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        if self.latest.load(Ordering::SeqCst) != run.id {
            self.supersede();
            return;
        }
        if now.saturating_duration_since(run.looked) < LOOK {
            return;
        }
        run.looked = now;
        if run.accepted {
            if run.transcript.as_ref().is_some_and(interrupted) {
                // The user stopped it in its window, and has it in front of them.
                self.finish(Ok(Finished::Acted));
            } else if !self.pane.alive() {
                self.fail("the director's window was closed".into());
            } else if let Some(tokens) = self.pane.tokens()
                && run.tokens.as_ref() != Some(&tokens)
            {
                run.tokens = Some(tokens.clone());
                let _ = self.events.send(Event::Tokens { id: run.id, tokens });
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
            self.start(run, now);
        }
    }

    /// Stops the command under way because a newer recording has begun.
    fn supersede(&mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        self.current.store(0, Ordering::SeqCst);
        if run.accepted {
            self.pane.interrupt();
        } else {
            // It may still be starting, and would go on to carry the command out.
            self.pane.stop();
            self.used = None;
        }
        eprintln!(
            "earshot: command stopped, a newer recording started ({} ms after release)",
            run.released.elapsed().as_millis()
        );
    }

    fn fail(&mut self, why: String) {
        self.used = None;
        self.finish(Err(Problem::Command(why)));
    }

    fn finish(&mut self, outcome: Result<Finished, Problem>) {
        let Some(run) = self.run.take() else {
            return;
        };
        self.current.store(0, Ordering::SeqCst);
        eprintln!(
            "earshot: command {} {} ms after release",
            if outcome.is_ok() { "done" } else { "failed" },
            run.released.elapsed().as_millis()
        );
        let _ = self.events.send(Event::CommandDone {
            id: run.id,
            outcome,
        });
    }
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

/// Whether the user interrupted Claude in the transcript while it answered `prompt`. The entry for
/// an interrupt can be written late, after the next prompt has gone in, so its place says nothing.
fn interrupted((path, prompt): &(PathBuf, String)) -> bool {
    let tail = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(TAIL)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        Ok(tail)
    };
    // As its own message, which a tool result quoting the words is not.
    tail().is_ok_and(|tail| {
        String::from_utf8_lossy(&tail).lines().any(|line| {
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
    })
}

/// Starts the director's thread. Claude itself starts with the first command. `chrome` is whether
/// the MCP config also serves Pageboy's browser tools.
pub fn spawn(
    config: &Commands,
    mcp: &Path,
    chrome: bool,
    events: Sender<Event>,
    latest: Arc<AtomicU64>,
) -> Link {
    let token: Arc<str> = new_token().into();
    let pane = Tmux {
        config: config.clone(),
        data: crate::config::data_dir(),
        mcp: mcp.to_owned(),
        chrome,
        token: token.clone(),
        pane: None,
    };
    run(pane, events, latest, token)
}

fn run(
    pane: impl Pane + Send + 'static,
    events: Sender<Event>,
    latest: Arc<AtomicU64>,
    token: Arc<str>,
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
                latest,
                current,
                run: None,
                used: None,
            };
            loop {
                // Nothing to look after between commands: sleep until a message comes.
                let message = if director.run.is_some() {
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
    /// Whether Pageboy's browser tools are part of the director's session.
    chrome: bool,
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
        let Some((program, configured)) = self.config.claude_command.split_first() else {
            return Err("no command is configured".into());
        };
        let program = resolve_program(program)?;
        let mut line = vec![program.display().to_string()];
        line.extend(director_args(
            configured,
            &self.mcp,
            &self.data.join("director-prompt.md"),
            &self.data.join("director-settings.json"),
            self.chrome,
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

    fn interrupt(&mut self) {
        self.keys("Escape");
        // Esc and a key right after it would read as one key.
        std::thread::sleep(Duration::from_millis(300));
    }

    fn stop(&mut self) {
        let _ = self.tell(&["kill-pane"]);
        self.pane = None;
    }

    fn alive(&mut self) -> bool {
        self.tell(&["display-message", "-p", "#{pane_dead}"])
            .is_some_and(|said| said.trim() == "0")
    }

    fn tokens(&mut self) -> Option<String> {
        written(&self.tell(&["capture-pane", "-p"])?)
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

/// The pattern that allows every tool of the Pageboy server, which drives Chrome and reads pages.
pub const CHROME_TOOLS: &str = "mcp__pageboy__*";

/// The arguments for a fresh director: a full Claude session, with the user's own settings and MCP
/// servers, that also has Earshot's tools and, when Pageboy is installed, its Chrome tools.
fn director_args(
    configured: &[String],
    mcp: &Path,
    prompt: &Path,
    settings: &Path,
    chrome: bool,
) -> Vec<String> {
    let mut tools: Vec<String> = TOOLS.map(|tool| format!("mcp__earshot__{tool}")).into();
    if chrome {
        tools.push(CHROME_TOOLS.into());
    }
    let allowed = tools.join(",");
    let mut args = configured.to_vec();
    args.extend(
        [
            "--permission-mode",
            "auto",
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
        dead: bool,
        tokens: Option<String>,
    }

    impl Pane for Fake {
        fn start(&mut self, _: &str) -> Result<(), String> {
            self.dead = false;
            self.did.push("start".into());
            Ok(())
        }
        fn send(&mut self, text: &str) -> Result<(), String> {
            self.did.push(format!("send {text}"));
            Ok(())
        }
        fn interrupt(&mut self) {
            self.did.push("interrupt".into());
        }
        fn stop(&mut self) {
            self.did.push("stop".into());
        }
        fn alive(&mut self) -> bool {
            !self.dead
        }
        fn tokens(&mut self) -> Option<String> {
            self.tokens.clone()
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
            latest: Arc::new(AtomicU64::new(0)),
            current: Arc::new(AtomicU64::new(0)),
            run: None,
            used: None,
        };
        (director, incoming)
    }

    fn say(d: &mut Director<Fake>, id: u64, text: &str, at: Instant) {
        d.latest.store(id, Ordering::SeqCst);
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
                Event::CommandDone {
                    id: 1,
                    outcome: Ok(Finished::Acted)
                }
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

    #[test]
    fn a_newer_recording_interrupts_and_the_session_goes_on() {
        let (mut d, incoming) = director();
        let t = Instant::now();
        say(&mut d, 1, "a", t);
        ready(&mut d, t);
        hook(&mut d, submit(), t);
        d.latest.store(2, Ordering::SeqCst);
        d.tick(t);
        say(&mut d, 2, "b", t);
        assert_eq!(d.pane.did, ["start", "send a", "interrupt", "send b"]);
        // One that is not accepted yet might still be carried out: its session ends.
        say(&mut d, 3, "c", t);
        assert_eq!(d.pane.did[4..], ["stop", "start"]);
        assert_eq!(incoming.try_iter().count(), 0);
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
            false,
        );
        let after = |flag: &str| &args[args.iter().position(|a| a == flag).unwrap() + 1];
        assert_eq!(args[..2], ["--model", "glm-5.4"]);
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
        let args = director_args(
            &[],
            path("/d/mcp.json"),
            path("/d/prompt.md"),
            path("/d/settings.json"),
            true,
        );
        let allowed = &args[args.iter().position(|a| a == "--allowedTools").unwrap() + 1];
        assert!(allowed.split(',').any(|tool| tool == CHROME_TOOLS));
    }

    #[test]
    fn the_hooks_run_this_program() {
        let settings = hook_settings(Path::new("/Apps/It's/earshot"));
        for event in ["UserPromptSubmit", "PreToolUse", "Stop", "StopFailure"] {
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
        d.pane.tokens = Some("139".into());
        d.tick(t + LOOK);
        assert_eq!(incoming.try_iter().count(), 0, "not accepted yet");
        hook(&mut d, submit(), t);
        d.tick(t + 2 * LOOK);
        d.tick(t + 3 * LOOK);
        d.pane.tokens = None;
        d.tick(t + 4 * LOOK);
        d.pane.tokens = Some("1.2k".into());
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
