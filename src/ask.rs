//! Questions from Claude sessions to the user: the capsule expands, the user picks an option by
//! number key or answers by voice, and the answer goes back to whoever asked.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

/// The longest question from a permission hook that the capsule asks; a longer one is left to
/// Claude's own window. Questions from `ask_user` are shown in full, however long they are.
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
    /// Huss's number for this question, used to route the answer back.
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

impl Ask {
    /// The answer that `text`, spoken or typed, gives: the option it names, by its label or its
    /// number, or the words themselves. `None` when they name no option and only an option will do.
    pub fn answer_in_words(&self, text: String) -> Option<Answer> {
        if let Some(index) = named_option(&self.options, &text, !self.allow_free_text) {
            return Some(Answer::Choice {
                index: index + 1,
                label: self.options[index].clone(),
            });
        }
        (self.allow_free_text || self.options.is_empty()).then_some(Answer::Text { text })
    }
}

/// Which of `options` `text` names: the whole label, or its number in digits or words. With
/// `loose`, the first words of just one label will do too, such as "allow" for "Allow once".
fn named_option(options: &[String], text: &str, loose: bool) -> Option<usize> {
    let plain = |text: &str| {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
    };
    let said = plain(text);
    if said.is_empty() {
        return None;
    }
    let labels: Vec<_> = options.iter().map(|option| plain(option)).collect();
    if let Some(index) = labels.iter().position(|label| *label == said) {
        return Some(index);
    }
    let number: Vec<&str> = said
        .iter()
        .map(String::as_str)
        .filter(|word| !matches!(*word, "the" | "option" | "number"))
        .collect();
    let number = match number.as_slice() {
        ["1" | "one" | "first"] | ["first", "one"] => Some(0),
        ["2" | "two" | "second"] | ["second", "one"] => Some(1),
        ["3" | "three" | "third"] | ["third", "one"] => Some(2),
        ["4" | "four" | "fourth"] | ["fourth", "one"] => Some(3),
        _ => None,
    };
    if let Some(index) = number.filter(|index| *index < options.len()) {
        return Some(index);
    }
    let mut begun = labels
        .iter()
        .enumerate()
        .filter(|(_, label)| loose && label.starts_with(&said));
    match (begun.next(), begun.next()) {
        (Some((index, _)), None) => Some(index),
        _ => None,
    }
}

/// The question as it arrives from a client, before Huss numbers and checks it.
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
        question,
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
    fn prepare_refuses_empty_and_keeps_long_questions_whole() {
        assert!(prepare(draft("   ", &[])).is_err());
        assert!(prepare(draft("Pick", &["one", " "])).is_err());
        assert!(prepare(draft("Pick", &["1", "2", "3", "4", "5"])).is_err());
        // A question is never cut short: the card wraps it and scrolls if it is very long.
        let long = "word ".repeat(100);
        let ask = prepare(draft(&long, &[])).unwrap();
        assert_eq!(ask.question, long.trim());
        assert_eq!(ask.question.chars().count(), 499);
        // Option labels stay short.
        let option = "x".repeat(MAX_OPTION + 10);
        let ask = prepare(draft("Pick", &[&option])).unwrap();
        assert_eq!(ask.options[0].chars().count(), MAX_OPTION);
        assert!(ask.options[0].ends_with('…'));
    }

    #[test]
    fn words_that_name_an_option_pick_it() {
        let mut ask = prepare(draft("Run it?", &["Allow once", "Deny"])).unwrap();
        let picked = |ask: &Ask, text: &str| match ask.answer_in_words(text.into()) {
            Some(Answer::Choice { index, .. }) => Some(index),
            _ => None,
        };
        for (text, index) in [
            ("Allow once.", 1),
            ("deny", 2),
            ("2", 2),
            ("Option one.", 1),
            ("The second one", 2),
        ] {
            assert_eq!(picked(&ask, text), Some(index), "{text}");
        }
        // Free words stay the user's own.
        assert_eq!(
            ask.answer_in_words("allow".into()),
            Some(Answer::Text {
                text: "allow".into()
            })
        );
        // Where only an option will do, the start of one is enough, and anything else is no
        // answer: least of all permission.
        ask.allow_free_text = false;
        assert_eq!(picked(&ask, "Allow"), Some(1));
        for unclear in ["yes", "do not allow", "three", "", "..."] {
            assert_eq!(ask.answer_in_words(unclear.into()), None, "{unclear}");
        }
        ask.options = vec!["Merge now".into(), "Merge later".into()];
        assert_eq!(ask.answer_in_words("merge".into()), None);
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
