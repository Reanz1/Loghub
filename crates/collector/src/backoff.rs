//! Reconnect delay: 1 s doubling to a 60 s cap, with ±20 % jitter.

use std::time::Duration;

use rand::RngExt;

pub struct Backoff {
    attempt: u32,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

impl Backoff {
    pub fn new() -> Self {
        Self { attempt: 0 }
    }

    pub fn next_delay(&mut self) -> Duration {
        let base = (1u64 << self.attempt.min(6)).min(60) as f64;
        self.attempt = self.attempt.saturating_add(1);
        let jitter = rand::rng().random_range(0.8..=1.2);
        Duration::from_secs_f64(base * jitter)
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn within(d: Duration, base: f64) -> bool {
        let s = d.as_secs_f64();
        s >= base * 0.8 - 1e-9 && s <= base * 1.2 + 1e-9
    }

    #[test]
    fn backoff_bounds() {
        let mut b = Backoff::new();
        for n in 0..10u32 {
            let base = 2f64.powi(n as i32).min(60.0);
            let d = b.next_delay();
            assert!(within(d, base), "attempt {n}: {d:?} vs base {base}");
        }
        b.reset();
        assert!(within(b.next_delay(), 1.0));
    }
}
