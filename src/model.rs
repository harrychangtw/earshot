//! The Qwen3-ASR model: the pinned downloads, their check, and transcription through llama.cpp.

use crate::audio::SAMPLE_RATE;
use crate::config::data_dir;
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::mtmd::{
    MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputText, mtmd_default_marker,
};
use llama_cpp_2::sampling::LlamaSampler;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Context length in tokens: 60 s of sound is about 1,600 tokens, plus the prompt and reply.
const CONTEXT: u32 = 4096;
/// The most tokens a transcript may take: a minute of very fast speech is about 300.
const MAX_NEW_TOKENS: i32 = 512;
/// One second of silence, the warm-up recording.
static WARMUP: [f32; SAMPLE_RATE] = [0.0; SAMPLE_RATE];

/// A file to download, pinned to one revision of its repository.
#[derive(Clone, Copy)]
struct Pinned {
    file: &'static str,
    url: &'static str,
    sha256: &'static str,
    bytes: u64,
}

/// Qwen3-ASR 1.7B, 5-bit, mradermacher's quantisation of the official model (Apache-2.0).
const MODEL: Pinned = Pinned {
    file: "Qwen3-ASR-1.7B.Q5_K_M.gguf",
    url: "https://huggingface.co/mradermacher/Qwen3-ASR-1.7B-GGUF/resolve/664b960e358348943aefcdc26b3cf09eff1fb0ac/Qwen3-ASR-1.7B.Q5_K_M.gguf",
    sha256: "61ee49cb2dbf37d49ad9413661f8ee3e715ce14ba775b3f8dc528fa682cbe606",
    bytes: 1_471_801_824,
};

/// The audio projector, Q8_0, from the official repository (Apache-2.0).
const MMPROJ: Pinned = Pinned {
    file: "mmproj-Qwen3-ASR-1.7B-Q8_0.gguf",
    url: "https://huggingface.co/ggml-org/Qwen3-ASR-1.7B-GGUF/resolve/3b2c29585c2180452ccb14d3b6b58127f352400d/mmproj-Qwen3-ASR-1.7B-Q8_0.gguf",
    sha256: "24eaf9a96fa94fe36ed0c1de68d44cccdb3f2229ee614e5b1b5bab951bc37883",
    bytes: 355_709_376,
};

const FILES: [Pinned; 2] = [MODEL, MMPROJ];

fn path(pinned: &Pinned) -> PathBuf {
    data_dir().join(pinned.file)
}

/// Whether both files are there and whole. Their hashes were checked when they were downloaded.
pub fn present() -> bool {
    FILES
        .iter()
        .all(|p| std::fs::metadata(path(p)).is_ok_and(|m| m.len() == p.bytes))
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

/// Downloads one file unless a whole copy with the right hash is already there.
fn download_one(pinned: &Pinned, dir: &Path) -> Result<(), String> {
    let to = dir.join(pinned.file);
    if std::fs::metadata(&to).is_ok_and(|m| m.len() == pinned.bytes) {
        let got = sha256(&to).map_err(|e| e.to_string())?;
        println!("sha256 {got}");
        if got == pinned.sha256 {
            println!("already there: {}", to.display());
            return Ok(());
        }
    }
    let part = to.with_extension("part");
    println!("{}", pinned.url);
    let status = std::process::Command::new("/usr/bin/curl")
        .args(["-fL", "--progress-bar", "-o"])
        .args([part.as_os_str(), pinned.url.as_ref()])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        let _ = std::fs::remove_file(&part);
        return Err("download failed".into());
    }
    accept(&part, pinned.sha256, &to)?;
    println!("saved: {}", to.display());
    Ok(())
}

/// Downloads the model and projector once and checks their hashes. The only code here that uses
/// the network, and only `huss download` runs it.
pub fn download() -> Result<(), String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for pinned in &FILES {
        download_one(pinned, &dir)?;
    }
    Ok(())
}

/// The prompt for one recording, in the template llama-server used for the 070 benchmark: a user
/// turn holding the glossary and the language, then the audio marker and the assistant turn.
fn chat_prompt(glossary: Option<&str>) -> String {
    let text = match glossary {
        Some(terms) if !terms.is_empty() => terms,
        _ => "Transcribe audio to text",
    };
    format!(
        "<|im_start|>user\n{text} (language: en){}<|im_end|>\n<|im_start|>assistant\n",
        mtmd_default_marker()
    )
}

/// What the model may write before the transcript: a thinking block around its guess at the
/// language, or `language English<asr_text>`. Returns the transcript alone, or "" when generation
/// stopped inside a thinking block.
fn strip_prefix(raw: &str) -> &str {
    const THINK: &str = "<think>";
    const END_THINK: &str = "</think>";
    const ASR_TEXT: &str = "<asr_text>";
    let mut rest = raw;
    loop {
        let text = rest.trim_start();
        if let Some(after) = text.strip_prefix(THINK) {
            let Some(end) = after.find(END_THINK) else {
                // Generation stopped inside the thinking block: there is no transcript yet.
                return "";
            };
            rest = &after[end + END_THINK.len()..];
        } else if let Some(after) = text.strip_prefix("language ")
            && let Some(end) = after.find(ASR_TEXT)
        {
            rest = &after[end + ASR_TEXT.len()..];
        } else if let Some(after) = text.strip_prefix(ASR_TEXT) {
            rest = after;
        } else {
            return text;
        }
    }
}

/// The llama.cpp backend, started once per process: llama.cpp allows only one, and the model is
/// loaded again after each idle unload.
fn backend() -> Result<&'static LlamaBackend, String> {
    static BACKEND: OnceLock<LlamaBackend> = OnceLock::new();
    if let Some(backend) = BACKEND.get() {
        return Ok(backend);
    }
    // ggml logs every Metal pipeline it compiles and every tensor it loads. Huss's own
    // messages on stderr are all a user should see, so this goes before the backend starts.
    llama_cpp_2::send_logs_to_tracing(llama_cpp_2::LogOptions::default().with_logs_enabled(false));
    let backend = LlamaBackend::init().map_err(|e| e.to_string())?;
    Ok(BACKEND.get_or_init(|| backend))
}

/// The loaded model.
pub struct Model {
    // Fields drop in their order, so the context and the projector go before the model they
    // point into.
    ctx: LlamaContext<'static>,
    mtmd: MtmdContext,
    model: LlamaModel,
    /// The chat prompt for one recording, up to the assistant turn.
    prompt: String,
}

impl Model {
    /// Loads the model and runs it once, so the first dictation is as fast as the rest.
    pub fn load(prompt: Option<String>) -> Result<Model, String> {
        let backend = backend()?;
        let params = LlamaModelParams::default().with_n_gpu_layers(u32::MAX);
        let model_path = path(&MODEL);
        let model = LlamaModel::load_from_file(
            backend,
            model_path.to_str().ok_or("model path is not UTF-8")?,
            &params,
        )
        .map_err(|e| e.to_string())?;
        let mmproj_path = path(&MMPROJ);
        let mtmd_params = MtmdContextParams {
            print_timings: false,
            ..Default::default()
        };
        let mtmd = MtmdContext::init_from_file(
            mmproj_path.to_str().ok_or("projector path is not UTF-8")?,
            &model,
            &mtmd_params,
        )
        .map_err(|e| e.to_string())?;
        let ctx_params = LlamaContextParams::default().with_n_ctx(NonZeroU32::new(CONTEXT));
        let ctx = model
            .new_context(backend, ctx_params)
            .map_err(|e| e.to_string())?;
        // SAFETY: the context borrows the model, and `Model` declares the context before the
        // model so it is dropped first; neither is moved out of the struct.
        let ctx: LlamaContext<'static> = unsafe { std::mem::transmute(ctx) };
        let mut model = Model {
            ctx,
            mtmd,
            model,
            prompt: chat_prompt(prompt.as_deref()),
        };
        model.transcribe(&WARMUP)?;
        Ok(model)
    }

    pub fn transcribe(&mut self, samples: &[f32]) -> Result<String, String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        // Faint speech (another app's processing, a far microphone) is lifted before the model.
        let samples = crate::audio::lifted(samples);
        let bitmap = MtmdBitmap::from_audio_data(&samples).map_err(|e| e.to_string())?;
        let input = MtmdInputText {
            text: self.prompt.clone(),
            add_special: true,
            parse_special: true,
        };
        let chunks = self
            .mtmd
            .tokenize(input, &[&bitmap])
            .map_err(|e| e.to_string())?;
        self.ctx.clear_kv_cache();
        let n_batch = self.ctx.n_batch() as i32;
        let prompt_tokens = chunks
            .eval_chunks(&mut self.mtmd, &mut self.ctx, 0, 0, n_batch, true)
            .map_err(|e| e.to_string())?;
        let vocab = self.model.vocab();
        let mut sampler = LlamaSampler::greedy();
        let mut batch = LlamaBatch::new(1, 1);
        let mut pieces = Vec::new();
        let last = prompt_tokens + MAX_NEW_TOKENS - 1;
        for n_past in prompt_tokens..=last {
            let token = sampler.sample(&self.ctx, -1);
            if vocab.is_eog(token) {
                break;
            }
            pieces.extend(vocab.token_to_piece(token, true, None));
            if n_past == last {
                break;
            }
            batch.clear();
            batch
                .add(token, n_past, &[0], true)
                .map_err(|e| e.to_string())?;
            self.ctx.decode(&mut batch).map_err(|e| e.to_string())?;
        }
        let text = String::from_utf8_lossy(&pieces);
        Ok(strip_prefix(&text).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    /// A fresh directory with `part` holding "abc".
    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("huss-{}-{name}", std::process::id()));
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
        assert!(accept(&part, MODEL.sha256, &dir.join("model")).is_err());
        assert!(!part.exists() && !dir.join("model").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_prefix_before_the_transcript_is_stripped() {
        let plain = "It's needed to do VLM tuning on DeepSeek.";
        assert_eq!(strip_prefix(plain), plain);
        assert_eq!(
            strip_prefix("language English<asr_text>It's needed."),
            "It's needed."
        );
        assert_eq!(
            strip_prefix("<think>language English</think>It's needed."),
            "It's needed."
        );
        assert_eq!(
            strip_prefix("<think>\nlanguage English\n</think>\n\nIt's needed."),
            "It's needed."
        );
        assert_eq!(strip_prefix("<asr_text>It's needed."), "It's needed.");
        assert_eq!(strip_prefix("language English<asr_text>"), "");
        assert_eq!(strip_prefix(""), "");
        assert_eq!(strip_prefix("<think>language English</think>"), "");
        assert_eq!(strip_prefix("<think>language English"), "");
        assert_eq!(strip_prefix("<think>\nlanguage English\n"), "");
    }

    #[test]
    fn a_transcript_that_starts_with_language_survives() {
        assert_eq!(strip_prefix("language is fun"), "language is fun");
        assert_eq!(strip_prefix("languages are fun"), "languages are fun");
    }

    #[test]
    fn the_prompt_matches_the_benchmark_template() {
        assert_eq!(
            chat_prompt(Some("Glossary: VLM, MLX.")),
            "<|im_start|>user\nGlossary: VLM, MLX. (language: en)<__media__><|im_end|>\n<|im_start|>assistant\n"
        );
        assert_eq!(
            chat_prompt(None),
            "<|im_start|>user\nTranscribe audio to text (language: en)<__media__><|im_end|>\n<|im_start|>assistant\n"
        );
    }
}
