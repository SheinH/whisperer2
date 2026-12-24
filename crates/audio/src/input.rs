//! The microphone itself. Opened for a recording and closed right after it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::Thread;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize,
};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::recorder::CaptureError;

/// How much audio the ring holds if the worker thread falls behind.
const RING_SECONDS: usize = 2;
const PREFERRED_BUFFERS_PER_SECOND: u32 = 100; // 10 ms

/// Set by CoreAudio/WASAPI threads, read by the worker.
#[derive(Default)]
struct Signals {
    broken: AtomicBool,
    overruns: AtomicU32,
}

/// An open, running microphone in its own native format.
pub(crate) struct Input {
    stream: cpal::Stream,
    ring: Consumer<f32>,
    signals: Arc<Signals>,
    pub rate: u32,
    pub channels: usize,
}

impl Input {
    /// Opens the system's default microphone. `worker` is unparked whenever audio arrives.
    pub fn open(worker: Thread) -> Result<Self, CaptureError> {
        let device = cpal::default_host().default_input_device().ok_or(CaptureError::NoDevice)?;
        let supported = device.default_input_config()?;
        let format = supported.sample_format();
        let mut config = supported.config();
        if let SupportedBufferSize::Range { min, max } = *supported.buffer_size() {
            let frames = config.sample_rate / PREFERRED_BUFFERS_PER_SECOND;
            config.buffer_size = BufferSize::Fixed(frames.clamp(min, max));
        }

        let result = Self::start(&device, config, format, worker.clone());
        if result.is_err() && config.buffer_size != BufferSize::Default {
            tracing::debug!("the microphone refused a 10 ms buffer; using its default");
            config.buffer_size = BufferSize::Default;
            return Self::start(&device, config, format, worker);
        }
        result
    }

    fn start(
        device: &cpal::Device,
        config: StreamConfig,
        format: SampleFormat,
        worker: Thread,
    ) -> Result<Self, CaptureError> {
        let channels = usize::from(config.channels);
        let (producer, ring) =
            RingBuffer::new(config.sample_rate as usize * channels * RING_SECONDS);
        let signals = Arc::new(Signals::default());

        let build = match format {
            SampleFormat::F32 => build::<f32>,
            SampleFormat::F64 => build::<f64>,
            SampleFormat::I8 => build::<i8>,
            SampleFormat::I16 => build::<i16>,
            SampleFormat::I24 => build::<cpal::I24>,
            SampleFormat::I32 => build::<i32>,
            SampleFormat::U8 => build::<u8>,
            SampleFormat::U16 => build::<u16>,
            other => return Err(CaptureError::UnsupportedFormat(other.to_string())),
        };
        let stream = build(device, config, producer, Arc::clone(&signals), worker)?;
        stream.play()?;
        Ok(Self { stream, ring, signals, rate: config.sample_rate, channels })
    }

    /// Hands over the interleaved samples that have arrived, in whole frames.
    pub fn drain(&mut self, mut take: impl FnMut(&[f32])) {
        let available = self.ring.slots();
        let whole = available - available % self.channels;
        let Ok(chunk) = self.ring.read_chunk(whole) else { return };
        // The ring's capacity is a multiple of the frame size, so neither half splits a frame.
        let (first, second) = chunk.as_slices();
        for part in [first, second] {
            if !part.is_empty() {
                take(part);
            }
        }
        chunk.commit_all();
    }

    /// Stops delivery. What arrived before can still be drained.
    pub fn pause(&self) {
        if let Err(error) = self.stream.pause() {
            tracing::debug!(%error, "could not pause the microphone");
        }
    }

    /// The device disappeared or changed its format, and has to be opened again.
    pub fn is_broken(&self) -> bool {
        self.signals.broken.load(Ordering::Acquire)
    }

    /// How many buffers were dropped since the last call because the ring was full.
    pub fn take_overruns(&self) -> u32 {
        self.signals.overruns.swap(0, Ordering::Relaxed)
    }
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut ring: Producer<f32>,
    signals: Arc<Signals>,
    worker: Thread,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let on_error = {
        let (signals, worker) = (Arc::clone(&signals), worker.clone());
        // May run on the realtime thread too, so it only leaves a note for the worker.
        move |error: cpal::Error| match error.kind() {
            ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged => {}
            _ => {
                signals.broken.store(true, Ordering::Release);
                worker.unpark();
            }
        }
    };
    // Realtime thread: no allocation, locks, logging or I/O. Unparking is a semaphore signal.
    let on_audio = move |samples: &[T], _: &cpal::InputCallbackInfo| {
        match ring.write_chunk_uninit(samples.len()) {
            Ok(chunk) => {
                chunk.fill_from_iter(samples.iter().map(|sample| sample.to_sample::<f32>()));
            }
            Err(_) => {
                signals.overruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        worker.unpark();
    };
    device.build_input_stream(config, on_audio, on_error, None)
}
