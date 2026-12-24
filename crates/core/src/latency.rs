use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

const KEPT: usize = 256;

/// The most recent measurements of one latency. Displays as their median, p95 and p99.
#[derive(Debug, Default)]
pub struct Latency(VecDeque<Duration>);

impl Latency {
    pub fn record(&mut self, latency: Duration) {
        if self.0.len() == KEPT {
            self.0.pop_front();
        }
        self.0.push_back(latency);
    }

    fn percentile(sorted: &[Duration], percent: usize) -> Duration {
        let rank = (sorted.len() * percent).div_ceil(100).max(1);
        sorted[rank - 1]
    }
}

impl fmt::Display for Latency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("none");
        }
        let mut sorted: Vec<_> = self.0.iter().copied().collect();
        sorted.sort_unstable();
        let [p50, p95, p99] = [50, 95, 99].map(|percent| Self::percentile(&sorted, percent));
        write!(f, "p50 {p50:.1?}, p95 {p95:.1?}, p99 {p99:.1?} (n={})", sorted.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_of_recent_values() {
        let mut latency = Latency::default();
        for ms in 0..1000 {
            latency.record(Duration::from_millis(ms));
        }
        // 744 to 999 are left.
        assert_eq!(latency.to_string(), "p50 871.0ms, p95 987.0ms, p99 997.0ms (n=256)");
        assert_eq!(Latency::default().to_string(), "none");
    }
}
