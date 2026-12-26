//! The Whisper model: the pinned download, its check, and transcription.

use crate::audio::SAMPLE_RATE;
use crate::config::data_dir;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

const FILE: &str = "ggml-large-v3-turbo-q5_0.bin";
/// Pinned to one revision of the repository, MIT licence.
const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q5_0.bin";
const SHA256: &str = "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2";
const BYTES: u64 = 574_041_195;

/// Encoder frames per second of sound, and the whole window.
const FRAMES_PER_SECOND: usize = 50;
const FULL_WINDOW: usize = 1500;
/// The smallest encoder window that kept the full window's accuracy on the benchmark clips.
const MIN_WINDOW: usize = 512;

pub fn path() -> PathBuf {
    data_dir().join(FILE)
}

/// Whether the model is there and whole. The hash was checked when it was downloaded.
pub fn present() -> bool {
    std::fs::metadata(path()).is_ok_and(|m| m.len() == BYTES)
}

/// The SHA-256 of a file, in hex.
fn sha256(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            n => hasher.update(&buffer[..n]),
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Checks `part` against `want` and moves it to `to`, or deletes it.
fn accept(part: &Path, want: &str, to: &Path) -> Result<(), String> {
    let got = sha256(part).map_err(|e| e.to_string())?;
    println!("sha256 {got}");
    if got != want {
        let _ = std::fs::remove_file(part);
        return Err(format!("wrong sha256, expected {want}; file deleted"));
    }
    std::fs::rename(part, to).map_err(|e| e.to_string())
}

/// Downloads the model once and checks its hash. The only code here that uses the network, and
/// only `earshot download` runs it.
pub fn download() -> Result<(), String> {
    let to = path();
    if present() {
        let got = sha256(&to).map_err(|e| e.to_string())?;
        println!("sha256 {got}");
        if got == SHA256 {
            println!("already there: {}", to.display());
            return Ok(());
        }
    }
    std::fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
    let part = to.with_extension("part");
    println!("{URL}");
    let status = std::process::Command::new("/usr/bin/curl")
        .args(["-fL", "--progress-bar", "-o"])
        .args([part.as_os_str(), URL.as_ref()])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        let _ = std::fs::remove_file(&part);
        return Err("download failed".into());
    }
    accept(&part, SHA256, &to)?;
    println!("saved: {}", to.display());
    Ok(())
}

/// Encoder frames for a recording: enough to cover it, never below what keeps accuracy.
fn window(samples: usize) -> usize {
    (samples * FRAMES_PER_SECOND / SAMPLE_RATE + 64).clamp(MIN_WINDOW, FULL_WINDOW)
}

/// The loaded model.
pub struct Model {
    state: WhisperState,
    prompt: Option<String>,
}

impl Model {
    /// Loads the model and runs it once, so the first dictation is as fast as the rest.
    pub fn load(prompt: Option<String>) -> Result<Model, String> {
        whisper_rs::install_logging_hooks();
        let mut params = WhisperContextParameters::default();
        params.use_gpu(true).flash_attn(true);
        let state = WhisperContext::new_with_params(path(), params)
            .and_then(|context| context.create_state())
            .map_err(|e| e.to_string())?;
        let mut model = Model { state, prompt };
        model.transcribe(&vec![0.0; SAMPLE_RATE])?;
        Ok(model)
    }

    pub fn transcribe(&mut self, samples: &[f32]) -> Result<String, String> {
        let window = window(samples.len());
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some("en"));
        params.set_no_context(true);
        params.set_audio_ctx(window as i32);
        // Past one window Whisper needs its timestamps to know where to go on.
        params.set_no_timestamps(window < FULL_WINDOW);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        if let Some(prompt) = &self.prompt {
            params.set_initial_prompt(prompt);
        }
        self.state
            .full(params, samples)
            .map_err(|e| e.to_string())?;
        self.state
            .as_iter()
            .map(|s| s.to_str_lossy().map(|t| t.into_owned()))
            .collect::<Result<String, _>>()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    /// A fresh directory with `part` holding "abc".
    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("earshot-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("part"), "abc").unwrap();
        (dir.join("part"), dir)
    }

    #[test]
    fn a_right_hash_is_kept() {
        let (part, dir) = setup("right");
        accept(&part, ABC, &dir.join("model")).unwrap();
        assert_eq!(std::fs::read(dir.join("model")).unwrap(), b"abc");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_wrong_hash_is_deleted() {
        let (part, dir) = setup("wrong");
        assert!(accept(&part, SHA256, &dir.join("model")).is_err());
        assert!(!part.exists() && !dir.join("model").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn window_covers_the_recording() {
        assert_eq!(window(0), MIN_WINDOW);
        assert_eq!(window(5 * SAMPLE_RATE), MIN_WINDOW);
        assert_eq!(window(20 * SAMPLE_RATE), 1064);
        assert_eq!(window(60 * SAMPLE_RATE), FULL_WINDOW);
    }
}
