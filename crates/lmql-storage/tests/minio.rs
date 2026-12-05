//! Storage against a real S3 implementation (MinIO).
//!
//! Ignored by default. Run with a MinIO endpoint:
//!
//! ```text
//! LMQL_TEST_S3_ENDPOINT=http://127.0.0.1:9000 LMQL_TEST_S3_BUCKET=lmql-test \
//! LMQL_TEST_S3_ACCESS_KEY=... LMQL_TEST_S3_SECRET_KEY=... \
//!   cargo test -p lmql-storage --test minio -- --include-ignored
//! ```
//!
//! Each test works under its own random key prefix.

use bytes::Bytes;
use lmql_core::Span;
use lmql_storage::lifecycle::{migrate_segments, verify_segments, MigrateScope};
use lmql_storage::segment_reader::{ScanFilter, SegmentReader, SegmentSource, CORE_COLUMNS};
use lmql_storage::{ManifestManager, NoopHook, ObjectStorage, S3Backend, Segment, SegmentEntry};
use std::sync::Arc;

fn backend() -> Option<Arc<dyn ObjectStorage>> {
    let endpoint = std::env::var("LMQL_TEST_S3_ENDPOINT").ok()?;
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let backend = S3Backend::minio(
        &endpoint,
        &env("LMQL_TEST_S3_BUCKET", "lmql-test"),
        &env("LMQL_TEST_S3_ACCESS_KEY", "minioadmin"),
        &env("LMQL_TEST_S3_SECRET_KEY", "minioadmin"),
    )
    .unwrap()
    .with_prefix(&format!("minio-tests/{}", uuid::Uuid::new_v4()));
    Some(Arc::new(backend))
}

fn spans(project: &str, n: usize) -> Vec<Span> {
    (0..n)
        .map(|i| {
            Span::new(format!("op.{}", i % 5), project)
                .with_attribute("tier", format!("t{}", i % 4))
                .with_attribute("n", i as i64)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MinIO/S3 (set LMQL_TEST_S3_ENDPOINT)"]
async fn conditional_create_has_one_winner() {
    let Some(storage) = backend() else { return };
    for round in 0..5 {
        let key = format!("race/{}", round);
        let attempts = (0..16).map(|i| {
            let storage = storage.clone();
            let key = key.clone();
            tokio::spawn(async move {
                storage
                    .put_if_absent(&key, Bytes::from(format!("writer {}", i)))
                    .await
                    .unwrap()
            })
        });
        let won: Vec<bool> = futures::future::join_all(attempts)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(won.iter().filter(|w| **w).count(), 1, "round {}", round);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MinIO/S3 (set LMQL_TEST_S3_ENDPOINT)"]
async fn concurrent_manifest_commits_lose_nothing() {
    let Some(storage) = backend() else { return };
    // Two writers (as two servers sharing a bucket), 15 commits each.
    let writers = (0..2).map(|w| {
        let storage = storage.clone();
        tokio::spawn(async move {
            let manifest = ManifestManager::new(storage.clone()).await.unwrap();
            for i in 0..15 {
                let segment = Segment::new(spans(&format!("p{}-{}", w, i), 5));
                let key = segment.metadata.storage_key();
                let data = segment.serialize().unwrap();
                storage.put(&key, Bytes::from(data.clone())).await.unwrap();
                manifest
                    .commit_segment(SegmentEntry::for_segment(&segment, key, &data))
                    .await
                    .unwrap();
            }
        })
    });
    for w in futures::future::join_all(writers).await {
        w.unwrap();
    }
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    assert_eq!(manifest.current().await.segment_count(), 30);
    let report = verify_segments(&*storage, &manifest, None).await.unwrap();
    assert_eq!(report.failed(), 0, "{:?}", report.checks);
    assert_eq!(report.needs_upgrade(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MinIO/S3 (set LMQL_TEST_S3_ENDPOINT)"]
async fn maintenance_lease_is_exclusive() {
    use lmql_storage::lease::Lease;
    let Some(storage) = backend() else { return };
    let ttl = chrono::Duration::seconds(30);
    let attempts = (0..8).map(|i| {
        let storage = storage.clone();
        tokio::spawn(async move {
            Lease::try_acquire(storage, "maintenance", &format!("server-{}", i), ttl)
                .await
                .unwrap()
                .ok()
        })
    });
    let holders: Vec<Lease> = futures::future::join_all(attempts)
        .await
        .into_iter()
        .filter_map(|r| r.unwrap())
        .collect();
    assert_eq!(holders.len(), 1);
    holders[0].release().await.unwrap();
    // Released: another holder takes it.
    assert!(Lease::try_acquire(storage, "maintenance", "server-x", ttl)
        .await
        .unwrap()
        .is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MinIO/S3 (set LMQL_TEST_S3_ENDPOINT)"]
async fn ranged_scans_verify_checksums_and_footer() {
    let Some(storage) = backend() else { return };
    let segment = Segment::new(spans("p", 3000));
    let key = segment.metadata.storage_key();
    let data = segment.serialize().unwrap();
    storage.put(&key, Bytes::from(data.clone())).await.unwrap();
    let entry = SegmentEntry::for_segment(&segment, key.clone(), &data);
    assert!(entry.footer_checksum.is_some());

    let filter = ScanFilter {
        names: Some(vec!["op.1".into()]),
        ..Default::default()
    };
    let got = SegmentReader::scan_spans(
        SegmentSource::for_entry(storage.clone(), &entry),
        Some(CORE_COLUMNS),
        &filter,
    )
    .await
    .unwrap();
    assert_eq!(got.len(), 600);

    // A flipped byte in the data or in the footer region is detected.
    let footer = entry.footer_checksum.unwrap();
    for at in [data.len() / 3, (footer.offset + footer.len / 2) as usize] {
        let mut bad = data.clone();
        bad[at] ^= 0x40;
        storage.put(&key, Bytes::from(bad)).await.unwrap();
        let result = SegmentReader::scan_spans(
            SegmentSource::for_entry(storage.clone(), &entry),
            None,
            &ScanFilter::all(),
        )
        .await;
        assert!(result.is_err(), "corruption at byte {} not detected", at);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MinIO/S3 (set LMQL_TEST_S3_ENDPOINT)"]
async fn checksum_migration_upgrades_older_files() {
    let Some(storage) = backend() else { return };
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let bare = Segment::new(spans("a", 200));
    let key = bare.metadata.storage_key();
    let data = bare.serialize_without_checksums().unwrap();
    storage.put(&key, Bytes::from(data.clone())).await.unwrap();
    manifest
        .commit_segment(SegmentEntry::for_segment(&bare, key.clone(), &data))
        .await
        .unwrap();
    let report = migrate_segments(
        storage.clone(),
        &manifest,
        MigrateScope::Checksums,
        false,
        None,
        &NoopHook,
    )
    .await
    .unwrap();
    assert_eq!(report.migrated.len(), 1, "{:?}", report.failed);
    assert!(!storage.exists(&key).await.unwrap());
    let verify = verify_segments(&*storage, &manifest, None).await.unwrap();
    assert_eq!(verify.failed(), 0, "{:?}", verify.checks);
    assert_eq!(verify.needs_upgrade(), 0);
}
