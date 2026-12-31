//! The menu-bar item: a microphone that fills while listening, "Message director", "Show director", "Start at login" and Quit, and a
//! dictation that could not be typed.

use crate::insert::{copy_unsent, has_unsent};
use crate::hlog;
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
use std::cell::Cell;

const START_MONITOR: &str = "Start live monitor";

/// The menu-bar item and its menu. Kept for as long as huss runs.
pub struct Menu {
    item: Retained<NSStatusItem>,
    monitor: Retained<NSMenuItem>,
    /// The live monitor is on, which the icon shows.
    monitoring: Cell<bool>,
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
        #[unsafe(method(messageDirector:))]
        fn message_director(&self, _sender: &NSMenuItem) {
            crate::app::message_director();
        }
        #[unsafe(method(toggleMonitor:))]
        fn toggle_monitor(&self, _sender: &NSMenuItem) {
            crate::app::toggle_monitor();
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
        let message = menu_item(mtm, "Message director", sel!(messageDirector:), "");
        let monitor = menu_item(mtm, START_MONITOR, sel!(toggleMonitor:), "");
        let director = menu_item(mtm, "Show director", sel!(showDirector:), "");
        let login = menu_item(mtm, "Start at login", sel!(toggleLogin:), "");
        let quit = menu_item(mtm, "Quit Huss", sel!(terminate:), "q");
        let delegate = Delegate::alloc(mtm).set_ivars(Ivars {
            copy: copy.clone(),
            login: login.clone(),
        });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        unsafe {
            copy.setTarget(Some(&delegate));
            message.setTarget(Some(&delegate));
            monitor.setTarget(Some(&delegate));
            director.setTarget(Some(&delegate));
            login.setTarget(Some(&delegate));
        }
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        menu.addItem(&copy);
        menu.addItem(&message);
        menu.addItem(&monitor);
        menu.addItem(&director);
        menu.addItem(&login);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&quit);
        item.setMenu(Some(&menu));
        let menu = Menu {
            item,
            monitor,
            monitoring: Cell::new(false),
            _delegate: delegate,
        };
        menu.listening(false, mtm);
        menu
    }

    /// Shows whether the live monitor is on.
    pub fn monitoring(&self, on: bool, mtm: MainThreadMarker) {
        self.monitoring.set(on);
        self.monitor.setTitle(&NSString::from_str(if on {
            "Finish live monitor"
        } else {
            START_MONITOR
        }));
        self.listening(false, mtm);
    }

    /// Fills the microphone while it is open.
    pub fn listening(&self, on: bool, mtm: MainThreadMarker) {
        let symbol = match (on, self.monitoring.get()) {
            (true, _) => "mic.fill",
            (false, true) => "waveform",
            (false, false) => "mic",
        };
        if let Some(button) = self.item.button(mtm) {
            button.setImage(
                NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(symbol),
                    Some(&NSString::from_str("Huss")),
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
        hlog!("Start at login: {}", e.localizedDescription());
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
