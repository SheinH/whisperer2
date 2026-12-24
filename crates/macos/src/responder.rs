//! The one Objective-C object of the app: target of its menus, buttons and notifications.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSMenu, NSMenuDelegate, NSMenuItem};
use whisperer_platform::{EventSender, HostEvent, MenuCommand};

use crate::settings::Fields;
use crate::{app, keyboard_layout};

/// Menu items refer to these by their tag.
pub const COMMANDS: [MenuCommand; 6] = [
    MenuCommand::GrantAccessibility,
    MenuCommand::CopyLastTranscript,
    MenuCommand::OpenSettings,
    MenuCommand::OpenConfigFile,
    MenuCommand::OpenLog,
    MenuCommand::Quit,
];

pub struct Ivars {
    events: EventSender,
    settings: RefCell<Option<Fields>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WhispererResponder"]
    #[ivars = Ivars]
    pub struct Responder;

    // SAFETY: Nothing to uphold.
    unsafe impl NSObjectProtocol for Responder {}

    // SAFETY: The signature is the protocol's.
    unsafe impl NSMenuDelegate for Responder {
        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, _: &NSMenu) {
            self.send(HostEvent::Menu(MenuCommand::Opening));
        }
    }

    // SAFETY: The signatures are those of actions and notification handlers.
    impl Responder {
        #[unsafe(method(runCommand:))]
        fn run_command(&self, item: &NSMenuItem) {
            let command = usize::try_from(item.tag()).ok().and_then(|tag| COMMANDS.get(tag));
            if let Some(command) = command {
                self.send(HostEvent::Menu(*command));
            }
        }

        #[unsafe(method(saveSettings:))]
        fn save_settings(&self, _: Option<&AnyObject>) {
            if let Some(fields) = &*self.ivars().settings.borrow() {
                self.send(HostEvent::SettingsSaved(fields.read()));
                fields.close();
            }
        }

        #[unsafe(method(accessibilityChanged:))]
        fn accessibility_changed(&self, _: Option<&AnyObject>) {
            app::accessibility_changed();
        }

        #[unsafe(method(keyboardLayoutChanged:))]
        fn keyboard_layout_changed(&self, _: Option<&AnyObject>) {
            keyboard_layout::refresh(self.mtm());
        }
    }
);

impl Responder {
    pub fn new(events: EventSender, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { events, settings: RefCell::new(None) });
        // SAFETY: NSObject's init has this signature.
        unsafe { msg_send![super(this), init] }
    }

    /// Where Save reads the settings from.
    pub fn set_form_source(&self, fields: Fields) {
        self.ivars().settings.replace(Some(fields));
    }

    fn send(&self, event: HostEvent) {
        self.ivars().events.send(event);
    }
}
