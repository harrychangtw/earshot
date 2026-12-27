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
    /// Microphone to record from: "built-in" (the default), "default" for the macOS default,
    /// or a device name such as "AirPods".
    pub input_device: String,
    /// Show the director's tool calls in the capsule while a command runs.
    pub activity_feed: bool,
    /// Settings for voice commands (hold right Shift).
    pub commands: Commands,
}

/// Where a new Claude session is started.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Launcher {
    /// One tmux session with a split pane per Claude session, shown in an attached Ghostty
    /// window.
    Tmux,
    /// A new Ghostty window.
    Ghostty,
}

/// Settings for the command router. All have defaults that work with Roost on this Mac.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Commands {
    /// Folders scanned for the session launcher, each up to one level of nesting.
    pub roots: Vec<String>,
    /// Folders scanned for Raycast script commands, up to three levels deep; empty means `roots`.
    pub raycast_roots: Vec<String>,
    /// Spoken alias -> indexed folder name or path.
    pub folders: BTreeMap<String, String>,
    /// The program and arguments that start Claude, for sessions and, without a
    /// `director_command`, for the voice director.
    pub claude_command: Vec<String>,
    /// The program and arguments that start the voice director; empty means `claude_command`.
    pub director_command: Vec<String>,
    /// The program and arguments for Pageboy's MCP server, which gives the voice director its
    /// Chrome and web-page tools. Empty turns them off; they are added only if it is installed.
    pub pageboy_command: Vec<String>,
    /// The program and arguments for cue's MCP server, which gives the voice director its
    /// computer-use tools for the front window of any app. Empty turns them off; they are added
    /// only if it is installed.
    pub cue_command: Vec<String>,
    /// How a Claude session is started: "tmux" (the default) or "ghostty".
    pub claude_launcher: Launcher,
    /// Name of the tmux session the "tmux" launcher puts split panes in.
    pub tmux_session: String,
    /// When a session the director started finishes, fails or needs the user, wake the director
    /// to read it and report back.
    pub watch_sessions: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            vocabulary: Vec::new(),
            replacements: BTreeMap::new(),
            unload_after_minutes: 5,
            input_device: "built-in".into(),
            activity_feed: true,
            commands: Commands::default(),
        }
    }
}

impl Default for Commands {
    fn default() -> Self {
        Commands {
            roots: vec![
                "~/Documents/05-dev".into(),
                "~/Documents/03-cerulean".into(),
            ],
            raycast_roots: Vec::new(),
            folders: BTreeMap::new(),
            claude_command: vec!["claude-roost".into()],
            director_command: Vec::new(),
            pageboy_command: vec!["pageboy".into(), "mcp".into()],
            cue_command: vec!["cue".into(), "mcp".into()],
            claude_launcher: Launcher::Tmux,
            tmux_session: "claude".into(),
            watch_sessions: true,
        }
    }
}

impl Commands {
    /// The program and arguments that start the voice director.
    pub fn director(&self) -> &[String] {
        if self.director_command.is_empty() {
            &self.claude_command
        } else {
            &self.director_command
        }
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
        assert_eq!(config.unload_after(), Some(Duration::from_secs(300)));
        assert_eq!(config.input_device, "built-in");
        assert_eq!(config.commands.claude_command, ["claude-roost"]);
        assert_eq!(config.commands.director(), ["claude-roost"]);
        assert_eq!(config.commands.pageboy_command, ["pageboy", "mcp"]);
        assert_eq!(config.commands.cue_command, ["cue", "mcp"]);
        assert_eq!(config.commands.claude_launcher, Launcher::Tmux);
        assert_eq!(config.commands.tmux_session, "claude");
        assert!(config.commands.watch_sessions);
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
             input_device = \"AirPods\"\n\
             [replacements]\nghosty = \"Ghostty\"\n",
        )
        .unwrap();
        assert_eq!(config.prompt().unwrap(), "Glossary: tmux, Ghostty.");
        assert_eq!(config.unload_after(), None);
        assert_eq!(config.input_device, "AirPods");
        assert_eq!(config.replacements["ghosty"], "Ghostty");
    }

    #[test]
    fn command_settings_override_the_defaults() {
        let config = Config::parse(
            "[commands]\nroots = [\"/tmp/projects\"]\n\
             raycast_roots = [\"/tmp/raycast\", \"~/scripts/raycast\"]\n\
             claude_command = [\"/opt/bin/claude-roost\", \"--model\", \"glm-5.4\"]\n\
             director_command = [\"/opt/bin/fast\"]\n\
             pageboy_command = [\"/opt/bin/pageboy\", \"mcp\"]\n\
             cue_command = [\"/opt/bin/cue\", \"mcp\"]\n\
             claude_launcher = \"ghostty\"\n\
             tmux_session = \"work\"\n\
             watch_sessions = false\n\
             [commands.folders]\n\"idea lab\" = \"idea-lab\"\n",
        )
        .unwrap();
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
        assert_eq!(config.commands.director(), ["/opt/bin/fast"]);
        assert_eq!(config.commands.pageboy_command, ["/opt/bin/pageboy", "mcp"]);
        assert_eq!(config.commands.cue_command, ["/opt/bin/cue", "mcp"]);
        assert_eq!(config.commands.claude_launcher, Launcher::Ghostty);
        assert_eq!(config.commands.tmux_session, "work");
        assert!(!config.commands.watch_sessions);
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(Config::parse("vocabulry = []").is_err());
        assert!(Config::parse("unload_after_minutes = -1").is_err());
        assert!(Config::parse("vocabulary = \"tmux\"").is_err());
        assert!(Config::parse("[commands]\nnope = 1").is_err());
        assert!(Config::parse("[commands]\nclaude_launcher = \"tmuxy\"").is_err());
        // The old DeepSeek router settings are gone, so a stale key is refused.
        assert!(Config::parse("[commands]\nmodel = \"deepseek-v4.1-flash\"").is_err());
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
