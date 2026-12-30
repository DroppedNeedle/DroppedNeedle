//! Pacing shared by every jobs loop: interval, jitter, and recovery.
//!
//! Each loop owns a [`Schedule`]: how long to wait between cycles, how much
//! random spread to add so restarts do not synchronize fleets of timers, how
//! long to hold off after boot, and how backoff grows while cycles keep
//! failing. The floor ([`Schedule::min_delay`]) is the no-hot-loop guarantee:
//! even a zero interval with instant failures still waits out the floor, so a
//! broken seam burns log lines, never CPU.
//!
//! Randomness is a tiny self-contained splitmix64. A loop timer does not need
//! cryptographic randomness; tests seed it fixed and production seeds it from
//! the OS entropy source (`getrandom`).

use std::time::Duration;

/// Smallest gap the scheduler ever returns. Loops clamp their configured
/// floor up to at least this so a zeroed config cannot spin.
pub const ABSOLUTE_MIN_DELAY: Duration = Duration::from_millis(50);

/// How far backoff shifts compound before the cap takes over. Ten doublings
/// turn a 1 s base into ~17 minutes, past any sane cap.
const MAX_BACKOFF_SHIFT: u32 = 10;

/// Pacing for one background loop.
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    interval: Duration,
    jitter_max: Duration,
    initial_delay: Duration,
    min_delay: Duration,
    backoff_base: Duration,
    backoff_cap: Duration,
    jitter_start: bool,
}

impl Schedule {
    /// A plain fixed cadence: no jitter, no boot delay, a 1 s backoff base
    /// capped at 5 minutes, and the absolute floor as the minimum gap.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            jitter_max: Duration::ZERO,
            initial_delay: Duration::ZERO,
            min_delay: ABSOLUTE_MIN_DELAY,
            backoff_base: Duration::from_secs(1),
            backoff_cap: Duration::from_secs(5 * 60),
            jitter_start: false,
        }
    }

    /// Spread each cycle by up to this much, drawn uniformly per cycle.
    pub fn with_jitter(mut self, jitter_max: Duration) -> Self {
        self.jitter_max = jitter_max;
        self
    }

    /// Hold-off after boot before the first cycle.
    pub fn with_initial_delay(mut self, initial_delay: Duration) -> Self {
        self.initial_delay = initial_delay;
        self
    }

    /// Spread the boot hold-off by the jitter too, for loops whose first
    /// wait is a whole interval.
    pub fn with_jittered_start(mut self) -> Self {
        self.jitter_start = true;
        self
    }

    /// Smallest gap between cycles, whatever the interval says. Clamped up
    /// to [`ABSOLUTE_MIN_DELAY`] so zero stays safe.
    pub fn with_min_delay(mut self, min_delay: Duration) -> Self {
        self.min_delay = min_delay.max(ABSOLUTE_MIN_DELAY);
        self
    }

    /// Recovery pacing: after `failures` failed cycles in a row the next
    /// try comes after jitter plus `base * 2^failures`, capped at `cap`, in
    /// place of the interval; one clean cycle resets the count. A loop whose
    /// try dials a server sets `cap` to at least its interval (and
    /// `base * 1024 >= cap`), so once its backoff reaches the interval a
    /// failing loop runs no more often than a healthy one.
    pub fn with_backoff(mut self, base: Duration, cap: Duration) -> Self {
        self.backoff_base = base;
        self.backoff_cap = cap;
        self
    }

    /// Boot hold-off for this schedule.
    pub fn initial_delay(&self) -> Duration {
        self.initial_delay
    }

    /// The first wait: the boot hold-off, plus a jitter draw when the
    /// schedule asks for one.
    pub fn first_delay(&self, rng: &mut SplitMix64) -> Duration {
        if self.jitter_start {
            self.initial_delay
                .saturating_add(rng.below_duration(self.jitter_max))
        } else {
            self.initial_delay
        }
    }

    /// The longest wait between cycles when nothing fails: the interval,
    /// read as the idle ceiling by loops that also wake on a signal.
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// The smallest gap between cycles.
    pub fn min_delay(&self) -> Duration {
        self.min_delay
    }

    /// Delay before the next cycle after a clean one: the interval plus a
    /// fresh jitter draw, never below the floor.
    pub fn next_delay(&self, rng: &mut SplitMix64) -> Duration {
        self.interval
            .saturating_add(self.spread(rng, 0))
            .max(self.min_delay)
    }

    /// Delay before retrying after `failures` consecutive failures: a fresh
    /// jitter draw plus doubled backoff, without the interval, never below
    /// the floor.
    pub fn retry_delay(&self, rng: &mut SplitMix64, failures: u32) -> Duration {
        self.spread(rng, failures).max(self.min_delay)
    }

    /// A fresh jitter draw plus the backoff for `failures`.
    fn spread(&self, rng: &mut SplitMix64, failures: u32) -> Duration {
        let jitter = rng.below_duration(self.jitter_max);
        let backoff = if failures == 0 {
            Duration::ZERO
        } else {
            let shift = failures.min(MAX_BACKOFF_SHIFT + 1);
            let grown = self
                .backoff_base
                .checked_mul(1_u32 << shift.min(MAX_BACKOFF_SHIFT))
                .unwrap_or(self.backoff_cap);
            grown.min(self.backoff_cap)
        };
        jitter.saturating_add(backoff)
    }
}

/// Minimal splitmix64 for jitter draws. Deterministic per seed so tests can
/// pin exact sequences; production seeds from OS entropy.
#[derive(Debug, Clone)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    /// Fixed seed for tests and benches.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Seed from OS entropy. Two processes starting at the same instant still
    /// diverge on the first draw per loop, which is enough spread for timer
    /// jitter without reading the wall clock.
    pub fn seed_from_time() -> u64 {
        let mut bytes = [0u8; 8];
        let raw = if getrandom::fill(&mut bytes).is_ok() {
            u64::from_ne_bytes(bytes)
        } else {
            0x9E37_79B9_7F4A_7C15
        };
        raw ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }

    /// Next raw output.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    /// Uniform draw below `bound`. Zero bound draws zero.
    pub fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            return 0;
        }
        // Rejection-free modulo bias is irrelevant for timer jitter.
        self.next_u64() % bound
    }

    /// Uniform draw in `[0, max]`, millisecond resolution.
    pub fn below_duration(&mut self, max: Duration) -> Duration {
        Duration::from_millis(
            self.below(max.as_millis().saturating_add(1).min(u64::MAX as u128) as u64),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loop waits its interval plus jitter within bounds, retries after a
    /// backoff doubling up to its cap, and never waits less than the floor.
    #[test]
    fn next_and_retry_delays_follow_interval_jitter_backoff_and_floor() {
        let fixed = Schedule::new(Duration::from_secs(30));
        let mut rng = SplitMix64::new(7);
        assert_eq!(
            fixed.next_delay(&mut rng),
            Duration::from_secs(30),
            "fixed: interval without jitter"
        );

        let jittered = Schedule::new(Duration::from_secs(60)).with_jitter(Duration::from_secs(5));
        let mut rng = SplitMix64::new(1);
        for _ in 0..500 {
            let delay = jittered.next_delay(&mut rng);
            assert!(delay >= Duration::from_secs(60), "jitter: {delay:?}");
            assert!(
                delay <= Duration::from_secs(65) + Duration::from_millis(1),
                "jitter: {delay:?}"
            );
        }

        let backoff = Schedule::new(Duration::ZERO)
            .with_backoff(Duration::from_secs(1), Duration::from_secs(8));
        let mut rng = SplitMix64::new(3);
        let delays: Vec<Duration> = (1..=6).map(|f| backoff.retry_delay(&mut rng, f)).collect();
        for (index, secs) in [(0, 2), (1, 4), (2, 8), (3, 8), (5, 8)] {
            assert_eq!(
                delays[index],
                Duration::from_secs(secs),
                "backoff: failure {}",
                index + 1
            );
        }

        let floor = Schedule::new(Duration::ZERO).with_min_delay(Duration::ZERO);
        let mut rng = SplitMix64::new(9);
        assert_eq!(
            floor.next_delay(&mut rng),
            ABSOLUTE_MIN_DELAY,
            "floor: zero interval"
        );
        assert_eq!(
            floor.retry_delay(&mut rng, 100),
            Duration::from_secs(5 * 60),
            "floor: failures stack capped backoff, never spinning"
        );

        let seeds: std::collections::BTreeSet<u64> =
            (0..8).map(|_| SplitMix64::seed_from_time()).collect();
        assert!(
            seeds.len() > 1,
            "seed_from_time draws fresh entropy across calls"
        );
    }
}
