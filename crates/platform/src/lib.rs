//! What the rest of the app needs from an operating system, and nothing about how it is done.
//!
//! `whisperer-macos` implements [`Shell`] and [`Desktop`]. Everything above only sees these traits,
//! so it can be tested without a GUI, and a Windows port is one more crate that implements them.

pub mod hotkeys;
pub mod keys;
mod view;

use std::path::Path;
use std::sync::Arc;

pub use hotkeys::{Action, Bindings, HotkeyEvent};
pub use keys::{Chord, Key, Modifiers};
pub use view::{Phase, View};

/// Something that happened on the main thread and that the app has to react to.
#[derive(Debug)]
pub enum HostEvent {
    /// The first event, once the shell is ready.
    Launched,
    Hotkey(HotkeyEvent),
    Menu(MenuCommand),
    /// The user pressed Save in the settings window.
    SettingsSaved(SettingsForm),
    /// The platform gained or lost the ability to watch the keyboard.
    HotkeysAvailable(bool),
    /// Another thread has something for the host; see [`EventSender::wake`].
    Wake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    /// The menu is about to open.
    Opening,
    CopyLastTranscript,
    OpenSettings,
    OpenConfigFile,
    OpenLog,
    /// Store the text on the clipboard as the API key, then clear the clipboard. Offered on
    /// platforms without a settings window.
    ApiKeyFromClipboard,
    GrantAccessibility,
    Quit,
}

/// The settings a person is likely to change without opening the config file.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SettingsForm {
    pub endpoint: String,
    pub deployment: String,
    pub language: String,
    /// A new API key, or `None` to keep the stored one. Never filled in when showing the form.
    pub api_key: Option<String>,
    pub has_api_key: bool,
    pub method: InsertionMethod,
    pub show_transcript: bool,
    pub sound_cues: bool,
}

impl std::fmt::Debug for SettingsForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key must never reach a log.
        f.debug_struct("SettingsForm").finish_non_exhaustive()
    }
}

/// How a transcript gets into the focused app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InsertionMethod {
    /// Paste the final transcript in one go, then restore the clipboard.
    #[default]
    Paste,
    /// Type the final transcript as key events. For apps that refuse to paste.
    Type,
    /// Type finalized words while the user is still speaking.
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Started,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicrophoneAccess {
    Granted,
    /// Not asked yet; the system asks the first time the microphone is used.
    Undetermined,
    Denied,
}

/// The app's side of the main thread. Called for one event at a time, never re-entrantly.
pub trait Host {
    fn handle(&mut self, event: HostEvent, shell: &mut dyn Shell);
}

/// The native user interface. Lives on the main thread.
pub trait Shell {
    fn render(&mut self, view: &View);
    fn set_bindings(&mut self, bindings: Bindings);
    /// While dictating, the keys that only mean something then (cancel, select all) are active.
    fn set_dictating(&mut self, dictating: bool);
    fn play(&mut self, sound: Sound);
    fn microphone_access(&self) -> MicrophoneAccess;
    fn show_settings(&mut self, form: SettingsForm);
    fn request_accessibility(&mut self);
    fn copy_text(&mut self, text: &str);
    /// Takes the text off the clipboard, leaving it empty.
    fn take_clipboard_text(&mut self) -> Option<String>;
    fn open_file(&mut self, path: &Path);
    fn quit(&mut self);
}

/// The app that has the keyboard focus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusedApp {
    pub pid: u32,
    /// Bundle identifier on macOS (`com.apple.Terminal`), file name on Windows (`notepad.exe`).
    pub id: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DesktopError(pub String);

pub type DesktopResult<T = ()> = Result<T, DesktopError>;

/// Acting on other apps. Lives on the insertion thread, because these calls may block on them.
pub trait Desktop: Send {
    /// Everything on the clipboard, in every format, so that it can be put back.
    type Clipboard: Send;

    /// `None` when it can't be determined.
    fn focused_app(&mut self) -> Option<FocusedApp>;

    /// Changes whenever anyone writes to the clipboard.
    fn clipboard_version(&mut self) -> u64;
    fn save_clipboard(&mut self) -> DesktopResult<Self::Clipboard>;
    /// Puts text on the clipboard. `transient` asks clipboard managers not to record it.
    fn write_clipboard(&mut self, text: &str, transient: bool) -> DesktopResult;
    fn restore_clipboard(&mut self, saved: Self::Clipboard) -> DesktopResult;

    fn press_paste(&mut self) -> DesktopResult;
    fn press_enter(&mut self) -> DesktopResult;
    fn press_select_all(&mut self) -> DesktopResult;
    /// Sends one key event that carries `text`, at most [`MAX_UNITS_PER_EVENT`] UTF-16 units.
    fn type_chunk(&mut self, text: &str) -> DesktopResult;
}

/// macOS cuts off longer strings.
pub const MAX_UNITS_PER_EVENT: usize = 20;

/// Delivers events to the [`Host`] on the main thread, from any thread.
#[derive(Clone)]
pub struct EventSender(Arc<dyn Fn(HostEvent) + Send + Sync>);

impl EventSender {
    pub fn new(send: impl Fn(HostEvent) + Send + Sync + 'static) -> Self {
        Self(Arc::new(send))
    }

    pub fn send(&self, event: HostEvent) {
        (self.0)(event);
    }

    pub fn wake(&self) {
        self.send(HostEvent::Wake);
    }
}

/// The current input level, 0 to 1. Polled by the overlay while it shows the meter.
pub type LevelSource = Arc<dyn Fn() -> f32 + Send + Sync>;
