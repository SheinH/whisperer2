//! The menu bar icon and its menu.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::NSString;
use whisperer_platform::{MenuCommand, Phase, View};

use crate::responder::{COMMANDS, Responder};

/// Longer errors are cut off in the menu; the tooltip has all of it.
const MAX_ERROR_CHARS: usize = 80;

pub struct StatusItem {
    item: Retained<NSStatusItem>,
    status: Retained<NSMenuItem>,
    error: Retained<NSMenuItem>,
    grant: Retained<NSMenuItem>,
    copy: Retained<NSMenuItem>,
}

impl StatusItem {
    pub fn new(responder: &Responder, mtm: MainThreadMarker) -> Self {
        let menu = NSMenu::new(mtm);
        // Otherwise AppKit would enable the items that only show information.
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(responder)));

        let add = |title: &str, command: Option<MenuCommand>, shortcut: &str| {
            let tag = command.and_then(|command| COMMANDS.iter().position(|c| *c == command));
            let action = tag.map(|_| sel!(runCommand:));
            // SAFETY: The responder, which is the target, has this method.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    action,
                    &NSString::from_str(shortcut),
                )
            };
            item.setEnabled(tag.is_some());
            if let Some(tag) = tag {
                item.setTag(tag.cast_signed());
                // SAFETY: The responder outlives the menu; both live as long as the app.
                unsafe { item.setTarget(Some(responder)) };
            }
            menu.addItem(&item);
            item
        };
        let separator = || menu.addItem(&NSMenuItem::separatorItem(mtm));

        let status = add("", None, "");
        let error = add("", None, "");
        let grant = add("Allow Hotkeys and Typing…", Some(MenuCommand::GrantAccessibility), "");
        separator();
        let copy = add("Copy Last Transcript", Some(MenuCommand::CopyLastTranscript), "");
        separator();
        add("Settings…", Some(MenuCommand::OpenSettings), ",");
        add("Open Config File", Some(MenuCommand::OpenConfigFile), "");
        add("Show Log", Some(MenuCommand::OpenLog), "");
        separator();
        add("Quit Whisperer", Some(MenuCommand::Quit), "q");

        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(&menu));
        Self { item, status, error, grant, copy }
    }

    pub fn render(&self, view: &View, mtm: MainThreadMarker) {
        let label = view.phase.label();
        self.status.setTitle(&NSString::from_str(label));
        self.grant.setHidden(!view.needs_accessibility);
        self.copy.setEnabled(view.has_last_transcript);
        self.error.setHidden(view.last_error.is_none());
        if let Some(error) = &view.last_error {
            let mut title = format!("Last error: {error}");
            if let Some((end, _)) = title.char_indices().nth(MAX_ERROR_CHARS) {
                title.truncate(end);
                title.push('…');
            }
            self.error.setTitle(&NSString::from_str(&title));
            self.error.setToolTip(Some(&NSString::from_str(error)));
        }

        let symbol = match view.phase {
            _ if view.needs_accessibility => "exclamationmark.triangle",
            Phase::Idle | Phase::Done | Phase::Copied => "waveform",
            Phase::Opening | Phase::Listening => "waveform.circle.fill",
            Phase::Transcribing => "ellipsis.circle",
            Phase::Failed => "exclamationmark.circle",
        };
        let Some(button) = self.item.button(mtm) else { return };
        let description = NSString::from_str(&format!("Whisperer: {label}"));
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            Some(&description),
        );
        if let Some(image) = &image {
            image.setTemplate(true);
        }
        button.setImage(image.as_deref());
        button.setToolTip(Some(&description));
    }
}
