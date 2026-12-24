//! The settings window.

use std::cell::Cell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::Sel;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSBackingStoreType, NSButton, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSGridCellPlacement, NSGridRowAlignment, NSGridView, NSLayoutConstraint, NSMenu, NSMenuItem,
    NSPopUpButton, NSSecureTextField, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString};
use whisperer_platform::{InsertionMethod, SettingsForm};

use crate::responder::Responder;

const FIELD_WIDTH: f64 = 380.0;
const MARGIN: f64 = 20.0;

const METHODS: [(InsertionMethod, &str); 3] = [
    (InsertionMethod::Paste, "Paste when finished"),
    (InsertionMethod::Type, "Type when finished"),
    (InsertionMethod::Live, "Type while I'm talking"),
];

/// The controls, shared between the window and the responder that handles Save.
#[derive(Clone)]
pub struct Fields {
    window: Retained<NSWindow>,
    endpoint: Retained<NSTextField>,
    deployment: Retained<NSTextField>,
    language: Retained<NSTextField>,
    api_key: Retained<NSSecureTextField>,
    method: Retained<NSPopUpButton>,
    show_transcript: Retained<NSButton>,
    sound_cues: Retained<NSButton>,
    has_api_key: Rc<Cell<bool>>,
}

impl Fields {
    pub fn read(&self) -> SettingsForm {
        let text = |field: &NSTextField| field.stringValue().to_string();
        let method = usize::try_from(self.method.indexOfSelectedItem()).ok();
        SettingsForm {
            endpoint: text(&self.endpoint),
            deployment: text(&self.deployment),
            language: text(&self.language),
            api_key: Some(text(&self.api_key)).filter(|key| !key.trim().is_empty()),
            has_api_key: self.has_api_key.get(),
            method: method
                .and_then(|index| METHODS.get(index))
                .map_or_else(Default::default, |m| m.0),
            show_transcript: self.show_transcript.state() == NSControlStateValueOn,
            sound_cues: self.sound_cues.state() == NSControlStateValueOn,
        }
    }

    pub fn close(&self) {
        // Doesn't stay in memory longer than needed.
        self.api_key.setStringValue(&NSString::new());
        self.window.close();
    }
}

pub struct SettingsWindow {
    fields: Fields,
}

impl SettingsWindow {
    pub fn new(responder: &Responder, mtm: MainThreadMarker) -> Self {
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable;
        // SAFETY: The window isn't released when closed, as set right below.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(520.0, 360.0)),
                style,
                NSBackingStoreType::Buffered,
                true,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(&NSString::from_str("Whisperer Settings"));

        let field = |placeholder: &str| {
            let field = NSTextField::textFieldWithString(&NSString::new(), mtm);
            field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
            field
        };
        let checkbox = |title: &str| {
            // SAFETY: Without a target and an action there is nothing to go wrong.
            unsafe {
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(title),
                    None,
                    None,
                    mtm,
                )
            }
        };
        let method =
            NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
        for (_, title) in METHODS {
            method.addItemWithTitle(&NSString::from_str(title));
        }
        let fields = Fields {
            endpoint: field("https://<resource>.services.ai.azure.com"),
            deployment: field("Name of the MAI-Transcribe-2-Streaming deployment"),
            language: field("Detected automatically, or a code such as en"),
            api_key: NSSecureTextField::new(mtm),
            method,
            show_transcript: checkbox("Show the words as they are recognized"),
            sound_cues: checkbox("Play a sound when recording starts and stops"),
            has_api_key: Rc::default(),
            window,
        };

        // SAFETY: The responder has this method and outlives the window.
        let save = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Save"),
                Some(responder),
                Some(sel!(saveSettings:)),
                mtm,
            )
        };
        save.setKeyEquivalent(&NSString::from_str("\r"));

        let label = |text: &str| NSTextField::labelWithString(&NSString::from_str(text), mtm);
        let note = label("Hotkeys and more are in the config file (see the menu).");
        note.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
        note.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));

        let row = |text: &str, control: &NSView| {
            let label = label(text);
            NSArray::<NSView>::from_slice(&[&label, control])
        };
        let rows = NSArray::from_retained_slice(&[
            row("Endpoint:", &fields.endpoint),
            row("API key:", &fields.api_key),
            row("Deployment:", &fields.deployment),
            row("Language:", &fields.language),
            row("Insert text:", &fields.method),
            row("", &fields.show_transcript),
            row("", &fields.sound_cues),
            row("", &note),
            row("", &save),
        ]);
        let grid = NSGridView::gridViewWithViews(&rows, mtm);
        grid.setRowAlignment(NSGridRowAlignment::FirstBaseline);
        grid.setRowSpacing(10.0);
        grid.setColumnSpacing(8.0);
        grid.columnAtIndex(0).setXPlacement(NSGridCellPlacement::Trailing);
        if let Some(cell) = grid.cellAtColumnIndex_rowIndex(1, rows.len().cast_signed() - 1).into()
        {
            let cell: Retained<objc2_app_kit::NSGridCell> = cell;
            cell.setXPlacement(NSGridCellPlacement::Trailing);
        }
        grid.setTranslatesAutoresizingMaskIntoConstraints(false);

        let content = NSView::new(mtm);
        content.addSubview(&grid);
        NSLayoutConstraint::activateConstraints(&NSArray::from_retained_slice(&[
            fields.endpoint.widthAnchor().constraintEqualToConstant(FIELD_WIDTH),
            fields.deployment.widthAnchor().constraintEqualToConstant(FIELD_WIDTH),
            fields.language.widthAnchor().constraintEqualToConstant(FIELD_WIDTH),
            fields.api_key.widthAnchor().constraintEqualToConstant(FIELD_WIDTH),
            grid.topAnchor().constraintEqualToAnchor_constant(&content.topAnchor(), MARGIN),
            grid.leadingAnchor().constraintEqualToAnchor_constant(&content.leadingAnchor(), MARGIN),
            grid.trailingAnchor()
                .constraintEqualToAnchor_constant(&content.trailingAnchor(), -MARGIN),
            grid.bottomAnchor().constraintEqualToAnchor_constant(&content.bottomAnchor(), -MARGIN),
        ]));
        fields.window.setContentView(Some(&content));
        fields.window.setContentSize(content.fittingSize());
        fields.window.center();
        Self { fields }
    }

    pub fn show(&self, form: &SettingsForm) {
        let fields = &self.fields;
        if !fields.window.isVisible() {
            let set =
                |field: &NSTextField, text: &str| field.setStringValue(&NSString::from_str(text));
            set(&fields.endpoint, &form.endpoint);
            set(&fields.deployment, &form.deployment);
            set(&fields.language, &form.language);
            set(&fields.api_key, "");
            fields.has_api_key.set(form.has_api_key);
            let placeholder =
                if form.has_api_key { "Saved. Enter a new one to replace it" } else { "Required" };
            fields.api_key.setPlaceholderString(Some(&NSString::from_str(placeholder)));
            let method = METHODS.iter().position(|(method, _)| *method == form.method).unwrap_or(0);
            fields.method.selectItemAtIndex(method.cast_signed());
            for (checkbox, on) in [
                (&fields.show_transcript, form.show_transcript),
                (&fields.sound_cues, form.sound_cues),
            ] {
                checkbox.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            }
        }
        fields.window.makeKeyAndOrderFront(None);
    }

    pub fn fields(&self) -> Fields {
        self.fields.clone()
    }
}

/// Never visible, as the app has no menu bar of its own. But without it, Command+V and the like
/// would do nothing in the settings window.
pub fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let items: [(&str, Sel, &str); 7] = [
        ("Undo", sel!(undo:), "z"),
        ("Redo", sel!(redo:), "Z"),
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
        ("Close", sel!(performClose:), "w"),
    ];
    let edit = NSMenu::new(mtm);
    for (title, action, key) in items {
        // SAFETY: Standard actions, sent to whichever control has the focus.
        unsafe {
            edit.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            );
        }
    }
    let menu = NSMenu::new(mtm);
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&edit));
    menu.addItem(&holder);
    menu
}
