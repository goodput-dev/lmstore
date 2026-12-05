//! Leases in object storage: at most one holder at a time, across processes
//! and hosts that share the store.
//!
//! A lease named `n` is a sequence of generation objects
//! `_leases/{n}/{generation:020}`, each a small JSON record (holder, expiry).
//! The newest generation is the current state. Every change (acquire, renew,
//! take over an expired lease, release) creates the next generation with
//! [`ObjectStorage::put_if_absent`], so when several contenders race for the
//! same generation exactly one wins; the others see the winner's record.
//!
//! Expiry uses wall-clock time, so hosts need clocks that agree to within
//! [`CLOCK_SKEW_ALLOWANCE`]. A holder treats its lease as valid only until
//! `expires_at - CLOCK_SKEW_ALLOWANCE` (see [`Lease::is_valid`]); contenders
//! take over only after `expires_at + CLOCK_SKEW_ALLOWANCE`. A holder that
//! stalls past expiry (long GC pause, suspended VM) must not keep acting on
//! the lease: callers check [`Lease::is_valid`] between steps, and the steps
//! themselves commit through the manifest's compare-and-swap, so even a stale
//! holder cannot corrupt the manifest.

use crate::backend::ObjectStorage;
use bytes::Bytes;
use chrono::{DateTime, Duration, Utc};
use lmql_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// Prefix of all lease objects.
pub const LEASE_PREFIX: &str = "_leases/";

/// Clock disagreement between hosts that leases tolerate.
pub const CLOCK_SKEW_ALLOWANCE: Duration = Duration::seconds(5);

/// Name of the lease that serialises storage maintenance (compaction,
/// retention, blob GC, index repair and backfill) across servers and CLIs.
pub const MAINTENANCE_LEASE: &str = "maintenance";

/// Generations kept behind the current one (older ones are deleted).
const KEPT_GENERATIONS: u64 = 4;

/// One generation of a lease.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LeaseRecord {
    pub holder: String,
    pub generation: u64,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Set by an explicit release: free for anyone immediately.
    #[serde(default)]
    pub released: bool,
}

impl LeaseRecord {
    /// Whether another contender may take the lease over at `now`.
    pub fn is_free(&self, now: DateTime<Utc>) -> bool {
        self.released || now > self.expires_at + CLOCK_SKEW_ALLOWANCE
    }
}

fn generation_key(name: &str, generation: u64) -> String {
    format!("{}{}/{:020}", LEASE_PREFIX, name, generation)
}

/// The newest generation of lease `name`, if any.
pub async fn current_record(
    storage: &dyn ObjectStorage,
    name: &str,
) -> Result<Option<LeaseRecord>> {
    let prefix = format!("{}{}/", LEASE_PREFIX, name);
    let mut generations: Vec<u64> = storage
        .list(&prefix)
        .await?
        .iter()
        .filter_map(|k| k.strip_prefix(&prefix)?.parse().ok())
        .collect();
    generations.sort_unstable();
    // Walk down from the newest: a generation can be cleaned up between the
    // list and the read.
    for generation in generations.into_iter().rev() {
        match storage.get(&generation_key(name, generation)).await {
            Ok(data) => {
                let record: LeaseRecord = serde_json::from_slice(&data)
                    .map_err(|e| Error::Serialization(format!("lease {}: {}", name, e)))?;
                return Ok(Some(record));
            }
            Err(Error::SegmentNotFound { .. }) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// A held lease.
pub struct Lease {
    storage: Arc<dyn ObjectStorage>,
    name: String,
    holder: String,
    ttl: Duration,
    state: Mutex<LeaseRecord>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("name", &self.name)
            .field("record", &*self.state.lock().unwrap())
            .finish()
    }
}

impl Lease {
    /// Try once to acquire lease `name` for `holder`.
    ///
    /// Succeeds when the lease does not exist, is released, has expired, or
    /// is already held by `holder` (a restarted process reclaims its own
    /// lease). Returns `Ok(Err(record))` with the current holder otherwise.
    pub async fn try_acquire(
        storage: Arc<dyn ObjectStorage>,
        name: &str,
        holder: &str,
        ttl: Duration,
    ) -> Result<std::result::Result<Lease, LeaseRecord>> {
        // A few rounds: losing a race means re-reading the winner's record.
        for _ in 0..8 {
            let now = Utc::now();
            let current = current_record(&*storage, name).await?;
            let next_generation = match &current {
                None => 1,
                Some(r) if r.holder == holder || r.is_free(now) => r.generation + 1,
                Some(r) => return Ok(Err(r.clone())),
            };
            let record = LeaseRecord {
                holder: holder.to_string(),
                generation: next_generation,
                acquired_at: now,
                expires_at: now + ttl,
                released: false,
            };
            if write_generation(&*storage, name, &record).await? {
                let lease = Lease {
                    storage,
                    name: name.to_string(),
                    holder: holder.to_string(),
                    ttl,
                    state: Mutex::new(record),
                };
                lease.cleanup_old().await;
                return Ok(Ok(lease));
            }
        }
        match current_record(&*storage, name).await? {
            Some(r) => Ok(Err(r)),
            None => Err(Error::Conflict {
                reason: format!("lease {} is contended", name),
            }),
        }
    }

    /// Acquire, retrying every `poll` until `wait` has passed.
    pub async fn acquire_within(
        storage: Arc<dyn ObjectStorage>,
        name: &str,
        holder: &str,
        ttl: Duration,
        wait: std::time::Duration,
        poll: std::time::Duration,
    ) -> Result<std::result::Result<Lease, LeaseRecord>> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match Self::try_acquire(storage.clone(), name, holder, ttl).await? {
                Ok(lease) => return Ok(Ok(lease)),
                Err(record) if tokio::time::Instant::now() + poll > deadline => {
                    return Ok(Err(record))
                }
                Err(_) => tokio::time::sleep(poll).await,
            }
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn holder(&self) -> &str {
        &self.holder
    }

    pub fn record(&self) -> LeaseRecord {
        self.state.lock().unwrap().clone()
    }

    /// Whether the holder may still act on the lease (expiry minus the clock
    /// skew allowance has not passed).
    pub fn is_valid(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.released && Utc::now() < state.expires_at - CLOCK_SKEW_ALLOWANCE
    }

    /// Fail with [`Error::Conflict`] unless the lease is still valid.
    pub fn ensure_valid(&self) -> Result<()> {
        if self.is_valid() {
            Ok(())
        } else {
            Err(Error::Conflict {
                reason: format!("lease {} expired or was lost", self.name),
            })
        }
    }

    /// Extend the lease by its ttl. Returns `false` (and the lease becomes
    /// invalid) if it was lost: another holder took it over after expiry.
    pub async fn renew(&self) -> Result<bool> {
        let current = self.record();
        if current.released {
            return Ok(false);
        }
        let now = Utc::now();
        let next = LeaseRecord {
            generation: current.generation + 1,
            expires_at: now + self.ttl,
            ..current.clone()
        };
        if write_generation(&*self.storage, &self.name, &next).await? {
            *self.state.lock().unwrap() = next;
            self.cleanup_old().await;
            Ok(true)
        } else {
            // Someone else wrote the next generation: we no longer hold it.
            self.state.lock().unwrap().released = true;
            Ok(false)
        }
    }

    /// Give the lease up so others can take it at once.
    pub async fn release(&self) -> Result<()> {
        let current = self.record();
        if current.released {
            return Ok(());
        }
        let next = LeaseRecord {
            generation: current.generation + 1,
            expires_at: Utc::now(),
            released: true,
            ..current
        };
        self.state.lock().unwrap().released = true;
        let mut next = next;
        // A renewal still in flight may have taken the generation: release
        // on top of it. Losing to another holder means nothing to release.
        for _ in 0..4 {
            if write_generation(&*self.storage, &self.name, &next).await? {
                return Ok(());
            }
            match current_record(&*self.storage, &self.name).await? {
                Some(r) if r.holder == self.holder && !r.released => {
                    next.generation = r.generation + 1;
                }
                _ => return Ok(()),
            }
        }
        Ok(())
    }

    /// Renew in the background every ttl/3 until the returned handle is
    /// dropped or aborted, or the lease is lost.
    pub fn keep_alive(self: &Arc<Self>) -> KeepAlive {
        let lease = Arc::clone(self);
        let period = (self.ttl / 3)
            .to_std()
            .unwrap_or(std::time::Duration::from_secs(1))
            .max(std::time::Duration::from_millis(50));
        let handle = tokio::spawn(async move {
            loop {
                tokio::time::sleep(period).await;
                match lease.renew().await {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!(lease = %lease.name, "lease lost to another holder");
                        return;
                    }
                    // Transient storage error: the lease stays valid until
                    // expiry; try again next period.
                    Err(e) => {
                        tracing::warn!(lease = %lease.name, error = %e, "lease renewal failed")
                    }
                }
            }
        });
        KeepAlive(handle)
    }

    async fn cleanup_old(&self) {
        let generation = self.state.lock().unwrap().generation;
        if generation <= KEPT_GENERATIONS {
            return;
        }
        let prefix = format!("{}{}/", LEASE_PREFIX, self.name);
        if let Ok(keys) = self.storage.list(&prefix).await {
            for key in keys {
                let old = key
                    .strip_prefix(&prefix)
                    .and_then(|g| g.parse::<u64>().ok())
                    .is_some_and(|g| g + KEPT_GENERATIONS < generation);
                if old {
                    let _ = self.storage.delete(&key).await;
                }
            }
        }
    }
}

/// Background renewal of a lease; stops when dropped.
pub struct KeepAlive(tokio::task::JoinHandle<()>);

impl Drop for KeepAlive {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn write_generation(
    storage: &dyn ObjectStorage,
    name: &str,
    record: &LeaseRecord,
) -> Result<bool> {
    let data = serde_json::to_vec(record).map_err(|e| Error::Serialization(e.to_string()))?;
    storage
        .put_if_absent(&generation_key(name, record.generation), Bytes::from(data))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{LocalFsBackend, MemoryBackend};

    async fn exclusive(storage: Arc<dyn ObjectStorage>) {
        let ttl = Duration::seconds(30);
        let a = Lease::try_acquire(storage.clone(), "m", "a", ttl)
            .await
            .unwrap()
            .expect("a acquires a free lease");
        assert!(a.is_valid());
        let held = Lease::try_acquire(storage.clone(), "m", "b", ttl)
            .await
            .unwrap()
            .expect_err("b must not acquire a held lease");
        assert_eq!(held.holder, "a");

        assert!(a.renew().await.unwrap());
        a.release().await.unwrap();
        let b = Lease::try_acquire(storage.clone(), "m", "b", ttl)
            .await
            .unwrap()
            .expect("released lease is free");
        assert_eq!(b.record().holder, "b");
    }

    #[tokio::test]
    async fn lease_is_exclusive_memory() {
        exclusive(Arc::new(MemoryBackend::new())).await;
    }

    #[tokio::test]
    async fn lease_is_exclusive_local_fs() {
        let dir = tempfile::TempDir::new().unwrap();
        exclusive(Arc::new(LocalFsBackend::new(dir.path()).await.unwrap())).await;
    }

    #[tokio::test]
    async fn expired_lease_is_taken_over_and_old_holder_loses_it() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        // ttl shorter than the skew allowance: expires (for others) quickly.
        let a = Lease::try_acquire(storage.clone(), "m", "a", Duration::milliseconds(10))
            .await
            .unwrap()
            .unwrap();
        assert!(!a.is_valid(), "holder stops acting before expiry - skew");
        // Not yet free for others (expiry + skew allowance).
        assert!(
            Lease::try_acquire(storage.clone(), "m", "b", Duration::seconds(30))
                .await
                .unwrap()
                .is_err()
        );
        // Pretend time passed: rewrite the current generation as expired long ago.
        let mut record = a.record();
        record.generation += 1;
        record.expires_at = Utc::now() - Duration::minutes(5);
        assert!(write_generation(&*storage, "m", &record).await.unwrap());
        let b = Lease::try_acquire(storage.clone(), "m", "b", Duration::seconds(30))
            .await
            .unwrap()
            .expect("expired lease is taken over");
        assert!(b.is_valid());
        // The old holder's renewal loses the race and marks the lease lost.
        assert!(!a.renew().await.unwrap());
        assert!(!a.is_valid());
    }

    #[tokio::test]
    async fn concurrent_contenders_get_one_winner() {
        let dir = tempfile::TempDir::new().unwrap();
        let storage: Arc<dyn ObjectStorage> =
            Arc::new(LocalFsBackend::new(dir.path()).await.unwrap());
        let mut tasks = Vec::new();
        for i in 0..16 {
            let storage = storage.clone();
            tasks.push(tokio::spawn(async move {
                Lease::try_acquire(storage, "m", &format!("h{}", i), Duration::seconds(30))
                    .await
                    .unwrap()
                    .is_ok()
            }));
        }
        let mut winners = 0;
        for t in tasks {
            if t.await.unwrap() {
                winners += 1;
            }
        }
        assert_eq!(winners, 1);
    }

    #[tokio::test]
    async fn old_generations_are_cleaned_up() {
        let storage: Arc<dyn ObjectStorage> = Arc::new(MemoryBackend::new());
        let a = Lease::try_acquire(storage.clone(), "m", "a", Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        for _ in 0..20 {
            assert!(a.renew().await.unwrap());
        }
        let left = storage.list("_leases/m/").await.unwrap().len() as u64;
        assert!(left <= KEPT_GENERATIONS + 1, "{} generations left", left);
        assert_eq!(
            current_record(&*storage, "m")
                .await
                .unwrap()
                .unwrap()
                .generation,
            21
        );
    }
}
