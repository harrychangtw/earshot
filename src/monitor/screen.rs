//! A picture of the screen the pointer is on, without Huss's own windows, taken only when an
//! answer needs it. It stays in memory.

use crate::ffi::*;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSArray, NSData, NSDataBase64EncodingOptions, NSError, NSPoint, NSRect, NSString};
use std::ffi::c_void;
use std::sync::mpsc::channel;
use std::time::Duration;

/// The widest the picture is: text on a slide stays readable.
const WIDTH: f64 = 1600.0;
const WAIT: Duration = Duration::from_secs(4);

#[link(name = "ScreenCaptureKit", kind = "framework")]
unsafe extern "C" {}

/// Whether macOS lets Huss see the screen.
pub fn granted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Shows macOS's question about the screen, if it was never answered.
pub fn ask() {
    if !granted() {
        unsafe { CGRequestScreenCaptureAccess() };
    }
}

/// An object handed from one of the system's queues to the thread that waits for it.
struct Handed(Retained<AnyObject>);
// SAFETY: the objects are immutable results that only one thread uses at a time.
unsafe impl Send for Handed {}

/// Takes the picture, as a JPEG in base64.
pub fn picture() -> Result<String, String> {
    if !granted() {
        return Err("Screen Recording is off for Huss".into());
    }
    // SAFETY: documented ScreenCaptureKit and AppKit calls, with the types they take.
    unsafe {
        let (tx, rx) = channel();
        let got = RcBlock::new(move |content: *mut AnyObject, _: *mut NSError| {
            let _ = tx.send(Retained::retain(content).map(Handed));
        });
        let _: () = msg_send![
            class!(SCShareableContent),
            getShareableContentExcludingDesktopWindows: false,
            onScreenWindowsOnly: true,
            completionHandler: &*got
        ];
        let content = rx
            .recv_timeout(WAIT)
            .ok()
            .flatten()
            .ok_or("the screen could not be read")?
            .0;
        let displays: Retained<NSArray<AnyObject>> = msg_send![&*content, displays];
        let event = CGEventCreate(std::ptr::null());
        let pointer = CGEventGetLocation(event);
        if !event.is_null() {
            CFRelease(event);
        }
        let frame_of = |display: &AnyObject| -> NSRect { msg_send![display, frame] };
        let display = displays
            .iter()
            .find(|display| holds(frame_of(display), pointer))
            .or_else(|| displays.firstObject())
            .ok_or("there is no screen")?;
        let pid = std::process::id() as i32;
        let applications: Retained<NSArray<AnyObject>> = msg_send![&*content, applications];
        let own: Vec<Retained<AnyObject>> = applications
            .iter()
            .filter(|app| {
                let id: i32 = msg_send![&**app, processID];
                id == pid
            })
            .collect();
        let own = NSArray::from_retained_slice(&own);
        let none = NSArray::<AnyObject>::new();
        let filter: Retained<AnyObject> = msg_send![
            msg_send![class!(SCContentFilter), alloc],
            initWithDisplay: &*display,
            excludingApplications: &*own,
            exceptingWindows: &*none
        ];
        let size = frame_of(&display).size;
        let scale = (WIDTH / size.width).min(2.0);
        let settings: Retained<AnyObject> = msg_send![class!(SCStreamConfiguration), new];
        let _: () = msg_send![&*settings, setWidth: (size.width * scale) as usize];
        let _: () = msg_send![&*settings, setHeight: (size.height * scale) as usize];
        let _: () = msg_send![&*settings, setShowsCursor: true];

        let (tx, rx) = channel();
        let taken = RcBlock::new(move |image: *mut c_void, _: *mut NSError| {
            let _ = tx.send(jpeg(image));
        });
        let _: () = msg_send![
            class!(SCScreenshotManager),
            captureImageWithFilter: &*filter,
            configuration: &*settings,
            completionHandler: &*taken
        ];
        rx.recv_timeout(WAIT)
            .ok()
            .flatten()
            .ok_or_else(|| "the picture of the screen failed".into())
    }
}

fn holds(frame: NSRect, at: NSPoint) -> bool {
    (frame.origin.x..frame.origin.x + frame.size.width).contains(&at.x)
        && (frame.origin.y..frame.origin.y + frame.size.height).contains(&at.y)
}

/// The CGImage `image` as a JPEG in base64.
///
/// # Safety
/// `image` must be null or a CGImage.
unsafe fn jpeg(image: *mut c_void) -> Option<String> {
    if image.is_null() {
        return None;
    }
    unsafe {
        let data = CFDataCreateMutable(std::ptr::null(), 0);
        let kind = NSString::from_str("public.jpeg");
        let to = CGImageDestinationCreateWithData(
            data,
            &raw const *kind as CFTypeRef,
            1,
            std::ptr::null(),
        );
        let done = !to.is_null() && {
            CGImageDestinationAddImage(to, image, std::ptr::null());
            CGImageDestinationFinalize(to)
        };
        if !to.is_null() {
            CFRelease(to);
        }
        let text = done.then(|| {
            let data = &*(data as *const NSData);
            data.base64EncodedStringWithOptions(NSDataBase64EncodingOptions(0))
                .to_string()
        });
        CFRelease(data);
        text
    }
}
