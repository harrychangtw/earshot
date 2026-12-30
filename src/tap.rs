//! The keyboard event tap behind the talk key. It lives in this process only, so when huss
//! quits or crashes the keys work as before with nothing to undo.
#![allow(non_upper_case_globals)]

use crate::ffi::*;
use crate::hotkey::{
    AnswerKey, Chord, Command, Hotkey, Input, LEFT_SHIFT, RIGHT_OPTION, RIGHT_SHIFT,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::time::{Duration, Instant};

/// The keys that belong to the card on the capsule, and do not reach the focused app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardKeys {
    /// No card is up.
    None,
    /// A reply: Esc dismisses it, and the user types on in the app.
    Reply,
    /// A question with this many options: their numbers, Up/Down, Enter and Esc answer it. With
    /// no options only Esc is the card's, and Left/Right stay the app's.
    Question(u8),
    /// A question in a batch: besides the same keys, Left and Right move to the previous and
    /// next question even when there are no options.
    Batch(u8),
}

impl CardKeys {
    /// Marks [`CardKeys::Batch`] in the packed byte; option counts are far below it.
    const BATCH: u8 = 64;

    fn pack(self) -> u8 {
        match self {
            CardKeys::None => 0,
            CardKeys::Reply => 1,
            CardKeys::Question(options) => options.saturating_add(2).min(Self::BATCH - 1),
            CardKeys::Batch(options) => {
                Self::BATCH | options.saturating_add(2).min(Self::BATCH - 1)
            }
        }
    }

    fn unpack(packed: u8) -> CardKeys {
        match packed {
            0 => CardKeys::None,
            1 => CardKeys::Reply,
            more if more & Self::BATCH != 0 => CardKeys::Batch((more & !Self::BATCH) - 2),
            more => CardKeys::Question(more - 2),
        }
    }
}

/// How long the keyboard must have been quiet for a key to be meant for a question. One that comes
/// up in the middle of a sentence is not answered by the rest of that sentence.
const TYPING: Duration = Duration::from_millis(700);

static CARD_KEYS: AtomicU8 = AtomicU8::new(0);

/// Tells the tap which card is up.
pub fn set_card_keys(keys: CardKeys) {
    CARD_KEYS.store(keys.pack(), Ordering::SeqCst);
}

/// The box to type to the director has the keyboard.
static COMPOSING: AtomicBool = AtomicBool::new(false);

/// Tells the tap whether the user is typing to the director: every key is then the box's.
pub fn set_composing(composing: bool) {
    COMPOSING.store(composing, Ordering::SeqCst);
}

/// The key for the card on the capsule, out of all keys typed. One with another modifier held in
/// `flags` is a shortcut of the app's, such as Command + 1 for its first tab.
fn card_key(key: u16, flags: u64, card: CardKeys) -> Option<AnswerKey> {
    let modifiers = kCGEventFlagMaskControl
        | kCGEventFlagMaskCommand
        | NX_DEVICELALTKEYMASK
        | NX_DEVICERALTKEYMASK;
    if flags & modifiers != 0 {
        return None;
    }
    answer_key(key).filter(|key| match (card, key) {
        (CardKeys::None, _) => false,
        (_, AnswerKey::Escape) => true,
        (CardKeys::Reply, _) => false,
        (CardKeys::Question(options), AnswerKey::Digit(digit)) => *digit <= options,
        (CardKeys::Question(options), AnswerKey::Up | AnswerKey::Down | AnswerKey::Enter) => {
            options > 0
        }
        (CardKeys::Question(_), AnswerKey::Left | AnswerKey::Right) => false,
        (CardKeys::Batch(options), AnswerKey::Digit(digit)) => *digit <= options,
        (CardKeys::Batch(options), AnswerKey::Up | AnswerKey::Down | AnswerKey::Enter) => {
            options > 0
        }
        (CardKeys::Batch(_), AnswerKey::Left | AnswerKey::Right) => true,
    })
}

/// Tells keys meant for a card from those of a sentence the user is in the middle of.
#[derive(Debug, Default)]
struct Typing {
    /// When the user last typed something into the app.
    last: Option<Instant>,
    /// The card's key that is down: its release is the card's too.
    held: Option<u16>,
}

impl Typing {
    /// Whether key `key`, which would answer the card, does so at `at`, rather than going on with
    /// what the user is typing.
    fn answers(&mut self, key: u16, answer: AnswerKey, at: Instant) -> bool {
        let typing = self
            .last
            .is_some_and(|last| at.saturating_duration_since(last) < TYPING);
        if typing && answer != AnswerKey::Escape {
            return false;
        }
        self.held = Some(key);
        true
    }

    /// Whether the release of `key` belongs to the card.
    fn released(&mut self, key: u16) -> bool {
        self.held.take_if(|held| *held == key).is_some()
    }
}

/// The answer key `key` stands for, when a question is on screen.
fn answer_key(key: u16) -> Option<AnswerKey> {
    Some(match key {
        // 1 to 9 on the main keyboard.
        18 => AnswerKey::Digit(1),
        19 => AnswerKey::Digit(2),
        20 => AnswerKey::Digit(3),
        21 => AnswerKey::Digit(4),
        23 => AnswerKey::Digit(5),
        22 => AnswerKey::Digit(6),
        26 => AnswerKey::Digit(7),
        28 => AnswerKey::Digit(8),
        25 => AnswerKey::Digit(9),
        // 1 to 4 on the numeric keypad.
        83 => AnswerKey::Digit(1),
        84 => AnswerKey::Digit(2),
        85 => AnswerKey::Digit(3),
        86 => AnswerKey::Digit(4),
        126 => AnswerKey::Up,
        125 => AnswerKey::Down,
        123 => AnswerKey::Left,
        124 => AnswerKey::Right,
        36 | 76 => AnswerKey::Enter,
        53 => AnswerKey::Escape,
        _ => return None,
    })
}

/// Receives each command with the moment its key event reached the tap.
pub type Sink = Box<dyn Fn(Command, Instant) + Send + Sync>;

/// Stands for a mouse button among key codes, which end at 127.
const MOUSE: u16 = u16::MAX;

/// Marks the key events huss posts itself, which the tap lets through unread.
pub const OWN_EVENT: i64 = 0x6561_7273;

static SINK: OnceLock<Sink> = OnceLock::new();
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

thread_local! {
    static HOTKEY: RefCell<Hotkey> = RefCell::new(Hotkey::default());
    static TYPED: RefCell<Typing> = RefCell::new(Typing::default());
}

/// Whether Accessibility is granted, which the tap and pasting need.
pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// The key event `ty` as the hotkey reads it.
fn input_of(ty: u32, key: u16, repeat: bool, flags: u64) -> Option<Input> {
    match ty {
        // Hardware modifiers arrive as flagsChanged; a remapped or synthetic right Shift can come
        // as ordinary key events, and still means the command key.
        kCGEventKeyDown if key == RIGHT_SHIFT => Some(Input::Shift { down: true }),
        kCGEventKeyUp if key == RIGHT_SHIFT => Some(Input::Shift { down: false }),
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
    let composing = COMPOSING.load(Ordering::SeqCst);
    let verdict = HOTKEY.with_borrow_mut(|h| h.feed_at(input, at, composing));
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
    // While a card is on the capsule, its keys go to it instead of reaching the focused app: their
    // press, its repeats and its release, even when the card has gone by then.
    if ty == kCGEventKeyUp && TYPED.with_borrow_mut(|typed| typed.released(key)) {
        return std::ptr::null_mut();
    }
    if ty == kCGEventKeyDown {
        if repeat {
            if TYPED.with_borrow(|typed| typed.held == Some(key)) {
                return std::ptr::null_mut();
            }
        } else if !COMPOSING.load(Ordering::SeqCst)
            && let Some(answer) = card_key(
                key,
                flags,
                CardKeys::unpack(CARD_KEYS.load(Ordering::SeqCst)),
            )
        {
            if TYPED.with_borrow_mut(|typed| typed.answers(key, answer, at)) {
                send(Some(Command::Answer(answer)), at);
                return std::ptr::null_mut();
            }
        } else if key != RIGHT_SHIFT {
            TYPED.with_borrow_mut(|typed| typed.last = Some(at));
        }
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
        .name("huss-tap".into())
        .spawn(move || unsafe {
            let mask = (1u64 << kCGEventKeyDown)
                | (1u64 << kCGEventKeyUp)
                | (1u64 << kCGEventFlagsChanged)
                | (1u64 << kCGEventLeftMouseDown)
                | (1u64 << kCGEventRightMouseDown)
                | (1u64 << kCGEventOtherMouseDown);
            // At the HID head, ahead of every app and session tap, so Chrome or Meet cannot eat
            // right Shift before huss sees it.
            let tap = CGEventTapCreate(
                kCGHIDEventTap,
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
        // A remapped or synthetic right Shift that arrives as key events still works.
        assert_eq!(
            input_of(kCGEventKeyDown, RIGHT_SHIFT, false, 0),
            Some(Input::Shift { down: true })
        );
        assert_eq!(
            input_of(kCGEventKeyUp, RIGHT_SHIFT, false, 0),
            Some(Input::Shift { down: false })
        );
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

    #[test]
    fn a_reply_takes_only_esc_and_a_question_its_answers() {
        let (one, esc, a) = (18, 53, 0);
        let on = |card: CardKeys| {
            assert_eq!(CardKeys::unpack(card.pack()), card);
            [one, esc, a].map(|key| card_key(key, 0, card))
        };
        let (digit, escape) = (Some(AnswerKey::Digit(1)), Some(AnswerKey::Escape));
        assert_eq!(on(CardKeys::None), [None, None, None]);
        assert_eq!(on(CardKeys::Question(2)), [digit, escape, None]);
        assert_eq!(on(CardKeys::Reply), [None, escape, None]);
        // A question without options leaves the numbers, the arrows and Enter to the app.
        assert_eq!(on(CardKeys::Question(0)), [None, escape, None]);
        let (three, enter) = (20, 36);
        assert_eq!(card_key(enter, 0, CardKeys::Question(0)), None);
        assert_eq!(card_key(three, 0, CardKeys::Question(2)), None);
        assert_eq!(
            card_key(enter, 0, CardKeys::Question(2)),
            Some(AnswerKey::Enter)
        );
        // Left and Right are the app's on a question asked alone, and the batch's on one in a
        // batch even with no options to pick from.
        let (left, right) = (123, 124);
        for key in [left, right] {
            assert_eq!(card_key(key, 0, CardKeys::Question(2)), None);
            assert_eq!(card_key(key, 0, CardKeys::Question(0)), None);
            let batch = match key {
                123 => Some(AnswerKey::Left),
                124 => Some(AnswerKey::Right),
                _ => None,
            };
            assert_eq!(card_key(key, 0, CardKeys::Batch(2)), batch);
            assert_eq!(card_key(key, 0, CardKeys::Batch(0)), batch);
            assert_eq!(card_key(key, 0, CardKeys::Reply), None);
            assert_eq!(card_key(key, 0, CardKeys::None), None);
        }
        // A batch still answers by number, Up/Down and Enter only when it has options.
        assert_eq!(card_key(enter, 0, CardKeys::Batch(2)), Some(AnswerKey::Enter));
        assert_eq!(card_key(enter, 0, CardKeys::Batch(0)), None);
        assert_eq!(CardKeys::unpack(CardKeys::Batch(4).pack()), CardKeys::Batch(4));
        assert_eq!(CardKeys::unpack(CardKeys::Batch(0).pack()), CardKeys::Batch(0));
    }

    #[test]
    fn a_shortcut_with_a_number_is_the_apps() {
        for flags in [
            kCGEventFlagMaskCommand,
            kCGEventFlagMaskControl,
            NX_DEVICELALTKEYMASK,
        ] {
            assert_eq!(card_key(18, flags, CardKeys::Question(4)), None);
        }
    }

    #[test]
    fn a_question_is_not_answered_by_the_rest_of_a_sentence() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut typing = Typing::default();
        let enter = AnswerKey::Enter;
        assert!(typing.answers(36, enter, at(0)), "nothing was being typed");
        assert!(typing.released(36));
        assert!(!typing.released(36), "only once");
        typing.last = Some(at(1000));
        assert!(!typing.answers(36, enter, at(1300)));
        assert!(!typing.released(36), "the app gets the release as well");
        // Esc is always the card's, and pressing again works once the sentence is over.
        assert!(typing.answers(53, AnswerKey::Escape, at(1400)));
        assert!(typing.answers(18, AnswerKey::Digit(1), at(1800)));
        // Left and Right in the middle of typing move the caret in the app, not the card.
        typing.last = Some(at(1900));
        assert!(!typing.answers(123, AnswerKey::Left, at(2000)));
        assert!(typing.answers(123, AnswerKey::Left, at(2700)));
    }
}
