//! Questions from Claude sessions to the user: the capsule expands, the user picks an option by
//! number key or answers by voice, and the answer goes back to whoever asked.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

/// The longest question shown on the capsule, in characters.
pub const MAX_QUESTION: usize = 300;
/// The longest option label.
pub const MAX_OPTION: usize = 80;
/// The most options a question may carry.
pub const MAX_OPTIONS: usize = 4;
/// The longest source name shown above the question.
pub const MAX_SOURCE: usize = 40;

/// One question waiting for the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    /// Earshot's number for this question, used to route the answer back.
    pub id: u64,
    /// Who asked, shown above the question; empty when unknown.
    #[serde(default)]
    pub source: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// Whether a spoken or typed answer that is not one of the options is allowed.
    #[serde(default = "yes")]
    pub allow_free_text: bool,
    /// The voice command that owns this question, when the director asked it.
    #[serde(default)]
    pub owner: Option<u64>,
}

fn yes() -> bool {
    true
}

/// How a question was answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    /// The user picked option `index`, counted from 1.
    Choice { index: usize, label: String },
    /// The user answered by voice (or otherwise in their own words).
    Text { text: String },
    /// The user dismissed the question without answering.
    Cancelled,
}

impl Answer {
    /// The answer in words a Claude session reads as the tool result.
    pub fn describe(&self) -> String {
        match self {
            Answer::Choice { index, label } => format!("The user chose option {index}: {label}"),
            Answer::Text { text } => format!("The user answered: {text}"),
            Answer::Cancelled => "The user dismissed the question without answering.".into(),
        }
    }
}

/// The question as it arrives from a client, before Earshot numbers and checks it.
#[derive(Debug, Deserialize)]
pub struct Draft {
    #[serde(default)]
    pub source: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default = "yes")]
    pub allow_free_text: bool,
    #[serde(default)]
    pub owner: Option<u64>,
}

/// Number and trim `draft`, refusing what the capsule cannot show.
pub fn prepare(draft: Draft) -> Result<Ask, String> {
    let question: String = draft
        .question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if question.is_empty() {
        return Err("the question is empty".into());
    }
    let options: Vec<String> = draft
        .options
        .iter()
        .map(|option| option.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    if options.iter().any(String::is_empty) {
        return Err("an option is empty".into());
    }
    if options.len() > MAX_OPTIONS {
        return Err(format!("at most {MAX_OPTIONS} options are shown"));
    }
    let source: String = draft
        .source
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Ok(Ask {
        id: next_id(),
        source: clip(source, MAX_SOURCE),
        question: clip(question, MAX_QUESTION),
        options: options
            .into_iter()
            .map(|option| clip(option, MAX_OPTION))
            .collect(),
        allow_free_text: draft.allow_free_text,
        owner: draft.owner,
    })
}

pub(crate) fn clip(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// Questions waiting for an answer, by id: the session resolves them, the socket thread waits.
pub fn pending() -> &'static Mutex<HashMap<u64, Sender<Answer>>> {
    static PENDING: OnceLock<Mutex<HashMap<u64, Sender<Answer>>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registers `id` and returns the receiver its answer will arrive on.
pub fn wait_for(id: u64) -> Receiver<Answer> {
    let (tx, rx) = channel();
    pending().lock().unwrap().insert(id, tx);
    rx
}

/// Hands `answer` to the thread waiting for question `id`, if anyone still is.
pub fn resolve(id: u64, answer: Answer) {
    if let Some(tx) = pending().lock().unwrap().remove(&id) {
        let _ = tx.send(answer);
    }
}

/// Stops waiting for `id`, for a client that went away before an answer came.
pub fn forget(id: u64) {
    pending().lock().unwrap().remove(&id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(question: &str, options: &[&str]) -> Draft {
        Draft {
            source: "  Claude   Code ".into(),
            question: question.into(),
            options: options.iter().map(|o| (*o).into()).collect(),
            allow_free_text: true,
            owner: None,
        }
    }

    #[test]
    fn prepare_trims_and_numbers_questions() {
        let a = prepare(draft("  Which  profile? ", &[" Work ", "Personal"])).unwrap();
        let b = prepare(draft("Another?", &[])).unwrap();
        assert_eq!(a.question, "Which profile?");
        assert_eq!(a.options, ["Work", "Personal"]);
        assert_eq!(a.source, "Claude Code");
        assert!(b.id > a.id);
        assert!(a.allow_free_text);
        assert_eq!(a.owner, None);
    }

    #[test]
    fn prepare_refuses_empty_and_oversized() {
        assert!(prepare(draft("   ", &[])).is_err());
        assert!(prepare(draft("Pick", &["one", " "])).is_err());
        assert!(prepare(draft("Pick", &["1", "2", "3", "4", "5"])).is_err());
        let long = "a".repeat(MAX_QUESTION + 50);
        let ask = prepare(draft(&long, &[])).unwrap();
        assert_eq!(ask.question.chars().count(), MAX_QUESTION);
        assert!(ask.question.ends_with('…'));
    }

    #[test]
    fn an_answer_resolves_only_once() {
        let ask = prepare(draft("Pick", &["one", "two"])).unwrap();
        let rx = wait_for(ask.id);
        resolve(
            ask.id,
            Answer::Choice {
                index: 2,
                label: "two".into(),
            },
        );
        assert_eq!(
            rx.recv().unwrap(),
            Answer::Choice {
                index: 2,
                label: "two".into()
            }
        );
        // A second answer goes nowhere and does not panic.
        resolve(ask.id, Answer::Cancelled);
        forget(ask.id);
    }

    #[test]
    fn answers_are_described_for_the_tool_result() {
        assert_eq!(
            Answer::Choice {
                index: 1,
                label: "Work".into()
            }
            .describe(),
            "The user chose option 1: Work"
        );
        assert_eq!(
            Answer::Text {
                text: "the second one".into()
            }
            .describe(),
            "The user answered: the second one"
        );
        assert!(Answer::Cancelled.describe().contains("dismissed"));
    }
}
