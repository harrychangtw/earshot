//! The keyboard event tap behind the talk key. It lives in this process only, so when earshot
//! quits or crashes the keys work as before with nothing to undo.
#![allow(non_upper_case_globals)]

use crate::ffi::*;
use crate::hotkey::{Command, Hotkey, Input, RIGHT_OPTION};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::Instant;

/// Receives each command with the moment its key event reached the tap.
pub type Sink = Box<dyn Fn(Command, Instant) + Send + Sync>;

/// Marks the key events earshot posts itself, which the tap lets through unread.
pub const OWN_EVENT: i64 = 0x6561_7273;

static SINK: OnceLock<Sink> = OnceLock::new();
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

thread_local! {
    static HOTKEY: RefCell<Hotkey> = RefCell::new(Hotkey::default());
}

/// Whether Accessibility is granted, which the tap and pasting need.
pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// The key event `ty` as the hotkey reads it.
fn input_of(ty: u32, key: u16, flags: u64) -> Option<Input> {
    match ty {
        kCGEventKeyDown => Some(Input::Down { key }),
        kCGEventKeyUp => Some(Input::Up { key }),
        kCGEventFlagsChanged if key == RIGHT_OPTION => Some(if flags & NX_DEVICERALTKEYMASK != 0 {
            let others = kCGEventFlagMaskShift
                | kCGEventFlagMaskControl
                | kCGEventFlagMaskCommand
                | NX_DEVICELALTKEYMASK;
            Input::TalkDown {
                chord: flags & others != 0,
            }
        } else {
            Input::TalkUp
        }),
        // Another modifier, pressed or released: either way the hold is a shortcut now.
        kCGEventFlagsChanged => Some(Input::Down { key }),
        _ => None,
    }
}

fn feed(input: Input, at: Instant) -> bool {
    let verdict = HOTKEY.with_borrow_mut(|h| h.feed(input));
    if let (Some(command), Some(sink)) = (verdict.command, SINK.get()) {
        sink(command, at);
    }
    verdict.swallow
}

extern "C" fn on_event(_: *mut c_void, ty: u32, event: CGEventRef, _: *mut c_void) -> CGEventRef {
    let at = Instant::now();
    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        if !trusted() {
            // The grant is gone: leave, so the tap goes with the process.
            std::process::exit(0);
        }
        let tap = TAP.load(Ordering::SeqCst);
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
        // The release may have been missed while the tap was off.
        let flags = unsafe { CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState) };
        if flags & kCGEventFlagMaskAlternate == 0 {
            feed(Input::TalkUp, at);
        }
        return event;
    }
    let (key, flags, mark) = unsafe {
        (
            CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) as u16,
            CGEventGetFlags(event),
            CGEventGetIntegerValueField(event, kCGEventSourceUserData),
        )
    };
    if mark == OWN_EVENT {
        return event;
    }
    match input_of(ty, key, flags) {
        Some(input) if feed(input, at) => std::ptr::null_mut(),
        _ => event,
    }
}

/// Installs the tap on its own thread, so a busy main thread never delays typing.
/// Returns false if macOS refuses it (Accessibility not granted).
pub fn start(sink: Sink) -> bool {
    let _ = SINK.set(sink);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("earshot-tap".into())
        .spawn(move || unsafe {
            let mask = (1u64 << kCGEventKeyDown)
                | (1u64 << kCGEventKeyUp)
                | (1u64 << kCGEventFlagsChanged);
            let tap = CGEventTapCreate(
                kCGSessionEventTap,
                kCGHeadInsertEventTap,
                kCGEventTapOptionDefault,
                mask,
                on_event,
                std::ptr::null_mut(),
            );
            if tap.is_null() {
                let _ = tx.send(false);
                return;
            }
            TAP.store(tap as *mut c_void, Ordering::SeqCst);
            let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            let _ = tx.send(true);
            CFRunLoopRun();
        })
        .is_ok()
        && rx.recv().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIGHT: u64 = kCGEventFlagMaskAlternate | NX_DEVICERALTKEYMASK;

    #[test]
    fn right_option_alone_talks() {
        let input = |flags| input_of(kCGEventFlagsChanged, RIGHT_OPTION, flags);
        assert_eq!(input(RIGHT), Some(Input::TalkDown { chord: false }));
        assert_eq!(input(0), Some(Input::TalkUp));
        // Released while left Option stays down.
        assert_eq!(
            input(kCGEventFlagMaskAlternate | NX_DEVICELALTKEYMASK),
            Some(Input::TalkUp)
        );
    }

    #[test]
    fn right_option_with_a_modifier_is_a_chord() {
        for other in [
            kCGEventFlagMaskShift,
            kCGEventFlagMaskControl,
            kCGEventFlagMaskCommand,
            NX_DEVICELALTKEYMASK,
        ] {
            assert_eq!(
                input_of(kCGEventFlagsChanged, RIGHT_OPTION, RIGHT | other),
                Some(Input::TalkDown { chord: true })
            );
        }
    }

    #[test]
    fn other_modifiers_count_as_keys() {
        assert_eq!(
            input_of(kCGEventFlagsChanged, 55, kCGEventFlagMaskCommand),
            Some(Input::Down { key: 55 })
        );
    }
}
