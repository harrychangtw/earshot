//! The menu-bar item: a microphone that fills while listening, "Show director", "Start at login" and Quit, and a
//! dictation that could not be typed.

use crate::insert::{copy_unsent, has_unsent};
use objc2::rc::Retained;
use objc2::runtime::{ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSControlStateValue, NSControlStateValueMixed, NSControlStateValueOff, NSControlStateValueOn,
    NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSSquareStatusItemLength, NSStatusBar,
    NSStatusItem,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

/// The menu-bar item and its menu. Kept for as long as earshot runs.
pub struct Menu {
    item: Retained<NSStatusItem>,
    /// The menu holds its delegate weakly.
    _delegate: Retained<Delegate>,
}

struct Ivars {
    copy: Retained<NSMenuItem>,
    login: Retained<NSMenuItem>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSMenuDelegate for Delegate {
        /// Reads the state each time the menu opens: it can also change in System Settings.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            self.ivars().login.setState(mark(login_status()));
            self.ivars().copy.setHidden(!has_unsent());
        }
    }

    impl Delegate {
        #[unsafe(method(copyUnsent:))]
        fn copy_unsent(&self, _sender: &NSMenuItem) {
            copy_unsent();
        }
        #[unsafe(method(showDirector:))]
        fn show_director(&self, _sender: &NSMenuItem) {
            crate::app::show_director();
        }
        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _sender: &NSMenuItem) {
            toggle_login();
        }
    }
);

impl Menu {
    pub fn new(mtm: MainThreadMarker) -> Menu {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
        let copy = menu_item(mtm, "Copy last dictation", sel!(copyUnsent:), "");
        let director = menu_item(mtm, "Show director", sel!(showDirector:), "");
        let login = menu_item(mtm, "Start at login", sel!(toggleLogin:), "");
        let quit = menu_item(mtm, "Quit Earshot", sel!(terminate:), "q");
        let delegate = Delegate::alloc(mtm).set_ivars(Ivars {
            copy: copy.clone(),
            login: login.clone(),
        });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        unsafe {
            copy.setTarget(Some(&delegate));
            director.setTarget(Some(&delegate));
            login.setTarget(Some(&delegate));
        }
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        menu.addItem(&copy);
        menu.addItem(&director);
        menu.addItem(&login);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&quit);
        item.setMenu(Some(&menu));
        let menu = Menu {
            item,
            _delegate: delegate,
        };
        menu.listening(false, mtm);
        menu
    }

    /// Fills the microphone while it is open.
    pub fn listening(&self, on: bool, mtm: MainThreadMarker) {
        let symbol = if on { "mic.fill" } else { "mic" };
        if let Some(button) = self.item.button(mtm) {
            button.setImage(
                NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(symbol),
                    Some(&NSString::from_str("Earshot")),
                )
                .as_deref(),
            );
        }
    }
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Sel, key: &str) -> Retained<NSMenuItem> {
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    }
}

fn login_status() -> SMAppServiceStatus {
    unsafe { SMAppService::mainAppService().status() }
}

/// The menu mark for a login item's status: ticked when macOS will start it, a dash when it is
/// registered but switched off in System Settings.
fn mark(status: SMAppServiceStatus) -> NSControlStateValue {
    match status {
        SMAppServiceStatus::Enabled => NSControlStateValueOn,
        SMAppServiceStatus::RequiresApproval => NSControlStateValueMixed,
        _ => NSControlStateValueOff,
    }
}

/// Registers this app as a login item, or takes it off the list. Opens the list in System
/// Settings when only the user can change it there: the item is switched off, or macOS refused.
fn toggle_login() {
    let app = unsafe { SMAppService::mainAppService() };
    let done = match login_status() {
        SMAppServiceStatus::Enabled => unsafe { app.unregisterAndReturnError() },
        SMAppServiceStatus::RequiresApproval => {
            unsafe { SMAppService::openSystemSettingsLoginItems() };
            return;
        }
        _ => unsafe { app.registerAndReturnError() },
    };
    if let Err(e) = done {
        eprintln!("earshot: Start at login: {}", e.localizedDescription());
        unsafe { SMAppService::openSystemSettingsLoginItems() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_shows_what_macos_will_do() {
        assert_eq!(mark(SMAppServiceStatus::Enabled), NSControlStateValueOn);
        assert_eq!(
            mark(SMAppServiceStatus::RequiresApproval),
            NSControlStateValueMixed
        );
        assert_eq!(
            mark(SMAppServiceStatus::NotRegistered),
            NSControlStateValueOff
        );
        assert_eq!(mark(SMAppServiceStatus::NotFound), NSControlStateValueOff);
    }
}
