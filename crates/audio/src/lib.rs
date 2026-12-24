//! Microphone capture: from the default input device to 20 ms packets of 16 kHz mono PCM16.
//!
//! ```text
//! CPAL callback -> lock-free ring -> [worker thread] downmix -> resample -> PCM16 -> packets
//! ```

mod convert;
mod input;
mod level;
mod packet;
mod recorder;

pub use convert::{ConvertError, Converter};
pub use level::Level;
pub use packet::{AudioMessage, Packet, Packetizer, UtteranceId};
pub use recorder::{CaptureError, EndReason, Recorder, RecorderEvent};

/// What goes over the wire: 16 kHz, mono, signed 16-bit little-endian.
pub const SAMPLE_RATE: u32 = 16_000;
/// 20 ms.
pub const PACKET_SAMPLES: usize = 320;
pub const PACKET_BYTES: usize = PACKET_SAMPLES * 2;
