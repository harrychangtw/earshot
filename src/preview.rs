//! `huss preview NAME`: shows one state of the capsule with made-up contents for a few seconds,
//! above where the capsule stands, for a look at the design. It takes no lock, no socket, no keys
//! and no keyboard focus, so the installed app keeps running, and it writes no files. It prints
//! where the capsule is, for `screencapture -R`.

use crate::app;
use crate::ask::{Answer, Ask};
use crate::feed::{self, Activity};
use crate::monitor::{Attached, Kind, Said, View};
use crate::place;
use crate::session::{AskPhase, BatchView, For, QuestionView, ReplyView, Status, Voice};
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSScreen};
use serde_json::json;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

const NAMES: &str = "idle, listening, writing, progress, feed, queue, busy, message, question, \
                     batch, submit, open, answering, reply, long, links, monitor, amiss, asking, answer, aside, again, asks, attach, dictating, transcribing or tour; \
                     with +type or +typed for the box to type in, +context for what the monitor \
                     was given, +talk to dictate, +grip for the pointer on the capsule, \
                     +ghost for a suggestion, +close to close the box again, +trace to print the \
                     capsule's size as it changes";
/// How far above its own place the capsule is shown.
const UP: f64 = 260.0;
const SHOWN: Duration = Duration::from_secs(6);

/// What the monitor of a preview has been given.
const CONTEXT: &str = "AMD-ITRI 結案報告";

const QUESTION: &str = "What is the difference between a process and a thread?";
const ANSWER: &str = "A process is a running program with its own memory; a thread is a unit of \
                      execution inside a process. Threads of the same process share its memory.";

fn context() -> Option<Attached> {
    Some(Attached {
        kind: Kind::Folder,
        name: CONTEXT.into(),
    })
}

/// An answer, to the question of [`asking`] or to nobody's.
fn said(text: &str, asked: bool) -> Said {
    Said {
        question: asked.then(|| QUESTION.into()),
        text: text.into(),
    }
}

/// The monitor has heard a question, maybe with the `answer` to an earlier one still up.
fn asking(answer: Option<Said>) -> View {
    View::Answering {
        question: if answer.is_some() {
            "And which of the two is faster to start?".into()
        } else {
            QUESTION.into()
        },
        answer,
    }
}

/// Prints the milliseconds since `start`, and the size of the capsule and of the box to type in on
/// it, whenever they change.
fn trace(start: Instant, last: Option<[(f64, f64); 2]>) {
    let sizes = app::preview_sizes();
    if let Some([capsule, typed]) = sizes.filter(|_| sizes != last) {
        println!(
            "{:5} capsule {} x {}  box {} x {}",
            start.elapsed().as_millis(),
            capsule.0,
            capsule.1,
            typed.0,
            typed.1
        );
    }
    after(Duration::from_millis(4), move || trace(start, sizes));
}

fn after(delay: Duration, work: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, work);
}

fn ask(options: &[&str]) -> Ask {
    Ask {
        id: 1,
        source: "huss UI".into(),
        question: "Where should the drag tab go when the capsule is docked?".into(),
        options: options.iter().map(|&option| option.to_owned()).collect(),
        allow_free_text: true,
        owner: None,
    }
}

fn question(options: &[&str], phase: AskPhase) -> Status {
    Status::Question(QuestionView {
        ask: ask(options),
        selected: 0,
        phase,
        batch: None,
    })
}

/// Question 2 of 4 in a batch, gone back to, with the answer it was given before.
fn batch(options: &[&str]) -> Status {
    Status::Question(QuestionView {
        ask: ask(options),
        selected: 1,
        phase: AskPhase::Idle,
        batch: Some(BatchView {
            index: 1,
            count: 4,
            answered: Some(Answer::Choice {
                index: 2,
                label: "At the left end".into(),
            }),
        }),
    })
}

/// The final submit step of a batch, with every question answered.
fn submit() -> Status {
    Status::Question(QuestionView {
        ask: Ask {
            id: 9,
            source: "huss UI".into(),
            question: "Submit these answers?\n\
                       1. Where should the drag tab go when the capsule is docked? — At the left end\n\
                       2. Which browser do you prefer? — Safari\n\
                       3. Which profile should it open with? — Work\n\
                       4. Should the tab hide itself while you type? — Yes"
                .into(),
            options: vec!["Submit".into(), "Back".into()],
            allow_free_text: false,
            owner: None,
        },
        selected: 0,
        phase: AskPhase::Idle,
        batch: Some(BatchView {
            index: 4,
            count: 4,
            answered: None,
        }),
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
        "asking" => Status::Monitor(asking(None)),
        "again" => Status::Monitor(asking(Some(said(ANSWER, true)))),
        "monitor" | "asks" | "attach" => Status::Monitor(View::Listening),
        "amiss" => Status::Monitor(View::Quiet("Listening to the microphone only".into())),
        "answer" => Status::Monitor(View::Answer(said(ANSWER, true))),
        "aside" => Status::Monitor(View::Answer(said("ITRI is Taiwan's Industrial Technology Research Institute.", false))),
        "message" => Status::Message {
            text: "Copied. Paste it with Command V".into(),
            beep: false,
        },
        "question" => question(&options, AskPhase::Idle),
        "batch" => batch(&options),
        "submit" => submit(),
        "open" => question(&[], AskPhase::Idle),
        "answering" => question(&options, AskPhase::Listening),
        "reply" => reply("The build passed and the app is running again."),
        "long" => reply(
            "The build passed and the installed app is running again. Three things changed:\n\n\
             - The box and the card are one surface.\n- Queued messages are rows you can click.\n\
             - The capsule can be dragged by its tab.",
        ),
        "links" => reply(
            "The notes are on [Notion](https://app.notion.com/p/445ce790c62d81558d1edb9d74c72585?pvs=204), \
             or open https://app.notion.com/p/445ce790c62d81558d1edb9d74c72585?pvs=204 directly.\n\n\
             - The **first** point has `code` in it.\n- The second reads https://example.com/docs.",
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
    let monitors = matches!(shown, Some(Status::Monitor(_)));
    let to = match (asks, monitors) {
        (true, _) => For::Answer(1),
        (_, true) => For::Monitor,
        _ => For::Director,
    };
    if monitors {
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
    match shown {
        Some(Status::Monitor(view)) => {
            let context = context().filter(|_| extras.iter().any(|extra| extra == "context"));
            app::preview_monitor(view, context);
        }
        Some(shown) => app::preview(shown),
        None => {}
    }
    if state == "asks" {
        // A question is heard and answered, and so is another while that answer is up; the last one
        // has no answer.
        let context = context().filter(|_| extras.iter().any(|extra| extra == "context"));
        let views = [
            (1000, asking(None)),
            (2000, View::Answer(said(ANSWER, true))),
            (3000, asking(Some(said(ANSWER, true)))),
            (3800, View::Answer(Said {
                question: Some("And which of the two is faster to start?".into()),
                text: "A thread: it shares the memory that is there already.".into(),
            })),
            (4500, asking(None)),
            (5300, View::Listening),
        ];
        for (at, view) in views {
            after(Duration::from_millis(at), {
                let context = context.clone();
                move || app::preview_monitor(view, context)
            });
        }
    }
    if state == "attach" {
        // The box opens, a context is typed and sent, an answer comes and goes, and the monitor
        // starts to sum up.
        let at = Duration::from_millis;
        after(at(1000), || app::preview_box(For::Monitor, Some(CONTEXT)));
        after(at(2000), app::preview_send);
        after(at(3000), || app::preview_monitor(View::Answer(said(ANSWER, true)), context()));
        after(at(4000), || app::preview_monitor(View::Listening, context()));
        after(at(5000), || {
            app::preview_monitor(View::Busy("Summing up…".into()), None);
        });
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
        after(at(800), || app::preview_box(For::Director, Some("Hello")));
        after(at(1800), || app::preview(reply("The build passed.")));
        after(at(2800), || app::preview(Status::Idle));
        after(at(3600), || app::preview(reply("The build passed.")));
        after(at(4400), app::preview_close);
    }
    for extra in extras {
        let draft = match extra.as_str() {
            // The box shows what the monitor has.
            "type" if to == For::Monitor => None,
            "type" => Some(""),
            "typed" if to == For::Monitor => {
                Some("~/Documents/AMD-ITRI 結案報告\nThis meeting decides what goes in the final report")
            }
            "context" => continue,
            "trace" => {
                trace(Instant::now(), None);
                continue;
            }
            "typed" => Some(
                "Put it in the middle, but only while the pointer is on the capsule, so it stays out of the way",
            ),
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
                    app::preview_box(For::Director, Some("great, now please"))
                });
                after(Duration::from_millis(2000), || {
                    app::preview_ghost(" commit the fix and push it")
                });
                continue;
            }
            _ => return Err(format!("no extra {extra:?}: {NAMES}")),
        };
        after(Duration::from_millis(1800), move || {
            app::preview_box(to, draft);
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
