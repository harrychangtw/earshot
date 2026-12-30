//! Raw bindings to the C APIs huss needs: event taps, Accessibility, secure input, audio queues.
#![allow(non_upper_case_globals, non_snake_case)]

use objc2_foundation::NSPoint;
use std::ffi::c_void;

pub type CFTypeRef = *const c_void;
pub type CGEventRef = *mut c_void;

pub const kCGHIDEventTap: u32 = 0;
pub const kCGSessionEventTap: u32 = 1;
pub const kCGHeadInsertEventTap: u32 = 0;
pub const kCGEventTapOptionDefault: u32 = 0;
pub const kCGEventLeftMouseDown: u32 = 1;
pub const kCGEventRightMouseDown: u32 = 3;
pub const kCGEventOtherMouseDown: u32 = 25;
pub const kCGEventKeyDown: u32 = 10;
pub const kCGEventKeyUp: u32 = 11;
pub const kCGEventFlagsChanged: u32 = 12;
pub const kCGEventTapDisabledByTimeout: u32 = 0xFFFF_FFFE;
pub const kCGEventTapDisabledByUserInput: u32 = 0xFFFF_FFFF;
pub const kCGKeyboardEventKeycode: u32 = 9;
pub const kCGKeyboardEventAutorepeat: u32 = 8;
pub const kCGEventSourceUserData: u32 = 42;
pub const kCGEventSourceStatePrivate: i32 = -1;
pub const kCGEventSourceStateCombinedSessionState: i32 = 0;
pub const kCGEventSourceStateHIDSystemState: i32 = 1;

pub const kCGWindowListOptionOnScreenOnly: u32 = 1;
pub const kCGWindowListExcludeDesktopElements: u32 = 1 << 4;
pub const kAXValueCGRectType: u32 = 3;

pub const kCGEventFlagMaskControl: u64 = 0x0004_0000;

pub const kCGEventFlagMaskCommand: u64 = 0x0010_0000;
/// Device bits inside the event flags: which side's Option key is down.
pub const NX_DEVICELALTKEYMASK: u64 = 0x20;
pub const NX_DEVICERALTKEYMASK: u64 = 0x40;
/// Device bits inside the event flags: which side's Shift key is down.
pub const NX_DEVICELSHIFTKEYMASK: u64 = 0x02;
pub const NX_DEVICERSHIFTKEYMASK: u64 = 0x04;

pub type TapCallback =
    extern "C" fn(proxy: *mut c_void, ty: u32, event: CGEventRef, info: *mut c_void) -> CGEventRef;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> bool;
    pub static kAXTrustedCheckOptionPrompt: CFTypeRef;
    pub fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    pub fn AXUIElementCreateSystemWide() -> CFTypeRef;
    pub fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> i32;
    pub fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        name: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    pub fn AXUIElementCopyMultipleAttributeValues(
        element: CFTypeRef,
        names: CFTypeRef,
        options: u32,
        values: *mut CFTypeRef,
    ) -> i32;
    pub fn AXUIElementCopyParameterizedAttributeValue(
        element: CFTypeRef,
        name: CFTypeRef,
        parameter: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    pub fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        name: CFTypeRef,
        value: CFTypeRef,
    ) -> i32;
    pub fn AXValueGetTypeID() -> usize;
    pub fn AXValueGetValue(value: CFTypeRef, kind: u32, to: *mut c_void) -> bool;
    pub fn CGWindowListCopyWindowInfo(options: u32, relative_to: u32) -> CFTypeRef;
    pub fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: TapCallback,
        info: *mut c_void,
    ) -> CFTypeRef;
    pub fn CGEventTapEnable(tap: CFTypeRef, enable: bool);
    pub fn CGEventGetFlags(event: CGEventRef) -> u64;
    pub fn CGEventSetFlags(event: CGEventRef, flags: u64);
    pub fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    pub fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    pub fn CGEventSourceCreate(state: i32) -> CFTypeRef;
    pub fn CGEventSourceFlagsState(state: i32) -> u64;
    pub fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    pub fn CGEventCreateKeyboardEvent(source: CFTypeRef, key: u16, down: bool) -> CGEventRef;
    pub fn CGEventCreate(source: CFTypeRef) -> CGEventRef;
    pub fn CGEventGetLocation(event: CGEventRef) -> NSPoint;
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    pub fn CGRequestScreenCaptureAccess() -> bool;
    pub fn CGImageDestinationCreateWithData(
        data: *mut c_void,
        kind: CFTypeRef,
        count: usize,
        options: CFTypeRef,
    ) -> *mut c_void;
    pub fn CGImageDestinationAddImage(to: *mut c_void, image: *mut c_void, properties: CFTypeRef);
    pub fn CGImageDestinationFinalize(to: *mut c_void) -> bool;
    pub fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub static kCFRunLoopCommonModes: CFTypeRef;
    pub fn CFMachPortCreateRunLoopSource(
        alloc: CFTypeRef,
        port: CFTypeRef,
        order: isize,
    ) -> CFTypeRef;
    pub fn CFRunLoopGetCurrent() -> CFTypeRef;
    pub fn CFRunLoopAddSource(rl: CFTypeRef, src: CFTypeRef, mode: CFTypeRef);
    pub fn CFRunLoopRun();
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFDataCreateMutable(alloc: CFTypeRef, capacity: isize) -> *mut c_void;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    pub fn IsSecureEventInputEnabled() -> bool;
}

pub type AudioQueueRef = *mut c_void;

/// Core Audio's description of a sample format.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AudioStreamBasicDescription {
    pub sample_rate: f64,
    pub format_id: u32,
    pub format_flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
    pub reserved: u32,
}

/// The head of Core Audio's queue buffer; huss reads only these fields.
#[repr(C)]
pub struct AudioQueueBuffer {
    pub capacity: u32,
    pub data: *mut c_void,
    pub byte_size: u32,
}

pub const kAudioFormatLinearPCM: u32 = u32::from_be_bytes(*b"lpcm");
pub const kAudioFormatFlagIsFloat: u32 = 1;
pub const kAudioFormatFlagIsPacked: u32 = 8;
pub const kAudioQueuePropertyCurrentDevice: u32 = u32::from_be_bytes(*b"aqcd");

/// Core Audio's address of a property: selector, scope, element.
#[repr(C)]
pub struct AudioObjectPropertyAddress {
    pub selector: u32,
    pub scope: u32,
    pub element: u32,
}

pub const kAudioObjectSystemObject: u32 = 1;
pub const kAudioHardwarePropertyDefaultInputDevice: u32 = u32::from_be_bytes(*b"dIn ");
pub const kAudioDevicePropertyHogMode: u32 = u32::from_be_bytes(*b"oink");
pub const kAudioObjectPropertyScopeGlobal: u32 = u32::from_be_bytes(*b"glob");
pub const kAudioObjectPropertyScopeInput: u32 = u32::from_be_bytes(*b"inpt");
pub const kAudioObjectPropertyElementMain: u32 = 0;
pub const kAudioObjectPropertyName: u32 = u32::from_be_bytes(*b"lnam");
pub const kAudioHardwarePropertyDevices: u32 = u32::from_be_bytes(*b"dev#");
pub const kAudioDevicePropertyTransportType: u32 = u32::from_be_bytes(*b"tran");
pub const kAudioDevicePropertyDeviceUID: u32 = u32::from_be_bytes(*b"uid ");
pub const kAudioDevicePropertyStreamConfiguration: u32 = u32::from_be_bytes(*b"slay");
pub const kAudioDevicePropertyDeviceIsAlive: u32 = u32::from_be_bytes(*b"livn");
pub const kAudioDeviceTransportTypeBuiltIn: u32 = u32::from_be_bytes(*b"bltn");

pub const kAudioTapPropertyFormat: u32 = u32::from_be_bytes(*b"tfmt");

pub type AudioQueueInputCallback = extern "C" fn(
    info: *mut c_void,
    queue: AudioQueueRef,
    buffer: *mut AudioQueueBuffer,
    start: *const c_void,
    packets: u32,
    descriptions: *const c_void,
);

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    pub fn AudioQueueNewInput(
        format: *const AudioStreamBasicDescription,
        callback: AudioQueueInputCallback,
        info: *mut c_void,
        run_loop: CFTypeRef,
        mode: CFTypeRef,
        flags: u32,
        out: *mut AudioQueueRef,
    ) -> i32;
    pub fn AudioQueueAllocateBuffer(
        queue: AudioQueueRef,
        size: u32,
        out: *mut *mut AudioQueueBuffer,
    ) -> i32;
    pub fn AudioQueueEnqueueBuffer(
        queue: AudioQueueRef,
        buffer: *mut AudioQueueBuffer,
        descriptions: u32,
        description: *const c_void,
    ) -> i32;
    pub fn AudioQueueStart(queue: AudioQueueRef, at: *const c_void) -> i32;
    pub fn AudioQueueStop(queue: AudioQueueRef, immediate: bool) -> i32;
    pub fn AudioQueueDispose(queue: AudioQueueRef, immediate: bool) -> i32;
    pub fn AudioQueueSetProperty(
        queue: AudioQueueRef,
        property: u32,
        data: *const c_void,
        size: u32,
    ) -> i32;
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    pub fn AudioHardwareCreateAggregateDevice(composition: CFTypeRef, out: *mut u32) -> i32;
    pub fn AudioHardwareDestroyAggregateDevice(device: u32) -> i32;
    pub fn AudioDeviceCreateIOProcID(
        device: u32,
        callback: *const c_void,
        info: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    pub fn AudioDeviceDestroyIOProcID(device: u32, proc_id: *mut c_void) -> i32;
    pub fn AudioDeviceStart(device: u32, proc_id: *mut c_void) -> i32;
    pub fn AudioDeviceStop(device: u32, proc_id: *mut c_void) -> i32;
    pub fn AudioObjectGetPropertyDataSize(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        out_size: *mut u32,
    ) -> i32;
    pub fn AudioObjectGetPropertyData(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        io_size: *mut u32,
        out_data: *mut c_void,
    ) -> i32;
}
