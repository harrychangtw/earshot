//! Earshot: local system-wide dictation for macOS. Hold right Option, talk, let go.

mod app;
mod ask;
mod audio;
mod bench;
mod command;
mod config;
mod content;
mod director;
mod feed;
mod ffi;
mod folders;
mod hotkey;
mod insert;
mod ipc;
mod mcp;
mod memory;
mod menu;
mod microphone;
mod model;
mod motion;
mod overlay;
mod progress;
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

const USAGE: &str = "usage: earshot [download | transcribe WAV... | bench WAV [RUNS] | mcp]";

fn main() {
    // Without this ggml wakes the GPU driver twice a second for minutes after each dictation.
    // SAFETY: no other thread runs yet.
    unsafe { std::env::set_var("GGML_METAL_NO_RESIDENCY", "1") };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        [] => {
            app::run();
            Ok(())
        }
        ["download"] => model::download(),
        ["transcribe", wavs @ ..] if !wavs.is_empty() => transcribe(wavs),
        ["bench", wav] => bench::run(wav, 20),
        ["bench", wav, runs] => match runs.parse() {
            Ok(runs) if runs > 0 => bench::run(wav, runs),
            _ => Err(USAGE.into()),
        },
        ["mcp"] => mcp::serve(),
        ["hook"] => {
            ipc::hook();
            Ok(())
        }
        _ => Err(USAGE.into()),
    };
    if let Err(e) = done {
        eprintln!("earshot: {e}");
        std::process::exit(1);
    }
}

/// Prints what would be inserted for each file, and how long it took.
fn transcribe(wavs: &[&str]) -> Result<(), String> {
    let config = config::Config::load()?;
    let mut model = model::Model::load(config.prompt())?;
    let replacements: Vec<_> = config.replacements.into_iter().collect();
    for path in wavs {
        let samples = audio::read_wav(path)?;
        let start = std::time::Instant::now();
        let text = if audio::has_speech(&samples) {
            text::finish(&model.transcribe(&samples)?, &replacements)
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
