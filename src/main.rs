//! Huss: local system-wide dictation for macOS. Hold right Option, talk, let go.

mod app;
mod ask;
mod audio;
mod bench;
mod caption;
mod command;
mod compose;
mod config;
mod content;
mod director;
mod doctor;
mod feed;
mod ffi;
mod folders;
mod grip;
mod hotkey;
mod insert;
mod ipc;
mod legacy;
mod locate;
mod log;
mod mcp;
mod memory;
mod menu;
mod microphone;
mod model;
mod monitor;
mod motion;
mod operator;
mod overlay;
mod place;
mod predict;
mod preview;
mod progress;
mod queue;
mod quiet;
mod raycast;
mod reply;
mod reports;
mod session;
mod sessions;
mod tap;
mod text;
mod waveform;
mod writer;

const USAGE: &str = "usage: huss [doctor | download | transcribe WAV... | bench WAV [RUNS] | \
                     listen SECONDS | where [SECONDS] | mcp | preview NAME]";

fn main() {
    // Without this ggml wakes the GPU driver twice a second for minutes after each dictation.
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("GGML_METAL_NO_RESIDENCY", "1") };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        [] => {
            clear_environment();
            config::migrate()
                .and_then(|()| ipc::claim())
                .map(|()| app::run())
        }
        ["doctor"] => doctor::run(),
        ["download"] => model::download(),
        ["--version" | "-V"] => {
            println!("huss {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["transcribe", wavs @ ..] if !wavs.is_empty() => transcribe(wavs),
        ["bench", wav] => bench::run(wav, 20),
        ["bench", wav, runs] => match runs.parse() {
            Ok(runs) if runs > 0 => bench::run(wav, runs),
            _ => Err(USAGE.into()),
        },
        ["preview", name] => preview::run(name),
        ["listen", seconds] => match seconds.parse() {
            Ok(seconds) => monitor::listen(seconds),
            Err(_) => Err(USAGE.into()),
        },
        ["where"] => locate::show(0),
        ["where", seconds] => match seconds.parse() {
            Ok(seconds) => locate::show(seconds),
            Err(_) => Err(USAGE.into()),
        },
        ["mcp"] => mcp::serve(),
        ["hook"] => {
            ipc::hook();
            Ok(())
        }
        _ => Err(USAGE.into()),
    };
    if let Err(e) = done {
        hlog!("{e}");
        std::process::exit(1);
    }
}

/// Removes the variables a Claude session or another Huss hands down, so the app, the tmux
/// server it may start and every session launched from it begin from the user's own environment.
/// `huss mcp` and `huss hook` need theirs, so only the app itself does this.
fn clear_environment() {
    for (name, _) in std::env::vars_os() {
        if let Some(name) = name.to_str()
            && inherited(name)
        {
            // SAFETY: called at startup, before any thread runs.
            unsafe { std::env::remove_var(name) };
        }
    }
}

/// Whether `name` is one the app clears when it opens: `HUSS_*` except the signing
/// certificate, `EARSHOT_*` from before the rename, `CLAUDECODE`, `CLAUDE_*` and `ANTHROPIC_*`.
fn inherited(name: &str) -> bool {
    (name.starts_with("HUSS_") && name != "HUSS_SIGN_ID")
        || name.starts_with(legacy::PREFIX)
        || name == "CLAUDECODE"
        || name.starts_with("CLAUDE_")
        || name.starts_with("ANTHROPIC_")
}

/// Prints what would be inserted for each file, and how long it took.
fn transcribe(wavs: &[&str]) -> Result<(), String> {
    let config = config::Config::load()?;
    let prompt = config.prompt();
    let mut model = model::Model::load(prompt.clone())?;
    let replacements: Vec<_> = config.replacements.into_iter().collect();
    for path in wavs {
        let samples = audio::read_wav(path)?;
        let start = std::time::Instant::now();
        let text = if audio::has_speech(&samples) {
            text::finish(
                &model.transcribe(&samples)?,
                &replacements,
                prompt.as_deref(),
            )
        } else {
            None
        };
        let name = std::path::Path::new(path).file_stem().unwrap_or_default();
        println!(
            "{}\t{}\t{}",
            name.to_string_lossy(),
            start.elapsed().as_millis(),
            text.unwrap_or_default().trim_end()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_from_a_claude_session_or_huss_are_cleared_but_the_sign_id_is_kept() {
        for name in [
            "HUSS_DIRECTOR",
            "HUSS_SESSION",
            "EARSHOT_DIRECTOR",
            "EARSHOT_SESSION",
            "CLAUDECODE",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
        ] {
            assert!(inherited(name), "{name}");
        }
        for name in [
            "HUSS_SIGN_ID",
            "PATH",
            "HOME",
            "CLAUDES",
            "ANTHROPICS",
            "MY_CLAUDE_CONFIG_DIR",
        ] {
            assert!(!inherited(name), "{name}");
        }
    }
}
