//! What the Mac itself plays: a Core Audio tap on every app's output, read through a private
//! aggregate device. The sound still goes to the speakers. macOS asks once for "System Audio
//! Recording"; without that the tap hands over silence.

use super::resample::Resampler;
use crate::audio::{AudioBufferList, check, monitor_heard, property};
use crate::ffi::*;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{AnyThread, ClassType, class, msg_send};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSObject, NSString, NSUUID, ns_string};
use std::ffi::{CStr, c_void};
use std::ptr::null_mut;
use std::sync::Mutex;

type CreateTap = unsafe extern "C" fn(*const AnyObject, *mut u32) -> i32;
type DestroyTap = unsafe extern "C" fn(u32) -> i32;

/// The tap calls came with macOS 14.2, so they are looked up rather than linked.
///
/// # Safety
/// `F` must be the function's type.
unsafe fn find<F: Copy>(name: &CStr) -> Option<F> {
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    // SAFETY: a function pointer is as large as a data pointer here.
    (!found.is_null()).then(|| unsafe { std::mem::transmute_copy(&found) })
}

struct Shared {
    /// Mono sound at the tap's own rate, as it came in.
    raw: Mutex<Vec<f32>>,
}

/// The running tap. Dropping it stops listening.
pub struct SystemAudio {
    tap: u32,
    device: u32,
    proc_id: *mut c_void,
    shared: Box<Shared>,
    resampler: Resampler,
}

// SAFETY: Core Audio's calls may come from any thread, and the callback only reads `shared`.
unsafe impl Send for SystemAudio {}

extern "C" fn on_sound(
    _: u32,
    _: *const c_void,
    input: *const AudioBufferList,
    _: *const c_void,
    _: *mut AudioBufferList,
    _: *const c_void,
    info: *mut c_void,
) -> i32 {
    // SAFETY: `info` is the `Shared` that outlives the callback, and Core Audio hands over
    // buffers of f32 samples, `byte_size` bytes each.
    unsafe {
        let shared = &*(info as *const Shared);
        if input.is_null() || (*input).count == 0 {
            return 0;
        }
        let buffer = &(*input).buffers[0];
        if buffer.data.is_null() {
            return 0;
        }
        let channels = buffer.channels.max(1) as usize;
        let samples =
            std::slice::from_raw_parts(buffer.data as *const f32, buffer.byte_size as usize / 4);
        let mut raw = shared.raw.lock().unwrap_or_else(|e| e.into_inner());
        let before = raw.len();
        raw.extend(
            samples
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
        monitor_heard(&raw[before..]);
    }
    0
}

impl SystemAudio {
    pub fn start() -> Result<SystemAudio, String> {
        // SAFETY: these are the two functions' documented types.
        let create = unsafe { find::<CreateTap>(c"AudioHardwareCreateProcessTap") }
            .ok_or("hearing the Mac needs macOS 14.2 or later")?;
        let nobody = NSArray::<NSNumber>::new();
        // SAFETY: documented initialiser and properties of CATapDescription.
        let (description, uid) = unsafe {
            let new: Allocated<AnyObject> = msg_send![class!(CATapDescription), alloc];
            let description: Option<Retained<AnyObject>> =
                msg_send![new, initMonoGlobalTapButExcludeProcesses: &*nobody];
            let description = description.ok_or("no tap description")?;
            let _: () = msg_send![&*description, setName: ns_string!("Huss")];
            let _: () = msg_send![&*description, setPrivate: true];
            let uuid: Retained<NSUUID> = msg_send![&*description, UUID];
            (description, uuid.UUIDString())
        };
        let mut audio = SystemAudio {
            tap: 0,
            device: 0,
            proc_id: null_mut(),
            shared: Box::new(Shared {
                raw: Mutex::new(Vec::new()),
            }),
            resampler: Resampler::new(48_000.0),
        };
        // SAFETY: plain Core Audio calls. What was made is taken down again when `audio` drops,
        // the callback before the memory it uses.
        unsafe {
            check(
                "AudioHardwareCreateProcessTap",
                create(&*description, &mut audio.tap),
            )?;
            let format: AudioStreamBasicDescription =
                property(audio.tap, kAudioTapPropertyFormat, kAudioObjectPropertyScopeGlobal)
                    .ok_or("the tap has no format")?;
            if format.format_flags & kAudioFormatFlagIsFloat == 0 || format.sample_rate < 8000.0 {
                return Err("the Mac's sound has a format Huss does not know".into());
            }
            audio.resampler = Resampler::new(format.sample_rate);
            let composition = composition(&uid);
            check(
                "AudioHardwareCreateAggregateDevice",
                AudioHardwareCreateAggregateDevice(
                    &raw const *composition as CFTypeRef,
                    &mut audio.device,
                ),
            )?;
            let info = &raw const *audio.shared as *mut c_void;
            check(
                "AudioDeviceCreateIOProcID",
                AudioDeviceCreateIOProcID(
                    audio.device,
                    on_sound as *const c_void,
                    info,
                    &mut audio.proc_id,
                ),
            )?;
            check(
                "AudioDeviceStart",
                AudioDeviceStart(audio.device, audio.proc_id),
            )?;
        }
        Ok(audio)
    }

    /// The sound since the last call, at the rate the model hears.
    pub fn take(&mut self) -> Vec<f32> {
        let raw = std::mem::take(&mut *self.shared.raw.lock().unwrap_or_else(|e| e.into_inner()));
        self.resampler.push(&raw)
    }
}

/// A device of this process alone with nothing in it but the tap `uid`. Without an output device
/// in it, it goes on when headphones come and go.
fn composition(uid: &NSString) -> Retained<NSDictionary<NSString, NSObject>> {
    let on = NSNumber::new_bool(true);
    let tap = NSDictionary::<NSString, NSObject>::from_slices(
        &[ns_string!("uid"), ns_string!("drift")],
        &[uid.as_super(), on.as_super().as_super()],
    );
    let taps = NSArray::from_slice(&[&*tap]);
    let own = NSUUID::init(NSUUID::alloc()).UUIDString();
    NSDictionary::from_slices(
        &[
            ns_string!("uid"),
            ns_string!("name"),
            ns_string!("private"),
            ns_string!("taps"),
        ],
        &[
            own.as_super(),
            ns_string!("Huss monitor").as_super(),
            on.as_super().as_super(),
            taps.as_super(),
        ],
    )
}

impl Drop for SystemAudio {
    fn drop(&mut self) {
        // SAFETY: each object is taken down once, if it was made.
        unsafe {
            if !self.proc_id.is_null() {
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            if self.device != 0 {
                AudioHardwareDestroyAggregateDevice(self.device);
            }
            if self.tap != 0
                && let Some(destroy) = find::<DestroyTap>(c"AudioHardwareDestroyProcessTap")
            {
                destroy(self.tap);
            }
        }
    }
}
