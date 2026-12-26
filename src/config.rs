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
    /// Settings for voice commands (Right Option + Shift).
    pub commands: Commands,
}

/// Settings for the command router. All have defaults that work with Roost on this Mac.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Commands {
    /// OpenAI-style base URL of the router model.
    pub endpoint: String,
    /// Model name sent in each routing request.
    pub model: String,
    /// File holding the bearer token, read for each command and never logged.
    pub key_file: String,
    /// Folders scanned for the session launcher, each up to one level of nesting.
    pub roots: Vec<String>,
    /// Folders scanned for Raycast script commands, up to three levels deep; empty means `roots`.
    pub raycast_roots: Vec<String>,
    /// Spoken alias -> indexed folder name or path.
    pub folders: BTreeMap<String, String>,
    /// How long a routing request may take, in seconds.
    pub timeout_seconds: u64,
    /// The program and arguments that start a Claude session in a new Ghostty window.
    pub claude_command: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            vocabulary: Vec::new(),
            replacements: BTreeMap::new(),
            unload_after_minutes: 30,
            commands: Commands::default(),
        }
    }
}

impl Default for Commands {
    fn default() -> Self {
        Commands {
            endpoint: "https://roost-api.cerulean.works/v1".into(),
            model: "deepseek-v4.1-flash".into(),
            key_file: "~/.config/roost/key".into(),
            roots: vec![
                "~/Documents/05-dev".into(),
                "~/Documents/03-cerulean".into(),
            ],
            raycast_roots: Vec::new(),
            folders: BTreeMap::new(),
            timeout_seconds: 8,
            claude_command: vec!["claude-roost".into()],
        }
    }
}

impl Commands {
    pub fn key_path(&self) -> PathBuf {
        expand(&self.key_file)
    }

    pub fn root_paths(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|root| expand(root)).collect()
    }

    pub fn raycast_paths(&self) -> Vec<PathBuf> {
        if self.raycast_roots.is_empty() {
            self.root_paths()
        } else {
            self.raycast_roots.iter().map(|root| expand(root)).collect()
        }
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_seconds.max(1))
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

/// `input` with a leading `~` replaced by the home folder.
pub fn expand(input: &str) -> PathBuf {
    if input == "~" {
        return home();
    }
    match input.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(input),
    }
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
        assert_eq!(
            config.commands.endpoint,
            "https://roost-api.cerulean.works/v1"
        );
        assert_eq!(config.commands.model, "deepseek-v4.1-flash");
        assert_eq!(config.commands.timeout(), Duration::from_secs(8));
        assert_eq!(config.commands.claude_command, ["claude-roost"]);
        assert_eq!(config.commands.roots.len(), 2);
        assert!(config.commands.raycast_roots.is_empty());
        assert_eq!(
            config.commands.raycast_paths(),
            config.commands.root_paths()
        );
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
    fn command_settings_override_the_defaults() {
        let config = Config::parse(
            "[commands]\nmodel = \"glm-5.4\"\ntimeout_seconds = 3\nroots = [\"/tmp/projects\"]\n\
             raycast_roots = [\"/tmp/raycast\", \"~/scripts/raycast\"]\n\
             claude_command = [\"/opt/bin/claude-roost\", \"--permission-mode\", \"auto\"]\n\
             [commands.folders]\n\"idea lab\" = \"idea-lab\"\n",
        )
        .unwrap();
        assert_eq!(config.commands.model, "glm-5.4");
        assert_eq!(config.commands.endpoint, Commands::default().endpoint);
        assert_eq!(config.commands.timeout(), Duration::from_secs(3));
        assert_eq!(config.commands.roots, ["/tmp/projects"]);
        assert_eq!(config.commands.raycast_roots.len(), 2);
        assert_eq!(
            config.commands.raycast_paths(),
            [
                PathBuf::from("/tmp/raycast"),
                std::env::home_dir().unwrap().join("scripts/raycast"),
            ]
        );
        assert_eq!(config.commands.folders["idea lab"], "idea-lab");
        assert_eq!(config.commands.claude_command.len(), 3);
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(Config::parse("vocabulry = []").is_err());
        assert!(Config::parse("unload_after_minutes = -1").is_err());
        assert!(Config::parse("vocabulary = \"tmux\"").is_err());
        assert!(Config::parse("[commands]\nnope = 1").is_err());
        assert!(Config::parse("[commands]\ntimeout_seconds = 0").is_ok());
        assert_eq!(
            Config::parse("[commands]\ntimeout_seconds = 0")
                .unwrap()
                .commands
                .timeout(),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn tilde_expands_only_at_the_start() {
        assert_eq!(expand("~"), std::env::home_dir().unwrap());
        assert_eq!(
            expand("~/Documents/05-dev"),
            std::env::home_dir().unwrap().join("Documents/05-dev")
        );
        assert_eq!(expand("/tmp/a"), PathBuf::from("/tmp/a"));
        assert_eq!(expand("relative/a"), PathBuf::from("relative/a"));
    }
}
