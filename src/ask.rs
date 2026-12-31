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
/// The most questions one batch may ask.
pub const MAX_BATCH: usize = 8;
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

/// A batch of questions asked together: shown one at a time on the capsule, then a final
/// submit step, and answered together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskBatch {
    /// The batch's id, which its answer goes back under.
    pub id: u64,
    /// Who asked, shown above each question; empty when unknown.
    #[serde(default)]
    pub source: String,
    /// The voice command that owns this batch, when the director asked it.
    #[serde(default)]
    pub owner: Option<u64>,
    /// The questions, in order. Each has an id of its own for its card.
    pub questions: Vec<Ask>,
}

/// One question of a batch and the answer given to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    pub question: String,
    pub answer: Answer,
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
    /// The user submitted a batch of questions: one answer for each, in the order asked.
    Submitted { answers: Vec<Answered> },
}

impl Answer {
    /// The answer in words a Claude session reads as the tool result.
    pub fn describe(&self) -> String {
        match self {
            Answer::Choice { index, label } => format!("The user chose option {index}: {label}"),
            Answer::Text { text } => format!("The user answered: {text}"),
            Answer::Cancelled => "The user dismissed the question without answering.".into(),
            Answer::Submitted { answers } => {
                let mut text = String::from("The user answered the questions:");
                for (index, item) in answers.iter().enumerate() {
                    let said = match &item.answer {
                        Answer::Choice { index, label } => {
                            format!("chose option {index}: {label}")
                        }
                        Answer::Text { text } => format!("answered: {text}"),
                        Answer::Cancelled => "dismissed the question".into(),
                        Answer::Submitted { .. } => item.answer.brief(),
                    };
                    text.push_str(&format!("\n{}. {} — {said}", index + 1, item.question));
                }
                text
            }
        }
    }

    /// The answer in a few words, for a card that shows it again to be revised.
    pub fn brief(&self) -> String {
        match self {
            Answer::Choice { label, .. } => label.clone(),
            Answer::Text { text } => text.clone(),
            Answer::Cancelled => "Dismissed".into(),
            Answer::Submitted { answers } => {
                let said: Vec<String> = answers.iter().map(|item| item.answer.brief()).collect();
                said.join("; ")
            }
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

/// One question of a batch, as it arrives from a client.
#[derive(Clone, Debug, Deserialize)]
pub struct DraftQuestion {
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default = "yes")]
    pub allow_free_text: bool,
}

/// The question as it arrives from a client, before Huss numbers and checks it.
#[derive(Debug, Deserialize)]
pub struct Draft {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default = "yes")]
    pub allow_free_text: bool,
    #[serde(default)]
    pub owner: Option<u64>,
    /// Several questions asked together as a batch; empty for a single question.
    #[serde(default)]
    pub questions: Vec<DraftQuestion>,
}

/// What one ask turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prepared {
    /// One question, answered and sent back at once.
    One(Ask),
    /// Several questions, shown one at a time with a final submit step and sent back together.
    Batch(AskBatch),
}

impl Prepared {
    /// The id the answer arrives under.
    pub fn id(&self) -> u64 {
        match self {
            Prepared::One(ask) => ask.id,
            Prepared::Batch(batch) => batch.id,
        }
    }
}

/// Number and trim `draft`, refusing what the capsule cannot show.
pub fn prepare(draft: Draft) -> Result<Prepared, String> {
    let source: String = draft
        .source
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let source = clip(source, MAX_SOURCE);
    if !draft.questions.is_empty() {
        if !draft.question.trim().is_empty() {
            return Err("give either question or questions, not both".into());
        }
        if draft.questions.len() > MAX_BATCH {
            return Err(format!(
                "at most {MAX_BATCH} questions are asked at once"
            ));
        }
        let mut trimmed = Vec::with_capacity(draft.questions.len());
        for item in &draft.questions {
            trimmed.push((
                parts(&item.question, &item.options)?,
                item.allow_free_text,
            ));
        }
        if trimmed.len() == 1 {
            let ((question, options), allow_free_text) = trimmed.pop().expect("one question");
            return Ok(Prepared::One(Ask {
                id: next_id(),
                source,
                question,
                options,
                allow_free_text,
                owner: draft.owner,
            }));
        }
        let id = next_id();
        let questions = trimmed
            .into_iter()
            .map(|((question, options), allow_free_text)| Ask {
                id: next_id(),
                source: source.clone(),
                question,
                options,
                allow_free_text,
                owner: draft.owner,
            })
            .collect();
        return Ok(Prepared::Batch(AskBatch {
            id,
            source,
            owner: draft.owner,
            questions,
        }));
    }
    let (question, options) = parts(&draft.question, &draft.options)?;
    Ok(Prepared::One(Ask {
        id: next_id(),
        source,
        question,
        options,
        allow_free_text: draft.allow_free_text,
        owner: draft.owner,
    }))
}

/// `question` and `options` trimmed, checked and clipped for the capsule.
fn parts(question: &str, options: &[String]) -> Result<(String, Vec<String>), String> {
    let question: String = question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if question.is_empty() {
        return Err("the question is empty".into());
    }
    let options: Vec<String> = options
        .iter()
        .map(|option| option.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    if options.iter().any(String::is_empty) {
        return Err("an option is empty".into());
    }
    if options.len() > MAX_OPTIONS {
        return Err(format!("at most {MAX_OPTIONS} options are shown"));
    }
    Ok((
        question,
        options
            .into_iter()
            .map(|option| clip(option, MAX_OPTION))
            .collect(),
    ))
}

/// A fresh id for a card that is not an ask of its own, such as a batch's submit step.
pub fn fresh_id() -> u64 {
    next_id()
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
            questions: Vec::new(),
        }
    }

    fn one(draft: Draft) -> Ask {
        match prepare(draft).unwrap() {
            Prepared::One(ask) => ask,
            Prepared::Batch(_) => panic!("expected one question"),
        }
    }

    fn batch_draft(questions: &[(&str, &[&str])]) -> Draft {
        Draft {
            source: "Claude Code".into(),
            question: String::new(),
            options: Vec::new(),
            allow_free_text: true,
            owner: None,
            questions: questions
                .iter()
                .map(|(question, options)| DraftQuestion {
                    question: (*question).into(),
                    options: options.iter().map(|o| (*o).into()).collect(),
                    allow_free_text: true,
                })
                .collect(),
        }
    }

    #[test]
    fn prepare_trims_and_numbers_questions() {
        let a = one(draft("  Which  profile? ", &[" Work ", "Personal"]));
        let b = one(draft("Another?", &[]));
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
        let ask = one(draft(&long, &[]));
        assert_eq!(ask.question, long.trim());
        assert_eq!(ask.question.chars().count(), 499);
        // Option labels stay short.
        let option = "x".repeat(MAX_OPTION + 10);
        let ask = one(draft("Pick", &[&option]));
        assert_eq!(ask.options[0].chars().count(), MAX_OPTION);
        assert!(ask.options[0].ends_with('…'));
    }

    #[test]
    fn a_batch_of_questions_has_its_own_id_and_no_submit_for_one() {
        // One question passed as a batch is just a question, answered at once.
        assert!(matches!(
            prepare(batch_draft(&[("Which?", &["A", "B"])])).unwrap(),
            Prepared::One(Ask { ref options, .. }) if options == &["A", "B"]
        ));
        let Prepared::Batch(batch) =
            prepare(batch_draft(&[("Which?", &["A"]), ("Why?", &[])])).unwrap()
        else {
            panic!("expected a batch");
        };
        assert_eq!(batch.source, "Claude Code");
        assert_eq!(batch.questions.len(), 2);
        assert_eq!(batch.questions[0].question, "Which?");
        assert_eq!(batch.questions[1].question, "Why?");
        assert_ne!(batch.questions[0].id, batch.questions[1].id);
        assert_ne!(batch.id, batch.questions[0].id);
        assert_eq!(batch.questions[0].source, "Claude Code");
        // Both forms together, too many questions and an empty one are refused.
        let both = Draft {
            question: "Which?".into(),
            ..batch_draft(&[("Which?", &[]), ("Why?", &[])])
        };
        assert!(prepare(both).is_err());
        let many: Vec<(&str, &[&str])> = (0..=MAX_BATCH).map(|_| ("Pick?", &[][..])).collect();
        assert!(prepare(batch_draft(&many)).is_err());
        assert!(prepare(batch_draft(&[("Which?", &["A"]), (" ", &[])])).is_err());
    }

    #[test]
    fn words_that_name_an_option_pick_it() {
        let mut ask = one(draft("Run it?", &["Allow once", "Deny"]));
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
        let ask = one(draft("Pick", &["one", "two"]));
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
        let submitted = Answer::Submitted {
            answers: vec![
                Answered {
                    question: "Which browser?".into(),
                    answer: Answer::Choice {
                        index: 1,
                        label: "Safari".into(),
                    },
                },
                Answered {
                    question: "Which profile?".into(),
                    answer: Answer::Text {
                        text: "work".into(),
                    },
                },
            ],
        };
        let text = submitted.describe();
        assert!(text.contains("Which browser?"));
        assert!(text.contains("chose option 1: Safari"));
        assert!(text.contains("Which profile?"));
        assert!(text.contains("answered: work"));
        assert_eq!(submitted.brief(), "Safari; work");
    }
}
