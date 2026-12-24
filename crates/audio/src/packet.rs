use std::fmt;

use crate::{PACKET_BYTES, PACKET_SAMPLES};

/// Names one dictation across all threads. Later dictations have larger ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtteranceId(pub u64);

impl fmt::Display for UtteranceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// Up to 20 ms of audio as it goes over the wire. Only the last one of a recording is shorter.
#[derive(Clone)]
pub struct Packet {
    bytes: [u8; PACKET_BYTES],
    len: usize,
}

impl Packet {
    pub fn from_samples(samples: &[i16]) -> Self {
        assert!(samples.len() <= PACKET_SAMPLES, "a packet holds {PACKET_SAMPLES} samples");
        let mut bytes = [0; PACKET_BYTES];
        for (to, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
            *to = sample.to_le_bytes();
        }
        Self { bytes, len: samples.len() * 2 }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl fmt::Debug for Packet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Packet({} bytes)", self.len)
    }
}

/// What the recorder sends. A channel that closes without `End` was abandoned, not finished.
#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "nearly all are packets, and boxing would allocate")]
pub enum AudioMessage {
    Packet(Packet),
    End,
}

/// Converts samples to PCM16 and cuts them into packets.
pub struct Packetizer {
    samples: [i16; PACKET_SAMPLES],
    len: usize,
}

impl Default for Packetizer {
    fn default() -> Self {
        Self { samples: [0; PACKET_SAMPLES], len: 0 }
    }
}

impl Packetizer {
    pub fn push(&mut self, samples: &[f32], mut emit: impl FnMut(Packet)) {
        for sample in samples {
            self.samples[self.len] = to_pcm16(*sample);
            self.len += 1;
            if self.len == PACKET_SAMPLES {
                emit(Packet::from_samples(&self.samples));
                self.len = 0;
            }
        }
    }

    /// The incomplete packet at the end, if any.
    pub fn flush(&mut self) -> Option<Packet> {
        let len = std::mem::take(&mut self.len);
        (len > 0).then(|| Packet::from_samples(&self.samples[..len]))
    }
}

#[expect(clippy::cast_possible_truncation, reason = "clamped to the range of i16")]
fn to_pcm16(sample: f32) -> i16 {
    (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_covers_the_full_range_and_clips() {
        assert_eq!(to_pcm16(0.0), 0);
        assert_eq!(to_pcm16(-1.0), i16::MIN);
        assert_eq!(to_pcm16(1.0), i16::MAX);
        assert_eq!(to_pcm16(7.5), i16::MAX);
        assert_eq!(to_pcm16(f32::NAN), 0);
    }

    #[test]
    fn packets_are_little_endian() {
        assert_eq!(Packet::from_samples(&[0x0102, -2]).as_bytes(), [0x02, 0x01, 0xFE, 0xFF]);
    }

    #[test]
    fn no_sample_is_lost_across_packet_boundaries() {
        let mut packetizer = Packetizer::default();
        let mut sizes = Vec::new();
        for _ in 0..7 {
            packetizer.push(&[0.5; 100], |packet| sizes.push(packet.as_bytes().len()));
        }
        assert_eq!(sizes, [PACKET_BYTES, PACKET_BYTES]);
        assert_eq!(packetizer.flush().unwrap().as_bytes().len(), 60 * 2);
        assert!(packetizer.flush().is_none());
    }
}
