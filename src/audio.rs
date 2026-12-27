//! Microphone capture: 16 kHz mono in memory, open only between `start` and `finish`.

use crate::ffi::*;
use objc2_foundation::NSString;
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

/// Which microphone to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    /// The Mac's built-in microphone; the system default if there is none.
    BuiltIn,
    /// Whatever macOS uses as its default input.
    Default,
    /// The input whose name matches this text, ignoring case; the system default if none does.
    Named(String),
}

impl Input {
    /// Reads the `input_device` setting: "built-in" (the default), "default", or a device name.
    pub fn parse(value: &str) -> Input {
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("built-in")
            || trimmed.eq_ignore_ascii_case("builtin")
        {
            Input::BuiltIn
        } else if trimmed.eq_ignore_ascii_case("default") || trimmed.eq_ignore_ascii_case("system")
        {
            Input::Default
        } else {
            Input::Named(trimmed.to_string())
        }
    }
}

/// An input-capable audio device, as the Hardware Abstraction Layer sees it.
#[derive(Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub uid: String,
    pub built_in: bool,
}

/// Picks the device `input` asks for from `devices`. `None` means the system default.
pub fn choose<'a>(input: &Input, devices: &'a [Device]) -> Option<&'a Device> {
    match input {
        Input::Default => None,
        Input::BuiltIn => devices.iter().find(|d| d.built_in),
        Input::Named(name) => {
            let want = name.to_lowercase();
            devices
                .iter()
                .find(|d| d.name.to_lowercase() == want)
                .or_else(|| {
                    devices
                        .iter()
                        .find(|d| d.name.to_lowercase().contains(&want))
                })
        }
    }
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        selector,
        scope,
        element: kAudioObjectPropertyElementMain,
    }
}

fn property<T: Copy>(object: u32, selector: u32, scope: u32) -> Option<T> {
    let addr = address(selector, scope);
    let mut size = std::mem::size_of::<T>() as u32;
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &addr,
            0,
            null(),
            &mut size,
            value.as_mut_ptr().cast(),
        )
    };
    (status == 0 && size as usize == std::mem::size_of::<T>())
        .then(|| unsafe { value.assume_init() })
}

fn string_property(object: u32, selector: u32) -> Option<String> {
    let cf: CFTypeRef = property(object, selector, kAudioObjectPropertyScopeGlobal)?;
    if cf.is_null() {
        return None;
    }
    // SAFETY: Core Audio returns a CFString (bridged to NSString) that this call owns.
    let text = unsafe { (*(cf as *const NSString)).to_string() };
    unsafe { CFRelease(cf) };
    Some(text)
}

#[repr(C)]
struct AudioBuffer {
    channels: u32,
    byte_size: u32,
    data: *mut c_void,
}

/// A variable-length Core Audio list of buffers.
#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 1],
}

/// Audio devices report input channels in an AudioBufferList: a buffer count, then each
/// AudioBuffer's channel count, byte size and pointer.
fn input_channels(id: u32) -> usize {
    let addr = address(
        kAudioDevicePropertyStreamConfiguration,
        kAudioObjectPropertyScopeInput,
    );
    let mut size = 0u32;
    if unsafe { AudioObjectGetPropertyDataSize(id, &addr, 0, null(), &mut size) } != 0
        || size < std::mem::offset_of!(AudioBufferList, buffers) as u32
    {
        return 0;
    }
    let mut bytes = vec![0u8; size as usize];
    if unsafe {
        AudioObjectGetPropertyData(id, &addr, 0, null(), &mut size, bytes.as_mut_ptr().cast())
    } != 0
    {
        return 0;
    }
    let len = (size as usize).min(bytes.len());
    let count = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let start = std::mem::offset_of!(AudioBufferList, buffers);
    let stride = std::mem::size_of::<AudioBuffer>();
    let mut channels = 0;
    for i in 0..count {
        let at = start + i * stride;
        if at + std::mem::size_of::<u32>() > len {
            break;
        }
        channels +=
            u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
    }
    channels
}

fn input_devices() -> Vec<Device> {
    let addr = address(
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    );
    let mut size = 0u32;
    if unsafe {
        AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &addr, 0, null(), &mut size)
    } != 0
    {
        return Vec::new();
    }
    let mut ids = vec![0u32; size as usize / std::mem::size_of::<u32>()];
    if unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject,
            &addr,
            0,
            null(),
            &mut size,
            ids.as_mut_ptr().cast(),
        )
    } != 0
    {
        return Vec::new();
    }
    ids.truncate((size as usize / std::mem::size_of::<u32>()).min(ids.len()));
    ids.into_iter()
        .filter_map(|id| {
            let alive: u32 = property(
                id,
                kAudioDevicePropertyDeviceIsAlive,
                kAudioObjectPropertyScopeGlobal,
            )?;
            if alive == 0 || input_channels(id) == 0 {
                return None;
            }
            let transport: u32 = property(
                id,
                kAudioDevicePropertyTransportType,
                kAudioObjectPropertyScopeGlobal,
            )?;
            let name = string_property(id, kAudioObjectPropertyName)?;
            let uid = string_property(id, kAudioDevicePropertyDeviceUID)?;
            Some(Device {
                name,
                uid,
                built_in: transport == kAudioDeviceTransportTypeBuiltIn,
            })
        })
        .collect()
}

/// The UID of the device the setting asks for, or `None` to leave the queue on the system
/// default: a Mac without a built-in microphone, or an override that is not connected.
fn selected_uid(input: &Input) -> Option<String> {
    let devices = input_devices();
    if let Some(device) = choose(input, &devices) {
        return Some(device.uid.clone());
    }
    if let Input::Named(name) = input {
        eprintln!("earshot: no microphone named {name:?}; using the system default");
    }
    None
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
    /// Opens the input `input` asks for. `on_chunk` runs on an audio thread each time a minute of
    /// sound has arrived, until the session takes it.
    pub fn start(
        input: &Input,
        on_chunk: impl Fn() + Send + Sync + 'static,
    ) -> Result<Recording, String> {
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
            if let Some(uid) = selected_uid(input) {
                // kAudioQueueProperty_CurrentDevice takes the device's UID as a CFString.
                let ns = NSString::from_str(&uid);
                let value: CFTypeRef = &*ns as *const NSString as CFTypeRef;
                let status = AudioQueueSetProperty(
                    recording.queue,
                    kAudioQueuePropertyCurrentDevice,
                    (&value as *const CFTypeRef).cast(),
                    std::mem::size_of::<CFTypeRef>() as u32,
                );
                if status != 0 {
                    eprintln!(
                        "earshot: could not select microphone {uid:?} ({status}); using the system default"
                    );
                }
            }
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

    fn device(name: &str, built_in: bool) -> Device {
        Device {
            name: name.into(),
            uid: format!("uid-{name}"),
            built_in,
        }
    }

    #[test]
    fn input_setting_reads_special_values_and_names() {
        assert_eq!(Input::parse(""), Input::BuiltIn);
        assert_eq!(Input::parse("built-in"), Input::BuiltIn);
        assert_eq!(Input::parse(" Built-In "), Input::BuiltIn);
        assert_eq!(Input::parse("default"), Input::Default);
        assert_eq!(Input::parse("AirPods"), Input::Named("AirPods".into()));
    }

    #[test]
    fn the_built_in_microphone_wins_over_airpods() {
        let devices = [
            device("Harry's AirPods Pro", false),
            device("MacBook Pro Microphone", true),
        ];
        assert_eq!(
            choose(&Input::BuiltIn, &devices).unwrap().uid,
            "uid-MacBook Pro Microphone"
        );
        assert_eq!(choose(&Input::Default, &devices), None);
        assert_eq!(
            choose(&Input::Named("airpods".into()), &devices)
                .unwrap()
                .uid,
            "uid-Harry's AirPods Pro"
        );
    }

    #[test]
    fn a_named_input_matches_exactly_first_then_by_part() {
        let devices = [
            device("AirPods", false),
            device("Studio Display Microphone", true),
        ];
        assert_eq!(
            choose(&Input::Named("AIRPODS".into()), &devices)
                .unwrap()
                .uid,
            "uid-AirPods"
        );
        assert_eq!(
            choose(&Input::Named("display".into()), &devices)
                .unwrap()
                .uid,
            "uid-Studio Display Microphone"
        );
        assert_eq!(choose(&Input::Named("Blue Yeti".into()), &devices), None);
    }

    #[test]
    fn without_a_built_in_input_the_default_is_kept() {
        let devices = [device("AirPods", false)];
        assert_eq!(choose(&Input::BuiltIn, &devices), None);
    }
}
