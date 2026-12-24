//! The audio worker thread: runs one recording at a time and sleeps in between.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::sync::mpsc as sink;

use crate::input::Input;
use crate::{AudioMessage, Converter, Level, Packet, Packetizer, UtteranceId};

/// The microphone delivers every few milliseconds. This long without anything and it is dead.
const STALL: Duration = Duration::from_millis(1500);
/// How often in a row to try opening the microphone, and how long to wait in between. A device
/// change takes the system a moment to sort out.
const OPEN_ATTEMPTS: u32 = 4;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(250);

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no microphone is connected")]
    NoDevice,
    #[error("microphone: {0}")]
    Device(#[from] cpal::Error),
    #[error("the microphone uses an unsupported sample format ({0})")]
    UnsupportedFormat(String),
    #[error(transparent)]
    Convert(#[from] crate::ConvertError),
    #[error("the microphone stopped responding")]
    Stalled,
    #[error("the microphone only delivers silence; check that it isn't muted or blocked")]
    OnlySilence,
    #[error("the network can't keep up with the audio")]
    Backlog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Requested,
    /// The longest allowed duration was reached.
    LimitReached,
    /// The microphone went away for good. What was recorded until then is kept.
    DeviceLost,
}

#[derive(Debug)]
pub enum RecorderEvent {
    /// The first audio arrived, this long after the recording was asked for.
    Started { id: UtteranceId, startup: Duration },
    /// All audio was handed over.
    Ended { id: UtteranceId, reason: EndReason, recorded: Duration },
    /// The recording is void.
    Failed { id: UtteranceId, error: CaptureError },
}

struct StartRequest {
    id: UtteranceId,
    sink: sink::Sender<AudioMessage>,
    max_duration: Duration,
    /// Keeps recording for a moment after the stop, for the end of the last word.
    tail: Duration,
    requested: Instant,
}

enum Command {
    Start(StartRequest),
    Stop(UtteranceId),
    Abort(UtteranceId),
}

/// Controls the audio worker thread. Dropping it ends the thread.
pub struct Recorder {
    commands: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
    level: Level,
}

impl Recorder {
    /// `on_event` is called on the worker thread.
    pub fn spawn(on_event: impl Fn(RecorderEvent) + Send + 'static) -> std::io::Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let level = Level::default();
        let worker = Worker { commands: receiver, on_event, level: level.clone() };
        let thread = thread::Builder::new().name("audio".into()).spawn(move || worker.run())?;
        Ok(Self { commands: Some(commands), thread: Some(thread), level })
    }

    pub fn start(
        &self,
        id: UtteranceId,
        sink: sink::Sender<AudioMessage>,
        max_duration: Duration,
        tail: Duration,
    ) {
        let requested = Instant::now();
        self.send(Command::Start(StartRequest { id, sink, max_duration, tail, requested }));
    }

    /// Ends the recording and hands over everything up to now.
    pub fn stop(&self, id: UtteranceId) {
        self.send(Command::Stop(id));
    }

    /// Ends the recording and throws it away. No further events come for it.
    pub fn abort(&self, id: UtteranceId) {
        self.send(Command::Abort(id));
    }

    pub fn level(&self) -> Level {
        self.level.clone()
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            // Fails only if the worker panicked, which the panic hook has reported.
            let _ = commands.send(command);
        }
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

struct Worker<F> {
    commands: Receiver<Command>,
    on_event: F,
    level: Level,
}

/// How a recording came to its end inside the worker.
enum Outcome {
    Ended(EndReason, Duration),
    Failed(CaptureError),
    Aborted,
}

impl<F: Fn(RecorderEvent)> Worker<F> {
    fn run(self) {
        while let Ok(command) = self.commands.recv() {
            // Stop and Abort for a recording that already ended by itself.
            let Command::Start(request) = command else { continue };
            let id = request.id;
            let outcome = self.record(request);
            self.level.reset();
            match outcome {
                Outcome::Ended(reason, recorded) => {
                    (self.on_event)(RecorderEvent::Ended { id, reason, recorded });
                }
                Outcome::Failed(error) => (self.on_event)(RecorderEvent::Failed { id, error }),
                Outcome::Aborted => {}
            }
        }
    }

    fn record(&self, request: StartRequest) -> Outcome {
        let StartRequest { id, sink, max_duration, tail, requested } = request;
        let mut take = Take::new(sink);
        let mut open_failures = 0;
        let mut stop_at: Option<Instant> = None;

        // One turn per opened microphone; usually there is only one.
        let end = 'device: loop {
            let opened = Input::open(thread::current())
                .and_then(|input| Ok((Converter::new(input.rate, input.channels)?, input)));
            let (mut converter, mut input) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    open_failures += 1;
                    tracing::warn!(%error, attempt = open_failures, "could not open the microphone");
                    if open_failures == OPEN_ATTEMPTS {
                        break if take.is_empty() { Err(error) } else { Ok(EndReason::DeviceLost) };
                    }
                    match self.commands.recv_timeout(OPEN_RETRY_DELAY) {
                        Ok(Command::Abort(target)) if target == id => return Outcome::Aborted,
                        Ok(Command::Stop(target)) if target == id => {
                            break Ok(EndReason::Requested);
                        }
                        Err(RecvTimeoutError::Disconnected) => return Outcome::Aborted,
                        _ => continue,
                    }
                }
            };
            tracing::debug!(rate = input.rate, channels = input.channels, "microphone open");

            let mut last_audio = Instant::now();
            let end = loop {
                match self.commands.try_recv() {
                    Ok(Command::Stop(target)) if target == id => {
                        stop_at.get_or_insert_with(|| Instant::now() + tail);
                    }
                    Ok(Command::Abort(target)) if target == id => return Outcome::Aborted,
                    Err(TryRecvError::Disconnected) => return Outcome::Aborted,
                    _ => {}
                }

                let was_empty = take.is_empty();
                let mut arrived = false;
                input.drain(|samples| {
                    arrived = true;
                    take.add(&mut converter, samples, &self.level);
                });
                if arrived {
                    last_audio = Instant::now();
                    open_failures = 0;
                    if was_empty {
                        let startup = requested.elapsed();
                        (self.on_event)(RecorderEvent::Started { id, startup });
                    }
                }
                let overruns = input.take_overruns();
                if overruns > 0 {
                    tracing::warn!(%id, overruns, "audio was lost: the ring buffer overran");
                }
                match take.sink_state {
                    SinkState::Open => {}
                    SinkState::Full => return Outcome::Failed(CaptureError::Backlog),
                    // The transcription gave up, and has said so itself.
                    SinkState::Closed => return Outcome::Aborted,
                }

                let now = Instant::now();
                if stop_at.is_some_and(|at| at <= now) {
                    break Some(EndReason::Requested);
                }
                if take.recorded >= max_duration {
                    break Some(EndReason::LimitReached);
                }
                if input.is_broken() || now - last_audio > STALL {
                    tracing::warn!(broken = input.is_broken(), "microphone lost; opening it again");
                    break None;
                }
                let wake_at = (last_audio + STALL).min(stop_at.unwrap_or(last_audio + STALL));
                thread::park_timeout(
                    wake_at.saturating_duration_since(now) + Duration::from_millis(1),
                );
            };

            // Whatever comes next, this microphone's audio is complete now.
            input.pause();
            input.drain(|samples| take.add(&mut converter, samples, &self.level));
            converter.finish(|samples| {
                take.packetizer.push(samples, |p| take.sink_state.send(&take.sink, p))
            });
            match end {
                Some(reason) => {
                    // Before the stream is closed, which can take a while.
                    let result = take.finish(reason);
                    drop(input);
                    return result;
                }
                None if stop_at.is_some() => break 'device Ok(EndReason::Requested),
                None => {
                    open_failures += 1;
                    if open_failures >= OPEN_ATTEMPTS {
                        break 'device if take.is_empty() {
                            Err(CaptureError::Stalled)
                        } else {
                            Ok(EndReason::DeviceLost)
                        };
                    }
                }
            }
        };
        match end {
            Ok(reason) => take.finish(reason),
            Err(error) => Outcome::Failed(error),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SinkState {
    Open,
    Full,
    Closed,
}

impl SinkState {
    fn send(&mut self, sink: &sink::Sender<AudioMessage>, packet: Packet) {
        if *self != Self::Open {
            return;
        }
        *self = match sink.try_send(AudioMessage::Packet(packet)) {
            Ok(()) => Self::Open,
            Err(sink::error::TrySendError::Full(_)) => Self::Full,
            Err(sink::error::TrySendError::Closed(_)) => Self::Closed,
        };
    }
}

/// The recording so far, whichever microphones it came from.
struct Take {
    sink: sink::Sender<AudioMessage>,
    sink_state: SinkState,
    packetizer: Packetizer,
    recorded: Duration,
    /// A live microphone always has some noise. Digital silence means it is muted or blocked.
    heard_anything: bool,
}

impl Take {
    fn new(sink: sink::Sender<AudioMessage>) -> Self {
        Self {
            sink,
            sink_state: SinkState::Open,
            packetizer: Packetizer::default(),
            recorded: Duration::ZERO,
            heard_anything: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.recorded.is_zero()
    }

    fn add(&mut self, converter: &mut Converter, samples: &[f32], level: &Level) {
        self.heard_anything = self.heard_anything || samples.iter().any(|sample| *sample != 0.0);
        level.update(samples);
        #[expect(clippy::cast_precision_loss, reason = "a chunk has a few thousand frames")]
        let frames = (samples.len() / converter.channels()) as f64;
        self.recorded += Duration::from_secs_f64(frames / f64::from(converter.rate()));
        converter.process(samples, |mono| {
            self.packetizer.push(mono, |packet| self.sink_state.send(&self.sink, packet));
        });
    }

    fn finish(mut self, reason: EndReason) -> Outcome {
        if !self.is_empty() && !self.heard_anything {
            return Outcome::Failed(CaptureError::OnlySilence);
        }
        if let Some(packet) = self.packetizer.flush() {
            self.sink_state.send(&self.sink, packet);
        }
        match self.sink_state {
            SinkState::Closed => return Outcome::Aborted,
            SinkState::Full => return Outcome::Failed(CaptureError::Backlog),
            SinkState::Open => {}
        }
        let recorded = self.recorded;
        match self.sink.try_send(AudioMessage::End) {
            Ok(()) => Outcome::Ended(reason, recorded),
            Err(sink::error::TrySendError::Full(_)) => Outcome::Failed(CaptureError::Backlog),
            Err(sink::error::TrySendError::Closed(_)) => Outcome::Aborted,
        }
    }
}
