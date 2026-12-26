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

/// Stands for a mouse button among key codes, which end at 127.
const MOUSE: u16 = u16::MAX;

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
fn input_of(ty: u32, key: u16, repeat: bool, flags: u64) -> Option<Input> {
    match ty {
        kCGEventKeyDown => Some(Input::Down { key, repeat }),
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
        kCGEventFlagsChanged => Some(Input::Down { key, repeat: false }),
        // Option-click and Option-drag.
        kCGEventLeftMouseDown | kCGEventRightMouseDown | kCGEventOtherMouseDown => {
            Some(Input::Down {
                key: MOUSE,
                repeat: false,
            })
        }
        _ => None,
    }
}

/// Whether a real mouse button is down; one left down by another program does not count.
fn mouse_down() -> bool {
    (0..3).any(|button| unsafe {
        CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, button)
    })
}

fn feed(input: Input, at: Instant) -> bool {
    let verdict = HOTKEY.with_borrow_mut(|h| h.feed(input));
    send(verdict.command, at);
    verdict.swallow
}

fn send(command: Option<Command>, at: Instant) {
    if let (Some(command), Some(sink)) = (command, SINK.get()) {
        sink(command, at);
    }
}

extern "C" fn on_event(_: *mut c_void, ty: u32, event: CGEventRef, _: *mut c_void) -> CGEventRef {
    let at = Instant::now();
    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        if !trusted() {
            // The grant is gone: leave, so the tap goes with the process.
            crate::app::quit();
            return event;
        }
        let tap = TAP.load(Ordering::SeqCst);
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
        // The release may have been missed while the tap was off.
        let flags = unsafe { CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState) };
        let held = flags & NX_DEVICERALTKEYMASK != 0;
        send(HOTKEY.with_borrow_mut(|h| h.resync(held)), at);
        return event;
    }
    let (key, repeat, flags, mark) = unsafe {
        (
            CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) as u16,
            CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat) != 0,
            CGEventGetFlags(event),
            CGEventGetIntegerValueField(event, kCGEventSourceUserData),
        )
    };
    if mark == OWN_EVENT {
        return event;
    }
    let input = match input_of(ty, key, repeat, flags) {
        // Pressed in the middle of a drag, Option belongs to the drag.
        Some(Input::TalkDown { .. }) if mouse_down() => Some(Input::TalkDown { chord: true }),
        input => input,
    };
    match input {
        Some(input) if feed(input, at) => std::ptr::null_mut(),
        _ => event,
    }
}

/// Whether the tap is installed.
pub fn running() -> bool {
    !TAP.load(Ordering::SeqCst).is_null()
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
                | (1u64 << kCGEventFlagsChanged)
                | (1u64 << kCGEventLeftMouseDown)
                | (1u64 << kCGEventRightMouseDown)
                | (1u64 << kCGEventOtherMouseDown);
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

    const RIGHT: u64 = NX_DEVICERALTKEYMASK;

    #[test]
    fn right_option_alone_talks() {
        let input = |flags| input_of(kCGEventFlagsChanged, RIGHT_OPTION, false, flags);
        assert_eq!(input(RIGHT), Some(Input::TalkDown { chord: false }));
        assert_eq!(input(0), Some(Input::TalkUp));
        // Released while left Option stays down.
        assert_eq!(input(NX_DEVICELALTKEYMASK), Some(Input::TalkUp));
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
                input_of(kCGEventFlagsChanged, RIGHT_OPTION, false, RIGHT | other),
                Some(Input::TalkDown { chord: true })
            );
        }
    }

    #[test]
    fn a_click_counts_as_a_key() {
        for button in [
            kCGEventLeftMouseDown,
            kCGEventRightMouseDown,
            kCGEventOtherMouseDown,
        ] {
            assert_eq!(
                input_of(button, 0, false, RIGHT),
                Some(Input::Down {
                    key: MOUSE,
                    repeat: false
                })
            );
        }
    }

    #[test]
    fn other_modifiers_count_as_keys() {
        assert_eq!(
            input_of(kCGEventFlagsChanged, 55, false, kCGEventFlagMaskCommand),
            Some(Input::Down {
                key: 55,
                repeat: false
            })
        );
    }
}
