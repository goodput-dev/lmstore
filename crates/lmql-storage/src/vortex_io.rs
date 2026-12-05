//! Vortex glue: sessions, runtimes and ranged reads over [`ObjectStorage`].
//!
//! Vortex drives its I/O and decode work through a runtime handle stored in
//! the `VortexSession`. Two kinds of session are used:
//!
//! - [`blocking_session`]: bound to a process-wide `CurrentThreadRuntime`.
//!   Synchronous APIs (`Segment::serialize` / `Segment::deserialize` on
//!   in-memory bytes) block on it from the calling thread. This works from
//!   inside or outside a Tokio runtime because the work never touches Tokio.
//! - [`tokio_session`]: bound to the current Tokio runtime. Async scans use it
//!   so that [`ObjectStorageReadAt`] can issue Tokio-based I/O (local files,
//!   S3 via `object_store`). Sessions are cached per Tokio runtime.
//!
//! [`ObjectStorageReadAt`] implements Vortex's `VortexReadAt` over any
//! [`ObjectStorage`], so opening a segment fetches only the tail (postscript +
//! footer) and then the byte ranges of the column chunks a scan needs.

use crate::backend::ObjectStorage;
use futures::future::BoxFuture;
use futures::FutureExt;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use vortex::array::buffer::BufferHandle;
use vortex::buffer::{Alignment, ByteBufferMut};
use vortex::error::{vortex_err, VortexResult};
use vortex::io::runtime::current::CurrentThreadRuntime;
use vortex::io::runtime::tokio::TokioRuntime;
use vortex::io::runtime::BlockingRuntime;
use vortex::io::session::RuntimeSessionExt;
use vortex::io::{CoalesceConfig, VortexReadAt};
use vortex::session::VortexSession;
use vortex::VortexSessionDefault;

static BLOCKING_RUNTIME: LazyLock<CurrentThreadRuntime> = LazyLock::new(CurrentThreadRuntime::new);

static BLOCKING_SESSION: LazyLock<VortexSession> =
    LazyLock::new(|| VortexSession::default().with_handle(BLOCKING_RUNTIME.handle()));

static TOKIO_SESSIONS: LazyLock<Mutex<HashMap<tokio::runtime::Id, VortexSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The process-wide runtime used by synchronous Vortex calls.
pub fn blocking_runtime() -> &'static CurrentThreadRuntime {
    &BLOCKING_RUNTIME
}

/// A session whose work runs on [`blocking_runtime`].
pub fn blocking_session() -> VortexSession {
    BLOCKING_SESSION.clone()
}

/// A session bound to the current Tokio runtime.
///
/// Falls back to the blocking session outside Tokio.
pub fn tokio_session() -> VortexSession {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return blocking_session();
    };
    let id = handle.id();
    let mut sessions = TOKIO_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    sessions
        .entry(id)
        .or_insert_with(|| VortexSession::default().with_handle(TokioRuntime::current()))
        .clone()
}

/// Run a future to completion on the blocking runtime.
pub fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    BLOCKING_RUNTIME.block_on(fut)
}

/// Convert an lmql error into a Vortex error.
pub fn to_vortex_err(e: lmql_core::Error) -> vortex::error::VortexError {
    vortex_err!("object storage: {}", e)
}

/// Convert a Vortex error into an lmql error.
pub fn from_vortex_err(context: &str, e: vortex::error::VortexError) -> lmql_core::Error {
    lmql_core::Error::Serialization(format!("{}: {}", context, e))
}

/// Byte counters for a [`ObjectStorageReadAt`].
#[derive(Debug, Default)]
pub struct ReadStats {
    /// Number of ranged reads issued.
    pub requests: AtomicU64,
    /// Total bytes fetched.
    pub bytes: AtomicU64,
}

impl ReadStats {
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// `VortexReadAt` over an [`ObjectStorage`] key, using ranged reads.
#[derive(Clone)]
pub struct ObjectStorageReadAt {
    storage: Arc<dyn ObjectStorage>,
    key: Arc<str>,
    size: Option<u64>,
    coalesce: CoalesceConfig,
    stats: Arc<ReadStats>,
    verifier: Option<Arc<crate::integrity::RangeVerifier>>,
}

impl ObjectStorageReadAt {
    pub fn new(storage: Arc<dyn ObjectStorage>, key: impl Into<String>) -> Self {
        Self {
            storage,
            key: Arc::from(key.into()),
            size: None,
            coalesce: CoalesceConfig::object_storage(),
            stats: Arc::new(ReadStats::default()),
            verifier: None,
        }
    }

    /// Verify every range read against the file's checksum table (see
    /// [`crate::integrity`]): reads are widened to whole checksummed ranges.
    pub fn with_verifier(mut self, verifier: Arc<crate::integrity::RangeVerifier>) -> Self {
        self.verifier = Some(verifier);
        self
    }

    /// Provide the object size up front (saves a `HEAD`).
    pub fn with_size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    /// Override request coalescing.
    pub fn with_coalesce_config(mut self, config: CoalesceConfig) -> Self {
        self.coalesce = config;
        self
    }

    /// Byte/request counters (shared across clones).
    pub fn stats(&self) -> Arc<ReadStats> {
        self.stats.clone()
    }
}

impl VortexReadAt for ObjectStorageReadAt {
    fn uri(&self) -> Option<&Arc<str>> {
        Some(&self.key)
    }

    fn coalesce_config(&self) -> Option<CoalesceConfig> {
        Some(self.coalesce)
    }

    fn concurrency(&self) -> usize {
        16
    }

    fn size(&self) -> BoxFuture<'static, VortexResult<u64>> {
        if let Some(size) = self.size {
            return futures::future::ready(Ok(size)).boxed();
        }
        let storage = self.storage.clone();
        let key = self.key.clone();
        async move { storage.size(&key).await.map_err(to_vortex_err) }.boxed()
    }

    fn read_at(
        &self,
        offset: u64,
        length: usize,
        alignment: Alignment,
    ) -> BoxFuture<'static, VortexResult<BufferHandle>> {
        let storage = self.storage.clone();
        let key = self.key.clone();
        let stats = self.stats.clone();
        let verifier = self.verifier.clone();
        async move {
            let wanted = offset..offset + length as u64;
            // With a checksum table, fetch whole checksummed ranges.
            let fetch = match verifier.as_ref().and_then(|v| v.table()) {
                Some(Some(table)) => table.widen(wanted.clone()),
                _ => wanted.clone(),
            };
            let bytes = storage
                .get_range(&key, fetch.clone())
                .await
                .map_err(to_vortex_err)?;
            if bytes.len() as u64 != fetch.end - fetch.start {
                return Err(vortex_err!(
                    "short read from {}: wanted {} bytes at {}, got {}",
                    key,
                    fetch.end - fetch.start,
                    fetch.start,
                    bytes.len()
                ));
            }
            stats.requests.fetch_add(1, Ordering::Relaxed);
            stats.bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            if let Some(verifier) = &verifier {
                match verifier.table() {
                    Some(Some(table)) => {
                        table
                            .verify_within(fetch.start, &bytes)
                            .map_err(|e| vortex_err!("{}: {}", key, e))?;
                    }
                    Some(None) => {}
                    None => verifier.record_early(fetch.start, bytes.clone()),
                }
            }
            let start = (wanted.start - fetch.start) as usize;
            let mut buf = ByteBufferMut::with_capacity_aligned(length, alignment);
            buf.extend_from_slice(&bytes[start..start + length]);
            Ok(BufferHandle::new_host(buf.freeze()))
        }
        .boxed()
    }
}

/// The span id layout of a Vortex segment file, from its top-level schema.
pub fn id_layout(dtype: &vortex::dtype::DType) -> crate::columnar::IdLayout {
    match dtype.as_struct_fields_opt() {
        Some(fields) => {
            crate::columnar::IdLayout::detect(fields.names().iter().map(|n| n.as_ref()))
        }
        None => crate::columnar::IdLayout::Integer,
    }
}
