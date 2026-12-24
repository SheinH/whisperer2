//! The native macOS side: event tap, menu bar item, overlay, settings window, text insertion.
#![cfg(target_os = "macos")]

mod app;
mod desktop;
mod hotkeys;
mod keyboard_layout;
mod overlay;
mod responder;
mod settings;
mod status_item;

pub use app::run;
pub use desktop::MacDesktop;

use objc2_core_foundation::{CFPreferencesCopyAppValue, CFString};

/// Reads a setting that another app keeps in the user defaults.
pub fn read_defaults(app_id: &str, key: &str) -> Option<String> {
    let value = CFPreferencesCopyAppValue(&CFString::from_str(key), &CFString::from_str(app_id))?;
    value.downcast_ref::<CFString>().map(ToString::to_string)
}
