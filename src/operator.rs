//! The Mac operator: runs one rough computer-use goal as a child process that speaks one JSON
//! object per line (`caddy operate --json --goal "<goal>"`). Its steps are passed on as activity,
//! its questions go on the capsule through the same path as `ask_user`, and when it is done the
//! director is woken with its summary so it can tell the user. Only one operator runs at a time.

use crate::ask::{self, Answer, Draft};
use crate::command::{augmented_path, clip, one_line, resolve_program};
use crate::config::Commands;
use crate::reports::DotState;
use crate::session::Event;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest step line shown.
const STEP_TEXT: usize = 80;
/// How long the operator's process may take to exit after it says it is done.
const EXIT_WAIT: Duration = Duration::from_secs(5);
/// How long a stopped operator's process may take to exit after SIGTERM.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// The configured operator command with its program found, or `None` when it is off or not
/// installed.
pub fn program(config: &Commands) -> Option<(PathBuf, Vec<String>)> {
    let (program, args) = config.operator_command.split_first()?;
    let program = resolve_program(program).ok()?;
    Some((program, args.to_vec()))
}

/// Whether the operator can be started with `config`.
pub fn available(config: &Commands) -> bool {
    program(config).is_some()
}

/// The running operator, or the one this handle will start. Clones share it, so the director can
/// stop what the command worker started.
#[derive(Clone)]
pub struct Operator {
    inner: Arc<Inner>,
}

struct Inner {
    command: Vec<String>,
    events: Sender<Event>,
    current: Mutex<Option<Arc<Active>>>,
    next: AtomicU64,
}

struct Active {
    id: u64,
    pid: u32,
    /// Writes the user's answers to the operator, and closes its stdin to stop it.
    stdin: Mutex<Option<ChildStdin>>,
    /// The question waiting for an answer now, so stopping can dismiss it.
    ask: Mutex<Option<u64>>,
    stopped: AtomicBool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let current = self
            .current
            .lock()
            .ok()
            .and_then(|mut current| current.take());
        if let Some(active) = current {
            stop_active(&active);
        }
    }
}

impl Operator {
    pub fn new(command: Vec<String>, events: Sender<Event>) -> Operator {
        Operator {
            inner: Arc::new(Inner {
                command,
                events,
                current: Mutex::new(None),
                next: AtomicU64::new(1),
            }),
        }
    }

    /// The id of the operator running now, if any.
    #[cfg(test)]
    pub fn running(&self) -> Option<u64> {
        self.inner
            .current
            .lock()
            .ok()
            .and_then(|current| current.as_ref().map(|active| active.id))
    }

    /// The process id of the operator running now, if any.
    #[cfg(test)]
    pub fn pid(&self) -> Option<u32> {
        self.inner
            .current
            .lock()
            .ok()
            .and_then(|current| current.as_ref().map(|active| active.pid))
    }

    /// Starts one operator for `goal`, passing its steps on for command `origin`, and calls
    /// `wake` with the notice once it is done. Returns the operator's id at once.
    pub fn start(
        &self,
        goal: &str,
        origin: u64,
        wake: impl Fn(String) + Send + 'static,
    ) -> Result<u64, String> {
        let goal = goal.trim();
        if goal.is_empty() {
            return Err("the Mac operator needs a goal".into());
        }
        let (program, args) = self.parts()?;
        let mut current = self
            .inner
            .current
            .lock()
            .map_err(|_| "the Mac operator is busy".to_owned())?;
        if let Some(active) = current.as_ref() {
            return Err(format!(
                "another Mac task is still running (id {}); only one operator runs at a time",
                active.id
            ));
        }
        let mut command = Process::new(&program);
        for (name, _) in std::env::vars_os() {
            if let Some(name) = name.to_str()
                && inherited(name)
            {
                command.env_remove(name);
            }
        }
        command
            .args(&args)
            .arg("--goal")
            .arg(goal)
            .env("PATH", augmented_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|e| format!("could not start the Mac operator: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let id = self.inner.next.fetch_add(1, Ordering::SeqCst);
        let active = Arc::new(Active {
            id,
            pid: child.id(),
            stdin: Mutex::new(stdin),
            ask: Mutex::new(None),
            stopped: AtomicBool::new(false),
        });
        *current = Some(active.clone());
        drop(current);
        let _ = self.inner.events.send(Event::OperatorDot {
            id,
            state: DotState::Working,
            line: format!("Mac task: {}", clip(&one_line(goal), 60)),
        });
        let events = self.inner.events.clone();
        let inner = self.inner.clone();
        let monitor_active = active.clone();
        std::thread::Builder::new()
            .name("huss-operator".into())
            .spawn(move || {
                if let Some(stdout) = stdout {
                    monitor(stdout, &mut child, &monitor_active, origin, &events, &wake);
                } else {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = events.send(Event::OperatorDot {
                        id,
                        state: DotState::Failed,
                        line: "it gave no output".into(),
                    });
                    wake(failure_note(id, "it gave no output"));
                }
                clear(&inner, id);
            })
            .map_err(|e| format!("could not start the Mac operator: {e}"))?;
        Ok(id)
    }

    /// Stops the operator running now, if any. Returns whether there was one.
    pub fn stop(&self) -> bool {
        let active = self
            .inner
            .current
            .lock()
            .ok()
            .and_then(|current| current.clone());
        let Some(active) = active else {
            return false;
        };
        if active.stopped.swap(true, Ordering::SeqCst) {
            return false;
        }
        stop_active(&active);
        true
    }

    fn parts(&self) -> Result<(PathBuf, Vec<String>), String> {
        let (program, args) = self
            .inner
            .command
            .split_first()
            .ok_or("the Mac operator is not configured")?;
        let program = resolve_program(program)
            .map_err(|_| format!("the Mac operator is not installed ({program})"))?;
        Ok((program, args.to_vec()))
    }
}

/// Whether `name` is a variable the operator must not inherit from Huss or a Claude session.
fn inherited(name: &str) -> bool {
    ["CLAUDE", "ANTHROPIC", "HUSS", crate::legacy::PREFIX]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Closes the operator's stdin and sends SIGTERM, so it stops promptly and releases input.
fn stop_active(active: &Active) {
    if let Some(id) = active.ask.lock().ok().and_then(|mut ask| ask.take()) {
        ask::resolve(id, Answer::Cancelled);
    }
    if let Ok(mut stdin) = active.stdin.lock() {
        let _ = stdin.take();
    }
    // SAFETY: a plain kill of our own child process.
    unsafe {
        libc::kill(active.pid as i32, libc::SIGTERM);
    }
}

fn clear(inner: &Inner, id: u64) {
    if let Ok(mut current) = inner.current.lock()
        && current.as_ref().is_some_and(|active| active.id == id)
    {
        *current = None;
    }
}

fn monitor(
    stdout: impl std::io::Read + Send + 'static,
    child: &mut Child,
    active: &Active,
    origin: u64,
    events: &Sender<Event>,
    wake: &impl Fn(String),
) {
    // Read on a thread of its own so a stop is seen even while the operator says nothing: one
    // that ignores SIGTERM would otherwise hold the read open and never be killed.
    let (lines, incoming) = channel::<String>();
    let _ = std::thread::Builder::new()
        .name("huss-operator-out".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
    let mut done: Option<(bool, String)> = None;
    loop {
        if active.stopped.load(Ordering::SeqCst) {
            break;
        }
        match incoming.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match value.get("event").and_then(Value::as_str) {
                    Some("step") => {
                        let text = value
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let text = clip(&one_line(text), STEP_TEXT);
                        if !text.is_empty() {
                            let _ = events.send(Event::Progress {
                                id: origin,
                                text: text.clone(),
                            });
                            let _ = events.send(Event::OperatorDot {
                                id: active.id,
                                state: DotState::Working,
                                line: text,
                            });
                        }
                    }
                    Some("ask") => ask_operator(&value, active, events),
                    Some("done") => {
                        let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
                        let summary = value
                            .get("summary")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim()
                            .to_owned();
                        done = Some((ok, summary));
                        break;
                    }
                    _ => {}
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let stopped = active.stopped.load(Ordering::SeqCst);
    let status = wait_exit(child, if stopped { STOP_WAIT } else { EXIT_WAIT });
    if stopped {
        let _ = events.send(Event::OperatorDot {
            id: active.id,
            state: DotState::Done,
            line: "Stopped".into(),
        });
        return;
    }
    let (state, line, note) = match done {
        Some((true, summary)) if status.is_some_and(|status| status.success()) => {
            let line = or_default(&summary, "Done").to_owned();
            (DotState::Done, line, success_note(active.id, &summary))
        }
        Some((false, summary)) => {
            let reason = or_default(&summary, "it reported a failure");
            (
                DotState::Failed,
                reason.to_owned(),
                failure_note(active.id, reason),
            )
        }
        Some((true, _)) => {
            let reason = "it did not exit cleanly";
            (
                DotState::Failed,
                reason.to_owned(),
                failure_note(active.id, reason),
            )
        }
        None => {
            let reason = "it stopped without finishing";
            (
                DotState::Failed,
                reason.to_owned(),
                failure_note(active.id, reason),
            )
        }
    };
    let _ = events.send(Event::OperatorDot {
        id: active.id,
        state,
        line,
    });
    wake(note);
}

fn ask_operator(value: &Value, active: &Active, events: &Sender<Event>) {
    let question_id = value.get("id").and_then(Value::as_u64).unwrap_or_default();
    let question = value
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let options = value
        .get("options")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let draft = Draft {
        source: "Huss".into(),
        question: question.to_owned(),
        options,
        allow_free_text: true,
        owner: None,
        questions: Vec::new(),
    };
    let Ok(ask::Prepared::One(ask)) = ask::prepare(draft) else {
        send_answer(active, question_id, &Answer::Cancelled);
        return;
    };
    let rx = ask::wait_for(ask.id);
    if let Ok(mut waiting) = active.ask.lock() {
        *waiting = Some(ask.id);
    }
    if events.send(Event::Ask(ask.clone())).is_err() {
        ask::forget(ask.id);
        if let Ok(mut waiting) = active.ask.lock() {
            *waiting = None;
        }
        send_answer(active, question_id, &Answer::Cancelled);
        return;
    }
    let answer = loop {
        if active.stopped.load(Ordering::SeqCst) {
            ask::forget(ask.id);
            break None;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(answer) => break Some(answer),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                ask::forget(ask.id);
                break None;
            }
        }
    };
    if let Ok(mut waiting) = active.ask.lock() {
        *waiting = None;
    }
    match answer {
        Some(answer) => send_answer(active, question_id, &answer),
        // A stopped operator is on its way out; any other lost question is still answered no.
        None if !active.stopped.load(Ordering::SeqCst) => {
            send_answer(active, question_id, &Answer::Cancelled)
        }
        None => {}
    }
}

/// Writes one answer line to the operator, so every question it asks gets an answer.
fn send_answer(active: &Active, question: u64, answer: &Answer) {
    let line = answer_json(question, answer);
    if let Ok(mut stdin) = active.stdin.lock()
        && let Some(stdin) = stdin.as_mut()
    {
        let _ = writeln!(stdin, "{line}");
        let _ = stdin.flush();
    }
}

/// The answer in the contract's line: the number of the operator's question, and the option's
/// label or the spoken words. A dismissed question has an empty text, which means no.
fn answer_json(question: u64, answer: &Answer) -> Value {
    let text = match answer {
        Answer::Choice { label, .. } => label.as_str(),
        Answer::Text { text } => text.as_str(),
        Answer::Cancelled | Answer::Submitted { .. } => "",
    };
    json!({ "answer": question, "text": text })
}

fn wait_exit(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if started.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
}

fn success_note(id: u64, summary: &str) -> String {
    let summary = summary.trim_end_matches('.');
    if summary.is_empty() {
        format!(
            "[Huss notice, not a spoken command] The Mac operator finished (id {id}). Tell the \
             user it is done."
        )
    } else {
        format!(
            "[Huss notice, not a spoken command] The Mac operator finished (id {id}): {summary}. \
             Tell the user how it went."
        )
    }
}

fn failure_note(id: u64, reason: &str) -> String {
    format!(
        "[Huss notice, not a spoken command] The Mac operator failed (id {id}): {}. Tell the \
         user what went wrong and what they can do next.",
        one_line(reason)
    )
}

fn or_default<'a>(text: &'a str, default: &'a str) -> &'a str {
    if text.is_empty() { default } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn script(body: &str) -> Vec<String> {
        vec!["/bin/sh".into(), "-c".into(), body.into()]
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let started = Instant::now();
        while !condition() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(condition());
    }

    /// The next event from `incoming` that `wanted` accepts.
    fn until(
        incoming: &std::sync::mpsc::Receiver<Event>,
        wanted: impl Fn(&Event) -> bool,
    ) -> Event {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            let Ok(event) = incoming.recv_timeout(Duration::from_secs(5)) else {
                break;
            };
            if wanted(&event) {
                return event;
            }
        }
        panic!("the event did not come");
    }

    fn dot(id: u64, state: DotState) -> impl Fn(&Event) -> bool {
        move |event| {
            matches!(event, Event::OperatorDot { id: other, state: other_state, .. }
            if *other == id && *other_state == state)
        }
    }

    #[test]
    fn steps_are_passed_on_and_done_wakes_the_director_with_the_summary() {
        let (events, incoming) = channel();
        let (woke, notes) = channel();
        let operator = Operator::new(
            script(
                r#"printf '%s\n' '{"event":"plan","actions":["Open Settings","Reconnect"]}' '{"event":"step","text":"Pressed Settings…"}' '{"event":"done","ok":true,"summary":"Breadcrumbs is connected again."}'"#,
            ),
            events,
        );
        let id = operator
            .start("Reconnect Breadcrumbs", 7, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        assert_eq!(id, 1);
        assert!(matches!(
            until(&incoming, dot(1, DotState::Working)),
            Event::OperatorDot { id: 1, state: DotState::Working, line } if line == "Mac task: Reconnect Breadcrumbs"
        ));
        assert_eq!(
            until(&incoming, |event| matches!(event, Event::Progress { .. })),
            Event::Progress {
                id: 7,
                text: "Pressed Settings…".into(),
            }
        );
        assert!(matches!(
            until(&incoming, |event| matches!(
                event,
                Event::OperatorDot { state: DotState::Working, line, .. }
                    if line == "Pressed Settings…"
            )),
            Event::OperatorDot { .. }
        ));
        assert!(matches!(
            until(&incoming, dot(1, DotState::Done)),
            Event::OperatorDot { id: 1, state: DotState::Done, line }
                if line == "Breadcrumbs is connected again."
        ));
        let note = notes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(note.contains("Breadcrumbs is connected again."), "{note}");
        assert!(note.contains("Tell the user"), "{note}");
        wait_until(|| operator.running().is_none());
    }

    #[test]
    fn questions_go_on_the_capsule_and_the_answer_goes_back() {
        let dir = std::env::temp_dir();
        let answer_path = dir.join(format!(
            "huss-operator-answer-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&answer_path);
        let body = format!(
            r#"printf '%s\n' '{{"event":"ask","id":1,"question":"Send this message to Ann?","options":["Send it","Wait"]}}'
IFS= read -r line
printf '%s' "$line" > '{}'
printf '%s\n' '{{"event":"done","ok":true,"summary":"Drafted it."}}'"#,
            answer_path.display()
        );
        let (events, incoming) = channel();
        let (woke, notes) = channel();
        let operator = Operator::new(script(&body), events);
        operator
            .start("Draft a message to Ann", 3, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        let Event::Ask(ask) = until(&incoming, |event| matches!(event, Event::Ask(_))) else {
            panic!("expected a question");
        };
        assert_eq!(ask.question, "Send this message to Ann?");
        assert_eq!(ask.options, ["Send it", "Wait"]);
        assert_eq!(ask.owner, None);
        ask::resolve(
            ask.id,
            Answer::Choice {
                index: 2,
                label: "Wait".into(),
            },
        );
        notes.recv_timeout(Duration::from_secs(5)).unwrap();
        let written = std::fs::read_to_string(&answer_path).unwrap();
        assert_eq!(written, r#"{"answer":1,"text":"Wait"}"#);
        let _ = std::fs::remove_file(&answer_path);
    }

    #[test]
    fn a_dismissed_question_comes_back_as_empty_text() {
        assert_eq!(
            answer_json(7, &Answer::Cancelled),
            json!({ "answer": 7, "text": "" })
        );
        assert_eq!(
            answer_json(
                7,
                &Answer::Text {
                    text: "later".into()
                }
            ),
            json!({ "answer": 7, "text": "later" })
        );
        assert_eq!(
            answer_json(
                7,
                &Answer::Choice {
                    index: 1,
                    label: "Send it".into()
                }
            ),
            json!({ "answer": 7, "text": "Send it" })
        );
    }

    #[test]
    fn a_process_that_dies_without_done_is_a_failure() {
        let (events, incoming) = channel();
        let (woke, notes) = channel();
        let operator = Operator::new(
            script(r#"printf '%s\n' '{"event":"step","text":"Opening"}' ; exit 1"#),
            events,
        );
        operator
            .start("Open it", 1, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        let note = notes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            note.contains("failed") && note.contains("without finishing"),
            "{note}"
        );
        assert!(matches!(
            until(&incoming, dot(1, DotState::Failed)),
            Event::OperatorDot { id: 1, state: DotState::Failed, line }
                if line == "it stopped without finishing"
        ));
    }

    #[test]
    fn one_operator_runs_at_a_time_and_stop_ends_it() {
        let (events, incoming) = channel();
        let (woke, notes) = channel();
        let operator = Operator::new(script("exec sleep 30"), events);
        let id = operator
            .start("Wait", 2, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        let refused = operator.start("Something else", 2, |_| {}).unwrap_err();
        assert!(refused.contains("only one"), "{refused}");
        assert!(operator.stop());
        assert!(!operator.stop());
        wait_until(|| operator.running().is_none());
        assert!(notes.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(matches!(
            until(&incoming, dot(1, DotState::Done)),
            Event::OperatorDot { id: 1, state: DotState::Done, line } if line == "Stopped"
        ));
        assert_eq!(id, 1);
    }

    #[test]
    fn a_question_that_cannot_be_prepared_is_answered_no() {
        let path = std::env::temp_dir().join(format!(
            "huss-operator-unprepared-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let body = format!(
            r#"printf '%s\n' '{{"event":"ask","id":1,"question":"   ","options":[]}}'
IFS= read -r line
printf '%s' "$line" > '{}'
printf '%s\n' '{{"event":"done","ok":true,"summary":"Done."}}'"#,
            path.display()
        );
        let (events, _incoming) = channel();
        let (woke, notes) = channel();
        let operator = Operator::new(script(&body), events);
        operator
            .start("Ask", 1, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        notes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"answer":1,"text":""}"#
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_question_that_cannot_be_shown_is_answered_no() {
        let path = std::env::temp_dir().join(format!(
            "huss-operator-unshown-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let body = format!(
            r#"printf '%s\n' '{{"event":"ask","id":1,"question":"Send it?","options":["Send it","Wait"]}}'
IFS= read -r line
printf '%s' "$line" > '{}'
printf '%s\n' '{{"event":"done","ok":true,"summary":"Done."}}'"#,
            path.display()
        );
        let (events, incoming) = channel();
        // With nobody listening for the question, it cannot reach the capsule.
        drop(incoming);
        let (woke, notes) = channel();
        let operator = Operator::new(script(&body), events);
        operator
            .start("Ask", 1, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        notes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"answer":1,"text":""}"#
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_stopped_operator_that_ignores_sigterm_is_killed_and_reaped() {
        let ready =
            std::env::temp_dir().join(format!("huss-operator-ready-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&ready);
        let (events, _incoming) = channel();
        let (woke, _notes) = channel();
        let operator = Operator::new(
            script(&format!(
                "trap '' TERM; if [ \"$1\" = Again ]; then printf '%s\\n' '{{\"event\":\"done\",\"ok\":true,\"summary\":\"Started again.\"}}'; exit 0; fi; touch '{}'; exec sleep 30",
                ready.display()
            )),
            events,
        );
        operator
            .start("Wait", 2, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        // SIGTERM must arrive after the trap is in place.
        wait_until(|| ready.exists());
        let _ = std::fs::remove_file(&ready);
        let pid = operator.pid().unwrap();
        let started = Instant::now();
        assert!(operator.stop());
        wait_until(|| operator.running().is_none());
        assert!(
            started.elapsed() >= STOP_WAIT,
            "stopped too soon: {:?}",
            started.elapsed()
        );
        // A signal of 0 only checks that the process exists, zombie included: it is reaped.
        // SAFETY: a plain existence check of our own child.
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
        assert!(!alive, "operator {pid} was not reaped");
        // A new operator can start after the old one is gone.
        let (woke, notes) = channel();
        let id = operator
            .start("Again", 2, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        assert_eq!(id, 2);
        notes.recv_timeout(Duration::from_secs(5)).unwrap();
        wait_until(|| operator.running().is_none());
    }

    #[test]
    fn the_operator_does_not_inherit_claude_anthropic_or_huss_variables() {
        const NAMES: [&str; 3] = [
            "CLAUDE_TEST_LEAK",
            "ANTHROPIC_TEST_LEAK",
            "HUSS_TEST_LEAK",
        ];
        let names = NAMES;
        struct Restore(&'static [&'static str]);
        impl Drop for Restore {
            fn drop(&mut self) {
                for name in self.0 {
                    // SAFETY: only this test sets these names, and it removes them here.
                    unsafe { std::env::remove_var(name) };
                }
            }
        }
        let _restore = Restore(&NAMES);
        for name in names {
            // SAFETY: as above: these names belong to this test alone.
            unsafe { std::env::set_var(name, "secret") };
        }
        let path =
            std::env::temp_dir().join(format!("huss-operator-env-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let body = format!(
            "env > '{}'\nprintf '%s\\n' '{{\"event\":\"done\",\"ok\":true,\"summary\":\"Done.\"}}'",
            path.display()
        );
        let (events, _incoming) = channel();
        let (woke, notes) = channel();
        let operator = Operator::new(script(&body), events);
        operator
            .start("Check", 1, move |note| {
                let _ = woke.send(note);
            })
            .unwrap();
        notes.recv_timeout(Duration::from_secs(5)).unwrap();
        let seen = std::fs::read_to_string(&path).unwrap();
        for line in seen.lines() {
            let name = line.split('=').next().unwrap_or_default();
            assert!(!inherited(name), "{line}");
        }
        let _ = std::fs::remove_file(&path);
        for name in names {
            assert!(inherited(name), "{name}");
        }
        for name in ["PATH", "HOME", "MY_HUSS", "MY_CLAUDE", "NO_ANTHROPIC"] {
            assert!(!inherited(name), "{name}");
        }
    }

    #[test]
    fn the_program_is_found_or_none() {
        let config = |operator_command: Vec<String>| Commands {
            operator_command,
            ..Commands::default()
        };
        assert!(!available(&config(Vec::new())));
        assert!(!available(&config(vec!["/nonexistent/caddy".into()])));
        assert!(available(&config(vec!["/bin/sh".into()])));
    }
}
