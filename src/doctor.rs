//! `huss doctor`: checks what Huss needs on this Mac, one line each, for a person or an agent
//! setting it up. Permissions belong to the app, not to the terminal, so the running app is asked.

use crate::command::resolve_program;
use crate::config::{self, Config};
use crate::{ipc, microphone, model, monitor, tap};
use serde_json::{Value, json};
use std::path::Path;

/// What the running app can tell about itself.
pub fn status() -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "microphone": microphone::granted(),
        "accessibility": tap::trusted(),
        "screen_recording": monitor::screen::granted(),
    })
}

/// Prints the checks. Fails when plain dictation cannot work yet.
pub fn run() -> Result<(), String> {
    let mut missing = 0;
    let mut need = |good: bool, name: &str, fix: &str| {
        if !good {
            missing += 1;
        }
        println!("{}", line(if good { "ok" } else { "MISSING" }, name, good, fix));
    };
    let own = std::env::current_exe().unwrap_or_default();
    let download = format!("run: {} download", own.display());
    println!("huss {}\n\nDictation", env!("CARGO_PKG_VERSION"));
    need(model::present(), "speech model", &download);
    let config = Config::load();
    let why = config.as_ref().err().cloned().unwrap_or_default();
    let path = config::path();
    need(why.is_empty(), "settings", &format!("fix {}: {why}", path.display()));
    let app = ipc::request("status", json!({})).ok();
    need(app.is_some(), "app is running", "open /Applications/Huss.app");
    let on = |key: &str| app.as_ref().is_some_and(|app| app[key] == true);
    let allow = |pane: &str| {
        if app.is_some() {
            format!("System Settings > Privacy & Security > {pane}: turn on Huss")
        } else {
            "known once the app is running".into()
        }
    };
    need(on("microphone"), "Microphone", &allow("Microphone"));
    need(on("accessibility"), "Accessibility", &allow("Accessibility"));

    let want = |good: bool, name: &str, fix: &str| {
        println!("{}", line(if good { "ok" } else { "optional" }, name, good, fix));
    };
    let config = config.unwrap_or_default();
    println!("\nVoice director (right Shift)");
    let claude = config.commands.director().first().cloned().unwrap_or_default();
    want(
        resolve_program(&claude).is_ok(),
        &format!("Claude Code ({claude})"),
        "install it: https://claude.com/claude-code",
    );
    want(resolve_program("tmux").is_ok(), "tmux", "run: brew install tmux");
    want(
        Path::new("/Applications/Ghostty.app").exists()
            || config::expand("~/Applications/Ghostty.app").exists(),
        "Ghostty",
        "to watch the sessions, run: brew install --cask ghostty",
    );
    println!("\nLive monitor (right Option twice)");
    want(
        !config.monitor.url.is_empty() && config::expand(&config.monitor.key_file).exists(),
        "answers",
        "set url, model and key_file under [monitor] in the settings",
    );
    want(on("screen_recording"), "Screen Recording", &allow("Screen Recording"));
    if missing == 0 {
        println!("\nReady: hold right Option and talk.");
        return Ok(());
    }
    Err(format!("{missing} of the checks for dictation failed"))
}

fn line(mark: &str, name: &str, good: bool, fix: &str) -> String {
    if good {
        format!("  {mark:<9} {name}")
    } else {
        format!("  {mark:<9} {name}: {fix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_missing_says_what_to_do() {
        assert_eq!(line("ok", "tmux", true, "install"), "  ok        tmux");
        assert_eq!(
            line("MISSING", "tmux", false, "install"),
            "  MISSING   tmux: install"
        );
    }
}
