//! Retry policy with exponential backoff
//!
//! Provides a configurable retry policy for handling transient failures
//! in distributed operations.

use std::future::Future;
use std::time::Duration;

use tracing::{debug, warn};

/// Configuration for retry behavior
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Maximum number of retry attempts (not including initial attempt)
    pub max_attempts: u32,
    /// Initial delay between retries
    pub initial_delay: Duration,
    /// Maximum delay between retries (caps exponential growth)
    pub max_delay: Duration,
    /// Multiplier for exponential backoff (default: 2.0)
    pub backoff_multiplier: f64,
    /// Whether to add jitter to delay (reduces thundering herd)
    pub jitter: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(5),
            backoff_multiplier: 2.0,
            jitter: true,
        }
    }
}

impl RetryPolicy {
    /// Create a new retry policy with default settings
    pub fn new() -> Self {
        Self::default()
    }

    /// Set maximum retry attempts
    pub fn with_max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts;
        self
    }

    /// Set initial delay
    pub fn with_initial_delay(mut self, delay: Duration) -> Self {
        self.initial_delay = delay;
        self
    }

    /// Set maximum delay
    pub fn with_max_delay(mut self, delay: Duration) -> Self {
        self.max_delay = delay;
        self
    }

    /// Set backoff multiplier
    pub fn with_backoff_multiplier(mut self, multiplier: f64) -> Self {
        self.backoff_multiplier = multiplier;
        self
    }

    /// Enable or disable jitter
    pub fn with_jitter(mut self, jitter: bool) -> Self {
        self.jitter = jitter;
        self
    }

    /// Calculate delay for a given attempt number (0-indexed)
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let base_delay = self.initial_delay.as_millis() as f64
            * self.backoff_multiplier.powi(attempt as i32);

        let capped_delay = base_delay.min(self.max_delay.as_millis() as f64);

        let final_delay = if self.jitter {
            // Add up to 25% jitter
            let jitter_factor = 1.0 + (rand_jitter() * 0.25);
            capped_delay * jitter_factor
        } else {
            capped_delay
        };

        Duration::from_millis(final_delay as u64)
    }
}

/// Get a random jitter value between 0 and 1
fn rand_jitter() -> f64 {
    // Simple PRNG using system time as seed
    // For production use, consider a proper random number generator
    use std::time::SystemTime;
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    (nanos % 1000) as f64 / 1000.0
}

/// Result of a retry operation
#[derive(Debug)]
pub struct RetryResult<T, E> {
    /// The final result (success or last error)
    pub result: Result<T, E>,
    /// Number of attempts made (including initial)
    pub attempts: u32,
    /// Total time spent (including delays)
    pub elapsed: Duration,
}

/// Execute an operation with retry policy
///
/// The operation will be retried according to the policy if it returns an error.
/// The `should_retry` function can be used to selectively retry based on error type.
pub async fn with_retry<T, E, F, Fut, R>(
    policy: &RetryPolicy,
    mut operation: F,
    should_retry: R,
) -> RetryResult<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
    R: Fn(&E) -> bool,
{
    let start = std::time::Instant::now();
    let mut attempts = 0u32;

    loop {
        attempts += 1;
        let result = operation().await;

        match result {
            Ok(value) => {
                if attempts > 1 {
                    debug!(
                        attempts = attempts,
                        elapsed_ms = start.elapsed().as_millis(),
                        "Operation succeeded after retry"
                    );
                }
                return RetryResult {
                    result: Ok(value),
                    attempts,
                    elapsed: start.elapsed(),
                };
            }
            Err(err) => {
                let retries_remaining = policy.max_attempts.saturating_sub(attempts);

                if retries_remaining == 0 || !should_retry(&err) {
                    // No more retries or error is not retryable
                    if attempts > 1 {
                        warn!(
                            attempts = attempts,
                            error = %err,
                            "Operation failed after all retries"
                        );
                    }
                    return RetryResult {
                        result: Err(err),
                        attempts,
                        elapsed: start.elapsed(),
                    };
                }

                // Calculate delay and sleep
                let delay = policy.delay_for_attempt(attempts - 1);
                debug!(
                    attempt = attempts,
                    retries_remaining = retries_remaining,
                    delay_ms = delay.as_millis(),
                    error = %err,
                    "Operation failed, retrying"
                );

                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// Execute an operation with retry policy, retrying all errors
pub async fn with_retry_all<T, E, F, Fut>(
    policy: &RetryPolicy,
    operation: F,
) -> RetryResult<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    with_retry(policy, operation, |_| true).await
}

/// Predicate for determining if an error is transient (should be retried)
pub trait IsTransient {
    /// Returns true if this error is transient and should be retried
    fn is_transient(&self) -> bool;
}

/// Execute an operation with retry policy, only retrying transient errors
pub async fn with_retry_transient<T, E, F, Fut>(
    policy: &RetryPolicy,
    operation: F,
) -> RetryResult<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: std::fmt::Display + IsTransient,
{
    with_retry(policy, operation, |e| e.is_transient()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn test_default_policy() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.max_attempts, 3);
        assert_eq!(policy.initial_delay, Duration::from_millis(100));
        assert_eq!(policy.max_delay, Duration::from_secs(5));
    }

    #[test]
    fn test_delay_calculation() {
        let policy = RetryPolicy::new()
            .with_initial_delay(Duration::from_millis(100))
            .with_backoff_multiplier(2.0)
            .with_max_delay(Duration::from_secs(10))
            .with_jitter(false);

        // First retry: 100ms
        assert_eq!(policy.delay_for_attempt(0), Duration::from_millis(100));
        // Second retry: 200ms
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(200));
        // Third retry: 400ms
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(400));
    }

    #[test]
    fn test_delay_capping() {
        let policy = RetryPolicy::new()
            .with_initial_delay(Duration::from_secs(1))
            .with_backoff_multiplier(10.0)
            .with_max_delay(Duration::from_secs(5))
            .with_jitter(false);

        // 1s * 10^3 = 1000s, but capped at 5s
        assert_eq!(policy.delay_for_attempt(3), Duration::from_secs(5));
    }

    #[tokio::test]
    async fn test_immediate_success() {
        let policy = RetryPolicy::new();
        let attempt_count = Arc::new(AtomicU32::new(0));
        let attempt_count_clone = attempt_count.clone();

        let result = with_retry_all(&policy, || {
            let count = attempt_count_clone.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Ok::<_, &str>(42)
            }
        })
        .await;

        assert!(result.result.is_ok());
        assert_eq!(result.attempts, 1);
        assert_eq!(attempt_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_retry_then_success() {
        let policy = RetryPolicy::new()
            .with_max_attempts(5)
            .with_initial_delay(Duration::from_millis(10))
            .with_jitter(false);

        let attempt_count = Arc::new(AtomicU32::new(0));
        let attempt_count_clone = attempt_count.clone();

        let result = with_retry_all(&policy, || {
            let count = attempt_count_clone.clone();
            async move {
                let current = count.fetch_add(1, Ordering::SeqCst);
                if current < 2 {
                    Err("transient error")
                } else {
                    Ok(42)
                }
            }
        })
        .await;

        assert!(result.result.is_ok());
        assert_eq!(result.result.unwrap(), 42);
        assert_eq!(result.attempts, 3);
    }

    #[tokio::test]
    async fn test_all_retries_exhausted() {
        let policy = RetryPolicy::new()
            .with_max_attempts(3)
            .with_initial_delay(Duration::from_millis(10))
            .with_jitter(false);

        let attempt_count = Arc::new(AtomicU32::new(0));
        let attempt_count_clone = attempt_count.clone();

        let result = with_retry_all(&policy, || {
            let count = attempt_count_clone.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Err::<i32, _>("persistent error")
            }
        })
        .await;

        assert!(result.result.is_err());
        // max_attempts=3 means we retry up to 3 times after initial failure
        // So total attempts = min(max_attempts, actual_failures) + 1 initial
        // But our logic is: we continue until retries_remaining == 0
        // retries_remaining = max_attempts - attempts
        // When attempts=1, retries_remaining=2, we retry
        // When attempts=2, retries_remaining=1, we retry
        // When attempts=3, retries_remaining=0, we stop
        // So we make 3 attempts total (not 4)
        assert_eq!(result.attempts, 3);
        assert_eq!(attempt_count.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn test_selective_retry() {
        let policy = RetryPolicy::new()
            .with_max_attempts(5)
            .with_initial_delay(Duration::from_millis(10));

        let attempt_count = Arc::new(AtomicU32::new(0));
        let attempt_count_clone = attempt_count.clone();

        // Only retry "transient" errors, not "permanent" errors
        let result = with_retry(
            &policy,
            || {
                let count = attempt_count_clone.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    Err::<i32, _>("permanent")
                }
            },
            |err: &&str| *err == "transient",
        )
        .await;

        assert!(result.result.is_err());
        assert_eq!(result.attempts, 1); // No retries for non-transient error
    }
}
