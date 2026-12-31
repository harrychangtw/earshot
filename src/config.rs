//! `~/.config/huss/config.toml`. Every key is optional, and so is the file.

use crate::command::resolve_program;
use crate::legacy;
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
    /// Settings for the live monitor (tap right Option twice).
    pub monitor: Monitor,
    /// Inline ghost-text suggestions in the box to type to the director. Off unless turned on.
    pub autocomplete: Autocomplete,
}

/// Inline suggestions in the box to type to the director: after a short pause in typing, the
/// next few words are asked of this small, quick model and shown as grey ghost text.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Autocomplete {
    /// Off unless true.
    pub enabled: bool,
    /// The model that suggests the next few words. It has to answer quickly and without thinking.
    pub model: String,
    /// A server that speaks the Anthropic Messages API and takes the key as a bearer token. Empty
    /// means none: nothing is sent.
    pub url: String,
    /// The file that holds its key.
    pub key_file: String,
}

impl Default for Autocomplete {
    fn default() -> Self {
        Autocomplete {
            enabled: false,
            model: "deepseek-v4.1-flash-low".into(),
            url: String::new(),
            key_file: "~/.config/huss/key".into(),
        }
    }
}

/// Where the live monitor sends what was said, for its answers.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Monitor {
    /// The model that answers. It has to be quick, and to read pictures.
    pub model: String,
    /// A server that speaks the Anthropic Messages API and takes the key as a bearer token. Empty
    /// means none: nothing is sent.
    pub url: String,
    /// The file that holds its key.
    pub key_file: String,
    /// Read the window in front (its app, title, address, selection and text in view) before each
    /// question, and send that along.
    pub read_window: bool,
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor {
            model: "deepseek-v4.1-flash-low".into(),
            url: String::new(),
            key_file: "~/.config/huss/key".into(),
            read_window: true,
        }
    }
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

/// Settings for the command router. All have defaults.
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
    /// only if it is installed. With the default, `caddy mcp` is preferred when caddy is
    /// installed, else `cue mcp`.
    pub cue_command: Vec<String>,
    /// The program and arguments for the Mac operator that `operate_mac` starts; `--goal` and
    /// the goal are added. Empty turns the operator off; it is available only if it is installed.
    pub operator_command: Vec<String>,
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
            monitor: Monitor::default(),
            autocomplete: Autocomplete::default(),
        }
    }
}

impl Default for Commands {
    fn default() -> Self {
        Commands {
            roots: vec![
                "~/Developer".into(),
                "~/Projects".into(),
                "~/Code".into(),
                "~/dev".into(),
                "~/src".into(),
            ],
            raycast_roots: Vec::new(),
            folders: BTreeMap::new(),
            claude_command: vec!["claude-roost".into()],
            director_command: Vec::new(),
            pageboy_command: vec!["pageboy".into(), "mcp".into()],
            cue_command: vec!["caddy".into(), "mcp".into()],
            operator_command: vec!["caddy".into(), "operate".into(), "--json".into()],
            claude_launcher: Launcher::Tmux,
            tmux_session: "claude".into(),
            watch_sessions: true,
        }
    }
}

impl Commands {
    /// Without the default `claude-roost` on this Mac, plain `claude` takes its place.
    fn settle(&mut self, installed: impl Fn(&str) -> bool) {
        if self.claude_command == Commands::default().claude_command
            && !installed(&self.claude_command[0])
        {
            self.claude_command = vec!["claude".into()];
        }
    }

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
        .map(|mut config| {
            config.commands.settle(|program| resolve_program(program).is_ok());
            config
        })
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

pub fn path() -> PathBuf {
    legacy::folder(&home().join(".config")).join("config.toml")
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

/// Where the model files and everything Huss keeps live.
pub fn data_dir() -> PathBuf {
    legacy::folder(&home().join("Library/Application Support"))
}

/// Takes over the settings and data from before Huss had its name.
pub fn migrate() -> Result<(), String> {
    legacy::migrate(
        &home().join("Library/Application Support"),
        &home().join(".config"),
    )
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
        assert_eq!(config.commands.cue_command, ["caddy", "mcp"]);
        assert_eq!(
            config.commands.operator_command,
            ["caddy", "operate", "--json"]
        );
        assert_eq!(config.commands.claude_launcher, Launcher::Tmux);
        assert_eq!(config.autocomplete, Autocomplete::default());
        assert!(!config.autocomplete.enabled);
        assert_eq!(config.commands.tmux_session, "claude");
        assert!(config.commands.watch_sessions);
        assert_eq!(config.commands.roots.len(), 5);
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
             operator_command = [\"/opt/bin/caddy\", \"operate\", \"--json\"]\n\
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
        assert_eq!(
            config.commands.operator_command,
            ["/opt/bin/caddy", "operate", "--json"]
        );
        assert_eq!(config.commands.claude_launcher, Launcher::Ghostty);
        assert_eq!(config.commands.tmux_session, "work");
        assert!(!config.commands.watch_sessions);
    }

    #[test]
    fn plain_claude_stands_in_for_a_roost_that_is_not_there() {
        let mut commands = Commands::default();
        commands.settle(|_| true);
        assert_eq!(commands.claude_command, ["claude-roost"]);
        commands.settle(|_| false);
        assert_eq!(commands.director(), ["claude"]);
        // A command the user chose is never swapped for another.
        commands.claude_command = vec!["claude-roost".into(), "--model".into(), "x".into()];
        commands.settle(|_| false);
        assert_eq!(commands.claude_command.len(), 3);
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

    #[test]
    fn suggestions_are_off_until_turned_on() {
        let config =
            Config::parse("[autocomplete]\nenabled = true\nmodel = \"glm-5.4-low\"").unwrap();
        assert!(config.autocomplete.enabled);
        assert_eq!(config.autocomplete.model, "glm-5.4-low");
        assert_eq!(config.autocomplete.url, Autocomplete::default().url);
        assert_eq!(
            config.autocomplete.key_file,
            Autocomplete::default().key_file
        );
        assert!(Config::parse("[autocomplete]\nsecret = \"x\"").is_err());
    }

    #[test]
    fn the_monitor_can_be_pointed_at_another_model() {
        let config = Config::parse("[monitor]\nmodel = \"other\"").unwrap();
        assert_eq!(config.monitor.model, "other");
        assert_eq!(config.monitor.url, Monitor::default().url);
        assert!(config.monitor.read_window);
        let config = Config::parse("[monitor]\nread_window = false").unwrap();
        assert!(!config.monitor.read_window);
        assert!(Config::parse("[monitor]\nkey = \"x\"").is_err());
    }
}
