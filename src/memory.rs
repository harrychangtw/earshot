//! What the director knows about the user from one session to the next: facts they asked it to
//! keep, and the apps, sites, projects and scripts their voice commands use most. One small file
//! on this Mac, which only commands given through Earshot write to.

use crate::ask::clip;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_NOTES: usize = 60;
const MAX_NOTE: usize = 200;
/// The most things counted, and how many of them the director is told.
const MAX_USED: usize = 200;
const TOLD: usize = 25;
/// Days after which a use counts half.
const HALF_LIFE: f64 = 14.0;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
struct Use {
    /// Uses so far, each fading with time, as of `at`.
    score: f64,
    /// Seconds since 1970.
    at: u64,
}

impl Use {
    fn now(&self, now: u64) -> f64 {
        let days = now.saturating_sub(self.at) as f64 / 86_400.0;
        self.score * 0.5f64.powf(days / HALF_LIFE)
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Contents {
    notes: Vec<String>,
    /// By kind and name, such as "app: Safari".
    used: BTreeMap<String, Use>,
}

pub struct Memory {
    path: PathBuf,
    contents: Contents,
}

impl Memory {
    /// Reads the file, or starts empty. One that cannot be read is kept beside the new one.
    pub fn load(path: PathBuf) -> Memory {
        let contents = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                eprintln!("earshot: memory not read, starting a new one: {e}");
                let _ = std::fs::rename(&path, path.with_extension("json.bad"));
                Contents::default()
            }),
            Err(_) => Contents::default(),
        };
        Memory { path, contents }
    }

    /// Keeps `note`, replacing the oldest when there are too many.
    pub fn remember(&mut self, note: &str) -> Result<String, String> {
        let note = tidy(note)?;
        let notes = &mut self.contents.notes;
        notes.retain(|kept| !kept.eq_ignore_ascii_case(&note));
        notes.push(note.clone());
        if notes.len() > MAX_NOTES {
            notes.remove(0);
        }
        self.save()?;
        Ok(format!("Remembered: {note}"))
    }

    /// Drops `note`, which must be one that is kept.
    pub fn forget(&mut self, note: &str) -> Result<String, String> {
        let note = tidy(note)?;
        let before = self.contents.notes.len();
        self.contents
            .notes
            .retain(|kept| !kept.eq_ignore_ascii_case(&note));
        if self.contents.notes.len() == before {
            return Err("there is no such note; give it word for word".into());
        }
        self.save()?;
        Ok(format!("Forgot: {note}"))
    }

    /// Counts one use of `name`.
    pub fn used(&mut self, name: &str) {
        self.used_at(name, seconds());
        if let Err(e) = self.save() {
            eprintln!("earshot: {e}");
        }
    }

    fn used_at(&mut self, name: &str, now: u64) {
        let used = &mut self.contents.used;
        let score = used.get(name).map_or(0.0, |u| u.now(now)) + 1.0;
        used.insert(name.to_owned(), Use { score, at: now });
        if used.len() > MAX_USED
            && let Some(least) = used
                .iter()
                .filter(|(kept, _)| *kept != name)
                .min_by(|a, b| a.1.now(now).total_cmp(&b.1.now(now)))
                .map(|(name, _)| name.clone())
        {
            used.remove(&least);
        }
    }

    /// The memory in the director's instructions: the notes, and what is used most, first.
    pub fn prompt(&self) -> String {
        self.prompt_at(seconds())
    }

    fn prompt_at(&self, now: u64) -> String {
        let mut used: Vec<_> = self.contents.used.iter().collect();
        used.sort_by(|a, b| b.1.now(now).total_cmp(&a.1.now(now)));
        let list = |lines: Vec<&str>| match lines.as_slice() {
            [] => "(none yet)".to_owned(),
            lines => format!("- {}", lines.join("\n- ")),
        };
        format!(
            "Notes:\n{}\n\nUsed most:\n{}",
            list(self.contents.notes.iter().map(String::as_str).collect()),
            list(
                used.iter()
                    .take(TOLD)
                    .map(|(name, _)| name.as_str())
                    .collect()
            )
        )
    }

    /// Writes the file whole, for this user only.
    fn save(&self) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let new = self.path.with_extension("json.new");
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&new)?;
            file.write_all(serde_json::to_string_pretty(&self.contents)?.as_bytes())?;
            std::fs::rename(&new, &self.path)
        };
        write().map_err(|e| format!("could not write the memory: {e}"))
    }
}

fn tidy(note: &str) -> Result<String, String> {
    let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
    if note.is_empty() {
        return Err("the note is empty".into());
    }
    Ok(clip(note, MAX_NOTE))
}

fn seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(name: &str) -> Memory {
        let file = format!("earshot-memory-{name}-{}.json", std::process::id());
        let path = std::env::temp_dir().join(file);
        let _ = std::fs::remove_file(&path);
        Memory::load(path)
    }

    #[test]
    fn notes_last_and_are_forgotten_word_for_word() {
        let mut m = memory("notes");
        assert!(m.prompt().contains("(none yet)"));
        m.remember(" Flock is \n https://flock.cerulean.work ")
            .unwrap();
        m.remember("flock is https://flock.cerulean.work").unwrap();
        assert!(m.remember("  ").is_err());
        let mut m = Memory::load(m.path);
        assert_eq!(m.contents.notes, ["flock is https://flock.cerulean.work"]);
        assert!(m.forget("flock").is_err());
        m.forget("Flock is https://flock.cerulean.work").unwrap();
        assert!(m.contents.notes.is_empty());
        let _ = std::fs::remove_file(&m.path);
    }

    #[test]
    fn what_is_used_often_and_lately_comes_first() {
        let mut m = memory("used");
        let day = 86_400;
        for _ in 0..5 {
            m.used_at("app: Old", 0);
        }
        m.used_at("app: New", 100 * day);
        m.used_at("app: New", 100 * day);
        let told = m.prompt_at(100 * day);
        assert!(told.find("app: New") < told.find("app: Old"), "{told}");
        for i in 0..2 * MAX_USED {
            m.used_at(&format!("site: {i}"), 100 * day);
        }
        assert_eq!(m.contents.used.len(), MAX_USED);
        assert_eq!(m.prompt_at(100 * day).matches("- ").count(), TOLD);
    }

    #[test]
    fn a_broken_file_is_set_aside() {
        let m = memory("broken");
        std::fs::write(&m.path, "{ not json").unwrap();
        let m = Memory::load(m.path);
        assert!(m.contents.notes.is_empty());
        let bad = m.path.with_extension("json.bad");
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "{ not json");
        let _ = std::fs::remove_file(&bad);
    }
}
