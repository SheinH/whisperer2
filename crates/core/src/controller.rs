//! Carries out what the engine decides. Lives on the main thread and never blocks it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

use tokio::sync::mpsc as audio_queue;
use whisperer_audio::{Recorder, RecorderEvent, UtteranceId};
use whisperer_platform::{
    Desktop, EventSender, Host, HostEvent, HotkeyEvent, LevelSource, MenuCommand, MicrophoneAccess,
    SettingsForm, Shell, Sound, View,
};
use whisperer_transcription::{AUDIO_QUEUE_PACKETS, Transcriber, TranscriptEvent};

use crate::config::{Config, ConfigFile};
use crate::engine::{Effect, Engine, Event};
use crate::inserter::{Inserter, InsertionReport};
use crate::latency::Latency;
use crate::service::{self, LegacySettings};

/// From the worker threads to the main thread.
enum Message {
    Recorder(RecorderEvent),
    Transcript { id: UtteranceId, event: TranscriptEvent, received: Instant },
    Inserted(InsertionReport),
    ApiKey(Option<String>),
    ApiKeySaved(Result<(), String>),
}

/// What the controller needs besides the shell and the desktop.
pub struct Setup {
    pub config_file: ConfigFile,
    pub log_file: PathBuf,
    pub legacy: LegacySettings,
}

#[derive(Default)]
struct Latencies {
    microphone: Latency,
    transcript: Latency,
    insertion: Latency,
}

pub struct Controller {
    engine: Engine,
    recorder: Recorder,
    transcriber: Transcriber,
    inserter: Inserter,
    messages: Receiver<Message>,
    outbox: Outbox,
    setup: Setup,
    config: Config,
    config_error: Option<String>,
    api_key: Option<String>,
    hotkeys_available: bool,
    view: Option<View>,
    latencies: Latencies,
    /// When the final transcript of a dictation arrived, until it is inserted.
    completed: Option<(UtteranceId, Instant)>,
}

/// Sends messages to the controller and wakes it up.
#[derive(Clone)]
struct Outbox {
    messages: Sender<Message>,
    events: EventSender,
}

impl Outbox {
    fn send(&self, message: Message) {
        // Fails only while the app is quitting.
        if self.messages.send(message).is_ok() {
            self.events.wake();
        }
    }
}

impl Controller {
    pub fn new<D: Desktop + 'static>(
        events: EventSender,
        desktop: D,
        setup: Setup,
    ) -> std::io::Result<Self> {
        let (sender, messages) = mpsc::channel();
        let outbox = Outbox { messages: sender, events };
        let recorder = {
            let outbox = outbox.clone();
            Recorder::spawn(move |event| outbox.send(Message::Recorder(event)))?
        };
        let transcriber = {
            let outbox = outbox.clone();
            Transcriber::spawn(move |id, event| {
                outbox.send(Message::Transcript { id, event, received: Instant::now() });
            })?
        };
        let inserter = {
            let outbox = outbox.clone();
            Inserter::spawn(desktop, move |report| outbox.send(Message::Inserted(report)))?
        };
        Ok(Self {
            engine: Engine::default(),
            recorder,
            transcriber,
            inserter,
            messages,
            outbox,
            setup,
            config: Config::default(),
            config_error: None,
            api_key: None,
            hotkeys_available: true,
            view: None,
            latencies: Latencies::default(),
            completed: None,
        })
    }

    pub fn level(&self) -> LevelSource {
        let level = self.recorder.level();
        Arc::new(move || level.get())
    }

    fn launched(&mut self, shell: &mut dyn Shell) {
        // Applied even if the file is broken, so that there are hotkeys at all.
        self.apply_config(shell);
        self.reload_config(shell);
        // The credential store may ask the user for permission, so it can take any time.
        let (outbox, legacy) = (self.outbox.clone(), self.setup.legacy);
        thread::spawn(move || outbox.send(Message::ApiKey(service::load_api_key(legacy))));
    }

    fn reload_config(&mut self, shell: &mut dyn Shell) {
        match self.setup.config_file.load_if_changed() {
            None => {}
            Some(Ok(config)) => {
                tracing::info!("settings loaded");
                self.config = config;
                self.config_error = None;
                self.apply_config(shell);
            }
            Some(Err(error)) => {
                tracing::error!(%error, "keeping the previous settings");
                self.config_error = Some(error.to_string());
            }
        }
    }

    fn apply_config(&mut self, shell: &mut dyn Shell) {
        shell.set_bindings(self.config.hotkeys.bindings());
        self.inserter.configure(self.config.insertion.clone());
        self.apply_service();
    }

    fn apply_service(&mut self) {
        let service = service::service_config(
            &self.config.service,
            self.api_key.as_deref(),
            self.setup.legacy,
        );
        if let Err(error) = self.transcriber.configure(service) {
            tracing::error!(%error, "could not apply the service settings");
        }
    }

    fn hotkey(&mut self, event: HotkeyEvent, shell: &mut dyn Shell) {
        if self.engine.would_start(event) {
            self.reload_config(shell);
            // A blocked microphone delivers silence, which is hard to tell from a quiet room.
            if shell.microphone_access() == MicrophoneAccess::Denied {
                let error = "microphone access is off; turn it on in the system's privacy settings";
                let effects = self.engine.refuse(error.into());
                self.run(effects, shell);
                return;
            }
        }
        self.advance(Event::Hotkey(event), shell);
    }

    fn advance(&mut self, event: Event, shell: &mut dyn Shell) {
        let effects = self.engine.handle(event);
        self.run(effects, shell);
    }

    fn run(&mut self, effects: Vec<Effect>, shell: &mut dyn Shell) {
        for effect in effects {
            match effect {
                Effect::Start(id) => {
                    // Both at once: connecting takes about as long as opening the microphone.
                    let (sink, audio) = audio_queue::channel(AUDIO_QUEUE_PACKETS);
                    let recording = &self.config.recording;
                    self.recorder.start(id, sink, recording.max_duration(), recording.tail());
                    if let Err(error) = self.transcriber.transcribe(id, audio) {
                        self.outbox.send(Message::Transcript {
                            id,
                            event: TranscriptEvent::Failed(error),
                            received: Instant::now(),
                        });
                    }
                }
                Effect::StopCapture(id) => self.recorder.stop(id),
                Effect::Abandon(id) => {
                    self.recorder.abort(id);
                    // If this fails, the recorder closing the audio queue has the same effect.
                    let _ = self.transcriber.cancel(id);
                }
                Effect::Insert(command) => self.inserter.send_command(command),
                Effect::SetDictating(dictating) => shell.set_dictating(dictating),
                Effect::Play(sound) => {
                    if self.config.sounds.cues || sound == Sound::Failed {
                        shell.play(sound);
                    }
                }
            }
        }
    }

    fn receive(&mut self, message: Message, shell: &mut dyn Shell) {
        match message {
            Message::Recorder(RecorderEvent::Started { id, startup }) => {
                self.latencies.microphone.record(startup);
                tracing::info!(%id, ?startup, all = %self.latencies.microphone, "recording");
                self.advance(Event::CaptureStarted(id), shell);
            }
            Message::Recorder(RecorderEvent::Ended { id, reason, recorded }) => {
                tracing::info!(%id, ?reason, ?recorded, "recording ended");
                self.advance(Event::CaptureEnded(id), shell);
            }
            Message::Recorder(RecorderEvent::Failed { id, error }) => {
                tracing::error!(%id, %error, "recording failed");
                self.advance(Event::CaptureFailed(id, error.to_string()), shell);
            }
            Message::Transcript { id, event, received } => {
                match &event {
                    // The transcript itself is private and never logged.
                    TranscriptEvent::Completed { transcript, timings } => {
                        self.completed = Some((id, received));
                        self.latencies.transcript.record(timings.finalize);
                        tracing::info!(
                            %id,
                            characters = transcript.chars().count(),
                            finalize = ?timings.finalize,
                            reused_connection = timings.reused_connection,
                            all = %self.latencies.transcript,
                            "transcribed"
                        );
                    }
                    TranscriptEvent::Failed(error) => {
                        tracing::error!(%id, %error, "transcription failed");
                    }
                    _ => {}
                }
                self.advance(Event::Transcript(id, event), shell);
            }
            Message::Inserted(InsertionReport { id, outcome, dispatched }) => {
                if let Some((completed_id, received)) = self.completed.take()
                    && completed_id == id
                {
                    let latency = dispatched.saturating_duration_since(received);
                    self.latencies.insertion.record(latency);
                    let all = &self.latencies.insertion;
                    tracing::info!(%id, ?outcome, ?latency, %all, "inserted");
                }
                self.advance(Event::Inserted(id, outcome), shell);
            }
            Message::ApiKey(key) => {
                self.api_key = key;
                self.apply_service();
            }
            Message::ApiKeySaved(result) => self.engine.set_error(result.err()),
        }
    }

    fn menu(&mut self, command: MenuCommand, shell: &mut dyn Shell) {
        match command {
            MenuCommand::Opening => self.reload_config(shell),
            MenuCommand::CopyLastTranscript => shell.copy_text(self.engine.last_transcript()),
            MenuCommand::OpenSettings => {
                self.reload_config(shell);
                let service = service::resolve(&self.config.service, self.setup.legacy);
                shell.show_settings(SettingsForm {
                    endpoint: service.endpoint,
                    deployment: service.deployment,
                    language: service.language,
                    api_key: None,
                    has_api_key: self.api_key.is_some(),
                    method: self.config.insertion.method,
                    show_transcript: self.config.overlay.transcript,
                    sound_cues: self.config.sounds.cues,
                });
            }
            MenuCommand::OpenConfigFile => shell.open_file(self.setup.config_file.path()),
            MenuCommand::OpenLog => shell.open_file(&self.setup.log_file),
            MenuCommand::ApiKeyFromClipboard => match shell.take_clipboard_text() {
                Some(key) if !key.trim().is_empty() => self.save_api_key(&key),
                _ => self.engine.set_error(Some("copy the API key to the clipboard first".into())),
            },
            MenuCommand::GrantAccessibility => shell.request_accessibility(),
            MenuCommand::Quit => shell.quit(),
        }
    }

    fn save_settings(&mut self, form: &SettingsForm, shell: &mut dyn Shell) {
        if let Err(error) = self.setup.config_file.save_form(form) {
            tracing::error!(%error, "could not save the settings");
            self.config_error = Some(error.to_string());
            return;
        }
        self.reload_config(shell);
        if let Some(key) = form.api_key.as_deref().filter(|key| !key.trim().is_empty()) {
            self.save_api_key(key);
        }
    }

    fn save_api_key(&mut self, key: &str) {
        let key = key.trim().to_owned();
        self.api_key = Some(key.clone());
        self.apply_service();
        let outbox = self.outbox.clone();
        thread::spawn(move || outbox.send(Message::ApiKeySaved(service::store_api_key(&key))));
    }

    fn render(&mut self, shell: &mut dyn Shell) {
        let (finalized, provisional) = self.engine.text();
        let error = self.config_error.as_deref().or(self.engine.last_error());
        let view = View {
            phase: self.engine.phase(),
            finalized: finalized.to_owned(),
            provisional: provisional.to_owned(),
            last_error: error.map(str::to_owned),
            has_last_transcript: !self.engine.last_transcript().is_empty(),
            needs_accessibility: !self.hotkeys_available,
            overlay: self.config.overlay.enabled,
            overlay_transcript: self.config.overlay.transcript,
        };
        if self.view.as_ref() != Some(&view) {
            shell.render(&view);
            self.view = Some(view);
        }
    }
}

impl Host for Controller {
    fn handle(&mut self, event: HostEvent, shell: &mut dyn Shell) {
        match event {
            HostEvent::Launched => self.launched(shell),
            HostEvent::Hotkey(event) => self.hotkey(event, shell),
            HostEvent::Menu(command) => self.menu(command, shell),
            HostEvent::SettingsSaved(form) => self.save_settings(&form, shell),
            HostEvent::HotkeysAvailable(available) => {
                tracing::info!(available, "hotkeys");
                self.hotkeys_available = available;
            }
            HostEvent::Wake => {
                while let Ok(message) = self.messages.try_recv() {
                    self.receive(message, shell);
                }
            }
        }
        self.render(shell);
    }
}
