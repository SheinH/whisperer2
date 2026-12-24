use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// The loudness of the microphone right now, for the overlay's meter.
#[derive(Debug, Clone, Default)]
pub struct Level(Arc<AtomicU32>);

/// Room noise. Shown as nothing.
const QUIET_DB: f32 = -50.0;
/// Loud speech. Shown as full scale.
const LOUD_DB: f32 = -10.0;

impl Level {
    /// 0 to 1.
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub(crate) fn update(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        #[expect(clippy::cast_precision_loss, reason = "a chunk has a few thousand samples")]
        let mean_square = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
        let db = 10.0 * mean_square.max(1e-12).log10();
        self.set(((db - QUIET_DB) / (LOUD_DB - QUIET_DB)).clamp(0.0, 1.0));
    }

    pub(crate) fn reset(&self) {
        self.set(0.0);
    }

    fn set(&self, level: f32) {
        self.0.store(level.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_loudness_to_unit_range() {
        let level = Level::default();
        level.update(&[0.0; 64]);
        assert_eq!(level.get(), 0.0);
        level.update(&[1.0; 64]);
        assert_eq!(level.get(), 1.0);
        level.update(&[0.0316; 64]); // -30 dB
        assert!((level.get() - 0.5).abs() < 0.01);
    }
}
