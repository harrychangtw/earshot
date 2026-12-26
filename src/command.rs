//! The voice-command worker: sends a command transcript to the Roost router, turns its tool
//! calls into actions and runs them, or falls back to pasting the transcript.

use crate::config::{Commands, expand};
use crate::folders::Index;
use crate::insert::insert;
use crate::raycast;
use crate::roost::{self, ToolCall};
use crate::session::{Event, Finished, Problem};
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use serde_json::Value;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

/// Where macOS's own launcher lives.
const OPEN: &str = "/usr/bin/open";
/// How long the last action's status stays up before the usual landing.
const LANDING_PAUSE: Duration = Duration::from_millis(650);
/// Longest piece of spoken text put in one status line.
const STATUS_TEXT: usize = 44;
/// How long scanned project and Raycast indexes are kept before a fresh scan.
const INDEX_TTL: Duration = Duration::from_secs(300);
/// How long the first command waits for an index scan already under way.
const WARM_WAIT: Duration = Duration::from_secs(2);
/// How long a scan may run before another attempt is allowed.
const SCAN_GRACE: Duration = Duration::from_secs(30);
/// How long an app launch may take to hand back control.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);

/// A transcribed command to route and carry out.
pub struct Request {
    pub id: u64,
    pub text: String,
    /// The app in front when the keys were released, for a fallback paste.
    pub target: Option<i32>,
    pub released: Instant,
}

/// One piece of work for the command worker.
pub enum Job {
    /// The command key went down: start scanning the indexes in the background.
    Warm,
    /// Route a command transcript and carry out what it asks for.
    Route(Request),
}

/// One thing a command asks Earshot to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    StartClaude {
        folder: PathBuf,
        name: String,
        prompt: Option<String>,
    },
    Search {
        query: String,
    },
    OpenUrl {
        url: String,
    },
    OpenApp {
        app: String,
    },
    Raycast {
        script: PathBuf,
        title: String,
        arguments: Vec<String>,
    },
}

/// Why the router's calls became no actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlanError {
    /// The named folder is not in the index, or more than one matches.
    NoFolder,
    /// The named Raycast script is not in the index, or more than one matches.
    NoScript,
    /// A call is unknown or its arguments cannot be used.
    BadArguments,
}

/// What the router gave back, before anything is done.
enum Routed {
    Calls(Vec<ToolCall>),
    MissingKey,
    Failed(roost::Error),
}

/// What to do with a transcript after routing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Decision {
    Act(Vec<Action>),
    Paste { note: Option<String> },
}

/// The scanned project and Raycast indexes, kept for a few minutes between commands.
struct Catalog {
    index: Index,
    scripts: raycast::Index,
    scanned: Instant,
}

impl Catalog {
    fn scan(config: &Commands) -> Catalog {
        Catalog {
            index: Index::scan(&config.root_paths(), &config.folders),
            scripts: raycast::Index::scan(&config.raycast_paths()),
            scanned: Instant::now(),
        }
    }

    fn stale(&self) -> bool {
        self.scanned.elapsed() >= INDEX_TTL
    }

    fn empty() -> Catalog {
        Catalog {
            index: Index::default(),
            scripts: raycast::Index::default(),
            scanned: Instant::now(),
        }
    }
}

fn start_scan(config: &Commands, fresh_tx: &Sender<Result<Catalog, ()>>) -> bool {
    let tx = fresh_tx.clone();
    let config = config.clone();
    std::thread::Builder::new()
        .name("earshot-index-refresh".into())
        .spawn(move || {
            let scanned =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Catalog::scan(&config)))
                    .map_err(|_| ());
            let _ = tx.send(scanned);
        })
        .is_ok()
}

/// Starts the command worker. It reads its settings and key for each command.
/// `latest` holds the number of the newest recording the session started; a command stops
/// before doing anything once a newer recording has taken the keyboard. The indexes are warmed
/// in the background when the command key goes down and refreshed once they are old, so a
/// command rarely waits for the scan.
pub fn spawn(config: Commands, events: Sender<Event>, latest: Arc<AtomicU64>) -> Sender<Job> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("earshot-commands".into())
        .spawn(move || {
            let launcher = System::new(&config);
            let (fresh_tx, fresh_rx) = channel();
            let mut catalog: Option<Catalog> = None;
            let mut refreshing: Option<Instant> = None;
            for job in rx {
                while let Ok(fresh) = fresh_rx.try_recv() {
                    refreshing = None;
                    if let Ok(fresh) = fresh {
                        catalog = Some(fresh);
                    }
                }
                if refreshing.is_some_and(|started| started.elapsed() >= SCAN_GRACE) {
                    refreshing = None;
                }
                match job {
                    Job::Warm => {
                        if refreshing.is_none()
                            && catalog.as_ref().is_none_or(Catalog::stale)
                            && start_scan(&config, &fresh_tx)
                        {
                            refreshing = Some(Instant::now());
                        }
                    }
                    Job::Route(request) => {
                        if catalog.is_none() {
                            if refreshing.is_none() && start_scan(&config, &fresh_tx) {
                                refreshing = Some(Instant::now());
                            }
                            if refreshing.is_some() {
                                match fresh_rx.recv_timeout(WARM_WAIT) {
                                    Ok(Ok(fresh)) => {
                                        catalog = Some(fresh);
                                        refreshing = None;
                                    }
                                    Ok(Err(()))
                                    | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                        refreshing = None;
                                    }
                                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                                }
                            }
                        }
                        if latest.load(Ordering::SeqCst) != request.id {
                            log_superseded(&request.released);
                            continue;
                        }
                        {
                            let empty = Catalog::empty();
                            let current = catalog.as_ref().unwrap_or(&empty);
                            handle(&config, &launcher, current, &events, &latest, request);
                        }
                        if refreshing.is_none()
                            && catalog.as_ref().is_none_or(Catalog::stale)
                            && start_scan(&config, &fresh_tx)
                        {
                            refreshing = Some(Instant::now());
                        }
                    }
                }
            }
        })
        .expect("a thread");
    tx
}

fn handle<L: Launch>(
    config: &Commands,
    launch: &L,
    catalog: &Catalog,
    events: &Sender<Event>,
    latest: &Arc<AtomicU64>,
    request: Request,
) {
    let Request {
        id,
        text,
        target,
        released,
    } = request;
    let is_current = || latest.load(Ordering::SeqCst) == id;
    if !is_current() {
        log_superseded(&released);
        return;
    }
    let mut missing_key = false;
    let decision = match read_key(config) {
        None => {
            missing_key = true;
            decide(Routed::MissingKey, &catalog.index, &catalog.scripts)
        }
        Some(key) => {
            let started = Instant::now();
            let routed = match roost::route(config, &key, &catalog.index, &catalog.scripts, &text) {
                Ok(calls) => Routed::Calls(calls),
                Err(error) => Routed::Failed(error),
            };
            log_routed(&routed, started.elapsed());
            decide(routed, &catalog.index, &catalog.scripts)
        }
    };
    match decision {
        Decision::Act(actions) => {
            let outcome = perform(id, &actions, launch, events, LANDING_PAUSE, &is_current);
            match outcome {
                Ok(Performed::All) => {
                    eprintln!(
                        "earshot: command ran {} action(s) {} ms after release",
                        actions.len(),
                        released.elapsed().as_millis()
                    );
                    let _ = events.send(Event::CommandDone {
                        id,
                        outcome: Ok(Finished::Acted),
                    });
                }
                Ok(Performed::Superseded) => log_superseded(&released),
                Err(problem) => {
                    eprintln!(
                        "earshot: command failed {} ms after release",
                        released.elapsed().as_millis()
                    );
                    let _ = events.send(Event::CommandDone {
                        id,
                        outcome: Err(problem),
                    });
                }
            }
        }
        Decision::Paste { note } => {
            if !is_current() {
                log_superseded(&released);
                return;
            }
            let events = events.clone();
            let latest = latest.clone();
            DispatchQueue::main().exec_async(move || {
                if latest.load(Ordering::SeqCst) != id {
                    log_superseded(&released);
                    return;
                }
                let mtm = MainThreadMarker::new().expect("the main queue");
                let outcome = match insert(&text, target, mtm) {
                    Ok(()) => Ok(Finished::Pasted(note)),
                    Err(problem) => Err(problem),
                };
                // Times only: what was said is never logged.
                let how = if outcome.is_ok() {
                    "pasted"
                } else {
                    "not pasted"
                };
                let why = if missing_key {
                    "command key missing"
                } else {
                    "command fell back"
                };
                eprintln!(
                    "earshot: {why}, {how} {} ms after release",
                    released.elapsed().as_millis()
                );
                let _ = events.send(Event::CommandDone { id, outcome });
            });
        }
    }
}

fn log_superseded(released: &Instant) {
    eprintln!(
        "earshot: command skipped, a newer recording started ({} ms after release)",
        released.elapsed().as_millis()
    );
}

/// The bearer token, read for each command and never logged.
fn read_key(config: &Commands) -> Option<String> {
    let text = std::fs::read_to_string(config.key_path()).ok()?;
    key_from_text(&text)
}

/// The first non-empty line of a key file, refusing control characters.
fn key_from_text(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(|line| line.trim().trim_start_matches('\u{feff}').trim())
        .find(|line| !line.is_empty())?;
    (!line.chars().any(char::is_control)).then(|| line.to_owned())
}

fn log_routed(routed: &Routed, took: Duration) {
    // Times, counts and failure kinds only: neither what was said nor the key is logged.
    match routed {
        Routed::Calls(calls) if calls.is_empty() => eprintln!(
            "earshot: command router chose no action in {} ms",
            took.as_millis()
        ),
        Routed::Calls(calls) => eprintln!(
            "earshot: command routed in {} ms, {} action(s)",
            took.as_millis(),
            calls.len()
        ),
        Routed::Failed(error) => {
            let why = match error {
                roost::Error::Timeout => "timed out".to_owned(),
                roost::Error::Unreachable => "unreachable".to_owned(),
                roost::Error::Refused(code) => format!("refused HTTP {code}"),
                roost::Error::BadResponse(_) => "returned a bad answer".to_owned(),
            };
            eprintln!("earshot: command router {why} in {} ms", took.as_millis());
        }
        Routed::MissingKey => {}
    }
}

/// What became of a command's actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Performed {
    All,
    /// A newer recording took the keyboard before the next action ran.
    Superseded,
}

/// Runs the actions in order, showing each one's status. The first failure stops the rest,
/// and no further action runs once a newer recording has started.
fn perform<L: Launch>(
    id: u64,
    actions: &[Action],
    launch: &L,
    events: &Sender<Event>,
    pause: Duration,
    is_current: &dyn Fn() -> bool,
) -> Result<Performed, Problem> {
    for action in actions {
        if !is_current() {
            return Ok(Performed::Superseded);
        }
        let _ = events.send(Event::Progress {
            id,
            text: status(action),
        });
        launch.run(action).map_err(Problem::Command)?;
    }
    if !pause.is_zero() {
        std::thread::sleep(pause);
    }
    Ok(Performed::All)
}

fn decide(routed: Routed, index: &Index, scripts: &raycast::Index) -> Decision {
    match routed {
        Routed::MissingKey => Decision::Paste {
            note: Some("Roost key missing, pasted".into()),
        },
        Routed::Failed(error) => Decision::Paste {
            note: Some(failure_note(&error).into()),
        },
        Routed::Calls(calls) if calls.is_empty() => Decision::Paste { note: None },
        Routed::Calls(calls) => match plan(&calls, index, scripts) {
            Ok(actions) => Decision::Act(actions),
            Err(PlanError::NoFolder) => Decision::Paste {
                note: Some("No matching folder, pasted".into()),
            },
            Err(PlanError::NoScript) => Decision::Paste {
                note: Some("No matching Raycast script, pasted".into()),
            },
            Err(PlanError::BadArguments) => Decision::Paste {
                note: Some("Could not carry out command, pasted".into()),
            },
        },
    }
}

fn failure_note(error: &roost::Error) -> &'static str {
    match error {
        roost::Error::Timeout => "Roost timed out, pasted",
        roost::Error::Unreachable => "Roost unreachable, pasted",
        roost::Error::Refused(401 | 403) => "Roost refused the key, pasted",
        roost::Error::Refused(_) | roost::Error::BadResponse(_) => "Roost error, pasted",
    }
}

/// Turns the router's tool calls into actions, all or nothing: one bad call plans nothing.
fn plan(
    calls: &[ToolCall],
    folders: &Index,
    scripts: &raycast::Index,
) -> Result<Vec<Action>, PlanError> {
    calls
        .iter()
        .map(|call| action(call, folders, scripts))
        .collect()
}

fn action(call: &ToolCall, folders: &Index, scripts: &raycast::Index) -> Result<Action, PlanError> {
    let args = arguments(&call.arguments)?;
    match call.name.as_str() {
        "start_claude_session" => {
            let wanted = required(&args, "folder")?;
            let folder = folders.resolve(&wanted).map_err(|_| PlanError::NoFolder)?;
            let prompt = optional(&args, "prompt")?;
            if prompt.as_deref().is_some_and(|text| text.starts_with('-')) {
                return Err(PlanError::BadArguments);
            }
            Ok(Action::StartClaude {
                folder: folder.path.clone(),
                name: folder.name.clone(),
                prompt,
            })
        }
        "search_ai_mode" => Ok(Action::Search {
            query: required(&args, "query")?,
        }),
        "open_url" => {
            let url = required(&args, "url")?;
            if !valid_url(&url) {
                return Err(PlanError::BadArguments);
            }
            Ok(Action::OpenUrl { url })
        }
        "open_app" => {
            let app = required(&args, "app")?;
            if !valid_app(&app) {
                return Err(PlanError::BadArguments);
            }
            Ok(Action::OpenApp { app })
        }
        "run_raycast_script" => {
            let wanted = required(&args, "script")?;
            let script = scripts.resolve(&wanted).map_err(|_| PlanError::NoScript)?;
            let arguments = script_arguments(&args)?;
            if arguments.len() > script.arguments.len() {
                return Err(PlanError::BadArguments);
            }
            Ok(Action::Raycast {
                script: script.path.clone(),
                title: script.title.clone(),
                arguments,
            })
        }
        _ => Err(PlanError::BadArguments),
    }
}

/// The ordered arguments for a Raycast script call: an array of strings, or one string.
/// An argument that starts with `-` is refused, so the model cannot pass the script flags.
fn script_arguments(args: &serde_json::Map<String, Value>) -> Result<Vec<String>, PlanError> {
    let arguments = match args.get("arguments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                Value::Number(number) => Ok(number.to_string()),
                _ => Err(PlanError::BadArguments),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(PlanError::BadArguments),
    };
    if arguments.iter().any(|argument| argument.starts_with('-')) {
        return Err(PlanError::BadArguments);
    }
    Ok(arguments)
}

fn arguments(raw: &str) -> Result<serde_json::Map<String, Value>, PlanError> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(PlanError::BadArguments),
    }
}

fn required(args: &serde_json::Map<String, Value>, key: &str) -> Result<String, PlanError> {
    match args.get(key).and_then(Value::as_str).map(str::trim) {
        Some(text) if !text.is_empty() => Ok(text.to_owned()),
        _ => Err(PlanError::BadArguments),
    }
}

fn optional(args: &serde_json::Map<String, Value>, key: &str) -> Result<Option<String>, PlanError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let text = text.trim();
            Ok((!text.is_empty()).then(|| text.to_owned()))
        }
        Some(_) => Err(PlanError::BadArguments),
    }
}

fn valid_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let rest = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty() && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn valid_app(app: &str) -> bool {
    !app.is_empty()
        && !app.starts_with('-')
        && !app.contains(['/', '\\'])
        && app != "."
        && app != ".."
        && !app.chars().any(char::is_control)
}

/// The Google AI Mode address for `query`, with the query percent-encoded.
pub fn search_url(query: &str) -> String {
    let mut encoded = String::with_capacity(query.len());
    for byte in query.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char);
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    format!("https://www.google.com/search?udm=50&q={encoded}")
}

/// The status line shown while `action` runs, in plain words.
pub fn status(action: &Action) -> String {
    match action {
        Action::StartClaude { name, .. } => {
            ending(format!("Starting Claude in {}", clip(name, STATUS_TEXT)))
        }
        Action::Search { query } => ending(format!(
            "Searching AI Mode for {}",
            clip(query, STATUS_TEXT)
        )),
        Action::OpenUrl { url } => ending(format!("Opening {}", clip(&host(url), STATUS_TEXT))),
        Action::OpenApp { app } => ending(format!("Opening {}", clip(app, STATUS_TEXT))),
        Action::Raycast { title, .. } => ending(format!("Running {}", clip(title, STATUS_TEXT))),
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Adds the trailing dots unless the text already ends with them.
fn ending(mut text: String) -> String {
    if !text.ends_with('…') {
        text.push('…');
    }
    text
}

/// The host part of an http or https URL, without a leading `www.`.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let host = authority.split(':').next().unwrap_or_default();
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.is_empty() {
        url.to_owned()
    } else {
        host.to_owned()
    }
}

/// Runs one action in the real world.
trait Launch {
    /// On failure returns what could not be done, in plain words.
    fn run(&self, action: &Action) -> Result<(), String>;
}

/// Opens windows and apps through macOS's `open`, as a user would.
struct System {
    claude_command: Vec<String>,
}

impl System {
    fn new(config: &Commands) -> System {
        System {
            claude_command: config.claude_command.clone(),
        }
    }

    fn start_claude(&self, folder: &Path, name: &str, prompt: Option<&str>) -> Result<(), String> {
        let Some(program) = self.claude_command.first() else {
            return Err("could not start Claude: no command is configured".into());
        };
        if !folder.is_dir() {
            return Err(format!(
                "could not start Claude: {name} is not there any more"
            ));
        }
        let program =
            resolve_program(program).map_err(|why| format!("could not start Claude: {why}"))?;
        let args = &self.claude_command[1..];
        let mut command = ghostty_command(&program, args, folder, prompt);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match command.spawn() {
            Ok(child) => match wait_quiet(child, LAUNCH_TIMEOUT) {
                Ok(true) => Ok(()),
                _ => Err(format!("could not start Claude in {name}")),
            },
            Err(_) => Err(format!("could not start Claude in {name}")),
        }
    }
}

impl Launch for System {
    fn run(&self, action: &Action) -> Result<(), String> {
        match action {
            Action::StartClaude {
                folder,
                name,
                prompt,
            } => self.start_claude(folder, name, prompt.as_deref()),
            Action::Search { query } => {
                open_zen(&search_url(query)).map_err(|()| "could not search in Zen".to_owned())
            }
            Action::OpenUrl { url } => {
                open_zen(url).map_err(|()| format!("could not open {url} in Zen"))
            }
            Action::OpenApp { app } => open_app(app).map_err(|()| format!("could not open {app}")),
            Action::Raycast {
                script,
                title,
                arguments,
            } => run_script(script, title, arguments),
        }
    }
}

/// Starts a Raycast script command in the background with `arguments`, in the script's own
/// folder and with the PATH a new window would see.
fn run_script(script: &Path, title: &str, arguments: &[String]) -> Result<(), String> {
    if !is_executable(script) {
        return Err(format!("could not run {title}: the script is missing"));
    }
    let mut command = Process::new(script);
    command
        .args(arguments)
        .env("PATH", augmented_path())
        .current_dir(script.parent().unwrap_or_else(|| Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| format!("could not run {title}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens `url` as a new tab in Zen.
fn open_zen(url: &str) -> Result<(), ()> {
    let mut command = Process::new(OPEN);
    command.arg("-a").arg("Zen").arg(url);
    run_quiet(command)
}

/// Opens a macOS application by name.
fn open_app(app: &str) -> Result<(), ()> {
    let mut command = Process::new(OPEN);
    command.arg("-a").arg(app);
    run_quiet(command)
}

fn run_quiet(mut command: Process) -> Result<(), ()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().map_err(|_| ())?;
    match wait_quiet(child, LAUNCH_TIMEOUT) {
        Ok(true) => Ok(()),
        _ => Err(()),
    }
}

/// Waits for a launched program, killing it if it does not finish within `timeout`.
fn wait_quiet(mut child: std::process::Child, timeout: Duration) -> Result<bool, ()> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return Err(()),
        }
    }
}

/// The `open` command that starts a new Ghostty window in `folder` and runs `program` there,
/// with `prompt` as its last argument.
fn ghostty_command(
    program: &Path,
    args: &[String],
    folder: &Path,
    prompt: Option<&str>,
) -> Process {
    let mut command = Process::new(OPEN);
    command
        .env("PATH", augmented_path())
        .arg("-na")
        .arg("Ghostty.app")
        .arg("--args")
        .arg(format!("--working-directory={}", folder.display()))
        .arg("-e")
        .arg(program)
        .args(args);
    if let Some(prompt) = prompt {
        command.arg(prompt);
    }
    command
}

/// Finds a program by path, or in the PATH a new Ghostty window will see.
fn resolve_program(program: &str) -> Result<PathBuf, String> {
    let program = program.trim();
    if program.is_empty() {
        return Err("no command is configured".into());
    }
    if program.contains('/') {
        let path = expand(program);
        if is_executable(&path) {
            return Ok(path);
        }
        return Err(format!("could not find {program}"));
    }
    for dir in std::env::split_paths(&augmented_path()) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Ok(candidate);
        }
    }
    Err(format!("could not find {program}"))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The folders a new Ghostty window looks in for `claude-roost` and other tools: a window
/// opened by `open` does not get the shell's PATH.
fn augmented_path() -> OsString {
    let mut dirs = vec![
        expand("~/.local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(existing) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Folder;
    use std::cell::RefCell;

    fn index() -> Index {
        Index {
            folders: vec![Folder {
                name: "repo-a".into(),
                path: PathBuf::from("/tmp/repo-a"),
                description: "Does things.".into(),
                aliases: Vec::new(),
            }],
        }
    }

    fn scripts() -> raycast::Index {
        raycast::Index {
            scripts: vec![
                raycast::Script {
                    title: "Sort Inbox".into(),
                    path: PathBuf::from("/tmp/raycast/sort-inbox.sh"),
                    description: "Sort loose files.".into(),
                    arguments: vec!["mode".into()],
                },
                raycast::Script {
                    title: "Word Count".into(),
                    path: PathBuf::from("/tmp/raycast/word-count.sh"),
                    description: "Count the characters selected.".into(),
                    arguments: Vec::new(),
                },
            ],
        }
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn the_search_url_encodes_the_query() {
        assert_eq!(
            search_url("rust ai"),
            "https://www.google.com/search?udm=50&q=rust%20ai"
        );
        assert_eq!(
            search_url("c++ & café?"),
            "https://www.google.com/search?udm=50&q=c%2B%2B%20%26%20caf%C3%A9%3F"
        );
    }

    #[test]
    fn tool_calls_become_actions_in_order() {
        let calls = [
            call(
                "start_claude_session",
                r#"{"folder":"repo-a","prompt":" fix the parser "}"#,
            ),
            call("search_ai_mode", r#"{"query":" rust "}"#),
            call("open_url", r#"{"url":"https://github.com/rust-lang"}"#),
            call("open_app", r#"{"app":"Obsidian"}"#),
            call(
                "run_raycast_script",
                r#"{"script":"Sort Inbox","arguments":["dry"]}"#,
            ),
        ];
        assert_eq!(
            plan(&calls, &index(), &scripts()).unwrap(),
            [
                Action::StartClaude {
                    folder: PathBuf::from("/tmp/repo-a"),
                    name: "repo-a".into(),
                    prompt: Some("fix the parser".into()),
                },
                Action::Search {
                    query: "rust".into()
                },
                Action::OpenUrl {
                    url: "https://github.com/rust-lang".into()
                },
                Action::OpenApp {
                    app: "Obsidian".into()
                },
                Action::Raycast {
                    script: PathBuf::from("/tmp/raycast/sort-inbox.sh"),
                    title: "Sort Inbox".into(),
                    arguments: vec!["dry".into()],
                },
            ]
        );
    }

    #[test]
    fn raycast_scripts_take_ordered_arguments() {
        let script = raycast::Index {
            scripts: vec![raycast::Script {
                title: "Sort Inbox".into(),
                path: PathBuf::from("/tmp/raycast/sort-inbox.sh"),
                description: String::new(),
                arguments: vec!["mode".into(), "note".into()],
            }],
        };
        let cases = [
            (r#"{"script":"sort inbox"}"#, vec![]),
            (
                r#"{"script":"sort-inbox","arguments":["dry","leave it"]}"#,
                vec!["dry".to_owned(), "leave it".to_owned()],
            ),
            (
                r#"{"script":"sort-inbox","arguments":"dry"}"#,
                vec!["dry".to_owned()],
            ),
            (
                r#"{"script":"sort-inbox","arguments":[1]}"#,
                vec!["1".to_owned()],
            ),
        ];
        for (arguments, expected) in cases {
            let action = plan(&[call("run_raycast_script", arguments)], &index(), &script).unwrap();
            assert_eq!(
                action,
                [Action::Raycast {
                    script: PathBuf::from("/tmp/raycast/sort-inbox.sh"),
                    title: "Sort Inbox".into(),
                    arguments: expected,
                }],
                "{arguments}"
            );
        }
        for arguments in [
            r#"{"script":"sort-inbox","arguments":["a","b","c"]}"#,
            r#"{"script":"sort-inbox","arguments":[{}]}"#,
            r#"{"script":"sort-inbox","arguments":["--force"]}"#,
            r#"{"script":"sort-inbox","arguments":[-1]}"#,
            r#"{"script":"unknown"}"#,
            r#"{"script":""}"#,
        ] {
            let error =
                plan(&[call("run_raycast_script", arguments)], &index(), &script).unwrap_err();
            let expected = if arguments.contains("unknown") {
                PlanError::NoScript
            } else {
                PlanError::BadArguments
            };
            assert_eq!(error, expected, "{arguments}");
        }
        // A script that declares no arguments refuses them.
        assert_eq!(
            plan(
                &[call(
                    "run_raycast_script",
                    r#"{"script":"Word Count","arguments":["extra"]}"#
                )],
                &index(),
                &scripts()
            ),
            Err(PlanError::BadArguments)
        );
    }

    #[test]
    fn a_missing_or_blank_prompt_is_no_prompt() {
        for arguments in [
            r#"{"folder":"repo-a"}"#,
            r#"{"folder":"repo-a","prompt":"  "}"#,
            r#"{"folder":"repo-a","prompt":null}"#,
        ] {
            let actions = plan(
                &[call("start_claude_session", arguments)],
                &index(),
                &scripts(),
            )
            .unwrap();
            assert!(matches!(
                &actions[0],
                Action::StartClaude { prompt: None, .. }
            ));
        }
        assert_eq!(
            plan(
                &[call(
                    "start_claude_session",
                    r#"{"folder":"repo-a","prompt":7}"#
                )],
                &index(),
                &scripts()
            ),
            Err(PlanError::BadArguments)
        );
    }

    #[test]
    fn an_unknown_folder_plans_nothing() {
        let calls = [
            call("open_app", r#"{"app":"Slack"}"#),
            call("start_claude_session", r#"{"folder":"nowhere"}"#),
        ];
        assert_eq!(plan(&calls, &index(), &scripts()), Err(PlanError::NoFolder));
    }

    #[test]
    fn unusable_arguments_plan_nothing() {
        let bad = [
            call("run_shell", r#"{"command":"rm"}"#),
            call("open_app", r#"{"app":""}"#),
            call("open_app", r#"{"app":"--force"}"#),
            call("open_app", r#"{"app":"/Applications/Slack.app"}"#),
            call("open_app", r#"not json"#),
            call("open_app", r#"["Slack"]"#),
            call("open_url", r#"{"url":"ftp://example.com"}"#),
            call("open_url", r#"{"url":"https://"}"#),
            call("open_url", r#"{"url":"https://example.com/a b"}"#),
            call("search_ai_mode", r#"{"query":42}"#),
            call("start_claude_session", r#"{"folder":3}"#),
            call(
                "start_claude_session",
                r#"{"folder":"repo-a","prompt":"--dangerously-skip-permissions"}"#,
            ),
            call(
                "start_claude_session",
                r#"{"folder":"repo-a","prompt":"  -p hello"}"#,
            ),
        ];
        for c in bad {
            assert_eq!(
                plan(std::slice::from_ref(&c), &index(), &scripts()),
                Err(PlanError::BadArguments),
                "{c:?}"
            );
        }
    }

    #[test]
    fn a_decision_acts_or_pastes_with_the_right_note() {
        let open = call("open_app", r#"{"app":"Slack"}"#);
        assert_eq!(
            decide(Routed::Calls(vec![open.clone()]), &index(), &scripts()),
            Decision::Act(vec![Action::OpenApp {
                app: "Slack".into()
            }])
        );
        assert_eq!(
            decide(Routed::Calls(Vec::new()), &index(), &scripts()),
            Decision::Paste { note: None }
        );
        assert_eq!(
            decide(Routed::MissingKey, &index(), &scripts()),
            Decision::Paste {
                note: Some("Roost key missing, pasted".into())
            }
        );
        for (error, note) in [
            (roost::Error::Timeout, "Roost timed out, pasted"),
            (roost::Error::Unreachable, "Roost unreachable, pasted"),
            (roost::Error::Refused(401), "Roost refused the key, pasted"),
            (roost::Error::Refused(403), "Roost refused the key, pasted"),
            (roost::Error::Refused(500), "Roost error, pasted"),
            (
                roost::Error::BadResponse("no choices".into()),
                "Roost error, pasted",
            ),
        ] {
            assert_eq!(
                decide(Routed::Failed(error), &index(), &scripts()),
                Decision::Paste {
                    note: Some(note.into())
                }
            );
        }
        assert_eq!(
            decide(
                Routed::Calls(vec![call("start_claude_session", r#"{"folder":"x"}"#)]),
                &index(),
                &scripts()
            ),
            Decision::Paste {
                note: Some("No matching folder, pasted".into())
            }
        );
        assert_eq!(
            decide(
                Routed::Calls(vec![call("run_raycast_script", r#"{"script":"nope"}"#)]),
                &index(),
                &scripts()
            ),
            Decision::Paste {
                note: Some("No matching Raycast script, pasted".into())
            }
        );
        assert_eq!(
            decide(
                Routed::Calls(vec![call("open_app", r#"{"app":""}"#)]),
                &index(),
                &scripts()
            ),
            Decision::Paste {
                note: Some("Could not carry out command, pasted".into())
            }
        );
    }

    #[test]
    fn each_action_has_a_plain_status_line() {
        assert_eq!(
            status(&Action::StartClaude {
                folder: PathBuf::from("/tmp/earshot"),
                name: "earshot".into(),
                prompt: None,
            }),
            "Starting Claude in earshot…"
        );
        assert_eq!(
            status(&Action::Search {
                query: "local dictation".into()
            }),
            "Searching AI Mode for local dictation…"
        );
        assert_eq!(
            status(&Action::OpenUrl {
                url: "https://www.github.com/rust-lang".into()
            }),
            "Opening github.com…"
        );
        assert_eq!(
            status(&Action::OpenApp {
                app: "Obsidian".into()
            }),
            "Opening Obsidian…"
        );
        assert_eq!(
            status(&Action::Raycast {
                script: PathBuf::from("/tmp/raycast/word-count.sh"),
                title: "Word Count".into(),
                arguments: Vec::new(),
            }),
            "Running Word Count…"
        );
        let long = "a".repeat(100);
        let line = status(&Action::Search { query: long });
        assert!(line.ends_with("…"));
        assert!(!line.contains("……"));
        assert!(line.chars().count() < 80);
    }

    #[test]
    fn the_ghostty_command_opens_a_new_window_in_the_folder() {
        let program = Path::new("/Users/x/.local/bin/claude-roost");
        let folder = Path::new("/Users/x/Documents/05-dev/earshot");
        let command = ghostty_command(program, &[], folder, Some("fix the parser"));
        assert_eq!(command.get_program(), OPEN);
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "-na",
                "Ghostty.app",
                "--args",
                "--working-directory=/Users/x/Documents/05-dev/earshot",
                "-e",
                "/Users/x/.local/bin/claude-roost",
                "fix the parser",
            ]
        );
        let path = command
            .get_envs()
            .find(|(name, _)| *name == "PATH")
            .and_then(|(_, value)| value)
            .expect("PATH is passed to the window");
        let dirs: Vec<_> = std::env::split_paths(path).collect();
        assert!(dirs.contains(&expand("~/.local/bin")));

        let command = ghostty_command(
            program,
            &["--permission-mode".into(), "auto".into()],
            folder,
            None,
        );
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            &args[args.len() - 2..],
            ["--permission-mode", "auto"],
            "{args:?}"
        );
    }

    #[test]
    fn a_raycast_script_runs_in_its_own_folder_with_its_arguments() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("earshot-run-script-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("record.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '%s|%s|%s' \"$1\" \"$2\" \"$(pwd -P)\" > \"$0.out\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_script(&script, "Record", &["one".into(), "two".into()]).unwrap();
        let out = dir.join("record.sh.out");
        let mut waited = 0;
        while !out.exists() && waited < 200 {
            std::thread::sleep(Duration::from_millis(10));
            waited += 1;
        }
        let written = std::fs::read_to_string(&out).unwrap();
        assert_eq!(
            written,
            format!("one|two|{}", dir.canonicalize().unwrap().display())
        );
        assert!(run_script(&dir.join("missing.sh"), "Missing", &[]).is_err());
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(run_script(&script, "Record", &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_is_found_by_path_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("earshot-command-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("fake-claude-roost");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            resolve_program(&program.display().to_string()),
            Ok(program.clone())
        );
        assert!(resolve_program(&dir.join("missing").display().to_string()).is_err());
        assert!(resolve_program("  ").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct FakeLaunch {
        fail_on: Option<usize>,
        ran: RefCell<Vec<Action>>,
    }

    impl Launch for FakeLaunch {
        fn run(&self, action: &Action) -> Result<(), String> {
            let mut ran = self.ran.borrow_mut();
            if self.fail_on == Some(ran.len()) {
                return Err("could not open that".into());
            }
            ran.push(action.clone());
            Ok(())
        }
    }

    #[test]
    fn actions_run_in_order_with_a_status_for_each() {
        let (tx, rx) = channel();
        let launch = FakeLaunch {
            fail_on: None,
            ran: RefCell::new(Vec::new()),
        };
        let actions = [
            Action::OpenApp {
                app: "Obsidian".into(),
            },
            Action::Search {
                query: "rust".into(),
            },
        ];
        let outcome = perform(4, &actions, &launch, &tx, Duration::ZERO, &|| true);
        assert_eq!(outcome, Ok(Performed::All));
        assert_eq!(launch.ran.borrow().as_slice(), actions);
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            events,
            [
                Event::Progress {
                    id: 4,
                    text: "Opening Obsidian…".into()
                },
                Event::Progress {
                    id: 4,
                    text: "Searching AI Mode for rust…".into()
                },
            ]
        );
    }

    #[test]
    fn the_first_failing_action_stops_the_rest() {
        let (tx, rx) = channel();
        let launch = FakeLaunch {
            fail_on: Some(1),
            ran: RefCell::new(Vec::new()),
        };
        let actions = [
            Action::OpenApp {
                app: "Obsidian".into(),
            },
            Action::OpenApp { app: "Nope".into() },
            Action::OpenUrl {
                url: "https://example.com".into(),
            },
        ];
        let outcome = perform(1, &actions, &launch, &tx, Duration::ZERO, &|| true);
        assert_eq!(outcome, Err(Problem::Command("could not open that".into())));
        assert_eq!(launch.ran.borrow().len(), 1);
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[test]
    fn actions_stop_once_a_newer_recording_starts() {
        let (tx, rx) = channel();
        let launch = FakeLaunch {
            fail_on: None,
            ran: RefCell::new(Vec::new()),
        };
        let checks = std::cell::Cell::new(0);
        let is_current = || {
            let seen = checks.get();
            checks.set(seen + 1);
            seen == 0
        };
        let actions = [
            Action::OpenApp {
                app: "Obsidian".into(),
            },
            Action::OpenUrl {
                url: "https://example.com".into(),
            },
        ];
        let outcome = perform(3, &actions, &launch, &tx, Duration::ZERO, &is_current);
        assert_eq!(outcome, Ok(Performed::Superseded));
        assert_eq!(launch.ran.borrow().len(), 1);
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn a_superseded_command_does_nothing() {
        let (tx, rx) = channel();
        let launch = FakeLaunch {
            fail_on: None,
            ran: RefCell::new(Vec::new()),
        };
        let catalog = Catalog {
            index: index(),
            scripts: scripts(),
            scanned: Instant::now(),
        };
        let latest = Arc::new(AtomicU64::new(2));
        handle(
            &Commands::default(),
            &launch,
            &catalog,
            &tx,
            &latest,
            Request {
                id: 1,
                text: "open slack".into(),
                target: Some(7),
                released: Instant::now(),
            },
        );
        assert!(launch.ran.borrow().is_empty());
        assert_eq!(rx.try_iter().count(), 0);
    }

    #[test]
    fn a_key_file_takes_the_first_line_and_refuses_control_characters() {
        assert_eq!(
            key_from_text("\n  sk-abc  \nsk-other\n"),
            Some("sk-abc".into())
        );
        assert_eq!(key_from_text("sk-abc\nsk-other"), Some("sk-abc".into()));
        assert_eq!(key_from_text("sk-abc\r\n"), Some("sk-abc".into()));
        assert_eq!(key_from_text("\u{feff}sk-bom\n"), Some("sk-bom".into()));
        assert_eq!(key_from_text("sk-\u{7}abc\nsk-good"), None);
        assert_eq!(key_from_text("   \n"), None);
    }

    #[test]
    fn a_launch_that_hangs_is_killed() {
        let mut command = Process::new("/bin/sleep");
        command
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command.spawn().unwrap();
        let started = Instant::now();
        assert_eq!(wait_quiet(child, Duration::from_millis(50)), Err(()));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_launch_that_finishes_is_ok() {
        let mut command = Process::new("/usr/bin/true");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = command.spawn().unwrap();
        assert_eq!(wait_quiet(child, LAUNCH_TIMEOUT), Ok(true));
    }
}
