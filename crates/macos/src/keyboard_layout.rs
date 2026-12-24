//! Finds the keys that make Command+V and Command+A in the current keyboard layout. Shortcuts go
//! by the character, but key events carry a position, and on a Dvorak keyboard V is elsewhere.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU16, Ordering};

use objc2::MainThreadMarker;
use objc2_core_foundation::{CFData, CFRetained, CFString, CFType};

pub const CHANGED_NOTIFICATION: &str =
    "com.apple.Carbon.TISNotifySelectedKeyboardInputSourceChanged";

// The positions on a QWERTY keyboard, until told otherwise.
static KEY_A: AtomicU16 = AtomicU16::new(0);
static KEY_V: AtomicU16 = AtomicU16::new(9);

pub fn key_a() -> u16 {
    KEY_A.load(Ordering::Relaxed)
}

pub fn key_v() -> u16 {
    KEY_V.load(Ordering::Relaxed)
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C-unwind" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut CFType;
    fn TISGetInputSourceProperty(source: &CFType, key: &CFString) -> *const CFData;
    static kTISPropertyUnicodeKeyLayoutData: &'static CFString;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const c_void,
        key_code: u16,
        action: u16,
        modifiers: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        capacity: usize,
        length: *mut usize,
        characters: *mut u16,
    ) -> i32;
}

/// Looks the keys up again. The system only allows this on the main thread.
pub fn refresh(_: MainThreadMarker) {
    for (slot, letter) in [(&KEY_A, 'a'), (&KEY_V, 'v')] {
        if let Some(code) = find_key(letter) {
            slot.store(code, Ordering::Relaxed);
        }
    }
    tracing::debug!(a = key_a(), v = key_v(), "keyboard layout");
}

fn find_key(letter: char) -> Option<u16> {
    const ACTION_DOWN: u16 = 0;
    /// Command, as UCKeyTranslate wants it. Some layouts turn into QWERTY while it is held.
    const COMMAND: u32 = 1;
    const NO_DEAD_KEYS: u32 = 1;

    // SAFETY: On the main thread, as promised by the caller's marker. The source is owned by us,
    // and the layout data it hands out is used only while it is alive.
    unsafe {
        let source = std::ptr::NonNull::new(TISCopyCurrentKeyboardLayoutInputSource())?;
        let source = CFRetained::from_raw(source);
        let layout =
            TISGetInputSourceProperty(&source, kTISPropertyUnicodeKeyLayoutData).as_ref()?;
        (0..128).find(|code| {
            let (mut dead_keys, mut length, mut characters) = (0, 0, [0; 4]);
            let status = UCKeyTranslate(
                layout.byte_ptr().cast(),
                *code,
                ACTION_DOWN,
                COMMAND,
                u32::from(LMGetKbdType()),
                NO_DEAD_KEYS,
                &raw mut dead_keys,
                characters.len(),
                &raw mut length,
                characters.as_mut_ptr(),
            );
            status == 0 && length == 1 && u32::from(characters[0]) == u32::from(letter)
        })
    }
}
