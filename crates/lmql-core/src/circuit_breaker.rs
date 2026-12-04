//! Circuit Breaker Pattern Implementation
//!
//! Protects external service calls (Redis, S3) from cascading failures.
//! The circuit breaker has three states:
//! - Closed: Normal operation, requests flow through
//! - Open: Failures exceeded threshold, requests fail fast
//! - HalfOpen: Testing if service recovered, limited requests allowed

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::{debug, info, warn};

/// Circuit breaker states
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CircuitState {
    /// Circuit is closed, requests flow through normally
    Closed = 0,
    /// Circuit is open, requests fail fast
    Open = 1,
    /// Circuit is half-open, testing recovery
    HalfOpen = 2,
}

impl From<u8> for CircuitState {
    fn from(value: u8) -> Self {
        match value {
            0 => CircuitState::Closed,
            1 => CircuitState::Open,
            2 => CircuitState::HalfOpen,
            _ => CircuitState::Closed,
        }
    }
}

/// Circuit breaker configuration
#[derive(Debug, Clone)]
pub struct CircuitBreakerConfig {
    /// Number of failures before opening the circuit
    pub failure_threshold: u32,
    /// Number of successes in half-open state to close the circuit
    pub success_threshold: u32,
    /// How long to wait before transitioning from open to half-open
    pub timeout: Duration,
    /// Name for logging/metrics
    pub name: String,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            success_threshold: 3,
            timeout: Duration::from_secs(30),
            name: "default".to_string(),
        }
    }
}

/// Circuit breaker errors
#[derive(Error, Debug)]
pub enum CircuitBreakerError<E> {
    /// Circuit is open, request rejected
    #[error("Circuit breaker '{name}' is open, request rejected")]
    CircuitOpen { name: String },

    /// The underlying operation failed
    #[error("Operation failed: {0}")]
    OperationFailed(#[source] E),
}

/// Circuit breaker for protecting external service calls
pub struct CircuitBreaker {
    config: CircuitBreakerConfig,
    state: AtomicU8,
    failure_count: AtomicU32,
    success_count: AtomicU32,
    last_failure_time: AtomicU64,
    start_time: Instant,
}

impl CircuitBreaker {
    /// Create a new circuit breaker with the given configuration
    pub fn new(config: CircuitBreakerConfig) -> Self {
        info!(
            name = %config.name,
            failure_threshold = config.failure_threshold,
            success_threshold = config.success_threshold,
            timeout_secs = config.timeout.as_secs(),
            "Circuit breaker created"
        );

        Self {
            config,
            state: AtomicU8::new(CircuitState::Closed as u8),
            failure_count: AtomicU32::new(0),
            success_count: AtomicU32::new(0),
            last_failure_time: AtomicU64::new(0),
            start_time: Instant::now(),
        }
    }

    /// Create a circuit breaker with default configuration and a name
    pub fn with_name(name: impl Into<String>) -> Self {
        Self::new(CircuitBreakerConfig {
            name: name.into(),
            ..Default::default()
        })
    }

    /// Get the current state of the circuit breaker
    pub fn state(&self) -> CircuitState {
        self.check_state_transition();
        CircuitState::from(self.state.load(Ordering::SeqCst))
    }

    /// Get the circuit breaker name
    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// Check if the circuit allows requests
    pub fn is_closed(&self) -> bool {
        self.state() == CircuitState::Closed
    }

    /// Check if the circuit is open (rejecting requests)
    pub fn is_open(&self) -> bool {
        self.state() == CircuitState::Open
    }

    /// Execute an operation through the circuit breaker
    pub async fn call<F, T, E, Fut>(&self, operation: F) -> Result<T, CircuitBreakerError<E>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        // Check state and possibly transition
        self.check_state_transition();

        let current_state = CircuitState::from(self.state.load(Ordering::SeqCst));

        match current_state {
            CircuitState::Closed => {
                // Normal operation
                self.execute_and_record(operation).await
            }
            CircuitState::Open => {
                // Reject request
                debug!(
                    name = %self.config.name,
                    "Circuit open, rejecting request"
                );
                Err(CircuitBreakerError::CircuitOpen {
                    name: self.config.name.clone(),
                })
            }
            CircuitState::HalfOpen => {
                // Allow limited requests for testing
                self.execute_and_record(operation).await
            }
        }
    }

    /// Execute operation and record result
    async fn execute_and_record<F, T, E, Fut>(
        &self,
        operation: F,
    ) -> Result<T, CircuitBreakerError<E>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        match operation().await {
            Ok(result) => {
                self.record_success();
                Ok(result)
            }
            Err(e) => {
                self.record_failure();
                Err(CircuitBreakerError::OperationFailed(e))
            }
        }
    }

    /// Record a successful operation
    fn record_success(&self) {
        let current_state = CircuitState::from(self.state.load(Ordering::SeqCst));

        match current_state {
            CircuitState::Closed => {
                // Reset failure count on success
                self.failure_count.store(0, Ordering::SeqCst);
            }
            CircuitState::HalfOpen => {
                // Count successes in half-open state
                let successes = self.success_count.fetch_add(1, Ordering::SeqCst) + 1;
                if successes >= self.config.success_threshold {
                    info!(
                        name = %self.config.name,
                        successes = successes,
                        "Circuit breaker closing after successful recovery"
                    );
                    self.transition_to(CircuitState::Closed);
                }
            }
            CircuitState::Open => {
                // Should not happen, but handle gracefully
            }
        }
    }

    /// Record a failed operation
    fn record_failure(&self) {
        let current_state = CircuitState::from(self.state.load(Ordering::SeqCst));

        // Update last failure time
        let elapsed = self.start_time.elapsed().as_millis() as u64;
        self.last_failure_time.store(elapsed, Ordering::SeqCst);

        match current_state {
            CircuitState::Closed => {
                let failures = self.failure_count.fetch_add(1, Ordering::SeqCst) + 1;
                if failures >= self.config.failure_threshold {
                    warn!(
                        name = %self.config.name,
                        failures = failures,
                        threshold = self.config.failure_threshold,
                        "Circuit breaker opening due to failures"
                    );
                    self.transition_to(CircuitState::Open);
                }
            }
            CircuitState::HalfOpen => {
                // Single failure in half-open state reopens circuit
                warn!(
                    name = %self.config.name,
                    "Circuit breaker reopening after failure in half-open state"
                );
                self.transition_to(CircuitState::Open);
            }
            CircuitState::Open => {
                // Already open, just update failure time
            }
        }
    }

    /// Check if state should transition (open -> half-open after timeout)
    fn check_state_transition(&self) {
        let current_state = CircuitState::from(self.state.load(Ordering::SeqCst));

        if current_state == CircuitState::Open {
            let last_failure = self.last_failure_time.load(Ordering::SeqCst);
            let elapsed = self.start_time.elapsed().as_millis() as u64;
            let time_since_failure = Duration::from_millis(elapsed - last_failure);

            if time_since_failure >= self.config.timeout {
                info!(
                    name = %self.config.name,
                    timeout_secs = self.config.timeout.as_secs(),
                    "Circuit breaker transitioning to half-open"
                );
                self.transition_to(CircuitState::HalfOpen);
            }
        }
    }

    /// Transition to a new state
    fn transition_to(&self, new_state: CircuitState) {
        self.state.store(new_state as u8, Ordering::SeqCst);

        // Reset counters on state transition
        match new_state {
            CircuitState::Closed => {
                self.failure_count.store(0, Ordering::SeqCst);
                self.success_count.store(0, Ordering::SeqCst);
            }
            CircuitState::Open => {
                self.success_count.store(0, Ordering::SeqCst);
            }
            CircuitState::HalfOpen => {
                self.success_count.store(0, Ordering::SeqCst);
                self.failure_count.store(0, Ordering::SeqCst);
            }
        }
    }

    /// Manually reset the circuit breaker to closed state
    pub fn reset(&self) {
        info!(name = %self.config.name, "Circuit breaker manually reset");
        self.transition_to(CircuitState::Closed);
    }

    /// Get metrics for this circuit breaker
    pub fn metrics(&self) -> CircuitBreakerMetrics {
        CircuitBreakerMetrics {
            name: self.config.name.clone(),
            state: self.state(),
            failure_count: self.failure_count.load(Ordering::SeqCst),
            success_count: self.success_count.load(Ordering::SeqCst),
        }
    }
}

/// Metrics snapshot for a circuit breaker
#[derive(Debug, Clone)]
pub struct CircuitBreakerMetrics {
    pub name: String,
    pub state: CircuitState,
    pub failure_count: u32,
    pub success_count: u32,
}

impl CircuitBreakerMetrics {
    /// Get state as a string for metrics/logging
    pub fn state_str(&self) -> &'static str {
        match self.state {
            CircuitState::Closed => "closed",
            CircuitState::Open => "open",
            CircuitState::HalfOpen => "half_open",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn test_circuit_breaker_closed_state() {
        let cb = CircuitBreaker::with_name("test");
        assert!(cb.is_closed());
        assert!(!cb.is_open());
    }

    #[tokio::test]
    async fn test_circuit_breaker_opens_on_failures() {
        let config = CircuitBreakerConfig {
            failure_threshold: 3,
            success_threshold: 2,
            timeout: Duration::from_millis(100),
            name: "test".to_string(),
        };
        let cb = CircuitBreaker::new(config);

        // Simulate failures
        for _ in 0..3 {
            let result: Result<(), CircuitBreakerError<&str>> =
                cb.call(|| async { Err("error") }).await;
            assert!(matches!(
                result,
                Err(CircuitBreakerError::OperationFailed(_))
            ));
        }

        // Circuit should now be open
        assert!(cb.is_open());

        // Next request should fail fast
        let result: Result<(), CircuitBreakerError<&str>> = cb.call(|| async { Ok(()) }).await;
        assert!(matches!(
            result,
            Err(CircuitBreakerError::CircuitOpen { .. })
        ));
    }

    #[tokio::test]
    async fn test_circuit_breaker_half_open_recovery() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            success_threshold: 2,
            timeout: Duration::from_millis(50),
            name: "test".to_string(),
        };
        let cb = CircuitBreaker::new(config);

        // Open the circuit
        for _ in 0..2 {
            let _: Result<(), _> = cb.call(|| async { Err::<(), _>("error") }).await;
        }
        assert!(cb.is_open());

        // Wait for timeout
        tokio::time::sleep(Duration::from_millis(60)).await;

        // Should be half-open now
        assert_eq!(cb.state(), CircuitState::HalfOpen);

        // Successful requests should close it
        for _ in 0..2 {
            let result: Result<i32, CircuitBreakerError<&str>> = cb.call(|| async { Ok(42) }).await;
            assert!(result.is_ok());
        }

        assert!(cb.is_closed());
    }

    #[tokio::test]
    async fn test_circuit_breaker_resets_on_success() {
        let config = CircuitBreakerConfig {
            failure_threshold: 3,
            success_threshold: 1,
            timeout: Duration::from_secs(30),
            name: "test".to_string(),
        };
        let cb = CircuitBreaker::new(config);

        // Two failures
        let _: Result<(), _> = cb.call(|| async { Err::<(), _>("error") }).await;
        let _: Result<(), _> = cb.call(|| async { Err::<(), _>("error") }).await;

        // One success should reset counter
        let _: Result<i32, _> = cb.call(|| async { Ok::<i32, &str>(42) }).await;

        // Two more failures shouldn't open circuit (only 2 consecutive)
        let _: Result<(), _> = cb.call(|| async { Err::<(), _>("error") }).await;
        let _: Result<(), _> = cb.call(|| async { Err::<(), _>("error") }).await;

        assert!(cb.is_closed());
    }

    #[tokio::test]
    async fn test_circuit_breaker_thread_safety() {
        let cb = Arc::new(CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 100,
            success_threshold: 10,
            timeout: Duration::from_secs(30),
            name: "concurrent".to_string(),
        }));

        let handles: Vec<_> = (0..10)
            .map(|_| {
                let cb = cb.clone();
                tokio::spawn(async move {
                    for _ in 0..10 {
                        let _: Result<i32, _> = cb.call(|| async { Ok::<i32, &str>(42) }).await;
                    }
                })
            })
            .collect();

        for h in handles {
            h.await.unwrap();
        }

        assert!(cb.is_closed());
    }

    #[test]
    fn test_metrics() {
        let cb = CircuitBreaker::with_name("metrics-test");
        let metrics = cb.metrics();

        assert_eq!(metrics.name, "metrics-test");
        assert_eq!(metrics.state, CircuitState::Closed);
        assert_eq!(metrics.state_str(), "closed");
    }
}
