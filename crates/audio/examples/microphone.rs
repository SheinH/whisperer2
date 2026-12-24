//! Records from the default microphone for a moment, several times, and reports how fast it opens
//! and whether all audio arrives. The audio is counted and thrown away.
//! `cargo run --release -p whisperer-audio --example microphone`

use std::sync::mpsc::channel;
use std::thread::sleep;
use std::time::Duration;

use whisperer_audio::{AudioMessage, Recorder, RecorderEvent, UtteranceId};

fn main() {
    let (sender, events) = channel();
    let recorder = Recorder::spawn(move |event| {
        let _ = sender.send(event);
    })
    .expect("a thread can be started");
    for round in 1..=5 {
        let id = UtteranceId(round);
        let (sink, mut audio) = tokio::sync::mpsc::channel(500);
        recorder.start(id, sink, Duration::from_secs(5), Duration::from_millis(40));
        match events.recv() {
            Ok(RecorderEvent::Started { startup, .. }) => {
                println!("first audio after {startup:.0?}")
            }
            other => {
                println!("{other:?}");
                continue;
            }
        }
        sleep(Duration::from_millis(700));
        recorder.stop(id);
        println!("  {:?}", events.recv());
        let (mut bytes, mut complete) = (0, false);
        while let Ok(message) = audio.try_recv() {
            match message {
                AudioMessage::Packet(packet) => bytes += packet.as_bytes().len(),
                AudioMessage::End => complete = true,
            }
        }
        println!("  {} ms arrived, complete: {complete}", bytes / 32);
        sleep(Duration::from_millis(300));
    }
}
