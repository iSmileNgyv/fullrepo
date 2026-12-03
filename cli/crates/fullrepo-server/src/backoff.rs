//! Exponential backoff for background loops and failed graph builds.

use std::time::Duration;

/// Delay after the `failures`-th consecutive failure: `base`, `2*base`, `4*base`, ... capped at `max`.
pub fn delay(base: Duration, max: Duration, failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(32);
    base.saturating_mul(1u32 << shift.min(31)).min(max)
}

/// What a background loop does after a failure.
pub struct Step {
    pub delay: Duration,
    /// True for the first failure of every backoff step; at the cap it is true only once.
    pub log: bool,
}

/// Consecutive-failure tracker of a polling loop: the pause grows from `base` to `max`.
pub struct Backoff {
    base: Duration,
    max: Duration,
    failures: u32,
}

impl Backoff {
    pub fn new(base: Duration, max: Duration) -> Self {
        Self {
            base,
            max,
            failures: 0,
        }
    }

    pub fn failure(&mut self) -> Step {
        self.failures = self.failures.saturating_add(1);
        let step = delay(self.base, self.max, self.failures);
        let capped_before =
            self.failures > 1 && delay(self.base, self.max, self.failures - 1) >= self.max;
        Step {
            delay: step,
            log: !capped_before,
        }
    }

    pub fn success(&mut self) {
        self.failures = 0;
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn delay_doubles_and_is_capped() {
        let max = Duration::from_secs(60);
        let seen: Vec<u64> = (1..=9).map(|n| delay(S, max, n).as_secs()).collect();
        assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(delay(S, max, 0), S);
        assert_eq!(delay(S, max, u32::MAX), max);
    }

    #[test]
    fn build_backoff_runs_from_one_minute_to_one_hour() {
        let (base, max) = (Duration::from_secs(60), Duration::from_secs(3600));
        assert_eq!(delay(base, max, 1), base);
        assert_eq!(delay(base, max, 3), Duration::from_secs(240));
        assert_eq!(delay(base, max, 20), max);
    }

    #[test]
    fn tracker_logs_each_step_once_and_resets_on_success() {
        let mut backoff = Backoff::new(Duration::from_secs(20), Duration::from_secs(60));
        let steps: Vec<(u64, bool)> = (0..5)
            .map(|_| {
                let step = backoff.failure();
                (step.delay.as_secs(), step.log)
            })
            .collect();
        // 20, 40, 60 (cap reached: logged once), then silent at the cap.
        assert_eq!(
            steps,
            [(20, true), (40, true), (60, true), (60, false), (60, false)]
        );
        backoff.success();
        assert_eq!(backoff.failures(), 0);
        let step = backoff.failure();
        assert_eq!((step.delay.as_secs(), step.log), (20, true));
    }
}
