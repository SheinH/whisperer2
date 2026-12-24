//! The main thread: AppKit's event loop, and the one place where events reach the host.

use std::cell::RefCell;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSPasteboard, NSPasteboardTypeString, NSSound, NSWorkspace,
};
use objc2_application_services::{
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFString};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotificationSuspensionBehavior, NSPoint, NSString, NSURL,
};
use whisperer_platform::{
    Bindings, EventSender, Host, HostEvent, LevelSource, MicrophoneAccess, SettingsForm, Shell,
    Sound, View,
};

use crate::hotkeys::Hotkeys;
use crate::keyboard_layout;
use crate::overlay::Overlay;
use crate::responder::Responder;
use crate::settings::SettingsWindow;
use crate::status_item::StatusItem;

struct App {
    host: Box<dyn Host>,
    shell: MacShell,
    events: Receiver<HostEvent>,
}

thread_local! {
    /// Set on the main thread while the app runs.
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs the app until the user quits. Must be called on the main thread.
///
/// `make_host` gets the means to send events to the host it creates. It also returns where the
/// overlay reads the input level.
pub fn run<E>(
    make_host: impl FnOnce(EventSender) -> Result<(Box<dyn Host>, LevelSource), E>,
) -> Result<(), E> {
    let mtm = MainThreadMarker::new().expect("the app runs on the main thread");
    let application = NSApplication::sharedApplication(mtm);
    application.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let (sender, events) = mpsc::channel();
    let sender = EventSender::new(move |event| {
        // Fails only while the app is quitting.
        if sender.send(event).is_ok() {
            DispatchQueue::main().exec_async(deliver);
        }
    });
    let (host, level) = make_host(sender.clone())?;

    let responder = Responder::new(sender.clone(), mtm);
    application.setMainMenu(Some(&crate::settings::main_menu(mtm)));
    let shell = MacShell {
        hotkeys: Hotkeys::new(sender.clone()),
        status_item: StatusItem::new(&responder, mtm),
        overlay: Overlay::new(level, mtm),
        settings: None,
        responder,
        mtm,
    };
    APP.set(Some(App { host, shell, events }));

    keyboard_layout::refresh(mtm);
    observe_system();
    request_microphone();
    sender.send(HostEvent::Launched);
    DispatchQueue::main().exec_async(install_hotkeys);
    if !is_trusted() {
        with_shell(MacShell::request_accessibility);
    }
    application.run();

    // Ends the worker threads in good order: one of them may still owe the user a clipboard.
    drop(APP.take());
    Ok(())
}

/// Hands all waiting events to the host.
fn deliver() {
    APP.with(|app| {
        // Already delivering, further up the stack. That loop will get to the new event too.
        let Ok(mut app) = app.try_borrow_mut() else { return };
        let Some(App { host, shell, events }) = &mut *app else { return };
        while let Ok(event) = events.try_recv() {
            host.handle(event, shell);
        }
    });
}

fn with_shell(action: impl FnOnce(&mut MacShell)) {
    APP.with(|app| {
        if let Ok(mut app) = app.try_borrow_mut()
            && let Some(app) = &mut *app
        {
            action(&mut app.shell);
        }
    });
}

/// Starts or stops watching the keyboard, depending on whether that is allowed.
fn install_hotkeys() {
    with_shell(|shell| shell.hotkeys.set_enabled(is_trusted()));
}

fn is_trusted() -> bool {
    // SAFETY: Has no preconditions.
    unsafe { AXIsProcessTrusted() }
}

fn observe_system() {
    with_shell(|shell| {
        let center = NSDistributedNotificationCenter::defaultCenter();
        for (name, selector) in [
            // Sent when any app gains or loses the accessibility permission. Not documented, but
            // the only way to notice without polling. If it ever goes away, a restart does it.
            ("com.apple.accessibility.api", sel!(accessibilityChanged:)),
            (keyboard_layout::CHANGED_NOTIFICATION, sel!(keyboardLayoutChanged:)),
        ] {
            let observer: &AnyObject = &shell.responder;
            // SAFETY: The responder has these methods, and lives as long as the app.
            unsafe {
                center.addObserver_selector_name_object_suspensionBehavior(
                    observer,
                    selector,
                    Some(&NSString::from_str(name)),
                    None,
                    // This app is never the active one, which would hold notifications back.
                    NSNotificationSuspensionBehavior::DeliverImmediately,
                );
            }
        }
    });
}

pub(crate) fn accessibility_changed() {
    // The answer lags behind the notification.
    for delay in [Duration::from_millis(200), Duration::from_secs(1)] {
        if let Ok(when) = DispatchTime::try_from(delay) {
            let _ = DispatchQueue::main().after(when, install_hotkeys);
        }
    }
}

fn microphone_access() -> MicrophoneAccess {
    // SAFETY: The constant is valid wherever AVFoundation is, and audio is a valid media type.
    let status = unsafe {
        let Some(audio) = AVMediaTypeAudio else { return MicrophoneAccess::Undetermined };
        AVCaptureDevice::authorizationStatusForMediaType(audio)
    };
    match status {
        AVAuthorizationStatus::Authorized => MicrophoneAccess::Granted,
        AVAuthorizationStatus::NotDetermined => MicrophoneAccess::Undetermined,
        _ => MicrophoneAccess::Denied,
    }
}

/// Asks right away, so that the question doesn't come up in the middle of the first dictation.
fn request_microphone() {
    if microphone_access() != MicrophoneAccess::Undetermined {
        return;
    }
    let done = RcBlock::new(|granted: Bool| {
        tracing::info!(granted = granted.as_bool(), "microphone access");
    });
    // SAFETY: As above; the block may be called on any thread.
    unsafe {
        if let Some(audio) = AVMediaTypeAudio {
            AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &done);
        }
    }
}

struct MacShell {
    hotkeys: Hotkeys,
    status_item: StatusItem,
    overlay: Overlay,
    settings: Option<SettingsWindow>,
    responder: Retained<Responder>,
    mtm: MainThreadMarker,
}

impl Shell for MacShell {
    fn render(&mut self, view: &View) {
        self.status_item.render(view, self.mtm);
        self.overlay.render(view);
    }

    fn set_bindings(&mut self, bindings: Bindings) {
        self.hotkeys.set_bindings(bindings);
    }

    fn set_dictating(&mut self, dictating: bool) {
        self.hotkeys.set_dictating(dictating);
    }

    fn play(&mut self, sound: Sound) {
        let name = match sound {
            Sound::Started => "Tink",
            Sound::Stopped => "Pop",
            // The classic "that didn't work". Unlike the alert sound, it means nothing else.
            Sound::Failed => "Basso",
        };
        if let Some(sound) = NSSound::soundNamed(&NSString::from_str(name)) {
            sound.play();
        }
    }

    fn microphone_access(&self) -> MicrophoneAccess {
        microphone_access()
    }

    fn show_settings(&mut self, form: SettingsForm) {
        let window =
            self.settings.get_or_insert_with(|| SettingsWindow::new(&self.responder, self.mtm));
        window.show(&form);
        self.responder.set_form_source(window.fields());
        NSApplication::sharedApplication(self.mtm).activate();
    }

    fn request_accessibility(&mut self) {
        // SAFETY: The constant is valid, and the dictionary has the documented key and value.
        unsafe {
            let options = CFDictionary::<CFString, CFBoolean>::from_slices(
                &[kAXTrustedCheckOptionPrompt],
                &[CFBoolean::new(true)],
            );
            AXIsProcessTrustedWithOptions(Some(options.as_opaque()));
        }
    }

    fn copy_text(&mut self, text: &str) {
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        // SAFETY: The constant is valid wherever AppKit is.
        pasteboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    }

    fn take_clipboard_text(&mut self) -> Option<String> {
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: The constant is valid wherever AppKit is.
        let text = pasteboard.stringForType(unsafe { NSPasteboardTypeString })?;
        pasteboard.clearContents();
        Some(text.to_string())
    }

    fn open_file(&mut self, path: &Path) {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        if !NSWorkspace::sharedWorkspace().openURL(&url) {
            // Probably nothing is set up to open this type. Show where it is instead.
            NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(
                &objc2_foundation::NSArray::from_retained_slice(&[url]),
            );
        }
    }

    fn quit(&mut self) {
        let application = NSApplication::sharedApplication(self.mtm);
        application.stop(None);
        // The loop only looks at the flag after an event.
        let nudge = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::ApplicationDefined,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            0.0,
            0,
            None,
            0,
            0,
            0,
        );
        if let Some(nudge) = nudge {
            application.postEvent_atStart(&nudge, true);
        }
    }
}
