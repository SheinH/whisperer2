//! Watches the keyboard with an event tap, which can also keep keys from the focused app.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use whisperer_platform::hotkeys::{KeyEvent, Matcher};
use whisperer_platform::{Bindings, EventSender, HostEvent, Key, Modifiers};

/// What the tap's callback works with. Only touched on the main thread.
struct State {
    matcher: RefCell<Matcher>,
    events: EventSender,
    tap: Cell<Option<NonNull<CFMachPort>>>,
}

pub struct Hotkeys {
    // Boxed, because the callback has its address. Declared before the tap is dropped below.
    state: Box<State>,
    tap: Option<Tap>,
    reported: Option<bool>,
}

struct Tap {
    port: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
}

impl Hotkeys {
    pub fn new(events: EventSender) -> Self {
        let state = State { matcher: RefCell::default(), events, tap: Cell::new(None) };
        Self { state: Box::new(state), tap: None, reported: None }
    }

    pub fn set_bindings(&mut self, bindings: Bindings) {
        self.state.matcher.borrow_mut().set_bindings(bindings);
    }

    pub fn set_dictating(&mut self, dictating: bool) {
        self.state.matcher.borrow_mut().set_dictating(dictating);
    }

    /// A tap has to go when the permission does: one that isn't trusted any more can hold up the
    /// whole system's keyboard.
    pub fn set_enabled(&mut self, enabled: bool) {
        match (enabled, &self.tap) {
            (true, None) => self.tap = self.install(),
            (false, Some(_)) => self.remove(),
            _ => {}
        }
        let working = self.tap.is_some();
        if self.reported != Some(working) {
            self.reported = Some(working);
            self.state.events.send(HostEvent::HotkeysAvailable(working));
        }
    }

    fn install(&self) -> Option<Tap> {
        let mask = [CGEventType::KeyDown, CGEventType::KeyUp, CGEventType::FlagsChanged]
            .iter()
            .fold(0, |mask, kind| mask | 1 << kind.0);
        // SAFETY: The callback has the right signature, and gets a pointer to our state, which
        // stays where it is until the tap has been removed in `remove`.
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                mask,
                Some(on_event),
                ptr::from_ref::<State>(&self.state).cast_mut().cast(),
            )
        }?;
        let source = CFMachPort::new_run_loop_source(None, Some(&port), 0)?;
        // SAFETY: The constant is valid wherever CoreFoundation is.
        let modes = unsafe { kCFRunLoopCommonModes };
        CFRunLoop::main()?.add_source(Some(&source), modes);
        self.state.tap.set(Some(NonNull::from(&*port)));
        Some(Tap { port, source })
    }

    fn remove(&mut self) {
        self.state.tap.set(None);
        if let Some(Tap { port, source }) = self.tap.take() {
            CGEvent::tap_enable(&port, false);
            if let Some(run_loop) = CFRunLoop::main() {
                // SAFETY: As in `install`.
                run_loop.remove_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            }
            port.invalidate();
        }
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Called on the main thread for every key event in the session, before any app sees it. The
/// whole system's typing waits for this, so everything else happens later, from the event queue.
/// What this app types itself enters further downstream and never comes through here.
unsafe extern "C-unwind" fn on_event(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    state: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: This is the pointer that `install` passed, and it is still valid.
    let state = unsafe { &*state.cast::<State>() };
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        state.resume();
        return pass;
    }
    // SAFETY: The system passes a valid event.
    let event = unsafe { event.as_ref() };
    let Some(event) = translate(kind, event) else { return pass };
    if state.handle(event) { ptr::null_mut() } else { pass }
}

impl State {
    /// Returns whether to swallow the event.
    fn handle(&self, event: KeyEvent) -> bool {
        // Can't be borrowed already: nothing that borrows it runs an event loop.
        let verdict = self.matcher.borrow_mut().handle(event);
        if let Some(event) = verdict.event {
            self.events.send(HostEvent::Hotkey(event));
        }
        verdict.swallow
    }

    /// The system switches a tap off when it is slow to answer. A key that was released in the
    /// meantime would otherwise count as held forever, and the recording go on with it.
    fn resume(&self) {
        tracing::warn!("the keyboard tap was interrupted; resuming");
        if let Some(tap) = self.tap.get() {
            // SAFETY: Cleared before the tap is released.
            CGEvent::tap_enable(unsafe { tap.as_ref() }, true);
        }
        let held = self.matcher.borrow().held_keys();
        for key in held {
            if !CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, key.mac_code()) {
                self.handle(KeyEvent { key, modifiers: Modifiers::NONE, down: false });
            }
        }
    }
}

fn translate(kind: CGEventType, event: &CGEvent) -> Option<KeyEvent> {
    let code = CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode);
    let key = Key::from_mac(u16::try_from(code).ok()?)?;
    let flags = CGEvent::flags(Some(event));
    let down = match kind {
        CGEventType::KeyDown => true,
        CGEventType::KeyUp => false,
        CGEventType::FlagsChanged => flags.0 & device_flag(key)? != 0,
        _ => return None,
    };
    let mut modifiers = Modifiers::NONE;
    for (flag, modifier) in [
        (CGEventFlags::MaskCommand, Modifiers::COMMAND),
        (CGEventFlags::MaskControl, Modifiers::CONTROL),
        (CGEventFlags::MaskAlternate, Modifiers::OPTION),
        (CGEventFlags::MaskShift, Modifiers::SHIFT),
    ] {
        if flags.contains(flag) {
            modifiers |= modifier;
        }
    }
    Some(KeyEvent { key, modifiers, down })
}

/// The flag of one particular modifier key (`NX_DEVICE*KEYMASK`). The usual flags don't tell
/// left from right.
fn device_flag(key: Key) -> Option<u64> {
    Some(match key.name() {
        "LeftControl" => 0x1,
        "LeftShift" => 0x2,
        "RightShift" => 0x4,
        "LeftCommand" => 0x8,
        "RightCommand" => 0x10,
        "LeftOption" => 0x20,
        "RightOption" => 0x40,
        "RightControl" => 0x2000,
        _ => return None,
    })
}
