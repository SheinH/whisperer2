//! Sends a WAV file down the same path as a dictation. Shows whether the service works, and how
//! fast, without a microphone, hotkeys or permissions.

use std::io::{Write, stdout};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc as audio_queue;
use whisperer_audio::{AudioMessage, Converter, Packet, Packetizer, UtteranceId};
use whisperer_core::config::ConfigFile;
use whisperer_core::service;
use whisperer_transcription::{Transcriber, TranscriptEvent};

use crate::{legacy_setting, logging};

const PACKET_INTERVAL: Duration = Duration::from_millis(20);

pub fn run(path: &Path, realtime: bool) -> Result<()> {
    logging::to_terminal();
    let packets = read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let seconds = packets.len() as f64 * PACKET_INTERVAL.as_secs_f64();

    let mut config_file = ConfigFile::at(ConfigFile::default_path()?);
    let config = config_file.load_if_changed().context("no settings")??;
    let api_key = service::load_api_key(legacy_setting);
    let service = service::service_config(&config.service, api_key.as_deref(), legacy_setting);

    let started = Instant::now();
    let (sender, events) = mpsc::channel();
    let transcriber = Transcriber::spawn(move |_, event| {
        let _ = sender.send((started.elapsed(), event));
    })?;
    transcriber.configure(service)?;
    let (sink, audio) = audio_queue::channel(packets.len() + 1);
    transcriber.transcribe(UtteranceId(1), audio)?;
    thread::spawn(move || {
        for (index, packet) in packets.into_iter().enumerate() {
            if realtime {
                let due = PACKET_INTERVAL * u32::try_from(index).unwrap_or(u32::MAX);
                thread::sleep(due.saturating_sub(started.elapsed()));
            }
            // Closed if the transcription failed, which is reported below.
            let _ = sink.try_send(AudioMessage::Packet(packet));
        }
        let _ = sink.try_send(AudioMessage::End);
    });

    let mut first_text = None;
    for (at, event) in events {
        match event {
            TranscriptEvent::Delta(text) => {
                first_text.get_or_insert(at);
                print!("{text}");
                stdout().flush()?;
            }
            TranscriptEvent::Intermediate(text) => {
                first_text.get_or_insert(at);
                tracing::debug!(text, "provisional");
            }
            TranscriptEvent::Restarted => println!("\n(connection lost; starting over)"),
            TranscriptEvent::Completed { transcript, timings } => {
                println!("\n\nFinal: {transcript}");
                println!(
                    "\n{seconds:.1} s of audio. First text after {:.0?}, final text {:.0?} after the end.",
                    first_text.unwrap_or(at),
                    timings.finalize
                );
                return Ok(());
            }
            TranscriptEvent::Failed(error) => bail!(error),
        }
    }
    bail!("the network thread ended unexpectedly")
}

fn read(path: &Path) -> Result<Vec<Packet>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / 2f32.powi(i32::from(spec.bits_per_sample) - 1);
            reader
                .samples::<i32>()
                .map(|sample| sample.map(|sample| sample as f32 * scale))
                .collect::<Result<_, _>>()?
        }
    };
    let mut converter = Converter::new(spec.sample_rate, usize::from(spec.channels))?;
    let mut packetizer = Packetizer::default();
    let mut packets = Vec::new();
    converter.process(&samples, |mono| packetizer.push(mono, |packet| packets.push(packet)));
    converter.finish(|mono| packetizer.push(mono, |packet| packets.push(packet)));
    packets.extend(packetizer.flush());
    Ok(packets)
}
