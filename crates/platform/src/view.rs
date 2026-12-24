/// What the user should see right now. The menu bar icon and the overlay both draw this.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub phase: Phase,
    /// Words the service won't change any more.
    pub finalized: String,
    /// The service's current guess at what follows.
    pub provisional: String,
    /// Stays in the menu until the next successful dictation.
    pub last_error: Option<String>,
    pub has_last_transcript: bool,
    /// The hotkeys don't work until the user grants the accessibility permission.
    pub needs_accessibility: bool,
    pub overlay: bool,
    pub overlay_transcript: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// The microphone is opening. Nothing is being recorded yet.
    Opening,
    Listening,
    Transcribing,
    /// Inserted. The overlay shows this briefly and then hides by itself, as with the next two.
    Done,
    /// The transcript could not be inserted safely and is on the clipboard instead.
    Copied,
    Failed,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::Idle | Phase::Done => "Ready",
            Phase::Opening => "Starting…",
            Phase::Listening => "Listening…",
            Phase::Transcribing => "Transcribing…",
            Phase::Copied => "Copied to the clipboard",
            Phase::Failed => "Failed",
        }
    }
}
