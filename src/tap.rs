//! The keyboard event tap behind the talk key. It lives in this process only, so when earshot
//! quits or crashes the keys work as before with nothing to undo.
#![allow(non_upper_case_globals)]

use crate::ffi::*;
use crate::hotkey::{Chord, Command, Hotkey, Input, LEFT_SHIFT, RIGHT_OPTION, RIGHT_SHIFT};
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
            let others = kCGEventFlagMaskControl
                | kCGEventFlagMaskCommand
                | NX_DEVICELALTKEYMASK
                | NX_DEVICELSHIFTKEYMASK;
            let chord = if flags & others != 0 {
                Chord::Other
            } else if flags & NX_DEVICERSHIFTKEYMASK != 0 {
                Chord::Shift
            } else {
                Chord::None
            };
            Input::TalkDown { chord }
        } else {
            Input::TalkUp
        }),
        kCGEventFlagsChanged if key == LEFT_SHIFT => Some(Input::Down { key, repeat: false }),
        kCGEventFlagsChanged if key == RIGHT_SHIFT => {
            let others = kCGEventFlagMaskControl | kCGEventFlagMaskCommand | NX_DEVICELALTKEYMASK;
            if flags & others != 0 {
                // Right Shift is part of another shortcut, which interrupts the hold.
                Some(Input::Down { key, repeat: false })
            } else {
                Some(Input::Shift {
                    down: flags & NX_DEVICERSHIFTKEYMASK != 0,
                })
            }
        }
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
        let ro_held = flags & NX_DEVICERALTKEYMASK != 0;
        let shift_held = flags & NX_DEVICERSHIFTKEYMASK != 0;
        send(
            HOTKEY.with_borrow_mut(|h| h.resync(ro_held, shift_held)),
            at,
        );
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
        Some(Input::TalkDown { .. }) if mouse_down() => Some(Input::TalkDown {
            chord: Chord::Other,
        }),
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
        assert_eq!(input(RIGHT), Some(Input::TalkDown { chord: Chord::None }));
        assert_eq!(input(0), Some(Input::TalkUp));
        // Released while left Option stays down.
        assert_eq!(input(NX_DEVICELALTKEYMASK), Some(Input::TalkUp));
    }

    #[test]
    fn right_option_with_shift_is_a_command() {
        assert_eq!(
            input_of(
                kCGEventFlagsChanged,
                RIGHT_OPTION,
                false,
                RIGHT | NX_DEVICERSHIFTKEYMASK
            ),
            Some(Input::TalkDown {
                chord: Chord::Shift
            })
        );
    }

    #[test]
    fn right_option_with_a_modifier_is_a_chord() {
        for other in [
            kCGEventFlagMaskControl,
            kCGEventFlagMaskCommand,
            NX_DEVICELALTKEYMASK,
            NX_DEVICELSHIFTKEYMASK,
            NX_DEVICERSHIFTKEYMASK | kCGEventFlagMaskControl,
        ] {
            assert_eq!(
                input_of(kCGEventFlagsChanged, RIGHT_OPTION, false, RIGHT | other),
                Some(Input::TalkDown {
                    chord: Chord::Other
                })
            );
        }
    }

    #[test]
    fn right_shift_alone_is_the_command_key() {
        let input = |key, flags| input_of(kCGEventFlagsChanged, key, false, flags);
        assert_eq!(
            input(RIGHT_SHIFT, NX_DEVICERSHIFTKEYMASK),
            Some(Input::Shift { down: true })
        );
        assert_eq!(input(RIGHT_SHIFT, 0), Some(Input::Shift { down: false }));
        // Left Shift is an ordinary modifier key.
        assert_eq!(
            input(LEFT_SHIFT, NX_DEVICELSHIFTKEYMASK),
            Some(Input::Down {
                key: LEFT_SHIFT,
                repeat: false
            })
        );
    }

    #[test]
    fn shift_with_another_modifier_interrupts_instead_of_upgrading() {
        for key in [LEFT_SHIFT, RIGHT_SHIFT] {
            assert_eq!(
                input_of(
                    kCGEventFlagsChanged,
                    key,
                    false,
                    NX_DEVICERSHIFTKEYMASK | RIGHT | kCGEventFlagMaskCommand
                ),
                Some(Input::Down { key, repeat: false })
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
