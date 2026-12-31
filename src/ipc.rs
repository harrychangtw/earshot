//! The local socket Huss's app listens on. Claude sessions reach it through `huss mcp`:
//! `ask` puts a question on the capsule and blocks until the user answers; `report` shows one line
//! about what was done and returns at once; `act` runs one of Huss's fixed actions; `hook` passes on
//! what the director's own hooks report, through `huss hook`; `answer_command` lets the director
//! give a queued command its own answer. The hooks of the sessions it started go to `sessions`, and a
//! permission that either needs is asked for on the capsule.

use crate::ask::{self, Answer, Draft};
use crate::command::Job;
use crate::director;
use crate::legacy;
use crate::session::Event;
use crate::sessions;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// How long a question waits for Huss to come back after it quit, such as for an update.
pub const PATIENCE: Duration = Duration::from_secs(180);
/// Between two tries to reach Huss, and two looks at whether an asker is still there.
const RETRY: Duration = Duration::from_millis(400);

/// Where the app listens. Under the app's data folder, so only this user reaches it.
pub fn socket_path() -> PathBuf {
    crate::config::data_dir().join("huss.sock")
}

/// Makes this the one Huss that owns the socket, the talk keys and the director, for as long as
/// it runs. A second one would take the socket away from the first, and leave it deaf when it
/// quits. Waits a moment for one that is just quitting.
pub fn claim() -> Result<(), String> {
    let path = crate::config::data_dir().join("huss.lock");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    }
    let until = Instant::now() + Duration::from_secs(5);
    while !lock(&path)? {
        if Instant::now() >= until {
            return Err("Huss is already running".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Locks `path` until this process ends. Returns whether nobody else had it.
fn lock(path: &std::path::Path) -> Result<bool, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    // SAFETY: a plain call on a file that is open.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if locked {
        // The lock goes with the file, which closes when the process ends.
        std::mem::forget(file);
    }
    Ok(locked)
}

#[derive(Clone)]
pub struct Context {
    pub events: Sender<Event>,
    pub commands: Sender<Job>,
    pub director: director::Link,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    id: u64,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(serde::Serialize)]
struct Response {
    id: u64,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Response {
    fn ok(id: u64, result: Value) -> Response {
        Response {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    fn error(id: u64, error: String) -> Response {
        Response {
            id,
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

/// Starts listening on the local socket, replacing any socket left by an earlier run.
pub fn serve(context: Context) -> Result<(), String> {
    let path = socket_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("could not listen on {}: {e}", path.display()))?;
    std::thread::Builder::new()
        .name("huss-ipc".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let context = context.clone();
                let _ = std::thread::Builder::new()
                    .name("huss-ipc-conn".into())
                    .spawn(move || {
                        let _ = handle(stream, context);
                    });
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn handle(stream: UnixStream, context: Context) -> Result<(), String> {
    let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut writer = stream;
    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(request) => answer(request, &context, &|| hung_up(&writer)),
            Err(e) => Response::error(0, format!("bad request: {e}")),
        };
        let text = serde_json::to_string(&response).map_err(|e| e.to_string())?;
        writer
            .write_all(format!("{text}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether the client at the other end of `stream` has gone.
fn hung_up(stream: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: reads at most one byte into a local, and leaves it in the stream.
    let read = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    read == 0
        || (read < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock)
}

/// Carries out `request`. `gone` tells whether whoever sent it has left.
fn answer(request: Request, context: &Context, gone: &dyn Fn() -> bool) -> Response {
    let id = request.id;
    match request.method.as_str() {
        "ask" => match ask(request.params, context, gone) {
            Ok(result) => Response::ok(id, result),
            Err(e) => Response::error(id, e),
        },
        "report" => match report(request.params, context) {
            Ok(result) => Response::ok(id, result),
            Err(e) => Response::error(id, e),
        },
        "act" => match act(request.params, context) {
            Ok(result) => Response::ok(id, result),
            Err(e) => Response::error(id, e),
        },
        "hook" => {
            let event = request.params.get("event").cloned().unwrap_or_default();
            context.director.hook(token(&request.params), event);
            Response::ok(id, json!({}))
        }
        "status" => Response::ok(id, crate::doctor::status()),
        // What is on the screen is for the director, not for any program that finds the socket.
        "where" if !context.director.is(token(&request.params)) => {
            Response::error(id, "only Huss's director can see where the user is".into())
        }
        "where" => match crate::locate::here() {
            Ok(place) => Response::ok(id, json!({ "place": place.describe() })),
            Err(e) => Response::error(id, e),
        },
        "check_sessions" => {
            sessions::check(&context.director, &context.events);
            Response::ok(id, json!({}))
        }
        "answer_command" => match answer_command(request.params, context) {
            Ok(result) => Response::ok(id, result),
            Err(e) => Response::error(id, e),
        },
        _ => Response::error(id, format!("unknown method {}", request.method)),
    }
}

/// The token that shows a request comes from the director.
fn token(params: &Value) -> &str {
    params
        .get("director")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn ask(params: Value, context: &Context, gone: &dyn Fn() -> bool) -> Result<Value, String> {
    let owner = context
        .director
        .current()
        .filter(|_| context.director.is(token(&params)));
    let draft: Draft = serde_json::from_value(params).map_err(|e| format!("bad ask: {e}"))?;
    let prepared = match ask::prepare(draft)? {
        ask::Prepared::One(mut ask) => {
            ask.owner = owner;
            ask::Prepared::One(ask)
        }
        ask::Prepared::Batch(mut batch) => {
            batch.owner = owner;
            for question in &mut batch.questions {
                question.owner = owner;
            }
            ask::Prepared::Batch(batch)
        }
    };
    let id = prepared.id();
    let rx = ask::wait_for(id);
    let sent = match prepared {
        ask::Prepared::One(ask) => context.events.send(Event::Ask(ask)),
        ask::Prepared::Batch(batch) => context.events.send(Event::AskBatch(batch)),
    };
    if sent.is_err() {
        ask::forget(id);
        return Err("Huss is not receiving events".into());
    }
    loop {
        match rx.recv_timeout(RETRY) {
            Ok(answer) => return Ok(json!({ "answer": answer })),
            Err(RecvTimeoutError::Disconnected) => return Err("the question was dropped".into()),
            // Nobody would hear the answer: do not let the user give it.
            Err(RecvTimeoutError::Timeout) if gone() => {
                ask::forget(id);
                let _ = context.events.send(Event::AskGone(id));
                return Err("whoever asked is gone".into());
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn report(params: Value, context: &Context) -> Result<Value, String> {
    let summary = params
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let line = crate::reports::line(summary)?;
    let session = params
        .get("session")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    // A session's own news ends or changes its lasting dot instead of adding a second report.
    let sent = match session.and_then(sessions::state_of) {
        Some(state) => Event::SessionDot {
            id: session.unwrap_or_default().to_owned(),
            state,
            line: line.clone(),
        },
        None => Event::Report(line),
    };
    context
        .events
        .send(sent)
        .map_err(|_| "Huss is not receiving events".to_owned())?;
    // A session the director started has news: wake the director to read it and report back.
    if let Some(id) = session
        && let Some(notice) = sessions::notice_for(id)
    {
        context.director.wake(id, notice);
    }
    Ok(json!({}))
}

/// Director only: ends the dot of queued command `command` with its own `answer`.
fn answer_command(params: Value, context: &Context) -> Result<Value, String> {
    if !context.director.is(token(&params)) {
        return Err("only Huss's director can answer a command".into());
    }
    let command = params
        .get("command")
        .and_then(Value::as_u64)
        .ok_or_else(|| "command is required".to_owned())?;
    let answer = params
        .get("answer")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|answer| !answer.is_empty())
        .ok_or_else(|| "answer is required".to_owned())?;
    context.director.answered(command, answer.to_owned());
    Ok(json!({}))
}

fn act(params: Value, context: &Context) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "no action name".to_owned())?
        .to_owned();
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let (tx, rx) = channel();
    context
        .commands
        .send(Job::Act {
            name,
            arguments,
            director: context.director.is(token(&params)),
            respond: tx,
        })
        .map_err(|_| "Huss's command worker is not running".to_owned())?;
    let result = rx
        .recv()
        .map_err(|_| "the action did not finish".to_owned())?;
    match result {
        Ok(message) => Ok(json!({ "message": message })),
        Err(e) => Err(e),
    }
}

/// Lets another thread call off a request that waits for the user.
#[derive(Default)]
pub struct Cancel {
    cancelled: AtomicBool,
    stream: Mutex<Option<UnixStream>>,
}

impl Cancel {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(stream) = self.stream.lock().unwrap().take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Hands over the connection to cut. Returns whether the request may go on.
    fn hold(&self, stream: &UnixStream) -> bool {
        *self.stream.lock().unwrap() = stream.try_clone().ok();
        !self.is_cancelled()
    }
}

/// Why a request got no result.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// There is no Huss to answer it.
    Away,
    /// Huss went away with the request open.
    Cut(String),
    Refused(String),
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Away => "Huss is not running".into(),
            Failure::Cut(why) | Failure::Refused(why) => why,
        }
    }
}

/// Sends one request to the running app and waits for its answer.
pub fn request(method: &str, params: Value) -> Result<Value, String> {
    send(&socket_path(), method, &params, &Cancel::default()).map_err(Failure::message)
}

/// Asks the user the question in `params` and waits for the answer. A Huss that quits
/// meanwhile, for an update, is asked again as soon as it is back, for up to `PATIENCE`; one that
/// was not there to begin with is waited for only with `wait`.
pub fn request_ask(params: Value, wait: bool, cancel: &Cancel) -> Result<Value, String> {
    ask_until(&socket_path(), &params, wait, PATIENCE, cancel)
}

fn ask_until(
    path: &std::path::Path,
    params: &Value,
    wait: bool,
    patience: Duration,
    cancel: &Cancel,
) -> Result<Value, String> {
    let mut until = wait.then(|| Instant::now() + patience);
    loop {
        let failure = match send(path, "ask", params, cancel) {
            Ok(result) => return Ok(result),
            Err(failure @ Failure::Refused(_)) => return Err(failure.message()),
            Err(failure) => failure,
        };
        if cancel.is_cancelled() {
            return Err("the question was called off".into());
        }
        if matches!(failure, Failure::Cut(_)) {
            until = Some(Instant::now() + patience);
        }
        if until.is_none_or(|until| Instant::now() >= until) {
            return Err(failure.message());
        }
        std::thread::sleep(RETRY.min(patience));
    }
}

fn send(
    path: &std::path::Path,
    method: &str,
    params: &Value,
    cancel: &Cancel,
) -> Result<Value, Failure> {
    let mut stream = UnixStream::connect(path).map_err(|_| Failure::Away)?;
    if !cancel.hold(&stream) {
        return Err(Failure::Cut("called off".into()));
    }
    let line = json!({ "id": 1, "method": method, "params": params }).to_string();
    stream
        .write_all(format!("{line}\n").as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| Failure::Cut(e.to_string()))?;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|e| Failure::Cut(format!("Huss did not answer: {e}")))?;
    if reply.trim().is_empty() {
        return Err(Failure::Cut("Huss closed the connection".into()));
    }
    let response: Value = serde_json::from_str(&reply)
        .map_err(|e| Failure::Refused(format!("bad answer from Huss: {e}")))?;
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(Failure::Refused(
            response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Huss refused the request")
                .to_owned(),
        ))
    }
}

/// The director's token, for its own tools and hooks; empty in any other session. A process with a
/// session id is that session, whatever else it carries.
pub fn director_token() -> String {
    let director = legacy::var(director::TOKEN);
    let session = legacy::var(sessions::SESSION);
    token_from(&director, &session).to_owned()
}

/// The director's token when `HUSS_DIRECTOR` is `director` and `HUSS_SESSION` is `session`.
fn token_from<'a>(director: &'a str, session: &str) -> &'a str {
    if session.is_empty() { director } else { "" }
}

/// `huss hook`: passes the event Claude puts on stdin on to the app. It never fails, and prints
/// only the user's answer about a permission: Claude would read anything else as an instruction.
pub fn hook() {
    let Ok(event) = serde_json::from_reader::<_, Value>(std::io::stdin()) else {
        return;
    };
    let session = legacy::var(sessions::SESSION);
    // A process with a session id is that session, whatever else it carries.
    let director = if session.is_empty() {
        director_token()
    } else {
        String::new()
    };
    if director.is_empty() {
        sessions::hook(&session, &event);
    }
    if event["hook_event_name"] == "PermissionRequest" {
        if let Some(decision) = permission(&event) {
            println!("{decision}");
            if director.is_empty() {
                sessions::hook(&session, &json!({ "hook_event_name": "PostToolUse" }));
            }
        }
        return;
    }
    if director.is_empty() {
        return;
    }
    let mut kept = serde_json::Map::new();
    for key in [
        "hook_event_name",
        "transcript_path",
        "prompt_id",
        "tool_name",
        "tool_input",
        "last_assistant_message",
        "error",
        "error_details",
    ] {
        if let Some(value) = event.get(key) {
            kept.insert(key.into(), value.clone());
        }
    }
    let _ = request("hook", json!({ "director": director, "event": kept }));
}

/// Asks the user on the capsule whether Claude may do what `event` asks permission for. `None`
/// leaves the question to Claude's own window.
fn permission(event: &Value) -> Option<Value> {
    let Some(question) = permission_question(event) else {
        let summary = format!("{} needs you in its window", asker());
        let mut report = json!({ "summary": summary });
        // A session's own hook tells the director which one, so it can be woken for it too.
        let session = legacy::var(sessions::SESSION);
        if !session.is_empty() {
            report["session"] = Value::String(session);
        }
        let _ = request("report", report);
        return None;
    };
    // Without Huss, Claude asks in its own window at once.
    let result = request_ask(
        json!({
            "source": asker(),
            "question": question,
            "options": ["Allow once", "Deny"],
            "allow_free_text": false,
            "director": director_token()
        }),
        false,
        &Cancel::default(),
    );
    decision(&answer_of(&result.ok()?).ok()?)
}

/// What to ask about a permission, or `None` when the capsule cannot show all that would be
/// allowed.
fn permission_question(event: &Value) -> Option<String> {
    let tool = event["tool_name"].as_str()?;
    if tool == "ExitPlanMode" {
        return None;
    }
    let input = &event["tool_input"];
    let what = match tool {
        "Bash" => format!("Run this command? {}", input["command"].as_str()?),
        "WebFetch" => format!("Fetch this page? {}", input["url"].as_str()?),
        "Read" => format!("Read {}?", input["file_path"].as_str()?),
        // Only where: the change itself is in the window.
        "Edit" | "Write" => return None,
        _ => format!("Use {tool} with {input}?"),
    };
    let what = what.split_whitespace().collect::<Vec<_>>().join(" ");
    (what.chars().count() <= ask::MAX_QUESTION).then_some(what)
}

fn decision(answer: &Answer) -> Option<Value> {
    let decision = match answer {
        Answer::Choice { index: 1, .. } => json!({ "behavior": "allow" }),
        Answer::Choice { index: 2, .. } => {
            json!({ "behavior": "deny", "message": "The user said no to this." })
        }
        _ => return None,
    };
    Some(json!({
        "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision }
    }))
}

/// Who asks the user, as the capsule names them: the director, or the project a session is in.
pub fn asker() -> String {
    if director_token().is_empty() {
        sessions::project().unwrap_or_else(|| "Claude".into())
    } else {
        "Huss".into()
    }
}

/// Parses the answer out of an `ask` response.
pub fn answer_of(result: &Value) -> Result<Answer, String> {
    let answer = result
        .get("answer")
        .ok_or_else(|| "no answer in response".to_owned())?;
    serde_json::from_value(answer.clone()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_is_asked_for_only_when_all_of_it_shows() {
        let bash =
            |command: &str| json!({ "tool_name": "Bash", "tool_input": { "command": command } });
        assert_eq!(
            permission_question(&bash("git push\n origin")).as_deref(),
            Some("Run this command? git push origin")
        );
        assert_eq!(permission_question(&bash(&"x".repeat(300))), None);
        let edit = json!({ "tool_name": "Edit", "tool_input": { "file_path": "/a" } });
        assert_eq!(permission_question(&edit), None);
    }

    #[test]
    fn only_a_picked_answer_decides_a_permission() {
        let choice = |index| Answer::Choice {
            index,
            label: String::new(),
        };
        let behavior = |answer: &Answer| {
            decision(answer).map(|d| d["hookSpecificOutput"]["decision"]["behavior"].clone())
        };
        assert_eq!(behavior(&choice(1)), Some("allow".into()));
        assert_eq!(behavior(&choice(2)), Some("deny".into()));
        let said = Answer::Text { text: "yes".into() };
        for unclear in [said, Answer::Cancelled] {
            assert_eq!(behavior(&unclear), None);
        }
    }

    #[test]
    fn a_process_with_a_session_id_is_that_session_whatever_else_it_carries() {
        assert_eq!(token_from("secret", ""), "secret");
        assert_eq!(token_from("secret", "tally-1"), "");
        assert_eq!(token_from("", "tally-1"), "");
        assert_eq!(token_from("", ""), "");
    }

    /// A path of its own for a test's socket or lock.
    fn place(name: &str) -> PathBuf {
        // Short: a socket's path takes no more than about a hundred characters.
        PathBuf::from(format!("/tmp/huss-{}-{name}", std::process::id()))
    }

    const NOW: Duration = Duration::from_millis(600);

    #[test]
    fn a_question_is_asked_again_when_huss_comes_back() {
        let path = place("again.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let place = path.clone();
        let asker = std::thread::spawn(move || {
            ask_until(
                &place,
                &json!({ "question": "Which?" }),
                false,
                Duration::from_secs(10),
                &Cancel::default(),
            )
        });
        // It quits with the question up, and its socket goes with it.
        drop(listener.accept().unwrap());
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let listener = UnixListener::bind(&path).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        assert!(line.contains("Which?"));
        let reply = json!({ "id": 1, "ok": true, "result": { "answer": "yes" } });
        (&stream)
            .write_all(format!("{reply}\n").as_bytes())
            .unwrap();
        assert_eq!(asker.join().unwrap().unwrap()["answer"], "yes");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_question_does_not_wait_for_ever_or_after_a_refusal() {
        let path = place("away.sock");
        let ask = |wait| ask_until(&path, &json!({}), wait, NOW, &Cancel::default());
        let start = Instant::now();
        assert_eq!(ask(false), Err("Huss is not running".into()));
        assert!(start.elapsed() < NOW);
        assert_eq!(ask(true), Err("Huss is not running".into()));
        assert!(start.elapsed() >= NOW);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let reply = json!({ "id": 1, "ok": false, "error": "the question is empty" });
            stream.write_all(format!("{reply}\n").as_bytes()).unwrap();
        });
        assert_eq!(ask(true), Err("the question is empty".into()));
        server.join().unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_question_is_taken_away_when_its_asker_leaves() {
        let (events, incoming) = channel();
        let (commands, _jobs) = channel();
        let context = Context {
            events,
            commands,
            director: director::Link::idle("token"),
        };
        let (client, server) = UnixStream::pair().unwrap();
        let handler = std::thread::spawn(move || handle(server, context));
        let line = json!({ "id": 1, "method": "ask", "params": { "question": "Which?" } });
        (&client).write_all(format!("{line}\n").as_bytes()).unwrap();
        let Ok(Event::Ask(ask)) = incoming.recv() else {
            panic!("a question");
        };
        // Still there: the question stays.
        assert!(incoming.recv_timeout(2 * RETRY).is_err());
        drop(client);
        assert_eq!(incoming.recv(), Ok(Event::AskGone(ask.id)));
        assert!(!ask::pending().lock().unwrap().contains_key(&ask.id));
        let _ = handler.join();
    }

    #[test]
    fn a_batch_of_questions_goes_to_the_capsule_and_its_answers_come_back_together() {
        let (events, incoming) = channel();
        let (commands, _jobs) = channel();
        let context = Context {
            events,
            commands,
            director: director::Link::idle("token"),
        };
        let (client, server) = UnixStream::pair().unwrap();
        let handler = std::thread::spawn(move || handle(server, context));
        let line = json!({
            "id": 1,
            "method": "ask",
            "params": {
                "questions": [
                    { "question": "Browser?", "options": ["Safari", "Zen"] },
                    { "question": "Why?" }
                ]
            }
        });
        (&client).write_all(format!("{line}\n").as_bytes()).unwrap();
        let Ok(Event::AskBatch(batch)) = incoming.recv() else {
            panic!("a batch");
        };
        assert_eq!(batch.questions.len(), 2);
        assert_ne!(batch.questions[0].id, batch.questions[1].id);
        // Nothing goes back until the user submits every answer together.
        assert!(incoming.recv_timeout(2 * RETRY).is_err());
        let submitted = Answer::Submitted {
            answers: vec![
                ask::Answered {
                    question: "Browser?".into(),
                    answer: Answer::Choice {
                        index: 1,
                        label: "Safari".into(),
                    },
                },
                ask::Answered {
                    question: "Why?".into(),
                    answer: Answer::Text {
                        text: "because".into(),
                    },
                },
            ],
        };
        ask::resolve(batch.id, submitted.clone());
        let mut reply = String::new();
        {
            let mut reader = BufReader::new(&client);
            reader.read_line(&mut reply).unwrap();
        }
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply["ok"], true);
        assert_eq!(answer_of(&reply["result"]).unwrap(), submitted);
        drop(client);
        let _ = handler.join();
    }

    #[test]
    fn a_question_can_be_called_off() {
        let path = place("off.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let cancel = std::sync::Arc::new(Cancel::default());
        let (place, held) = (path.clone(), cancel.clone());
        let asker = std::thread::spawn(move || {
            ask_until(&place, &json!({}), true, Duration::from_secs(10), &held)
        });
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut line).unwrap();
        cancel.cancel();
        assert!(asker.join().unwrap().is_err());
        line.clear();
        assert_eq!(reader.read_line(&mut line).unwrap(), 0, "it hung up");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_one_huss_holds_the_lock() {
        let path = place("lock");
        assert_eq!(lock(&path), Ok(true));
        assert_eq!(lock(&path), Ok(false));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_report_is_passed_on_and_answered_at_once() {
        let (events, incoming) = channel();
        let (commands, _jobs) = channel();
        let context = Context {
            events,
            commands,
            director: director::Link::idle("token"),
        };
        let send = |params: Value| {
            answer(
                Request {
                    id: 7,
                    method: "report".into(),
                    params,
                },
                &context,
                &|| false,
            )
        };
        assert!(send(json!({ "summary": " Opened\nSafari " })).ok);
        assert_eq!(
            incoming.try_recv(),
            Ok(Event::Report("Opened Safari".into()))
        );
        assert!(!send(json!({ "summary": "  " })).ok);
        assert!(!send(json!({})).ok);
        assert!(incoming.try_recv().is_err());
    }

    #[test]
    fn a_report_for_an_unknown_session_is_shown_as_a_plain_report() {
        let (events, incoming) = channel();
        let (commands, _jobs) = channel();
        let context = Context {
            events,
            commands,
            director: director::Link::idle("token"),
        };
        let response = answer(
            Request {
                id: 1,
                method: "report".into(),
                params: json!({ "summary": "done", "session": "no-such-session-1" }),
            },
            &context,
            &|| false,
        );
        assert!(response.ok);
        assert_eq!(incoming.try_recv(), Ok(Event::Report("done".into())));
    }

    #[test]
    fn only_the_director_answers_a_command() {
        let (events, _incoming) = channel();
        let (commands, _jobs) = channel();
        let context = Context {
            events,
            commands,
            director: director::Link::idle("token"),
        };
        let send = |params: Value| {
            answer(
                Request {
                    id: 1,
                    method: "answer_command".into(),
                    params,
                },
                &context,
                &|| false,
            )
        };
        assert!(
            !send(json!({ "command": 7, "answer": "Done." })).ok,
            "needs the director token"
        );
        assert!(!send(json!({ "director": "token" })).ok, "needs a command");
        assert!(
            !send(json!({ "director": "token", "command": 7, "answer": " " })).ok,
            "needs an answer"
        );
        assert!(send(json!({ "director": "token", "command": 7, "answer": "Done." })).ok);
    }
}
