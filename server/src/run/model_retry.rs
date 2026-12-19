//! Defines retry policy for one logical model call.

use std::time::Duration;

use super::ModelCycleFailure;

pub(super) const MAX_MODEL_RETRIES: u32 = 8;
const MODEL_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_MODEL_RETRY_WAIT: Duration = MODEL_RETRY_DELAY.saturating_mul(MAX_MODEL_RETRIES);

pub(super) fn retry_delay(
    failure: &ModelCycleFailure,
    retries: u32,
    rate_limit_retries: u32,
    waited: Duration,
) -> Option<Duration> {
    if !failure.retryable || retries >= MAX_MODEL_RETRIES {
        return None;
    }
    let delay = match failure.rate_limit {
        Some(rate_limit) => rate_limit.retry_after.unwrap_or_else(|| {
            let multiplier = 1_u32.checked_shl(rate_limit_retries).unwrap_or(u32::MAX);
            MODEL_RETRY_DELAY.saturating_mul(multiplier)
        }),
        None => MODEL_RETRY_DELAY,
    };
    let remaining = MAX_MODEL_RETRY_WAIT.checked_sub(waited)?;
    // If the delay does not fit, report the failure instead of retrying early.
    (delay <= remaining).then_some(delay)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::{model_cycle::RateLimit, RunFailure};

    fn failure(retryable: bool) -> ModelCycleFailure {
        ModelCycleFailure {
            failure: RunFailure::Provider("failed".into()),
            partial_text: String::new(),
            partial_reasoning: String::new(),
            usage: None,
            retryable,
            output_started: false,
            rate_limit: None,
        }
    }

    fn rate_limit(retry_after: Option<Duration>) -> ModelCycleFailure {
        ModelCycleFailure {
            rate_limit: Some(RateLimit { retry_after }),
            ..failure(true)
        }
    }

    #[test]
    fn other_failures_keep_eight_fixed_delays() {
        let retryable = failure(true);
        for retries in 0..MAX_MODEL_RETRIES {
            let waited = MODEL_RETRY_DELAY * retries;
            assert_eq!(
                retry_delay(&retryable, retries, 0, waited),
                Some(MODEL_RETRY_DELAY)
            );
        }
        assert_eq!(
            retry_delay(&retryable, MAX_MODEL_RETRIES, 0, MAX_MODEL_RETRY_WAIT),
            None
        );
    }

    #[test]
    fn terminal_failures_never_retry() {
        assert_eq!(retry_delay(&failure(false), 0, 0, Duration::ZERO), None);
    }

    #[test]
    fn rate_limits_without_a_header_back_off_within_the_budget() {
        let limited = rate_limit(None);
        for (retries, waited, expected) in [
            (0, 0, Some(5)),
            (1, 5, Some(10)),
            (2, 15, Some(20)),
            (3, 35, None),
        ] {
            assert_eq!(
                retry_delay(&limited, retries, retries, Duration::from_secs(waited)),
                expected.map(Duration::from_secs)
            );
        }
    }

    #[test]
    fn retry_after_is_honored_in_full_or_declined() {
        let delay = Duration::from_secs(30);
        let limited = rate_limit(Some(delay));
        assert_eq!(
            retry_delay(&limited, 2, 1, Duration::from_secs(10)),
            Some(delay)
        );
        assert_eq!(retry_delay(&limited, 2, 1, Duration::from_secs(11)), None);
        assert_eq!(
            retry_delay(&rate_limit(Some(Duration::MAX)), 0, 0, Duration::ZERO),
            None
        );
    }

    #[test]
    fn earlier_non_rate_limit_delays_use_budget_but_do_not_increase_backoff() {
        let limited = rate_limit(None);
        assert_eq!(
            retry_delay(&limited, 2, 0, Duration::from_secs(10)),
            Some(MODEL_RETRY_DELAY)
        );
        assert_eq!(
            retry_delay(&failure(true), 1, 1, MAX_MODEL_RETRY_WAIT),
            None
        );
    }
}
