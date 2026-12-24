use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler, WindowFunction};

use crate::SAMPLE_RATE;

#[derive(Debug, thiserror::Error)]
#[error("cannot convert audio from {rate} Hz with {channels} channels: {reason}")]
pub struct ConvertError {
    rate: u32,
    channels: usize,
    reason: String,
}

/// Turns interleaved audio in the device's format into 16 kHz mono, keeping its state from one
/// call to the next so that there are no seams. Allocates only when it is created.
pub struct Converter {
    rate: u32,
    channels: usize,
    resampler: Option<StreamResampler>,
    mono: Vec<f32>,
}

/// Frames are handled at most this many at a time, which bounds the buffers.
const BLOCK_FRAMES: usize = 1024;

impl Converter {
    pub fn new(rate: u32, channels: usize) -> Result<Self, ConvertError> {
        let error = |reason: String| ConvertError { rate, channels, reason };
        if channels == 0 {
            return Err(error("no channels".into()));
        }
        let resampler = match rate {
            SAMPLE_RATE => None,
            _ => Some(StreamResampler::new(rate).map_err(error)?),
        };
        Ok(Self { rate, channels, resampler, mono: Vec::with_capacity(BLOCK_FRAMES) })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// `interleaved` must hold whole frames.
    pub fn process(&mut self, interleaved: &[f32], mut emit: impl FnMut(&[f32])) {
        debug_assert_eq!(interleaved.len() % self.channels, 0);
        #[expect(clippy::cast_precision_loss, reason = "channel counts are small")]
        let scale = 1.0 / self.channels as f32;
        for block in interleaved.chunks(BLOCK_FRAMES * self.channels) {
            self.mono.clear();
            self.mono.extend(
                block.chunks_exact(self.channels).map(|frame| frame.iter().sum::<f32>() * scale),
            );
            match &mut self.resampler {
                None => emit(&self.mono),
                Some(resampler) => resampler.process(&self.mono, &mut emit),
            }
        }
    }

    /// Emits what is still inside the resampler. Nothing may be processed afterwards.
    pub fn finish(mut self, mut emit: impl FnMut(&[f32])) {
        if let Some(resampler) = &mut self.resampler {
            resampler.finish(&mut emit);
        }
    }
}

/// Feeds a fixed-size resampler from chunks of any size, and hides its delay: the output starts
/// with the first input sample and is exactly as long as the input.
struct StreamResampler {
    inner: Fft<f32>,
    input: Vec<f32>,
    chunk: usize,
    output: Vec<f32>,
    /// Output samples at the start that are only the resampler's delay.
    skip: usize,
    frames_in: u64,
    frames_out: u64,
    rate: u32,
}

impl StreamResampler {
    fn new(rate: u32) -> Result<Self, String> {
        // 20 ms at a time.
        let chunk = (rate / 50).max(1) as usize;
        let inner = Fft::new_custom(
            rate as usize,
            SAMPLE_RATE as usize,
            chunk,
            1,
            1,
            WindowFunction::BlackmanHarris2,
            FixedSync::Input,
        )
        .map_err(|error| error.to_string())?;
        Ok(Self {
            chunk: inner.input_frames_max(),
            input: Vec::with_capacity(inner.input_frames_max()),
            output: vec![0.0; inner.output_frames_max()],
            skip: inner.output_delay(),
            inner,
            frames_in: 0,
            frames_out: 0,
            rate,
        })
    }

    fn process(&mut self, mut mono: &[f32], emit: &mut impl FnMut(&[f32])) {
        self.frames_in += mono.len() as u64;
        while !mono.is_empty() {
            let take = mono.len().min(self.chunk - self.input.len());
            self.input.extend_from_slice(&mono[..take]);
            mono = &mono[take..];
            if self.input.len() == self.chunk {
                self.run(u64::MAX, emit);
            }
        }
    }

    fn finish(&mut self, emit: &mut impl FnMut(&[f32])) {
        let wanted = (self.frames_in * u64::from(SAMPLE_RATE)).div_ceil(u64::from(self.rate));
        // Push silence through until the last real sample has come out.
        while self.frames_out < wanted {
            self.input.resize(self.chunk, 0.0);
            self.run(wanted, emit);
        }
    }

    /// Resamples the full input chunk and emits the result, up to `limit` samples in total.
    fn run(&mut self, limit: u64, emit: &mut impl FnMut(&[f32])) {
        let capacity = self.output.len();
        let input = InterleavedSlice::new(&self.input[..], 1, self.chunk)
            .expect("the input buffer holds a whole chunk");
        let mut output = InterleavedSlice::new_mut(&mut self.output[..], 1, capacity)
            .expect("the output buffer has its own length");
        let (_, produced) = self
            .inner
            .process_into_buffer(&input, &mut output, None::<&Indexing>)
            .expect("both buffers have the sizes the resampler asked for");
        self.input.clear();

        let skipped = self.skip.min(produced);
        self.skip -= skipped;
        let room = usize::try_from(limit - self.frames_out).unwrap_or(usize::MAX);
        let fresh = &self.output[skipped..produced];
        let fresh = &fresh[..fresh.len().min(room)];
        self.frames_out += fresh.len() as u64;
        if !fresh.is_empty() {
            emit(fresh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine(rate: u32, channels: usize, frames: usize, hz: f32) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let sample = (TAU * hz * n as f32 / rate as f32).sin() * 0.5;
                std::iter::repeat_n(sample, channels)
            })
            .collect()
    }

    fn convert(rate: u32, channels: usize, input: &[f32], piece_frames: usize) -> Vec<f32> {
        let mut converter = Converter::new(rate, channels).unwrap();
        let mut out = Vec::new();
        for piece in input.chunks(piece_frames * channels) {
            converter.process(piece, |samples| out.extend_from_slice(samples));
        }
        converter.finish(|samples| out.extend_from_slice(samples));
        out
    }

    #[test]
    fn output_is_as_long_as_the_input_at_any_rate() {
        for rate in [8_000, 16_000, 22_050, 24_000, 44_100, 48_000, 96_000, 192_000] {
            for frames in [1, 37, 441, 9_999, rate as usize] {
                let out = convert(rate, 1, &sine(rate, 1, frames, 440.0), 512);
                let wanted = (frames as u64 * 16_000).div_ceil(u64::from(rate));
                assert_eq!(out.len() as u64, wanted, "{frames} frames at {rate} Hz");
            }
        }
    }

    #[test]
    fn speech_survives_in_place_and_undistorted() {
        for rate in [44_100, 48_000, 96_000] {
            let frames = rate as usize / 2;
            let out = convert(rate, 2, &sine(rate, 2, frames, 440.0), 471);
            let ideal = sine(16_000, 1, out.len(), 440.0);
            // The very ends ring, because the tone starts and stops abruptly.
            for n in 200..out.len() - 200 {
                assert!((out[n] - ideal[n]).abs() < 0.01, "sample {n} at {rate} Hz");
            }
        }
    }

    #[test]
    fn what_16_khz_cannot_carry_is_removed_rather_than_folded_back() {
        let out = convert(48_000, 1, &sine(48_000, 1, 48_000, 11_000.0), 480);
        let peak = out[400..out.len() - 400].iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        // The tone went in at 0.5, so this is 46 dB down.
        assert!(peak < 0.0025, "alias at {peak}");
    }

    #[test]
    fn result_does_not_depend_on_how_the_input_is_cut() {
        let input = sine(44_100, 1, 20_000, 700.0);
        let whole = convert(44_100, 1, &input, input.len());
        assert_eq!(whole, convert(44_100, 1, &input, 1));
        assert_eq!(whole, convert(44_100, 1, &input, 333));
    }

    #[test]
    fn native_rate_is_passed_through_untouched() {
        let input = sine(16_000, 1, 5_000, 440.0);
        assert_eq!(convert(16_000, 1, &input, 160), input);
    }
}
