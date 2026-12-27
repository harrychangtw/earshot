//! `earshot mcp`: a small MCP server on stdio that gives Claude sessions Earshot's tools — asking
//! the user a question on the capsule, reporting what was done and running Earshot's fixed actions.
//! The director alone also gets tools for the sessions it started, run directly (see `sessions`).
//! Every other tool call is a request over the local socket to the running app.

use crate::ipc;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

/// Serves MCP on stdin and stdout until the client closes stdin.
pub fn serve() -> Result<(), String> {
    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        // Notifications have no id and get no answer.
        let Some(id) = message.get("id").cloned() else {
            continue;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method.as_str() {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2025-06-18");
                write(
                    &stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": version,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "earshot", "version": env!("CARGO_PKG_VERSION") }
                        }
                    }),
                );
            }
            "ping" => write(
                &stdout,
                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            ),
            "tools/list" => {
                write(
                    &stdout,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tools() } }),
                );
                tell_ready();
            }
            "tools/call" => {
                let stdout = stdout.clone();
                // A call may block on the user for as long as they take; other calls (or a
                // cancel notification) still arrive on stdin meanwhile.
                let _ = std::thread::Builder::new()
                    .name("earshot-mcp-call".into())
                    .spawn(move || {
                        let reply = match call(&params) {
                            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                            Err((code, message)) => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": code, "message": message }
                            }),
                        };
                        write(&stdout, &reply);
                    });
            }
            _ => write(
                &stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("unknown method {method}") }
                }),
            ),
        }
    }
    Ok(())
}

/// Tells Earshot that its director has its tools now, so its first command can go in.
fn tell_ready() {
    let director = ipc::director_token();
    if director.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        // Claude still has to read the list.
        std::thread::sleep(std::time::Duration::from_millis(250));
        let event = json!({ "hook_event_name": crate::director::READY });
        let _ = ipc::request("hook", json!({ "director": director, "event": event }));
    });
}

fn write(stdout: &Arc<Mutex<std::io::Stdout>>, value: &Value) {
    let mut out = stdout.lock().unwrap();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

type RpcResult = Result<Value, (i64, String)>;

fn call(params: &Value) -> RpcResult {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or((-32602, "no tool name".to_owned()))?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if name == "ask_user" {
        return Ok(text_result(ask(&arguments)));
    }
    if name == "report_status" {
        return Ok(text_result(report(&arguments)));
    }
    if crate::sessions::NAMES.contains(&name) {
        return Ok(text_result(session_tool(name, &arguments)));
    }
    if !action_tools().contains(&name) {
        return Err((-32602, format!("unknown tool {name}")));
    }
    let params = json!({
        "name": name,
        "arguments": arguments,
        "director": ipc::director_token()
    });
    match ipc::request("act", params) {
        Ok(result) => {
            let message = result
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Done.")
                .to_owned();
            Ok(text_result(Ok(message)))
        }
        Err(e) => Ok(text_result(Err(e))),
    }
}

/// Asks the user on the capsule and waits for the answer.
fn ask(arguments: &Value) -> Result<String, String> {
    let question = arguments
        .get("question")
        .and_then(Value::as_str)
        .ok_or_else(|| "question is required".to_owned())?;
    let options = arguments
        .get("options")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| match item {
                    Value::String(text) => Ok(text.clone()),
                    _ => Err("options must be strings".to_owned()),
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let allow_free_text = arguments
        .get("allow_free_text")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let director = ipc::director_token();
    let result = ipc::request(
        "ask",
        json!({
            "source": ipc::asker(),
            "question": question,
            "options": options,
            "allow_free_text": allow_free_text,
            "director": director
        }),
    )?;
    let answer = ipc::answer_of(&result)?;
    Ok(answer.describe())
}

/// Shows one line about what was done, without waiting for the user.
fn report(arguments: &Value) -> Result<String, String> {
    let summary = arguments
        .get("summary")
        .and_then(Value::as_str)
        .ok_or_else(|| "summary is required".to_owned())?;
    ipc::request("report", json!({ "summary": summary }))?;
    Ok("Reported.".into())
}

/// Runs a tool that reads or steers other sessions, for the director only: the sessions it starts
/// have no director token.
fn session_tool(name: &str, arguments: &Value) -> Result<String, String> {
    session_tool_for(name, arguments, !ipc::director_token().is_empty())
}

fn session_tool_for(name: &str, arguments: &Value, director: bool) -> Result<String, String> {
    if !director {
        return Err("only Earshot's director can reach other sessions".into());
    }
    crate::sessions::call(name, arguments)
}

fn text_result(result: Result<String, String>) -> Value {
    match result {
        Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
        Err(text) => json!({
            "content": [{ "type": "text", "text": text }],
            "isError": true
        }),
    }
}

fn action_tools() -> [&'static str; 9] {
    [
        "remember",
        "forget",
        "open_app",
        "open_url",
        "full_screen",
        "open_tmux_session",
        "search_ai_mode",
        "run_raycast_script",
        "start_claude_session",
    ]
}

/// The tools offered to this session: the tools for other sessions are added only for the
/// director, which has a director token.
fn tools() -> Value {
    let director = !ipc::director_token().is_empty();
    tools_for(director)
}

fn tools_for(director: bool) -> Value {
    let mut tools = json!([
        {
            "name": "ask_user",
            "description": "Ask the user a question on the capsule near the bottom of their screen and wait for the answer. Use this whenever you need a decision, a missing detail or confirmation before acting — and not when the request is already clear. Put the context needed to choose in the question text itself. Give 1 to 4 options only when the answer is a choice, each a short label of a few words, under about 40 characters, never a sentence, the one you recommend first: the user picks one with keys 1-4, or holds right Shift and speaks, and can also dismiss the question with Esc. The call returns once the user answers or dismisses it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string", "description": "The question, short and plain, in one or two sentences." },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Up to 4 short option labels, a few words each and under about 40 characters, in the order shown to the user, the recommended one first."
                    },
                    "allow_free_text": { "type": "boolean", "description": "Whether a spoken answer that is not one of the options is allowed. Defaults to true." }
                },
                "required": ["question"]
            }
        },
        {
            "name": "report_status",
            "description": "Tell the user in one short line what was just done. It appears as a small circle near the bottom of their screen for about 15 seconds and shows the line when they point at it. Call it after each action, once the action's result is back. It returns at once and the user cannot answer it: to ask something use ask_user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string", "description": "What was done, in the past tense and at most 80 characters, for example \"Opened Safari\" or \"Could not find a folder called tally\"." }
                },
                "required": ["summary"]
            }
        },
        {
            "name": "remember",
            "description": "Keep one fact about the user for later voice commands, such as which site they call the dashboard or which browser they prefer. For Earshot's director only. Never keep passwords, keys or other secrets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note": { "type": "string", "description": "The fact in one plain sentence, at most 200 characters." }
                },
                "required": ["note"]
            }
        },
        {
            "name": "forget",
            "description": "Drop a note that was kept with remember. For Earshot's director only.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note": { "type": "string", "description": "The note, word for word." }
                },
                "required": ["note"]
            }
        },
        {
            "name": "open_app",
            "description": "Open a macOS application by its name, for example Safari, Obsidian, Slack or Calculator.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "The application's name." }
                },
                "required": ["app"]
            }
        },
        {
            "name": "open_url",
            "description": "Open a web address in a new tab or window of a browser: Zen by default, or the named app such as Safari. Only http or https addresses.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "A full http or https URL." },
                    "app": { "type": "string", "description": "The browser to open it in, for example Safari. Omit for Zen." }
                },
                "required": ["url"]
            }
        },
        {
            "name": "full_screen",
            "description": "Bring an app to the front and toggle full screen for its window. Use after opening or navigating the app.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "The application's name, for example Safari." }
                },
                "required": ["app"]
            }
        },
        {
            "name": "open_tmux_session",
            "description": "Open a new Ghostty window attached to a tmux session that is already running. Without a name it opens the only session, or answers with the names of all of them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session's name. Omit when unknown." }
                }
            }
        },
        {
            "name": "search_ai_mode",
            "description": "Open Google AI Mode in a new tab in Zen for this search query. Use when the user asks to search, google or look something up.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "The search query." }
                },
                "required": ["query"]
            }
        },
        {
            "name": "run_raycast_script",
            "description": "Run one of the listed Raycast script commands on this Mac. Use only when the user clearly asks for a listed script. Pass the script's arguments in order when it declares any.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "script": { "type": "string", "description": "A script title or file name from the Raycast list." },
                    "arguments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Arguments for the script, in order."
                    }
                },
                "required": ["script"]
            }
        },
        {
            "name": "start_claude_session",
            "description": "Start Claude (claude-roost) in one of the listed project folders. By default it opens an interactive session in a terminal the user can watch and steer, with `prompt` as its first message. Use mode \"oneshot\" only when the user asks for a background or one-shot run: it closes when the task finishes. Returns the session's id, for read_session and message_session. The user gets a report when it finishes. Use only when the user clearly asks for Claude or for a task in a named project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "folder": { "type": "string", "description": "A folder name or path from the project list." },
                    "prompt": { "type": "string", "description": "The task, as a clear instruction. Required for mode \"oneshot\"; omit for an interactive session when no task was given." },
                    "mode": { "type": "string", "enum": ["session", "oneshot"], "description": "\"session\" (the default) opens an interactive Claude session; \"oneshot\" runs the task out of sight and closes when it finishes." }
                },
                "required": ["folder"]
            }
        }
    ]);
    if director && let Some(list) = tools.as_array_mut() {
        list.extend(crate::sessions::definitions());
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_names(tools: &Value) -> Vec<String> {
        tools
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_tools_include_asking_and_app_control() {
        let tools = tools_for(false);
        let names = tool_names(&tools);
        let base = [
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
        ];
        assert_eq!(names, base);
        for tool in tools.as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            if name == "ask_user" || name == "report_status" {
                continue;
            }
            assert!(action_tools().contains(&name), "{name}");
        }
    }

    #[test]
    fn the_director_gets_the_session_tools_but_other_sessions_do_not() {
        let tools = tools_for(true);
        let names = tool_names(&tools);
        let expected: Vec<String> = [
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
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(names, expected);
        assert_eq!(names.len(), crate::director::TOOLS.len());
        assert!(
            names
                .iter()
                .all(|name| crate::director::TOOLS.contains(&name.as_str()))
        );
        let last: Vec<&str> = names[names.len() - crate::sessions::NAMES.len()..]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(last, crate::sessions::NAMES);
        let denied = session_tool_for("read_session", &json!({}), false).unwrap_err();
        assert!(denied.contains("director"), "{denied}");
    }

    #[test]
    fn text_results_mark_errors() {
        assert_eq!(
            text_result(Ok("ok".into())),
            json!({ "content": [{ "type": "text", "text": "ok" }] })
        );
        let error = text_result(Err("no".into()));
        assert_eq!(error["isError"], true);
        assert_eq!(error["content"][0]["text"], "no");
    }
}
