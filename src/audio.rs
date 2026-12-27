//! Microphone capture: 16 kHz mono in memory, open only between `start` and `finish`.

use crate::ffi::*;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

pub const SAMPLE_RATE: usize = 16_000;
/// Samples in one chunk of a long recording: a minute.
pub const CHUNK_SAMPLES: usize = 60 * SAMPLE_RATE;

/// 20 ms per buffer, so a release loses at most that much.
const BUFFER_SAMPLES: usize = SAMPLE_RATE / 50;
const BUFFERS: usize = 8;

/// 30 ms, the frame the speech check looks at.
const FRAME: usize = SAMPLE_RATE * 30 / 1000;
/// A frame this loud (RMS) counts as voice. A quiet room is about 0.001 to 0.002.
const VOICE_LEVEL: f32 = 0.005;
/// Voice frames a recording needs: 150 ms.
const VOICE_FRAMES: usize = 5;

/// The level of the latest buffer, as f32 bits.
static LEVEL: AtomicU32 = AtomicU32::new(0);

/// How loud the microphone is now (RMS).
pub fn level() -> f32 {
    f32::from_bits(LEVEL.load(Ordering::Relaxed))
}

fn rms(samples: &[f32]) -> f32 {
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len().max(1) as f32).sqrt()
}

/// A level as a height from 0 to 1: a quiet room (0.002) is 0 and loud speech (0.2) 1. By ear,
/// then bent so that syllables stand out.
pub fn rms_to_height(rms: f32) -> f64 {
    if !rms.is_finite() {
        return 0.0;
    }
    ((f64::from(rms).log10() + 2.7) / 2.0)
        .clamp(0.0, 1.0)
        .powf(1.8)
}

/// Whether `samples` hold enough sound to be speech. Without this Whisper invents words.
pub fn has_speech(samples: &[f32]) -> bool {
    samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .filter(|f| rms(*f) > VOICE_LEVEL)
        .take(VOICE_FRAMES)
        .count()
        == VOICE_FRAMES
}

/// Adds `new` to `samples`. True when this call fills the first chunk, so the session can take
/// it and keep recording. It fires once per chunk: `samples` may keep growing until it is taken.
fn append(samples: &mut Vec<f32>, new: &[f32]) -> bool {
    let before = samples.len();
    samples.extend_from_slice(new);
    before < CHUNK_SAMPLES && samples.len() >= CHUNK_SAMPLES
}

struct Shared {
    samples: Mutex<Vec<f32>>,
    on_chunk: Box<dyn Fn() + Send + Sync>,
}

/// A running recording. Dropping it closes the microphone and discards the sound.
pub struct Recording {
    queue: AudioQueueRef,
    shared: Box<Shared>,
}

extern "C" fn on_buffer(
    info: *mut c_void,
    queue: AudioQueueRef,
    buffer: *mut AudioQueueBuffer,
    _: *const c_void,
    _: u32,
    _: *const c_void,
) {
    // SAFETY: `info` is the `Shared` that `Recording` keeps until the queue is disposed, and
    // Core Audio owns `buffer`, filled with `byte_size` bytes of f32 samples.
    let (shared, new) = unsafe {
        let b = &*buffer;
        (
            &*(info as *const Shared),
            std::slice::from_raw_parts(b.data as *const f32, b.byte_size as usize / 4),
        )
    };
    LEVEL.store(rms(new).to_bits(), Ordering::Relaxed);
    let reached = append(
        &mut shared.samples.lock().unwrap_or_else(|e| e.into_inner()),
        new,
    );
    if reached {
        (shared.on_chunk)();
    }
    unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, null()) };
}

fn check(call: &str, status: i32) -> Result<(), String> {
    match status {
        0 => Ok(()),
        s => Err(format!("{call} failed ({s})")),
    }
}

impl Recording {
    /// Opens the default input. `on_chunk` runs on an audio thread each time a minute of sound
    /// has arrived, until the session takes it.
    pub fn start(on_chunk: impl Fn() + Send + Sync + 'static) -> Result<Recording, String> {
        LEVEL.store(0, Ordering::Relaxed);
        let format = AudioStreamBasicDescription {
            sample_rate: SAMPLE_RATE as f64,
            format_id: kAudioFormatLinearPCM,
            format_flags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels_per_frame: 1,
            bits_per_channel: 32,
            reserved: 0,
        };
        let mut recording = Recording {
            queue: null_mut(),
            shared: Box::new(Shared {
                samples: Mutex::new(Vec::with_capacity(10 * SAMPLE_RATE)),
                on_chunk: Box::new(on_chunk),
            }),
        };
        let info = &raw const *recording.shared as *mut c_void;
        unsafe {
            check(
                "AudioQueueNewInput",
                AudioQueueNewInput(
                    &format,
                    on_buffer,
                    info,
                    null(),
                    null(),
                    0,
                    &mut recording.queue,
                ),
            )?;
            for _ in 0..BUFFERS {
                let mut buffer = null_mut();
                check(
                    "AudioQueueAllocateBuffer",
                    AudioQueueAllocateBuffer(
                        recording.queue,
                        (BUFFER_SAMPLES * 4) as u32,
                        &mut buffer,
                    ),
                )?;
                check(
                    "AudioQueueEnqueueBuffer",
                    AudioQueueEnqueueBuffer(recording.queue, buffer, 0, null()),
                )?;
            }
            check("AudioQueueStart", AudioQueueStart(recording.queue, null()))?;
        }
        Ok(recording)
    }

    /// The sound so far. The microphone closes when the recording is dropped.
    pub fn take(&self) -> Vec<f32> {
        std::mem::take(
            &mut self
                .shared
                .samples
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if !self.queue.is_null() {
            unsafe {
                AudioQueueStop(self.queue, true);
                AudioQueueDispose(self.queue, true);
            }
        }
    }
}

/// Reads a 16 kHz mono 16-bit WAV file.
pub fn read_wav(path: &str) -> Result<Vec<f32>, String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| format!("{path}: {e}"))?;
    let spec = reader.spec();
    if (spec.sample_rate, spec.channels, spec.bits_per_sample) != (SAMPLE_RATE as u32, 1, 16) {
        return Err(format!("{path}: need 16 kHz mono 16-bit"));
    }
    reader
        .samples::<i16>()
        .map(|s| s.map(|s| s as f32 / 32768.0).map_err(|e| e.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(level: f32, ms: usize) -> Vec<f32> {
        // A square wave's RMS is its level.
        (0..SAMPLE_RATE * ms / 1000)
            .map(|i| if i / 20 % 2 == 0 { level } else { -level })
            .collect()
    }

    #[test]
    fn silence_and_room_noise_are_not_speech() {
        assert!(!has_speech(&[]));
        assert!(!has_speech(&tone(0.0, 2000)));
        assert!(!has_speech(&tone(0.002, 2000)));
    }

    #[test]
    fn a_click_is_not_speech_but_a_word_is() {
        let quiet = tone(0.001, 500);
        let with = |ms| [quiet.clone(), tone(0.05, ms), quiet.clone()].concat();
        assert!(!has_speech(&with(60)));
        assert!(has_speech(&with(250)));
    }

    #[test]
    fn heights_follow_the_ear() {
        assert_eq!(rms_to_height(0.0), 0.0);
        assert_eq!(rms_to_height(0.0015), 0.0);
        assert!((0.3..0.6).contains(&rms_to_height(0.03)));
        assert_eq!(rms_to_height(0.5), 1.0);
        assert_eq!(rms_to_height(f32::NAN), 0.0);
        assert_eq!(rms(&[]), 0.0);
        assert_eq!(rms(&[0.5, -0.5]), 0.5);
    }

    #[test]
    fn append_signals_each_chunk_once_and_keeps_the_rest() {
        let mut samples = vec![0.0; CHUNK_SAMPLES - 10];
        assert!(!append(&mut samples, &[0.0; 5]));
        assert!(append(&mut samples, &[0.0; 20]));
        assert_eq!(samples.len(), CHUNK_SAMPLES + 15);
        // Until the session takes the chunk, the next buffers do not signal again.
        assert!(!append(&mut samples, &[0.0; 20]));
        assert_eq!(samples.len(), CHUNK_SAMPLES + 35);
        // Once taken, the next minute signals again.
        samples.clear();
        assert!(!append(&mut samples, &[0.0; CHUNK_SAMPLES - 1]));
        assert!(append(&mut samples, &[0.0; 1]));
    }
}
