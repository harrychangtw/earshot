//! Microphone capture: 16 kHz mono in memory, open only between `start` and `finish`.

use crate::ffi::*;
use objc2_foundation::NSString;
use std::borrow::Cow;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: usize = 16_000;
/// Samples in one chunk of a long recording: a minute.
pub const CHUNK_SAMPLES: usize = 60 * SAMPLE_RATE;

/// 20 ms per buffer, so a release loses at most that much.
const BUFFER_SAMPLES: usize = SAMPLE_RATE / 50;
const BUFFERS: usize = 8;

/// How many times to try starting a microphone before giving up, and the pause between tries. A
/// call or voice-processing unit starting or stopping at that moment can fail a start briefly.
const START_TRIES: u32 = 2;
const RETRY_DELAY: Duration = Duration::from_millis(60);

/// 30 ms, the frame the speech check looks at.
const FRAME: usize = SAMPLE_RATE * 30 / 1000;
/// A frame this loud (RMS) counts as voice even in a noisy room. A quiet room is about 0.001 to
/// 0.002.
const VOICE_LEVEL: f32 = 0.005;
/// In a quiet recording the speech threshold drops with the room's own floor, but never below this
/// (RMS -52 dBFS): softer than this is not speech, however quiet the room is.
const QUIET_VOICE_LEVEL: f32 = 0.0025;
/// Quiet speech is counted when it stands this far (about 8 dB) above the recording's floor, as
/// when a call's voice processing or a far-away microphone turns the gain down.
const VOICE_ABOVE_FLOOR: f32 = 2.5;
/// Voice frames a recording needs: 150 ms.
const VOICE_FRAMES: usize = 5;
/// Faint recordings (peak below this) are lifted to LIFT_PEAK before transcription.
const LIFT_BELOW: f32 = 0.05;
const LIFT_PEAK: f32 = 0.3;
/// The most the model input is boosted (about 24 dB); below that it is noise, not speech.
const LIFT_MAX: f32 = 16.0;

/// The level of the latest buffer, as f32 bits.
static LEVEL: AtomicU32 = AtomicU32::new(0);

/// How loud the microphone is now (RMS).
pub fn level() -> f32 {
    f32::from_bits(LEVEL.load(Ordering::Relaxed))
}

pub fn rms(samples: &[f32]) -> f32 {
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len().max(1) as f32).sqrt()
}

/// How long the meter's recent peak holds: about a second, so loud syllables set the scale for
/// the bars around them.
const METER_PEAK_TAU: f32 = 0.45;
/// Headroom above the recent peak, so the loudest syllable reaches near the top of the bars
/// without pegging there.
const METER_HEADROOM: f32 = 1.25;
/// How far below the recent peak still lifts the bars: 30 dB.
const METER_RANGE_DB: f64 = 30.0;
/// Smoothing times for the bars: quick to follow syllables up and down while speech is heard,
/// and about a second to settle to dots once it stops.
const METER_ATTACK_TAU: f32 = 0.02;
const METER_FOLLOW_TAU: f32 = 0.05;
const METER_RELEASE_TAU: f32 = 0.22;
/// How long one tick of the overlay's meter timer is, used for the first level it sees.
const METER_TICK: f32 = 0.05;
/// Heights below this are drawn as dots anyway, and are reported as no level.
const METER_DOT: f64 = 0.01;

/// The meter's auto-gain: turns the microphone's raw level into a bar height from 0 to 1. The
/// bars scale to the loudest sound of the last second or so, so quiet speech that the recording
/// lift can still transcribe fills the bars, while the room's own floor and real silence stay at
/// dots. Pure state: the caller passes the level and the time.
pub struct Meter {
    /// Raw levels since the microphone opened, for the room's quiet floor.
    levels: Vec<f32>,
    /// The loudest recent level, falling away over about a second.
    peak: f32,
    /// The height shown now, from 0 to 1.
    height: f64,
    /// When the last level came in.
    last: Option<Instant>,
}

impl Meter {
    pub const fn new() -> Meter {
        Meter {
            levels: Vec::new(),
            peak: 0.0,
            height: 0.0,
            last: None,
        }
    }

    /// Takes the microphone's raw level (RMS) now and returns the height of its bar.
    pub fn update(&mut self, level: f32, now: Instant) -> f64 {
        let dt = self.last.map_or(METER_TICK, |last| {
            now.saturating_duration_since(last).as_secs_f32().min(1.0)
        });
        self.last = Some(now);
        let level = if level.is_finite() {
            level.max(0.0)
        } else {
            0.0
        };
        self.levels.push(level);
        // The same gate the speech check uses, over what the microphone has heard so far.
        let gate =
            (noise_floor(&self.levels) * VOICE_ABOVE_FLOOR).clamp(QUIET_VOICE_LEVEL, VOICE_LEVEL);
        self.peak *= (-dt / METER_PEAK_TAU).exp();
        let target = if level > gate {
            self.peak = self.peak.max(level);
            ratio_to_height(level / (self.peak * METER_HEADROOM))
        } else {
            0.0
        };
        let tau = if target == 0.0 {
            METER_RELEASE_TAU
        } else if target > self.height {
            METER_ATTACK_TAU
        } else {
            METER_FOLLOW_TAU
        };
        let follow = 1.0 - (-dt / tau).exp();
        self.height += (target - self.height) * f64::from(follow);
        if self.height < METER_DOT {
            self.height = 0.0;
        }
        self.height
    }
}

/// A level relative to the meter's recent peak, as a height from 0 to 1. The curve is in dB so
/// syllables spread across the full height, with headroom keeping the loudest just short of the
/// top.
fn ratio_to_height(ratio: f32) -> f64 {
    if !ratio.is_finite() || ratio <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * f64::from(ratio).log10();
    (1.0 + db / METER_RANGE_DB).clamp(0.0, 1.0)
}

/// The loudest that the monitor has heard since its bars last moved, as f32 bits.
static MONITOR_LEVEL: AtomicU32 = AtomicU32::new(0);
static MONITOR_METER: Mutex<Meter> = Mutex::new(Meter::new());

/// Takes in what the monitor hears, from the microphone or the Mac.
pub fn monitor_heard(samples: &[f32]) {
    // The bits of numbers from 0 up are in the order of the numbers.
    MONITOR_LEVEL.fetch_max(rms(samples).to_bits(), Ordering::Relaxed);
}

/// The height of the monitor's next bar, from 0 to 1.
pub fn monitor_height() -> f64 {
    let level = f32::from_bits(MONITOR_LEVEL.swap(0, Ordering::Relaxed));
    let mut meter = MONITOR_METER.lock().unwrap_or_else(|e| e.into_inner());
    meter.update(level, Instant::now())
}

/// The meter, while the microphone is open.
static METER: Mutex<Meter> = Mutex::new(Meter::new());

/// The microphone's level as a bar height from 0 to 1, auto-gained to the last second or so.
pub fn metered_height() -> f64 {
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    meter.update(level(), Instant::now())
}

/// Starts the meter over for a new recording: room floor, peak and bars reset.
fn reset_meter() {
    *METER.lock().unwrap_or_else(|e| e.into_inner()) = Meter::new();
}

/// The quiet floor of a recording: about the 10th percentile of its frame levels, so syllables
/// and pauses in the speech itself do not hide it.
fn noise_floor(frames: &[f32]) -> f32 {
    let mut sorted = frames.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted[sorted.len() / 10]
}

/// Whether `samples` hold enough sound to be speech. Without this Whisper invents words.
pub fn has_speech(samples: &[f32]) -> bool {
    let frames: Vec<f32> = samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|f| rms(f))
        .collect();
    if frames.len() < VOICE_FRAMES {
        return false;
    }
    // In a quiet room the threshold follows the room's floor down, so faint speech (for instance
    // from a microphone another app's processing has turned down) still counts; a noisy room keeps
    // the full VOICE_LEVEL, and a steady hum is not above the threshold set by its own level.
    let level = (noise_floor(&frames) * VOICE_ABOVE_FLOOR).clamp(QUIET_VOICE_LEVEL, VOICE_LEVEL);
    frames
        .iter()
        .filter(|&&r| r > level)
        .take(VOICE_FRAMES)
        .count()
        == VOICE_FRAMES
}

/// `samples` scaled up when they are faint, so that speech a call's processing made quiet still
/// transcribes well. Already clear recordings are returned untouched.
pub fn lifted(samples: &[f32]) -> Cow<'_, [f32]> {
    let peak = samples.iter().fold(0.0f32, |most, s| most.max(s.abs()));
    if peak <= 0.0 || peak >= LIFT_BELOW {
        return Cow::Borrowed(samples);
    }
    let gain = (LIFT_PEAK / peak).min(LIFT_MAX);
    Cow::Owned(samples.iter().map(|s| s * gain).collect())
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub uid: String,
    pub built_in: bool,
    /// Another process holds this device in hog mode, so opening it here would only yield
    /// silence. Normal sharing (a call holding the microphone alongside Huss) is not this.
    pub exclusive: bool,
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

pub(crate) fn property<T: Copy>(object: u32, selector: u32, scope: u32) -> Option<T> {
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
pub(crate) struct AudioBuffer {
    pub channels: u32,
    pub byte_size: u32,
    pub data: *mut c_void,
}

/// A variable-length Core Audio list of buffers.
#[repr(C)]
pub(crate) struct AudioBufferList {
    pub count: u32,
    pub buffers: [AudioBuffer; 1],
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
            let owner: i32 = property(
                id,
                kAudioDevicePropertyHogMode,
                kAudioObjectPropertyScopeGlobal,
            )
            .unwrap_or(-1);
            Some(Device {
                name,
                uid,
                built_in: transport == kAudioDeviceTransportTypeBuiltIn,
                exclusive: owner > 0 && owner != std::process::id() as i32,
            })
        })
        .collect()
}

/// The UID of the system's default input device, when it has one.
fn default_input_uid() -> Option<String> {
    let id: u32 = property(
        kAudioObjectSystemObject,
        kAudioHardwarePropertyDefaultInputDevice,
        kAudioObjectPropertyScopeGlobal,
    )?;
    string_property(id, kAudioDevicePropertyDeviceUID)
}

/// The microphones to try opening, best first, as device UIDs; `None` is the system default. The
/// one the setting asks for comes first, then the system default if it is another device. A
/// device another app holds exclusively is left out: opening it would only record silence.
pub fn candidates(
    input: &Input,
    devices: &[Device],
    default_uid: Option<&str>,
) -> Vec<Option<String>> {
    let default_exclusive =
        default_uid.is_some_and(|uid| devices.iter().any(|d| d.uid == uid && d.exclusive));
    let mut out = Vec::new();
    if let Some(device) = choose(input, devices).filter(|d| !d.exclusive) {
        out.push(Some(device.uid.clone()));
    }
    let already = default_uid.is_some_and(|uid| out.iter().any(|c| c.as_deref() == Some(uid)));
    if !default_exclusive && !already {
        out.push(None);
    }
    out
}

struct Shared {
    samples: Mutex<Vec<f32>>,
    on_chunk: Box<dyn Fn() + Send + Sync>,
    /// The bars follow this recording.
    metered: bool,
}

/// A running recording. Dropping it closes the microphone and discards the sound.
pub struct Recording {
    queue: AudioQueueRef,
    shared: Box<Shared>,
}

// SAFETY: Core Audio's queue calls may come from any thread, and `Shared` is behind a lock.
unsafe impl Send for Recording {}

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
    if shared.metered {
        LEVEL.store(rms(new).to_bits(), Ordering::Relaxed);
    } else {
        monitor_heard(new);
    }
    let reached = append(
        &mut shared.samples.lock().unwrap_or_else(|e| e.into_inner()),
        new,
    );
    if reached {
        (shared.on_chunk)();
    }
    unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, null()) };
}

pub(crate) fn check(call: &str, status: i32) -> Result<(), String> {
    match status {
        0 => Ok(()),
        s => Err(format!("{call} failed ({s})")),
    }
}

fn input_format() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        sample_rate: SAMPLE_RATE as f64,
        format_id: kAudioFormatLinearPCM,
        format_flags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        bytes_per_packet: 4,
        frames_per_packet: 1,
        bytes_per_frame: 4,
        channels_per_frame: 1,
        bits_per_channel: 32,
        reserved: 0,
    }
}

/// Creates, fills and starts an input queue on the device `uid`, or the system default when
/// `uid` is `None`. On failure the queue is disposed before returning.
///
/// # Safety
/// `info` must point to the `Shared` that lives until the returned queue is disposed.
unsafe fn open_queue(info: *mut c_void, uid: Option<&str>) -> Result<AudioQueueRef, String> {
    let format = input_format();
    let mut queue: AudioQueueRef = null_mut();
    unsafe {
        check(
            "AudioQueueNewInput",
            AudioQueueNewInput(&format, on_buffer, info, null(), null(), 0, &mut queue),
        )?;
        let started = (|| -> Result<(), String> {
            if let Some(uid) = uid {
                // kAudioQueueProperty_CurrentDevice takes the device's UID as a CFString.
                let ns = NSString::from_str(uid);
                let value: CFTypeRef = &*ns as *const NSString as CFTypeRef;
                let status = AudioQueueSetProperty(
                    queue,
                    kAudioQueuePropertyCurrentDevice,
                    (&value as *const CFTypeRef).cast(),
                    std::mem::size_of::<CFTypeRef>() as u32,
                );
                if status != 0 {
                    eprintln!(
                        "huss: could not select microphone {uid:?} ({status}); using the system default"
                    );
                }
            }
            for _ in 0..BUFFERS {
                let mut buffer = null_mut();
                check(
                    "AudioQueueAllocateBuffer",
                    AudioQueueAllocateBuffer(queue, (BUFFER_SAMPLES * 4) as u32, &mut buffer),
                )?;
                check(
                    "AudioQueueEnqueueBuffer",
                    AudioQueueEnqueueBuffer(queue, buffer, 0, null()),
                )?;
            }
            check("AudioQueueStart", AudioQueueStart(queue, null()))
        })();
        match started {
            Ok(()) => Ok(queue),
            Err(why) => {
                AudioQueueDispose(queue, true);
                Err(why)
            }
        }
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
        reset_meter();
        Recording::open(input, Box::new(on_chunk), true)
    }

    /// Opens the input for the monitor, beside any dictation: the bars do not follow it.
    pub fn listen(input: &Input) -> Result<Recording, String> {
        *MONITOR_METER.lock().unwrap_or_else(|e| e.into_inner()) = Meter::new();
        Recording::open(input, Box::new(|| ()), false)
    }

    fn open(
        input: &Input,
        on_chunk: Box<dyn Fn() + Send + Sync>,
        metered: bool,
    ) -> Result<Recording, String> {
        let devices = input_devices();
        if let Input::Named(name) = input
            && choose(input, &devices).is_none()
        {
            eprintln!("huss: no microphone named {name:?}; using the system default");
        }
        let default_uid = default_input_uid();
        let choices = candidates(input, &devices, default_uid.as_deref());
        if choices.is_empty() {
            return Err("the microphone is in use exclusively by another app".into());
        }
        let mut recording = Recording {
            queue: null_mut(),
            shared: Box::new(Shared {
                samples: Mutex::new(Vec::with_capacity(10 * SAMPLE_RATE)),
                on_chunk,
                metered,
            }),
        };
        let info = &raw const *recording.shared as *mut c_void;
        let mut last = "no microphone".to_owned();
        for (index, uid) in choices.iter().enumerate() {
            for attempt in 0..START_TRIES {
                // SAFETY: `info` points to `recording.shared`, which lives until the queue is
                // disposed in Drop.
                match unsafe { open_queue(info, uid.as_deref()) } {
                    Ok(queue) => {
                        recording.queue = queue;
                        return Ok(recording);
                    }
                    Err(why) => {
                        last = why;
                        if attempt + 1 < START_TRIES {
                            std::thread::sleep(RETRY_DELAY);
                        }
                    }
                }
            }
            if index + 1 < choices.len() {
                eprintln!(
                    "huss: microphone {} failed ({last}); trying another",
                    uid.as_deref().unwrap_or("(system default)")
                );
            }
        }
        Err(last)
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
    fn quiet_speech_over_a_quiet_room_is_heard_but_a_noisy_room_stays_quiet() {
        // A microphone turned down by a call's processing: speech at 0.003 over a 0.0005 floor.
        let quiet = tone(0.0005, 500);
        assert!(has_speech(
            &[quiet.clone(), tone(0.003, 250), quiet.clone()].concat()
        ));
        // The same level is not speech over a floor as loud as the room itself.
        let noisy = tone(0.003, 2000);
        assert!(!has_speech(&noisy));
        // Steady room noise at 0.002 is still not speech, even next to digital silence.
        let silence = tone(0.0, 500);
        assert!(!has_speech(
            &[silence.clone(), tone(0.002, 1000), silence].concat()
        ));
    }

    #[test]
    fn faint_recordings_are_lifted_for_the_model_and_clear_ones_are_untouched() {
        let quiet = [0.01f32, -0.02, 0.01];
        let up = lifted(&quiet);
        let peak = up.iter().fold(0.0f32, |most, s| most.max(s.abs()));
        assert!((peak - LIFT_PEAK).abs() < 1e-6);
        // Never more than LIFT_MAX, so near-silence is not blown up into noise.
        let tiny = [0.0001f32, -0.0001];
        let up = lifted(&tiny);
        assert!((up[0] - 0.0001 * LIFT_MAX).abs() < 1e-9);
        let loud = [0.5f32, -0.8];
        assert!(matches!(lifted(&loud), Cow::Borrowed(_)));
        assert_eq!(&*lifted(&loud), &loud[..]);
        // Ordinary speech is neither boosted nor cut.
        let normal = [0.1f32, -0.15];
        assert!(matches!(lifted(&normal), Cow::Borrowed(_)));
        assert_eq!(&*lifted(&[0.0, 0.0]), &[0.0, 0.0][..]);
        assert!(lifted(&[]).is_empty());
    }

    /// Runs `levels` through a new meter one tick apart, returning each bar height.
    fn meter_run(levels: &[f32]) -> Vec<f64> {
        let start = Instant::now();
        let mut meter = Meter::new();
        levels
            .iter()
            .enumerate()
            .map(|(i, &level)| {
                meter.update(level, start + Duration::from_millis(50 * (i + 1) as u64))
            })
            .collect()
    }

    #[test]
    fn room_tone_and_steady_hum_stay_at_dots() {
        for level in [0.0, 0.0005, 0.0015, 0.002, 0.003, 0.004] {
            let heights = meter_run(&[level; 60]);
            assert!(heights.iter().all(|&h| h == 0.0), "{level}: {heights:?}");
        }
    }

    #[test]
    fn speech_uses_the_bar_height_without_tiny_bars_or_pegging() {
        let room = [0.0015f32; 20];
        // Syllables of a few ticks each: stressed then softer, as a voice's level moves.
        let syllables = [
            0.06, 0.06, 0.06, 0.06, 0.02, 0.02, 0.02, 0.008, 0.008, 0.008, 0.06, 0.06, 0.06, 0.025,
            0.025, 0.025, 0.01, 0.01, 0.01, 0.06, 0.06, 0.06,
        ];
        let levels = [&room[..], &syllables].concat();
        let heights = meter_run(&levels);
        let speech = &heights[room.len()..];
        let high = speech.iter().cloned().fold(0.0f64, f64::max);
        let low = speech.iter().cloned().fold(1.0f64, f64::min);
        // The loudest syllables come close to the top but do not sit pinned there.
        assert!(high > 0.8, "high {high}");
        assert!(high < 0.97, "high {high}");
        // Softer syllables still lift clear of the dots, across the range.
        assert!(low > 0.25, "low {low}");
        assert!(high - low > 0.4, "range {low}..{high}");
    }

    #[test]
    fn quiet_speech_that_transcribes_fills_the_bars() {
        // A call's voice processing turns the microphone down: speech at 0.003 over a 0.0005 room.
        let quiet = tone(0.0005, 500);
        let speech = tone(0.003, 500);
        assert!(has_speech(
            &[quiet.clone(), speech.clone(), quiet.clone()].concat()
        ));
        let levels = [&[0.0005f32; 20][..], &[0.003; 20], &[0.0005; 20]].concat();
        let heights = meter_run(&levels);
        let during = &heights[20..40];
        assert!(
            during.iter().all(|&h| h > 0.75),
            "quiet speech should lift the bars: {during:?}"
        );
        // Once the speech stops the bars fall back to dots.
        assert_eq!(*heights.last().unwrap(), 0.0);
    }

    #[test]
    fn bars_fall_smoothly_and_settle_to_dots_about_a_second_after_speech() {
        let room = [0.0015f32; 20];
        let speech = [0.05f32; 10];
        let levels = [&room[..], &speech, &[0.0015; 30]].concat();
        let heights = meter_run(&levels);
        let after = &heights[30..]; // from the first silence tick
        // Still visibly falling a quarter-second later, lower half a second later.
        assert!(after[4] > 0.15, "{:?}", &after[..10]);
        assert!(after[9] < after[4]);
        assert!(after[14] < after[9] * 0.35);
        // Dots again by about a second.
        assert_eq!(after[19], 0.0, "{:?}", &after[..25]);
    }

    #[test]
    fn the_meter_scales_to_the_loudest_recent_sound() {
        // Loud speech sets the scale; after a pause, quiet speech is lifted to the same height.
        let room = [0.0015f32; 10];
        let loud = [0.2f32; 10];
        let pause = [0.0015f32; 20];
        let quiet = [0.02f32; 10];
        let levels = [&room[..], &loud, &pause, &quiet].concat();
        let heights = meter_run(&levels);
        let loud_high = heights[10..20].iter().cloned().fold(0.0f64, f64::max);
        let quiet_high = heights[40..50].iter().cloned().fold(0.0f64, f64::max);
        assert!(loud_high > 0.8, "{loud_high}");
        assert!(quiet_high > 0.8, "{quiet_high}");
    }

    #[test]
    fn ratio_heights_are_bounded() {
        assert_eq!(ratio_to_height(0.0), 0.0);
        assert_eq!(ratio_to_height(f32::NAN), 0.0);
        assert_eq!(ratio_to_height(1.0), 1.0);
        assert_eq!(ratio_to_height(0.001), 0.0);
        assert!(ratio_to_height(0.8) < 1.0);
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
            exclusive: false,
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

    #[test]
    fn candidates_try_the_setting_then_the_default_and_skip_an_exclusive_device() {
        let built_in = device("MacBook Pro Microphone", true);
        let airpods = device("Harry's AirPods Pro", false);
        let devices = [airpods.clone(), built_in.clone()];

        // Built-in is the default: one try.
        assert_eq!(
            candidates(&Input::BuiltIn, &devices, Some(&built_in.uid)),
            vec![Some(built_in.uid.clone())]
        );
        // Built-in differs from the default: try the default next.
        assert_eq!(
            candidates(&Input::BuiltIn, &devices, Some(&airpods.uid)),
            vec![Some(built_in.uid.clone()), None]
        );
        // Another app holds the built-in exclusively: fall back to the free default.
        let mut held = built_in.clone();
        held.exclusive = true;
        assert_eq!(
            candidates(
                &Input::BuiltIn,
                &[airpods.clone(), held.clone()],
                Some(&airpods.uid)
            ),
            vec![None]
        );
        // Both held: nothing left to open, rather than recording silence.
        let mut held_airpods = airpods.clone();
        held_airpods.exclusive = true;
        assert!(candidates(&Input::BuiltIn, &[held_airpods, held], Some(&airpods.uid)).is_empty());
        // The default setting asks for the system default alone.
        assert_eq!(
            candidates(&Input::Default, &devices, Some(&built_in.uid)),
            vec![None]
        );
    }
}
