//! The network thread's event loop.

use std::collections::VecDeque;
use std::future::{Future, pending};
use std::pin::{Pin, pin};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at, sleep_until};
use whisperer_audio::{AudioMessage, UtteranceId};

use crate::connection::{AttemptError, Connection, Incoming};
use crate::protocol::{self, ServerEvent};
use crate::{Command, ServiceConfig, Timings, TranscribeError, TranscriptEvent};

/// How long a connection is kept for a follow-up dictation. An idle socket costs nothing but can
/// die unnoticed, so not much longer.
const IDLE_CLOSE: Duration = Duration::from_secs(30);
/// The service ends a session after an hour.
const MAX_SESSION: Duration = Duration::from_secs(50 * 60);
/// While dictating, an unanswered ping means that the connection is dead.
const PING_INTERVAL: Duration = Duration::from_secs(2);
/// Without a working connection for this long, a dictation fails even if the user is still
/// talking, so that they don't talk to nobody.
const MAX_OUTAGE: Duration = Duration::from_secs(10);
/// How many times a working connection may be lost during one dictation.
const MAX_LOSSES: u32 = 3;
const RETRY_DELAYS: [Duration; 3] =
    [Duration::from_millis(100), Duration::from_millis(400), Duration::from_secs(1)];
/// Audio per message when catching up: 0.5 s.
const CATCH_UP_BYTES: usize = 16_000;

struct Job {
    id: UtteranceId,
    audio: mpsc::Receiver<AudioMessage>,
}

/// Keeps the connection between dictations, together with the settings it was made with.
struct Idle {
    connection: Box<Connection>,
    config: ServiceConfig,
    since: Instant,
}

pub async fn run(
    mut commands: mpsc::Receiver<Command>,
    on_event: impl Fn(UtteranceId, TranscriptEvent),
) {
    let mut config: Result<ServiceConfig, String> = Err("not configured yet".into());
    let mut queue = VecDeque::new();
    let mut idle: Option<Idle> = None;

    loop {
        let Some(job) = queue.pop_front() else {
            tokio::select! {
                command = commands.recv() => match command {
                    None => return,
                    Some(Command::Configure(new)) => config = *new,
                    Some(Command::Transcribe { id, audio }) => queue.push_back(Job { id, audio }),
                    Some(Command::Cancel(_)) => {}
                },
                () = expire(&mut idle) => idle = None,
            }
            continue;
        };

        let id = job.id;
        let service = match &config {
            Ok(service) => service.clone(),
            Err(problem) => {
                on_event(
                    id,
                    TranscriptEvent::Failed(TranscribeError::NotConfigured(problem.clone())),
                );
                continue;
            }
        };
        let reusable = idle
            .take()
            .filter(|idle| idle.config == service && idle.connection.opened.elapsed() < MAX_SESSION)
            .map(|idle| idle.connection);

        let mut dictation = Dictation::new(job, service.clone(), reusable);
        let end = {
            // Kept alive until it ends: dropping it halfway through a send could lose audio.
            let mut running = pin!(dictation.run(|event| on_event(id, event)));
            loop {
                tokio::select! {
                command = commands.recv() => match command {
                    None => return,
                    Some(Command::Configure(new)) => config = *new,
                    Some(Command::Transcribe { id, audio }) => queue.push_back(Job { id, audio }),
                    Some(Command::Cancel(target)) if target == id => break End::Abandoned,
                    Some(Command::Cancel(target)) => queue.retain(|job| job.id != target),
                },
                end = &mut running => break end,
                }
            }
        };
        match end {
            End::Completed { transcript, timings } => {
                idle = dictation.into_connection().map(|connection| Idle {
                    connection,
                    config: service,
                    since: Instant::now(),
                });
                on_event(id, TranscriptEvent::Completed { transcript, timings });
            }
            // The connection goes with it, so that nothing of this dictation arrives late.
            End::Failed(error) => on_event(id, TranscriptEvent::Failed(error)),
            End::Abandoned => tracing::debug!(%id, "dictation abandoned"),
        }
    }
}

/// Completes when the idle connection should be dropped. Reading from it notices when the
/// service closes it, and answers pings.
async fn expire(idle: &mut Option<Idle>) {
    let Some(idle) = idle else { return pending().await };
    let deadline = idle.since + IDLE_CLOSE;
    loop {
        tokio::select! {
            () = sleep_until(deadline) => return,
            received = idle.connection.receive() => match received {
                Ok(Incoming::Event(ServerEvent::Error(_))) | Err(_) => return,
                Ok(_) => {}
            },
        }
    }
}

enum End {
    Completed {
        transcript: String,
        timings: Timings,
    },
    Failed(TranscribeError),
    /// Cancelled, or the recorder went away without finishing.
    Abandoned,
}

type Connecting = Pin<Box<dyn Future<Output = Result<Connection, AttemptError>> + Send>>;

enum Link {
    Waiting { until: Instant },
    Connecting(Connecting),
    Up(Box<Connection>),
}

/// One dictation from its first packet to the final transcript. Keeps all of its audio, so that
/// it can be sent again if the connection breaks.
struct Dictation {
    id: UtteranceId,
    audio: mpsc::Receiver<AudioMessage>,
    config: ServiceConfig,
    link: Link,
    recorded: Vec<u8>,
    /// How much of `recorded` went to the current connection.
    sent: usize,
    committed: bool,
    /// Set once the audio is complete.
    ended: Option<Instant>,
    /// Text arrived from the current connection.
    has_text: bool,
    losses: u32,
    failed_attempts: usize,
    down_since: Instant,
    pings: Interval,
}

impl Dictation {
    fn new(job: Job, config: ServiceConfig, reusable: Option<Box<Connection>>) -> Self {
        let link = match reusable {
            Some(mut connection) => {
                connection.reused = true;
                Link::Up(connection)
            }
            None => Link::Connecting(Box::pin(Connection::open(config.clone()))),
        };
        let mut pings = interval_at(Instant::now(), PING_INTERVAL);
        pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            id: job.id,
            audio: job.audio,
            config,
            link,
            recorded: Vec::new(),
            sent: 0,
            committed: false,
            ended: None,
            has_text: false,
            losses: 0,
            failed_attempts: 0,
            down_since: Instant::now(),
            pings,
        }
    }

    fn into_connection(self) -> Option<Box<Connection>> {
        match self.link {
            Link::Up(connection) => Some(connection),
            _ => None,
        }
    }

    async fn run(&mut self, emit: impl Fn(TranscriptEvent)) -> End {
        loop {
            if self.ended.is_some() && self.recorded.is_empty() {
                // Nothing was recorded, so there is nothing to ask.
                return End::Completed { transcript: String::new(), timings: Timings::default() };
            }
            if let Err(lost) = self.send_pending().await
                && let Some(end) = self.connection_failed(lost, &emit)
            {
                return end;
            }
            let give_up = match self.ended {
                Some(ended) => ended + self.config.final_timeout,
                None => self.down_since + MAX_OUTAGE,
            };
            let up = matches!(self.link, Link::Up(_));

            tokio::select! {
                message = self.audio.recv(), if self.ended.is_none() => match message {
                    Some(AudioMessage::Packet(packet)) => {
                        self.recorded.extend_from_slice(packet.as_bytes());
                    }
                    Some(AudioMessage::End) => self.ended = Some(Instant::now()),
                    None => return End::Abandoned,
                },
                () = sleep_until(give_up), if self.ended.is_some() || !up => {
                    return End::Failed(TranscribeError::Timeout(match self.ended {
                        Some(_) => self.config.final_timeout,
                        None => MAX_OUTAGE,
                    }));
                }
                _ = self.pings.tick(), if up => {
                    if let Link::Up(connection) = &mut self.link
                        && let Err(lost) = connection.ping().await
                        && let Some(end) = self.connection_failed(lost, &emit)
                    {
                        return end;
                    }
                }
                progress = self.link.progress() => match progress {
                    Ok(Progress::Retry) => {
                        self.link = Link::Connecting(Box::pin(Connection::open(self.config.clone())));
                    }
                    Ok(Progress::Connected(connection)) => {
                        tracing::debug!(id = %self.id, "connected");
                        self.link = Link::Up(connection);
                        self.failed_attempts = 0;
                        self.pings.reset();
                    }
                    Ok(Progress::Received(event)) => {
                        if let Some(end) = self.received(event, &emit) {
                            return end;
                        }
                    }
                    Err(lost) => {
                        if let Some(end) = self.connection_failed(lost, &emit) {
                            return end;
                        }
                    }
                },
            }
        }
    }

    /// Sends the audio that hasn't been sent yet, and the commit once all of it has.
    async fn send_pending(&mut self) -> Result<(), AttemptError> {
        let Link::Up(connection) = &mut self.link else { return Ok(()) };
        while self.sent < self.recorded.len() {
            let end = self.recorded.len().min(self.sent + CATCH_UP_BYTES);
            let message = protocol::append(&self.recorded[self.sent..end]);
            connection.send(message).await?;
            self.sent = end;
        }
        if self.ended.is_some() && !self.committed {
            self.committed = true;
            connection.send(protocol::COMMIT.into()).await?;
        }
        Ok(())
    }

    fn received(&mut self, event: ServerEvent, emit: &impl Fn(TranscriptEvent)) -> Option<End> {
        match event {
            ServerEvent::Delta(text) => {
                self.has_text = true;
                emit(TranscriptEvent::Delta(text));
            }
            ServerEvent::Intermediate(text) => emit(TranscriptEvent::Intermediate(text)),
            ServerEvent::Completed(transcript) if self.committed => {
                let reused_connection = match &self.link {
                    Link::Up(connection) => connection.reused,
                    _ => false,
                };
                let finalize = self.ended.map_or(Duration::ZERO, |ended| ended.elapsed());
                let timings = Timings { reused_connection, finalize };
                return Some(End::Completed { transcript, timings });
            }
            ServerEvent::Error(message) => {
                // A session left over from before may simply have expired.
                let stale = matches!(&self.link, Link::Up(c) if c.reused) && !self.has_text;
                let error = TranscribeError::Service(message);
                return self.connection_failed(AttemptError { error, retry: stale }, emit);
            }
            ServerEvent::Other(kind) => tracing::debug!(kind, "ignoring an unknown event"),
            _ => {}
        }
        None
    }

    /// Arranges another attempt, or gives up.
    fn connection_failed(
        &mut self,
        failure: AttemptError,
        emit: &impl Fn(TranscriptEvent),
    ) -> Option<End> {
        let AttemptError { error, retry } = failure;
        let was_up = matches!(self.link, Link::Up(_));
        if was_up {
            self.losses += 1;
            self.down_since = Instant::now();
        }
        if !retry || self.losses > MAX_LOSSES || self.down_since.elapsed() > MAX_OUTAGE {
            return Some(End::Failed(error));
        }
        tracing::warn!(id = %self.id, %error, "trying to connect again");
        let delay = match self.failed_attempts {
            // Losing a connection says nothing about the next one.
            0 if was_up => Duration::ZERO,
            attempts => RETRY_DELAYS[attempts.min(RETRY_DELAYS.len() - 1)],
        };
        self.failed_attempts += 1;
        self.link = Link::Waiting { until: Instant::now() + delay };
        self.sent = 0;
        self.committed = false;
        self.has_text = false;
        if was_up {
            emit(TranscriptEvent::Restarted);
        }
        None
    }
}

enum Progress {
    Retry,
    Connected(Box<Connection>),
    Received(ServerEvent),
}

impl Link {
    /// The next thing to happen to the connection. Cancel safe.
    async fn progress(&mut self) -> Result<Progress, AttemptError> {
        match self {
            Link::Waiting { until } => {
                sleep_until(*until).await;
                Ok(Progress::Retry)
            }
            Link::Connecting(connecting) => {
                connecting.await.map(|connection| Progress::Connected(Box::new(connection)))
            }
            Link::Up(connection) => loop {
                if let Incoming::Event(event) = connection.receive().await? {
                    return Ok(Progress::Received(event));
                }
            },
        }
    }
}
