//! The microphone permission.

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2::{class, msg_send};
use objc2_foundation::NSString;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static NSString;
}

const NOT_DETERMINED: isize = 0;
const AUTHORIZED: isize = 3;

fn status() -> isize {
    // SAFETY: a documented class method that takes the media type and returns an NSInteger.
    unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio] }
}

pub fn granted() -> bool {
    status() == AUTHORIZED
}

/// Shows macOS's question if it was never answered.
pub fn ask() {
    if status() == NOT_DETERMINED {
        let answered = RcBlock::new(|_: Bool| {});
        // SAFETY: as documented; the method copies the block.
        unsafe {
            let _: () = msg_send![
                class!(AVCaptureDevice),
                requestAccessForMediaType: AVMediaTypeAudio,
                completionHandler: &*answered
            ];
        }
    }
}
