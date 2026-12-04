//! Worker draining for rolling restarts
//!
//! This module provides a state machine for gracefully draining workers
//! before shutdown. It enables rolling restarts by:
//! - Tracking in-flight requests
//! - Providing readiness probes for load balancers
//! - Waiting for requests to complete before shutdown

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, RwLock};
use tracing::{debug, info, warn};

/// Drain state machine
#[derive(Debug, Clone)]
pub enum DrainState {
    /// Normal operation - accepting requests
    Active,
    /// Draining - rejecting new connections, completing in-flight
    Draining {
        started_at: Instant,
        timeout: Duration,
    },
    /// Drained - safe to shut down
    Drained,
}

impl DrainState {
    /// Check if currently active (accepting requests)
    pub fn is_active(&self) -> bool {
        matches!(self, DrainState::Active)
    }

    /// Check if draining or drained
    pub fn is_draining(&self) -> bool {
        matches!(self, DrainState::Draining { .. } | DrainState::Drained)
    }
}

/// Result of a drain operation
#[derive(Debug, Clone)]
pub struct DrainResult {
    /// Number of in-flight requests that completed
    pub in_flight_completed: u64,
    /// Number of in-flight requests that timed out
    pub in_flight_timed_out: u64,
    /// Total drain duration
    pub drain_duration: Duration,
}

/// Manager for coordinating graceful shutdown
#[derive(Debug)]
pub struct DrainManager {
    /// Current drain state
    state: RwLock<DrainState>,
    /// Number of in-flight requests
    in_flight: AtomicU64,
    /// Notification channel for drain completion
    notify: broadcast::Sender<()>,
}

impl Default for DrainManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DrainManager {
    /// Create a new drain manager in active state
    pub fn new() -> Self {
        let (notify, _) = broadcast::channel(1);
        Self {
            state: RwLock::new(DrainState::Active),
            in_flight: AtomicU64::new(0),
            notify,
        }
    }

    /// Check if the worker is ready to accept requests
    ///
    /// Returns true if active, false if draining or drained.
    /// Used by readiness probes.
    pub async fn is_ready(&self) -> bool {
        let state = self.state.read().await;
        state.is_active()
    }

    /// Check if currently draining
    pub async fn is_draining(&self) -> bool {
        let state = self.state.read().await;
        state.is_draining()
    }

    /// Get the current drain state
    pub async fn state(&self) -> DrainState {
        self.state.read().await.clone()
    }

    /// Get current in-flight request count
    pub fn in_flight_count(&self) -> u64 {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Increment in-flight request count
    ///
    /// Call this when a request starts.
    pub fn request_started(&self) {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
    }

    /// Decrement in-flight request count
    ///
    /// Call this when a request completes.
    pub fn request_completed(&self) {
        let prev = self.in_flight.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 {
            // Last request completed, notify waiters
            let _ = self.notify.send(());
        }
    }

    /// Start draining with a timeout
    ///
    /// After calling this:
    /// - `is_ready()` will return false
    /// - New requests should be rejected with 503
    /// - In-flight requests continue until complete or timeout
    pub async fn start_drain(&self, timeout: Duration) -> Result<(), DrainError> {
        let mut state = self.state.write().await;

        match *state {
            DrainState::Active => {
                info!(
                    timeout_secs = timeout.as_secs(),
                    in_flight = self.in_flight_count(),
                    "Starting drain"
                );
                *state = DrainState::Draining {
                    started_at: Instant::now(),
                    timeout,
                };
                Ok(())
            }
            DrainState::Draining { .. } => Err(DrainError::AlreadyDraining),
            DrainState::Drained => Err(DrainError::AlreadyDrained),
        }
    }

    /// Wait for drain to complete
    ///
    /// Returns when either:
    /// - All in-flight requests complete
    /// - Timeout expires
    pub async fn wait_for_drain(&self) -> DrainResult {
        let (started_at, timeout) = {
            let state = self.state.read().await;
            match *state {
                DrainState::Draining {
                    started_at,
                    timeout,
                } => (started_at, timeout),
                DrainState::Active => {
                    warn!("wait_for_drain called while active, returning immediately");
                    return DrainResult {
                        in_flight_completed: 0,
                        in_flight_timed_out: 0,
                        drain_duration: Duration::ZERO,
                    };
                }
                DrainState::Drained => {
                    debug!("Already drained");
                    return DrainResult {
                        in_flight_completed: 0,
                        in_flight_timed_out: 0,
                        drain_duration: Duration::ZERO,
                    };
                }
            }
        };

        let initial_in_flight = self.in_flight_count();
        let mut rx = self.notify.subscribe();

        // Wait for either all requests to complete or timeout
        let remaining = timeout.saturating_sub(started_at.elapsed());
        let result = tokio::time::timeout(remaining, async {
            loop {
                if self.in_flight_count() == 0 {
                    break;
                }
                // Wait for notification or check periodically
                tokio::select! {
                    _ = rx.recv() => {
                        if self.in_flight_count() == 0 {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        })
        .await;

        let drain_duration = started_at.elapsed();
        let final_in_flight = self.in_flight_count();

        // Mark as drained
        {
            let mut state = self.state.write().await;
            *state = DrainState::Drained;
        }

        let (completed, timed_out) = if result.is_ok() {
            // All completed within timeout
            (initial_in_flight, 0)
        } else {
            // Timeout expired
            warn!(
                remaining = final_in_flight,
                timeout_secs = timeout.as_secs(),
                "Drain timeout expired with in-flight requests"
            );
            (
                initial_in_flight.saturating_sub(final_in_flight),
                final_in_flight,
            )
        };

        info!(
            completed = completed,
            timed_out = timed_out,
            duration_ms = drain_duration.as_millis(),
            "Drain complete"
        );

        DrainResult {
            in_flight_completed: completed,
            in_flight_timed_out: timed_out,
            drain_duration,
        }
    }

    /// Cancel draining and return to active state
    ///
    /// Only works if not yet drained.
    pub async fn cancel_drain(&self) -> Result<(), DrainError> {
        let mut state = self.state.write().await;
        match *state {
            DrainState::Active => Ok(()),
            DrainState::Draining { .. } => {
                info!("Drain cancelled, returning to active");
                *state = DrainState::Active;
                Ok(())
            }
            DrainState::Drained => Err(DrainError::AlreadyDrained),
        }
    }
}

/// Error during drain operations
#[derive(Debug, Clone, thiserror::Error)]
pub enum DrainError {
    #[error("already draining")]
    AlreadyDraining,
    #[error("already drained")]
    AlreadyDrained,
}

/// RAII guard for tracking in-flight requests
///
/// Automatically decrements the in-flight count when dropped.
pub struct InFlightGuard {
    manager: Arc<DrainManager>,
}

impl InFlightGuard {
    /// Create a new guard, incrementing the in-flight count
    pub fn new(manager: Arc<DrainManager>) -> Self {
        manager.request_started();
        Self { manager }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.manager.request_completed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_initial_state_is_active() {
        let manager = DrainManager::new();
        assert!(manager.is_ready().await);
        assert!(!manager.is_draining().await);
    }

    #[tokio::test]
    async fn test_drain_state_transitions() {
        let manager = DrainManager::new();

        // Start draining
        manager.start_drain(Duration::from_secs(60)).await.unwrap();
        assert!(!manager.is_ready().await);
        assert!(manager.is_draining().await);

        // Can't start draining again
        let result = manager.start_drain(Duration::from_secs(60)).await;
        assert!(matches!(result, Err(DrainError::AlreadyDraining)));
    }

    #[tokio::test]
    async fn test_in_flight_tracking() {
        let manager = DrainManager::new();
        assert_eq!(manager.in_flight_count(), 0);

        manager.request_started();
        assert_eq!(manager.in_flight_count(), 1);

        manager.request_started();
        assert_eq!(manager.in_flight_count(), 2);

        manager.request_completed();
        assert_eq!(manager.in_flight_count(), 1);

        manager.request_completed();
        assert_eq!(manager.in_flight_count(), 0);
    }

    #[tokio::test]
    async fn test_drain_waits_for_in_flight() {
        let manager = Arc::new(DrainManager::new());

        // Simulate in-flight requests
        manager.request_started();
        manager.request_started();

        // Start drain
        manager.start_drain(Duration::from_secs(5)).await.unwrap();

        // Complete requests in background
        let manager_clone = manager.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            manager_clone.request_completed();
            tokio::time::sleep(Duration::from_millis(100)).await;
            manager_clone.request_completed();
        });

        // Wait for drain
        let result = manager.wait_for_drain().await;
        assert_eq!(result.in_flight_completed, 2);
        assert_eq!(result.in_flight_timed_out, 0);
    }

    #[tokio::test]
    async fn test_drain_timeout() {
        let manager = Arc::new(DrainManager::new());

        // Simulate stuck request
        manager.request_started();

        // Start drain with short timeout
        manager
            .start_drain(Duration::from_millis(100))
            .await
            .unwrap();

        // Wait for drain (should timeout)
        let result = manager.wait_for_drain().await;
        assert_eq!(result.in_flight_completed, 0);
        assert_eq!(result.in_flight_timed_out, 1);
    }

    #[tokio::test]
    async fn test_in_flight_guard() {
        let manager = Arc::new(DrainManager::new());
        assert_eq!(manager.in_flight_count(), 0);

        {
            let _guard = InFlightGuard::new(manager.clone());
            assert_eq!(manager.in_flight_count(), 1);

            {
                let _guard2 = InFlightGuard::new(manager.clone());
                assert_eq!(manager.in_flight_count(), 2);
            }

            assert_eq!(manager.in_flight_count(), 1);
        }

        assert_eq!(manager.in_flight_count(), 0);
    }

    #[tokio::test]
    async fn test_cancel_drain() {
        let manager = DrainManager::new();

        // Start draining
        manager.start_drain(Duration::from_secs(60)).await.unwrap();
        assert!(!manager.is_ready().await);

        // Cancel
        manager.cancel_drain().await.unwrap();
        assert!(manager.is_ready().await);
    }
}
