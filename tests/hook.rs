//! Runs `huss hook` as a process, as Claude's hooks do, against a temporary data folder.

use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const SESSION: &str = "tally-1";

fn sessions_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/huss/sessions")
}

/// Runs `huss hook` with both the session and the director marker set, as a session started
/// from a director's tmux can have them.
fn run_hook(home: &Path, event: &Value) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_huss"))
        .arg("hook")
        .env("HOME", home)
        .env("HUSS_SESSION", SESSION)
        .env("HUSS_DIRECTOR", "director-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{event}\n").as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait().unwrap() {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("huss hook did not finish");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    child.wait_with_output().unwrap()
}

fn record(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn a_hook_run_with_session_and_director_set_updates_the_record() {
    let home = std::env::temp_dir().join(format!("huss-hook-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let dir = sessions_dir(&home);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{SESSION}.json"));
    std::fs::write(
        &path,
        json!({
            "id": SESSION,
            "project": "tally",
            "folder": "/dev/tally",
            "task": "fix the parser",
            "state": "starting",
            "tmux": true,
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(record(&path)["state"], "starting");

    let out = run_hook(
        &home,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "transcript_path": "/t.jsonl",
        }),
    );
    assert!(out.status.success(), "{out:?}");
    let working = record(&path);
    assert_eq!(working["state"], "working");
    assert_eq!(working["transcript"], "/t.jsonl");

    let out = run_hook(
        &home,
        &json!({
            "hook_event_name": "Stop",
            "transcript_path": "/t.jsonl",
            "last_assistant_message": "All tests pass.",
        }),
    );
    assert!(out.status.success(), "{out:?}");
    let done = record(&path);
    assert_eq!(done["state"], "done");
    assert_eq!(done["said"], "All tests pass.");

    let _ = std::fs::remove_dir_all(&home);
}
