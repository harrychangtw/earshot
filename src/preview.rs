//! `huss preview NAME`: shows one state of the capsule with made-up contents for a few seconds,
//! above where the capsule stands, for a look at the design. It takes no lock, no socket, no keys
//! and no keyboard focus, so the installed app keeps running, and it writes no files. It prints
//! where the capsule is, for `screencapture -R`.

use crate::app;
use crate::ask::Ask;
use crate::feed::{self, Activity};
use crate::monitor::View;
use crate::place;
use crate::session::{AskPhase, QuestionView, ReplyView, Status, Voice};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSScreen};
use serde_json::json;
use std::sync::mpsc::channel;
use std::time::Duration;

const NAMES: &str = "idle, listening, writing, progress, feed, queue, busy, message, question, \
                     open, answering, reply, long, monitor, amiss, answer, dictating, transcribing or tour; with +type or +typed for the box to type in, \
                     +talk to dictate, +grip for the tab, +ghost for a suggestion, \
                     +close to close the box again";
/// How far above its own place the capsule is shown.
const UP: f64 = 260.0;
const SHOWN: Duration = Duration::from_secs(6);

fn after(delay: Duration, work: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, work);
}

fn question(options: &[&str], phase: AskPhase) -> Status {
    Status::Question(QuestionView {
        ask: Ask {
            id: 1,
            source: "huss UI".into(),
            question: "Where should the drag tab go when the capsule is docked?".into(),
            options: options.iter().map(|&option| option.to_owned()).collect(),
            allow_free_text: true,
            owner: None,
        },
        selected: 0,
        phase,
    })
}

fn reply(text: &str) -> Status {
    Status::Reply(ReplyView {
        text: text.into(),
        listening: false,
        collapsed: false,
    })
}

/// The status that `name` stands for; `None` for a bare box to type in.
fn status(name: &str) -> Result<Option<Status>, String> {
    let options = [
        "In the middle of the top edge",
        "At the left end",
        "Nowhere",
    ];
    Ok(Some(match name {
        "idle" | "dictating" | "transcribing" | "tour" => return Ok(None),
        "listening" => Status::Listening,
        "writing" => Status::Writing,
        "progress" | "feed" | "queue" => Status::Progress("Writing release-prompts.md…".into()),
        "busy" => Status::Busy {
            text: "Writing release-prompts.md…".into(),
            voice: Voice::CommandListening,
        },
        "monitor" => Status::Monitor(View::Listening),
        "amiss" => Status::Monitor(View::Quiet("Listening to the microphone only".into())),
        "answer" => Status::Monitor(View::Answer(
            "A process is a running program with its own memory; a thread is a unit of execution \
             inside a process. Threads of the same process share its memory."
                .into(),
        )),
        "message" => Status::Message {
            text: "Copied. Paste it with Command V".into(),
            beep: false,
        },
        "question" => question(&options, AskPhase::Idle),
        "open" => question(&[], AskPhase::Idle),
        "answering" => question(&options, AskPhase::Listening),
        "reply" => reply("The build passed and the app is running again."),
        "long" => reply(
            "The build passed and the installed app is running again. Three things changed:\n\n\
             - The box and the card are one surface.\n- Queued messages are rows you can click.\n\
             - The capsule can be dragged by its tab.",
        ),
        _ => return Err(format!("no preview {name:?}: {NAMES}")),
    }))
}

fn steps() -> Vec<Activity> {
    let files = [
        "src/overlay.rs",
        "src/compose.rs",
        "docs/release-prompts.md",
    ];
    let step = |(at, file): (usize, &&str)| {
        feed::step(&at.to_string(), "Edit", &json!({ "file_path": file })).map(Activity::Began)
    };
    files.iter().enumerate().filter_map(step).collect()
}

pub fn run(name: &str) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let mut parts = name.split('+');
    let state = parts.next().unwrap_or_default().to_owned();
    let extras: Vec<String> = parts.map(str::to_owned).collect();
    let shown = status(&state)?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let (events, _incoming) = channel();
    app::set_up(events, mtm);
    if let Some(screen) = NSScreen::mainScreen(mtm) {
        place::grab();
        place::drag(0.0, UP, screen.visibleFrame());
    }
    let asks = matches!(shown, Some(Status::Question(_)));
    if state == "monitor" || state == "answer" {
        // Someone who speaks in phrases.
        std::thread::spawn(|| {
            for step in 0u32.. {
                let t = f64::from(step) * 0.05;
                let level = 0.12 * (t * 9.0).sin().abs() * (0.4 + (t * 2.3).sin()).max(0.0);
                crate::audio::monitor_heard(&[level as f32]);
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
    if state == "writing" {
        // It only ever follows a recording.
        app::preview(Status::Listening);
    }
    if let Some(shown) = shown {
        app::preview(shown);
    }
    if state == "feed" || state == "queue" {
        let waiting: &[&str] = match state.as_str() {
            "queue" => &["Then open the pull request", "And tell me when CI is green"],
            _ => &[],
        };
        after(Duration::from_millis(50), || {
            app::preview_work(steps(), "3.3k", waiting);
        });
    }
    if state == "dictating" || state == "transcribing" {
        // Into the box, which is open already.
        after(Duration::from_millis(1900), || {
            app::preview(Status::Listening);
        });
        if state == "transcribing" {
            after(Duration::from_millis(2400), || {
                app::preview(Status::Writing)
            });
        }
    }
    if state == "tour" {
        // The box opens by itself, a card joins it and leaves again, and the box closes.
        let at = Duration::from_millis;
        after(at(800), || app::preview_box(None, "Hello"));
        after(at(1800), || app::preview(reply("The build passed.")));
        after(at(2800), || app::preview(Status::Idle));
        after(at(3600), || app::preview(reply("The build passed.")));
        after(at(4400), app::preview_close);
    }
    for extra in extras {
        let draft = match extra.as_str() {
            "type" => "",
            "typed" => {
                "Put it in the middle, but only while the pointer is on the capsule, so it stays out of the way"
            }
            // A dictation over whatever is on show.
            "talk" => {
                after(Duration::from_millis(2300), || {
                    app::preview(Status::Listening)
                });
                continue;
            }
            "close" => {
                after(Duration::from_millis(2300), app::preview_close);
                continue;
            }
            "grip" => {
                after(Duration::from_millis(2500), app::preview_grip);
                continue;
            }
            "ghost" => {
                after(Duration::from_millis(1800), || {
                    app::preview_box(None, "great, now please")
                });
                after(Duration::from_millis(2000), || {
                    app::preview_ghost(" commit the fix and push it")
                });
                continue;
            }
            _ => return Err(format!("no extra {extra:?}: {NAMES}")),
        };
        after(Duration::from_millis(1800), move || {
            app::preview_box(asks.then_some(1), draft);
        });
    }
    after(Duration::from_secs(3), || {
        if let Some((x, y, width, height)) = app::preview_region() {
            println!("{x},{y},{width},{height}");
        }
    });
    after(SHOWN, app::quit);
    app.run();
    Ok(())
}
