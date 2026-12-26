//! `~/.config/earshot/config.toml`. Every key is optional, and so is the file.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Names and terms to expect, spelled as they should be typed.
    pub vocabulary: Vec<String>,
    /// Words to replace after transcription: what is heard, then what to type.
    pub replacements: BTreeMap<String, String>,
    /// Free the model after this many idle minutes; 0 keeps it. The next press loads it again.
    pub unload_after_minutes: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            vocabulary: Vec::new(),
            replacements: BTreeMap::new(),
            unload_after_minutes: 30,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|e| e.message().to_owned())
    }

    /// Reads the file. A missing file is the default.
    pub fn load() -> Result<Config, String> {
        match std::fs::read_to_string(path()) {
            Ok(text) => Config::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The vocabulary as the text the model is given as context, or `None` without any.
    pub fn prompt(&self) -> Option<String> {
        (!self.vocabulary.is_empty()).then(|| {
            // A NUL would end the C string early.
            format!("Glossary: {}.", self.vocabulary.join(", ")).replace('\0', "")
        })
    }

    pub fn unload_after(&self) -> Option<Duration> {
        (self.unload_after_minutes > 0)
            .then(|| Duration::from_secs(self.unload_after_minutes.saturating_mul(60)))
    }
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

fn path() -> PathBuf {
    home().join(".config/earshot/config.toml")
}

/// Where the model file lives.
pub fn data_dir() -> PathBuf {
    home().join("Library/Application Support/earshot")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_the_default() {
        let config = Config::parse("").unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.prompt(), None);
        assert_eq!(config.unload_after(), Some(Duration::from_secs(1800)));
    }

    #[test]
    fn reads_every_key() {
        let config = Config::parse(
            "vocabulary = [\"tmux\", \"Ghostty\"]\nunload_after_minutes = 0\n\
             [replacements]\nghosty = \"Ghostty\"\n",
        )
        .unwrap();
        assert_eq!(config.prompt().unwrap(), "Glossary: tmux, Ghostty.");
        assert_eq!(config.unload_after(), None);
        assert_eq!(config.replacements["ghosty"], "Ghostty");
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(Config::parse("vocabulry = []").is_err());
        assert!(Config::parse("unload_after_minutes = -1").is_err());
        assert!(Config::parse("vocabulary = \"tmux\"").is_err());
    }
}
