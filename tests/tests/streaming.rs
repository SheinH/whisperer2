//! Runs the real network thread against a scripted server on this machine.

use std::net::SocketAddr;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use whisperer_audio::{AudioMessage, Packet, UtteranceId};
use whisperer_transcription::{ServiceConfig, TranscribeError, Transcriber, TranscriptEvent};

/// What the mock does with one connection.
#[derive(Clone, Copy)]
enum Behavior {
    /// Transcribes each commit as "<n> bytes", with a delta per append.
    Work,
    /// Hangs up after receiving this many audio messages.
    DropAfter(usize),
    /// Answers the handshake with this HTTP status.
    Refuse(u16),
    /// Accepts audio and never answers.
    Ignore,
    /// Reports an error at the first audio.
    ServiceError,
    /// Works once, then hangs up when the next dictation begins.
    WorkOnce,
}

struct Server {
    address: SocketAddr,
    connections: std_mpsc::Receiver<()>,
    _runtime: Runtime,
}

impl Server {
    /// The last behavior is used for all further connections.
    fn start(behaviors: Vec<Behavior>) -> Self {
        let runtime = Runtime::new().unwrap();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
        let address = listener.local_addr().unwrap();
        let (connected, connections) = std_mpsc::channel();
        runtime.spawn(async move {
            let mut index = 0;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let _ = connected.send(());
                tokio::spawn(serve(stream, behaviors[index]));
                index = (index + 1).min(behaviors.len() - 1);
            }
        });
        Self { address, connections, _runtime: runtime }
    }

    fn connections(&self) -> usize {
        self.connections.try_iter().count()
    }
}

async fn serve(mut stream: TcpStream, behavior: Behavior) {
    if let Behavior::Refuse(status) = behavior {
        let _ = stream.read(&mut [0; 4096]).await;
        let response = format!("HTTP/1.1 {status} No\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.write_all(response.as_bytes()).await;
        return;
    }
    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
    send(&mut socket, json!({"type": "session.created", "session": {"id": "s"}})).await;
    let (mut bytes, mut appends, mut commits, mut configured) = (0, 0, 0, false);
    while let Some(Ok(message)) = socket.next().await {
        let Message::Text(text) = message else { continue };
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        match event["type"].as_str().unwrap() {
            "session.update" => {
                assert_eq!(event["session"]["audio"]["input"]["transcription"]["model"], "mock");
                configured = true;
                send(&mut socket, json!({"type": "session.updated"})).await;
            }
            "input_audio_buffer.append" => {
                assert!(configured, "audio before the session was configured");
                bytes += BASE64.decode(event["audio"].as_str().unwrap()).unwrap().len();
                appends += 1;
                match behavior {
                    Behavior::DropAfter(limit) if appends >= limit => return,
                    Behavior::WorkOnce if commits > 0 => return,
                    Behavior::ServiceError => {
                        let error = json!({"type": "error", "error": {"message": "boom"}});
                        send(&mut socket, error).await;
                    }
                    Behavior::Ignore => {}
                    _ => {
                        let kind = "conversation.item.input_audio_transcription.delta";
                        send(&mut socket, json!({"type": kind, "delta": "."})).await;
                    }
                }
            }
            "input_audio_buffer.commit" => {
                commits += 1;
                if !matches!(behavior, Behavior::Ignore) {
                    send(&mut socket, json!({"type": "input_audio_buffer.committed"})).await;
                    let kind = "conversation.item.input_audio_transcription.completed";
                    let transcript = format!("{bytes} bytes");
                    send(&mut socket, json!({"type": kind, "transcript": transcript})).await;
                }
                bytes = 0;
            }
            other => panic!("unexpected message {other}"),
        }
    }
}

async fn send(socket: &mut WebSocketStream<TcpStream>, event: Value) {
    let _ = socket.send(Message::text(event.to_string())).await;
}

struct Client {
    transcriber: Transcriber,
    events: std_mpsc::Receiver<(UtteranceId, TranscriptEvent)>,
}

impl Client {
    fn new(server: &Server, final_timeout: Duration) -> Self {
        let (sender, events) = std_mpsc::channel();
        let transcriber = Transcriber::spawn(move |id, event| {
            let _ = sender.send((id, event));
        })
        .unwrap();
        let config = ServiceConfig {
            endpoint: format!("http://{}", server.address).parse().unwrap(),
            api_key: "test".into(),
            deployment: "mock".into(),
            language: None,
            final_timeout,
        };
        transcriber.configure(Ok(config)).unwrap();
        Self { transcriber, events }
    }

    /// Sends `packets` packets of 640 bytes, `pace` apart.
    fn dictate(&self, id: u64, packets: usize, pace: Duration) {
        let (sink, audio) = mpsc::channel(1000);
        self.transcriber.transcribe(UtteranceId(id), audio).unwrap();
        for _ in 0..packets {
            // A closed queue means the dictation has failed; its event says why.
            let _ = sink.try_send(AudioMessage::Packet(Packet::from_samples(&[7; 320])));
            std::thread::sleep(pace);
        }
        let _ = sink.try_send(AudioMessage::End);
    }

    /// The events of one dictation, up to and including the last.
    fn finish(&self, id: u64) -> Vec<TranscriptEvent> {
        let mut seen = Vec::new();
        loop {
            let (event_id, event) =
                self.events.recv_timeout(Duration::from_secs(20)).expect("every dictation ends");
            assert_eq!(event_id, UtteranceId(id));
            let last =
                matches!(event, TranscriptEvent::Completed { .. } | TranscriptEvent::Failed(_));
            seen.push(event);
            if last {
                return seen;
            }
        }
    }
}

fn transcript(events: &[TranscriptEvent]) -> &str {
    match events.last().unwrap() {
        TranscriptEvent::Completed { transcript, .. } => transcript,
        other => panic!("{other:?}"),
    }
}

fn error(events: &[TranscriptEvent]) -> &TranscribeError {
    match events.last().unwrap() {
        TranscriptEvent::Failed(error) => error,
        other => panic!("{other:?}"),
    }
}

const FAST: Duration = Duration::from_millis(1);
const TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn every_byte_arrives_and_the_connection_is_reused() {
    let server = Server::start(vec![Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    for id in 1..=3 {
        client.dictate(id, 50, FAST);
        assert_eq!(transcript(&client.finish(id)), "32000 bytes");
    }
    assert_eq!(server.connections(), 1);
}

#[test]
fn overlapping_dictations_are_done_in_order() {
    let server = Server::start(vec![Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 20, Duration::ZERO);
    client.dictate(2, 10, Duration::ZERO);
    assert_eq!(transcript(&client.finish(1)), "12800 bytes");
    assert_eq!(transcript(&client.finish(2)), "6400 bytes");
}

#[test]
fn a_lost_connection_is_replaced_and_no_audio_is_missing() {
    let server =
        Server::start(vec![Behavior::DropAfter(5), Behavior::DropAfter(3), Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 100, Duration::from_millis(5));
    let events = client.finish(1);
    assert_eq!(transcript(&events), "64000 bytes");
    assert!(events.contains(&TranscriptEvent::Restarted));
    assert_eq!(server.connections(), 3);
}

#[test]
fn a_leftover_connection_that_died_costs_nothing() {
    let server = Server::start(vec![Behavior::WorkOnce, Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 10, FAST);
    client.finish(1);
    client.dictate(2, 10, FAST);
    assert_eq!(transcript(&client.finish(2)), "6400 bytes");
}

#[test]
fn a_server_that_is_down_for_a_moment_is_retried() {
    let server = Server::start(vec![Behavior::Refuse(503), Behavior::Refuse(503), Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 10, FAST);
    assert_eq!(transcript(&client.finish(1)), "6400 bytes");
}

#[test]
fn a_wrong_key_fails_at_once() {
    let server = Server::start(vec![Behavior::Refuse(401)]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 10, FAST);
    assert_eq!(error(&client.finish(1)), &TranscribeError::Unauthorized(401));
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_service_error_is_passed_on() {
    let server = Server::start(vec![Behavior::ServiceError]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 10, FAST);
    assert_eq!(error(&client.finish(1)), &TranscribeError::Service("boom".into()));
}

#[test]
fn a_missing_final_transcript_times_out() {
    let server = Server::start(vec![Behavior::Ignore]);
    let client = Client::new(&server, Duration::from_millis(300));
    client.dictate(1, 10, FAST);
    let started = Instant::now();
    assert!(matches!(error(&client.finish(1)), TranscribeError::Timeout(_)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn nothing_recorded_means_nothing_to_wait_for() {
    let server = Server::start(vec![Behavior::Ignore]);
    let client = Client::new(&server, TIMEOUT);
    client.dictate(1, 0, FAST);
    assert_eq!(transcript(&client.finish(1)), "");
}

#[test]
fn a_cancelled_dictation_is_never_heard_of_again() {
    let server = Server::start(vec![Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    let (sink, audio) = mpsc::channel(10);
    client.transcriber.transcribe(UtteranceId(1), audio).unwrap();
    client.transcriber.cancel(UtteranceId(1)).unwrap();
    let _ = sink.try_send(AudioMessage::Packet(Packet::from_samples(&[7; 320])));
    client.dictate(2, 10, FAST);
    assert_eq!(transcript(&client.finish(2)), "6400 bytes");
}

#[test]
fn without_settings_a_dictation_says_so() {
    let server = Server::start(vec![Behavior::Work]);
    let client = Client::new(&server, TIMEOUT);
    client.transcriber.configure(Err("add the API key".into())).unwrap();
    client.dictate(1, 1, FAST);
    let expected = TranscribeError::NotConfigured("add the API key".into());
    assert_eq!(error(&client.finish(1)), &expected);
}
