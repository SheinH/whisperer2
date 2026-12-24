//! Streams dictations to MAI-Transcribe-2-Streaming and reports the transcript as it forms.
//!
//! [`Transcriber`] owns the network thread. Each dictation is a queue of audio packets handed to
//! [`Transcriber::transcribe`]; what comes back are [`TranscriptEvent`]s, ending with exactly one
//! `Completed` or `Failed` unless the dictation is cancelled.

mod connection;
mod protocol;
mod worker;

use std::thread::{self, JoinHandle};
use std::time::Duration;

use tokio::sync::mpsc;
use whisperer_audio::{AudioMessage, UtteranceId};

pub use connection::{ConfigError, Endpoint};

/// Enough for a queue that has to wait for the dictation before it: 30 s.
pub const AUDIO_QUEUE_PACKETS: usize = 1500;

const COMMAND_QUEUE: usize = 64;

/// Everything needed to reach the service.
#[derive(Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    pub endpoint: Endpoint,
    pub api_key: String,
    pub deployment: String,
    /// A code such as `en`, or `None` to let the service detect it.
    pub language: Option<String>,
    /// How long the final transcript may take, counted from the end of the audio.
    pub final_timeout: Duration,
}

impl std::fmt::Debug for ServiceConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Without the key.
        f.debug_struct("ServiceConfig")
            .field("endpoint", &self.endpoint)
            .field("deployment", &self.deployment)
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptEvent {
    /// Finalized text, to be appended as it is.
    Delta(String),
    /// The current guess at what follows the finalized text. Replaces the previous guess.
    Intermediate(String),
    /// The connection was replaced and the audio is being sent again: forget the text so far.
    Restarted,
    /// The authoritative transcript.
    Completed {
        transcript: String,
        timings: Timings,
    },
    Failed(TranscribeError),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timings {
    /// Whether the connection was left over from the previous dictation.
    pub reused_connection: bool,
    /// From the end of the audio to the final transcript.
    pub finalize: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TranscribeError {
    #[error("{0}")]
    NotConfigured(String),
    #[error("the service rejected the API key (HTTP {0})")]
    Unauthorized(u16),
    #[error("the service answered HTTP {status}{detail}")]
    Http { status: u16, detail: String },
    #[error("connection lost: {0}")]
    Connection(String),
    #[error("service error: {0}")]
    Service(String),
    #[error("no final transcript within {} s", .0.as_secs_f32())]
    Timeout(Duration),
    #[error("the network thread is not responding")]
    Unavailable,
}

pub(crate) enum Command {
    Configure(Box<Result<ServiceConfig, String>>),
    Transcribe { id: UtteranceId, audio: mpsc::Receiver<AudioMessage> },
    Cancel(UtteranceId),
}

/// Controls the network thread. Dropping it closes the connection and ends the thread.
pub struct Transcriber {
    commands: Option<mpsc::Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl Transcriber {
    /// `on_event` is called on the network thread and must not block.
    pub fn spawn(
        on_event: impl Fn(UtteranceId, TranscriptEvent) + Send + 'static,
    ) -> std::io::Result<Self> {
        // Named explicitly, so that a second provider in the dependency tree changes nothing.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let (commands, receiver) = mpsc::channel(COMMAND_QUEUE);
        let thread = thread::Builder::new().name("network".into()).spawn(move || {
            runtime.block_on(worker::run(receiver, on_event));
        })?;
        Ok(Self { commands: Some(commands), thread: Some(thread) })
    }

    /// Takes effect with the next dictation. `Err` says what is missing; dictations fail with it.
    pub fn configure(&self, config: Result<ServiceConfig, String>) -> Result<(), TranscribeError> {
        self.send(Command::Configure(Box::new(config)))
    }

    /// Transcribes one dictation. Several can be queued; they are done in order.
    pub fn transcribe(
        &self,
        id: UtteranceId,
        audio: mpsc::Receiver<AudioMessage>,
    ) -> Result<(), TranscribeError> {
        self.send(Command::Transcribe { id, audio })
    }

    /// Drops a dictation. An event that is already under way may still arrive.
    pub fn cancel(&self, id: UtteranceId) -> Result<(), TranscribeError> {
        self.send(Command::Cancel(id))
    }

    fn send(&self, command: Command) -> Result<(), TranscribeError> {
        let commands = self.commands.as_ref().ok_or(TranscribeError::Unavailable)?;
        commands.try_send(command).map_err(|_| TranscribeError::Unavailable)
    }
}

impl Drop for Transcriber {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
