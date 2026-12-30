//! Puts text into the focused app: on the clipboard, Cmd+V, then the old clipboard back.
//! Main thread only.

use crate::ffi::*;
use crate::session::Problem;
use crate::tap::OWN_EVENT;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardContentsOptions, NSPasteboardItem, NSPasteboardTypeString,
    NSPasteboardWriting, NSWorkspace,
};
use objc2_foundation::{NSArray, NSString};
use std::cell::RefCell;
use std::time::Duration;

/// Virtual key code of V on the layouts macOS uses for shortcuts.
const KEY_V: u16 = 9;
/// How long the focused app has to read the clipboard before the old one returns. Generous: a
/// busy app that reads late would paste the user's own clipboard.
const RESTORE_AFTER: Duration = Duration::from_millis(1500);
/// Tells clipboard managers not to keep the transcript (nspasteboard.org).
const TRANSIENT: &str = "org.nspasteboard.TransientType";

/// Marks a password on the clipboard (nspasteboard.org).
const CONCEALED: &str = "org.nspasteboard.ConcealedType";

/// The user's clipboard while a transcript is on it.
struct Saved {
    items: Vec<Retained<NSPasteboardItem>>,
    /// The clipboard's change count once the transcript was written.
    count: isize,
}

thread_local! {
    static SAVED: RefCell<Option<Saved>> = const { RefCell::new(None) };
    /// The last transcript kept for "Copy last dictation": one that could not be typed, or one
    /// that was put on the clipboard without typing. In memory only.
    static UNSENT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The process in front, which gets what is typed.
pub fn front_app() -> Option<i32> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(app.processIdentifier())
}

/// Inserts `text` at the cursor of the focused app. If that is no longer `target`, or
/// typing is protected, the text is copied to the clipboard instead and kept for `copy_unsent`.
pub fn insert(text: &str, target: Option<i32>, mtm: MainThreadMarker) -> Result<(), Problem> {
    let blocked = if unsafe { IsSecureEventInputEnabled() } {
        Some(Problem::SecureInput)
    } else {
        (front_app() != target).then_some(Problem::AppChanged)
    };
    if let Some(problem) = blocked {
        // If the clipboard refuses the text too, say that rather than claim it was copied.
        copy_only(text, mtm)?;
        return Err(problem);
    }
    UNSENT.set(None);
    let board = NSPasteboard::generalPasteboard();
    let earlier = SAVED.take();
    let items = match earlier {
        // The last transcript is still there: what to restore is what it replaced.
        Some(s) if s.count == board.changeCount() => s.items,
        _ => copy_items(&board),
    };
    let written = write_text(&board, text);
    board.setString_forType(&NSString::from_str(""), &NSString::from_str(TRANSIENT));

    let count = board.changeCount();
    SAVED.set(Some(Saved { items, count }));
    let pasted = if written {
        press_cmd_v()
    } else {
        Err(Problem::Failed("the clipboard refused the text".into()))
    };
    let when = DispatchTime::try_from(RESTORE_AFTER).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, move || restore(count));
    pasted
}

/// Puts `text` on the clipboard without typing it and keeps it for "Copy last dictation". It
/// stays there like any copy the user made: no saved clipboard, no restore, no transient mark.
pub fn copy_only(text: &str, _: MainThreadMarker) -> Result<(), Problem> {
    copy_to(&NSPasteboard::generalPasteboard(), text)
}

/// Puts `text` on the clipboard as the user's own copy, such as text selected on a card. Nothing
/// else changes: no restore, no transient mark, and "Copy last dictation" keeps its text.
pub fn copy_plain(text: &str) {
    write_text(&NSPasteboard::generalPasteboard(), text);
}

/// As `copy_only`, on a chosen board.
fn copy_to(board: &NSPasteboard, text: &str) -> Result<(), Problem> {
    let written = write_text(board, text);
    UNSENT.set(Some(text.to_owned()));
    if written {
        Ok(())
    } else {
        Err(Problem::Failed("the clipboard refused the text".into()))
    }
}

/// Writes `text` as the board's only item, for this Mac only, and says whether it was set.
fn write_text(board: &NSPasteboard, text: &str) -> bool {
    // This Mac only: the plain call would offer the text to the user's other devices.
    board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
    board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
}

/// Whether a transcript is waiting to be copied.
pub fn has_unsent() -> bool {
    UNSENT.with_borrow(Option::is_some)
}

/// Puts the waiting transcript on the clipboard, because the user asked for it.
pub fn copy_unsent() {
    if let Some(text) = UNSENT.take() {
        write_text(&NSPasteboard::generalPasteboard(), &text);
    }
}

/// Gives the old clipboard back, unless a later insertion has taken over or the user copied
/// something in the meantime.
fn restore(count: isize) {
    let Some(saved) = SAVED.with_borrow_mut(|s| s.take_if(|s| s.count == count)) else {
        return;
    };
    put_back(&NSPasteboard::generalPasteboard(), saved);
}

/// Gives the old clipboard back now, because huss is about to quit.
pub fn restore_now() {
    if let Some(saved) = SAVED.take() {
        put_back(&NSPasteboard::generalPasteboard(), saved);
    }
}

fn put_back(board: &NSPasteboard, saved: Saved) {
    if board.changeCount() != saved.count {
        return;
    }
    // This Mac only: the items may have been, and there is no telling.
    board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
    if saved.items.iter().any(|i| is_concealed(i)) {
        return;
    }
    let items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = saved
        .items
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    if !items.is_empty() {
        board.writeObjects(&NSArray::from_retained_slice(&items));
    }
}

/// Whether a password manager marked the item. It is not put back: that would count as a new copy,
/// which the manager no longer clears after its delay.
fn is_concealed(item: &NSPasteboardItem) -> bool {
    item.types().iter().any(|t| t.to_string() == CONCEALED)
}

/// Copies every item in every type: an item cannot be written back once the board is cleared.
fn copy_items(board: &NSPasteboard) -> Vec<Retained<NSPasteboardItem>> {
    let Some(items) = board.pasteboardItems() else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| {
            let copy = NSPasteboardItem::init(NSPasteboardItem::alloc());
            for ty in item.types().iter() {
                if let Some(data) = item.dataForType(&ty) {
                    copy.setData_forType(&data, &ty);
                }
            }
            copy
        })
        .collect()
}

/// Presses Cmd+V, whatever keys are physically held. Marked, so our own tap ignores it.
fn press_cmd_v() -> Result<(), Problem> {
    unsafe {
        let source = CGEventSourceCreate(kCGEventSourceStatePrivate);
        let mut posted = true;
        for down in [true, false] {
            let event = CGEventCreateKeyboardEvent(source, KEY_V, down);
            if event.is_null() {
                posted = false;
                continue;
            }
            CGEventSetFlags(event, kCGEventFlagMaskCommand);
            CGEventSetIntegerValueField(event, kCGEventSourceUserData, OWN_EVENT);
            CGEventPost(kCGSessionEventTap, event);
            CFRelease(event);
        }
        if !source.is_null() {
            CFRelease(source);
        }
        posted
            .then_some(())
            .ok_or_else(|| Problem::Failed("no key event".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::msg_send;

    /// A private pasteboard, so the tests never touch the user's clipboard. Freed on drop.
    struct Board(Retained<NSPasteboard>);

    impl std::ops::Deref for Board {
        type Target = NSPasteboard;
        fn deref(&self) -> &NSPasteboard {
            &self.0
        }
    }

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: a documented method without arguments or result; nothing uses it after.
            unsafe { msg_send![&*self.0, releaseGlobally] }
        }
    }

    fn board(text: &str) -> Board {
        let board = Board(NSPasteboard::pasteboardWithUniqueName());
        write(&board, text);
        board
    }

    fn write(board: &NSPasteboard, text: &str) {
        board.clearContents();
        board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    }

    fn read(board: &NSPasteboard) -> Option<String> {
        board
            .stringForType(unsafe { NSPasteboardTypeString })
            .map(|s| s.to_string())
    }

    #[test]
    fn the_old_clipboard_comes_back() {
        let board = board("before");
        let items = copy_items(&board);
        write(&board, "transcript");
        let count = board.changeCount();
        put_back(&board, Saved { items, count });
        assert_eq!(read(&board).as_deref(), Some("before"));
    }

    #[test]
    fn an_empty_clipboard_comes_back_empty() {
        let board = board("transcript");
        let count = board.changeCount();
        let items = Vec::new();
        put_back(&board, Saved { items, count });
        assert_eq!(read(&board), None);
    }

    #[test]
    fn a_password_is_cleared_and_not_put_back() {
        let board = board("secret");
        board.setString_forType(&NSString::from_str(""), &NSString::from_str(CONCEALED));
        let items = copy_items(&board);
        write(&board, "transcript");
        let count = board.changeCount();
        put_back(&board, Saved { items, count });
        assert_eq!(read(&board), None);
    }

    #[test]
    fn a_newer_copy_is_left_alone() {
        let board = board("before");
        let items = copy_items(&board);
        write(&board, "transcript");
        let count = board.changeCount();
        write(&board, "copied by the user");
        put_back(&board, Saved { items, count });
        assert_eq!(read(&board).as_deref(), Some("copied by the user"));
    }

    #[test]
    fn the_write_helper_replaces_the_board() {
        let board = board("before");
        assert!(write_text(&board, "transcript"));
        assert_eq!(read(&board).as_deref(), Some("transcript"));
    }

    #[test]
    fn copy_only_leaves_the_text_and_keeps_it_for_the_menu() {
        let board = board("before");
        assert_eq!(copy_to(&board, "transcript"), Ok(()));
        assert_eq!(read(&board).as_deref(), Some("transcript"));
        // No transient mark: it is a real copy, not a paste on its way back.
        assert!(
            board
                .stringForType(&NSString::from_str(TRANSIENT))
                .is_none()
        );
        assert_eq!(UNSENT.with_borrow(Clone::clone), Some("transcript".into()));
    }
}
