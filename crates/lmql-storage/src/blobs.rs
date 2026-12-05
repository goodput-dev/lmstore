//! Content-addressed media blobs.
//!
//! Segments never hold media bytes (see [`crate::media`]). Media payloads live
//! in object storage under a per-project prefix:
//!
//! ```text
//! blobs/{project_hash}/{sha256}            hot
//! archive/blobs/{project_hash}/{sha256}    after retention archives it
//! ```
//!
//! Blobs are content addressed and scoped per project, so writes are
//! idempotent (the same bytes in the same project are stored once) and
//! retention or project deletion only has to look at one project's prefix.

use crate::backend::ObjectStorage;
use crate::media::{MediaRef, MEDIA_ATTRIBUTE};
use crate::segment::{hex, project_hash};
use base64::Engine;
use bytes::Bytes;
use lmql_core::{AttributeValue, Error, Result, Span};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Top-level prefix for hot blobs.
pub const BLOB_PREFIX: &str = "blobs/";

/// Prefix that archived objects (segments and blobs) are moved under.
pub const ARCHIVE_PREFIX: &str = "archive/";

/// Default size above which inline media is moved to blob storage (64 KiB).
pub const DEFAULT_INLINE_MEDIA_THRESHOLD: usize = 64 * 1024;

/// A stored blob.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    /// Project that owns the blob.
    pub project: String,
    /// Lowercase hex SHA-256 of the bytes.
    pub sha256: String,
    /// MIME type supplied by the producer.
    pub mime: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Hot storage key (`blobs/{project_hash}/{sha256}`).
    pub key: String,
}

/// Prefix holding all hot blobs of a project.
pub fn project_blob_prefix(project: &str) -> String {
    format!("{}{}/", BLOB_PREFIX, project_hash(project))
}

/// Hot key of a blob.
pub fn blob_key(project: &str, sha256_hex: &str) -> String {
    format!("{}{}", project_blob_prefix(project), sha256_hex)
}

/// Archive key for any hot key (segment or blob).
pub fn archive_key(hot_key: &str) -> String {
    if hot_key.starts_with(ARCHIVE_PREFIX) {
        hot_key.to_string()
    } else {
        format!("{}{}", ARCHIVE_PREFIX, hot_key)
    }
}

/// Lowercase hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// A hot blob older than this is rewritten when it is stored again, so its
/// modification time shows that a (possibly unflushed) span references it.
/// Blob GC's grace period must be longer than this plus the longest time a
/// span can take from upload to segment flush.
pub const BLOB_REFRESH_AGE: chrono::Duration = chrono::Duration::hours(1);

/// Store `data` as a blob of `project`.
///
/// Content addressed, so storing the same bytes again is idempotent. The
/// hot copy is always present afterwards (an archived copy alone is not
/// enough: archived blobs follow archived segments), and a hot copy older
/// than [`BLOB_REFRESH_AGE`] is rewritten to refresh its modification time,
/// which protects it from blob GC until the span referencing it is flushed.
pub async fn put_blob(
    storage: &dyn ObjectStorage,
    project: &str,
    data: Bytes,
    mime: &str,
) -> Result<BlobRef> {
    let sha = sha256_hex(&data);
    let key = blob_key(project, &sha);
    let size_bytes = data.len() as u64;
    let fresh = if storage.exists(&key).await? {
        match storage.last_modified(&key).await? {
            Some(at) => chrono::Utc::now() - at < BLOB_REFRESH_AGE,
            // Unknown age: GC never collects it, nothing to refresh.
            None => true,
        }
    } else {
        false
    };
    if !fresh {
        storage.put(&key, data).await?;
    }
    Ok(BlobRef {
        project: project.to_string(),
        sha256: sha,
        mime: mime.to_string(),
        size_bytes,
        key,
    })
}

/// Fetch a blob (from the hot or archive location) and verify its hash.
pub async fn get_blob(storage: &dyn ObjectStorage, blob: &BlobRef) -> Result<Bytes> {
    get_blob_by_key(storage, &blob.key, Some(&blob.sha256)).await
}

/// Fetch a blob by its hot key, falling back to the archive location.
/// When `expected_sha256` is given the content is verified.
pub async fn get_blob_by_key(
    storage: &dyn ObjectStorage,
    key: &str,
    expected_sha256: Option<&str>,
) -> Result<Bytes> {
    let data = match storage.get(key).await {
        Ok(data) => data,
        Err(hot_err) => match storage.get(&archive_key(key)).await {
            Ok(data) => data,
            Err(_) => return Err(hot_err),
        },
    };
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(&data);
        if actual != expected {
            return Err(Error::ObjectStorageError {
                message: format!(
                    "blob {} is corrupted: expected sha256 {}, got {}",
                    key, expected, actual
                ),
            });
        }
    }
    Ok(data)
}

/// Move inline media payloads larger than `threshold` bytes out of a span.
///
/// Each such `lmql.media` entry is stored with [`put_blob`] and rewritten to
/// carry `blob_key`, `sha256` and `size_bytes` instead of `data_base64`.
/// Payloads at or below the threshold stay inline. Returns the number of
/// payloads offloaded. Entries whose base64 does not decode are left as is.
pub async fn offload_inline_media(
    storage: &dyn ObjectStorage,
    span: &mut Span,
    threshold: usize,
) -> Result<usize> {
    let mut media: Vec<MediaRef> = match span.attributes.get(MEDIA_ATTRIBUTE) {
        Some(AttributeValue::String(json)) if json.contains("data_base64") => {
            match serde_json::from_str(json) {
                Ok(media) => media,
                Err(_) => return Ok(0),
            }
        }
        _ => return Ok(0),
    };

    let mut offloaded = 0;
    for entry in &mut media {
        let Some(encoded) = entry.data_base64.as_deref() else {
            continue;
        };
        // base64 expands 3 bytes to 4; skip the decode for small payloads.
        if encoded.len() / 4 * 3 <= threshold {
            continue;
        }
        let Ok(data) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            continue;
        };
        if data.len() <= threshold {
            continue;
        }
        let blob = put_blob(storage, &span.project, Bytes::from(data), &entry.mime).await?;
        entry.sha256 = Some(blob.sha256);
        entry.size_bytes = Some(blob.size_bytes);
        entry.blob_key = Some(blob.key);
        entry.data_base64 = None;
        offloaded += 1;
    }

    if offloaded > 0 {
        let json =
            serde_json::to_string(&media).map_err(|e| Error::Serialization(e.to_string()))?;
        span.attributes
            .insert(MEDIA_ATTRIBUTE.to_string(), AttributeValue::String(json));
    }
    Ok(offloaded)
}

/// Apply [`offload_inline_media`] to a batch. Returns payloads offloaded.
pub async fn offload_inline_media_batch(
    storage: &dyn ObjectStorage,
    spans: &mut [Span],
    threshold: usize,
) -> Result<usize> {
    let mut total = 0;
    for span in spans.iter_mut() {
        total += offload_inline_media(storage, span, threshold).await?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MemoryBackend;
    use crate::media::span_media;

    #[tokio::test]
    async fn test_put_get_blob_is_idempotent_and_scoped() {
        let storage = MemoryBackend::new();
        let a = put_blob(&storage, "p1", Bytes::from_static(b"img"), "image/png")
            .await
            .unwrap();
        let b = put_blob(&storage, "p1", Bytes::from_static(b"img"), "image/png")
            .await
            .unwrap();
        let c = put_blob(&storage, "p2", Bytes::from_static(b"img"), "image/png")
            .await
            .unwrap();
        assert_eq!(a, b);
        assert_ne!(a.key, c.key);
        assert!(a.key.starts_with(&project_blob_prefix("p1")));
        assert_eq!(storage.list(BLOB_PREFIX).await.unwrap().len(), 2);
        assert_eq!(
            get_blob(&storage, &a).await.unwrap(),
            Bytes::from_static(b"img")
        );

        // Archived blobs are still readable.
        storage.copy(&a.key, &archive_key(&a.key)).await.unwrap();
        storage.delete(&a.key).await.unwrap();
        assert_eq!(
            get_blob(&storage, &a).await.unwrap(),
            Bytes::from_static(b"img")
        );

        // Corruption is detected.
        storage
            .put(&archive_key(&a.key), Bytes::from_static(b"bad"))
            .await
            .unwrap();
        assert!(get_blob(&storage, &a).await.is_err());
    }

    #[tokio::test]
    async fn test_inline_media_is_offloaded_above_threshold() {
        let storage = MemoryBackend::new();
        let big = vec![7u8; 4096];
        let small = vec![1u8; 16];
        let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
        let media = serde_json::json!([
            {"direction": "input", "mime": "image/png", "data_base64": b64(&big)},
            {"direction": "output", "mime": "audio/wav", "data_base64": b64(&small)},
        ]);
        let mut span = Span::new("op", "proj").with_attribute(MEDIA_ATTRIBUTE, media.to_string());

        let n = offload_inline_media(&storage, &mut span, 1024)
            .await
            .unwrap();
        assert_eq!(n, 1);
        let refs = span_media(&span);
        assert_eq!(refs.len(), 2);
        assert!(refs[0].data_base64.is_none());
        assert_eq!(refs[0].size_bytes, Some(4096));
        assert_eq!(refs[0].sha256.as_deref(), Some(sha256_hex(&big).as_str()));
        let key = refs[0].blob_key.clone().unwrap();
        assert_eq!(key, blob_key("proj", &sha256_hex(&big)));
        assert_eq!(
            get_blob_by_key(&storage, &key, refs[0].sha256.as_deref())
                .await
                .unwrap()
                .len(),
            4096
        );
        // Small payload stays inline.
        assert!(refs[1].data_base64.is_some());
        assert!(refs[1].blob_key.is_none());

        // Spans without inline media are untouched.
        let mut plain = Span::new("op", "proj");
        assert_eq!(
            offload_inline_media(&storage, &mut plain, 0).await.unwrap(),
            0
        );
        assert!(!plain.attributes.contains_key(MEDIA_ATTRIBUTE));
    }
}
