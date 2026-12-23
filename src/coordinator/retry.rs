use std::time::Duration;
use uuid::Uuid;

/// Exponential backoff with equal jitter. Server minimums take precedence,
/// including a minimum longer than the local 30 second ceiling.
pub(super) fn delay(failures: u8, server_wait: Duration) -> Duration {
    let bytes = Uuid::new_v4().into_bytes();
    let sample = u16::from_be_bytes([bytes[0], bytes[1]]);
    compute(failures, server_wait, sample)
}

fn compute(failures: u8, server_wait: Duration, sample: u16) -> Duration {
    let ceiling = (500u64 << failures.min(6)).min(30_000);
    let jitter = (ceiling / 2) * u64::from(sample) / u64::from(u16::MAX);
    server_wait.max(Duration::from_millis(ceiling / 2 + jitter))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_jitter_and_retry_after() {
        for (attempt, low, high) in [
            (0, 250, 500),
            (1, 500, 1000),
            (5, 8000, 16000),
            (6, 15000, 30000),
            (u8::MAX, 15000, 30000),
        ] {
            assert_eq!(
                compute(attempt, Duration::ZERO, 0),
                Duration::from_millis(low)
            );
            assert_eq!(
                compute(attempt, Duration::ZERO, u16::MAX),
                Duration::from_millis(high)
            );
            assert_eq!(
                compute(attempt, Duration::from_secs(120), 0),
                Duration::from_secs(120)
            );
        }
    }
}
