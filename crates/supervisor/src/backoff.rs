use std::time::{Duration, Instant};

use crate::spec::RestartSpec;

pub(crate) const BACKOFF_WINDOW: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Default)]
pub(crate) struct Backoff {
    pub restarts: u32,
    pub window_start: Option<Instant>,
    step: usize,
}

impl Backoff {
    pub fn next_delay(&mut self, now: Instant, spec: &RestartSpec) -> Option<Duration> {
        if self.window_start.is_none_or(|start| now.duration_since(start) > BACKOFF_WINDOW) {
            *self = Self { restarts: 0, window_start: Some(now), step: 0 };
        }
        if spec.max_restarts.is_some_and(|max| max > 0 && self.restarts >= max) {
            return None;
        }
        let delay = match spec.backoff.as_slice() {
            [] => Duration::ZERO,
            steps => {
                let delay = steps[self.step.min(steps.len() - 1)];
                if self.step < steps.len() {
                    self.step += 1;
                }
                delay
            }
        };
        self.restarts += 1;
        Some(delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::RestartPolicy;

    fn spec(backoff: &[u64], max: Option<u32>) -> RestartSpec {
        RestartSpec {
            policy: RestartPolicy::Always,
            backoff: backoff.iter().map(|ms| Duration::from_millis(*ms)).collect(),
            max_restarts: max,
        }
    }

    #[test]
    fn walks_the_ladder_then_holds_last_step() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        let spec = spec(&[10, 20, 40], None);
        let delays: Vec<_> = (0..5).map(|_| backoff.next_delay(now, &spec).expect("unbounded")).collect();
        assert_eq!(delays, [10, 20, 40, 40, 40].map(Duration::from_millis));
    }

    #[test]
    fn budget_exhausts_within_window() {
        let mut backoff = Backoff::default();
        let now = Instant::now();
        let spec = spec(&[], Some(2));
        assert_eq!(backoff.next_delay(now, &spec), Some(Duration::ZERO));
        assert_eq!(backoff.next_delay(now, &spec), Some(Duration::ZERO));
        assert_eq!(backoff.next_delay(now, &spec), None);
    }

    #[test]
    fn window_expiry_resets_budget_and_ladder() {
        let mut backoff = Backoff::default();
        let start = Instant::now();
        let spec = spec(&[5, 50], Some(1));
        assert_eq!(backoff.next_delay(start, &spec), Some(Duration::from_millis(5)));
        assert_eq!(backoff.next_delay(start, &spec), None);
        let later = start + BACKOFF_WINDOW + Duration::from_secs(1);
        assert_eq!(backoff.next_delay(later, &spec), Some(Duration::from_millis(5)));
        assert_eq!(backoff.restarts, 1);
    }
}
