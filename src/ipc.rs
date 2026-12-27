//! The local socket Earshot's app listens on. Claude sessions reach it through `earshot mcp`:
//! `ask` puts a question on the capsule and blocks until the user answers; `report` shows one line
//! about what was done and returns at once; `act` runs one of Earshot's fixed actions; `hook` passes on
//! what the director's own hooks report, through `earshot hook`. The hooks of the sessions it started
//! go to `sessions`, and a permission that either needs is asked for on the capsule.

use crate::ask::{self, Answer, Draft};
use crate::command::Job;
use crate::director;
use crate::session::Event;
use crate::sessions;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};

/// Where the app listens. Under the app's data folder, so only this user reaches it.
pub fn socket_path() -> PathBuf {
    crate::config::data_dir().join("earshot.sock")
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
        .name("earshot-ipc".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let context = context.clone();
                let _ = std::thread::Builder::new()
                    .name("earshot-ipc-conn".into())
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
            Ok(request) => answer(request, &context),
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

fn answer(request: Request, context: &Context) -> Response {
    let id = request.id;
    match request.method.as_str() {
        "ask" => match ask(request.params, context) {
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

fn ask(params: Value, context: &Context) -> Result<Value, String> {
    let owner = context
        .director
        .current()
        .filter(|_| context.director.is(token(&params)));
    let draft: Draft = serde_json::from_value(params).map_err(|e| format!("bad ask: {e}"))?;
    let mut ask = ask::prepare(draft)?;
    ask.owner = owner;
    let rx = ask::wait_for(ask.id);
    if context.events.send(Event::Ask(ask.clone())).is_err() {
        ask::forget(ask.id);
        return Err("Earshot is not receiving events".into());
    }
    let answer = rx
        .recv()
        .map_err(|_| "the question was dropped".to_owned())?;
    Ok(json!({ "answer": answer }))
}

fn report(params: Value, context: &Context) -> Result<Value, String> {
    let summary = params
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let line = crate::reports::line(summary)?;
    context
        .events
        .send(Event::Report(line))
        .map_err(|_| "Earshot is not receiving events".to_owned())?;
    // A session the director started has news: wake the director to read it and report back.
    if let Some(id) = params.get("session").and_then(Value::as_str)
        && let Some(notice) = sessions::notice_for(id)
    {
        context.director.wake(notice);
    }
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
        .map_err(|_| "Earshot's command worker is not running".to_owned())?;
    let result = rx
        .recv()
        .map_err(|_| "the action did not finish".to_owned())?;
    match result {
        Ok(message) => Ok(json!({ "message": message })),
        Err(e) => Err(e),
    }
}

/// Sends one request to the running app and waits for its answer.
pub fn request(method: &str, params: Value) -> Result<Value, String> {
    let mut stream =
        UnixStream::connect(socket_path()).map_err(|_| "Earshot is not running".to_owned())?;
    let line = json!({ "id": 1, "method": method, "params": params }).to_string();
    stream
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|e| format!("Earshot did not answer: {e}"))?;
    if reply.trim().is_empty() {
        return Err("Earshot closed the connection".into());
    }
    let response: Value =
        serde_json::from_str(&reply).map_err(|e| format!("bad answer from Earshot: {e}"))?;
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Earshot refused the request")
            .to_owned())
    }
}

/// The director's token, for its own tools and hooks; empty in any other session.
pub fn director_token() -> String {
    std::env::var(director::TOKEN).unwrap_or_default()
}

/// `earshot hook`: passes the event Claude puts on stdin on to the app. It never fails, and prints
/// only the user's answer about a permission: Claude would read anything else as an instruction.
pub fn hook() {
    let Ok(event) = serde_json::from_reader::<_, Value>(std::io::stdin()) else {
        return;
    };
    let session = std::env::var(sessions::SESSION).unwrap_or_default();
    if director_token().is_empty() {
        sessions::hook(&session, &event);
    }
    if event["hook_event_name"] == "PermissionRequest" {
        if let Some(decision) = permission(&event) {
            println!("{decision}");
            if director_token().is_empty() {
                sessions::hook(&session, &json!({ "hook_event_name": "PostToolUse" }));
            }
        }
        return;
    }
    if director_token().is_empty() {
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
    let _ = request(
        "hook",
        json!({ "director": director_token(), "event": kept }),
    );
}

/// Asks the user on the capsule whether Claude may do what `event` asks permission for. `None`
/// leaves the question to Claude's own window.
fn permission(event: &Value) -> Option<Value> {
    let Some(question) = permission_question(event) else {
        let summary = format!("{} needs you in its window", asker());
        let mut report = json!({ "summary": summary });
        // A session's own hook tells the director which one, so it can be woken for it too.
        let session = std::env::var(sessions::SESSION).unwrap_or_default();
        if !session.is_empty() {
            report["session"] = Value::String(session);
        }
        let _ = request("report", report);
        return None;
    };
    let result = request(
        "ask",
        json!({
            "source": asker(),
            "question": question,
            "options": ["Allow once", "Deny"],
            "allow_free_text": false,
            "director": director_token()
        }),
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
        "Earshot".into()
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
}
