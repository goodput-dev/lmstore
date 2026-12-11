//! End-to-end tests of `lmstore storage verify | migrate | retention | gc-blobs |
//! repair-indexes | delete-project` against a local data directory containing
//! legacy v1 and v2 segments.

use bytes::Bytes;
use chrono::{Duration, Utc};
use lmql_core::Span;
use lmql_storage::{
    LocalFsBackend, ManifestManager, ObjectStorage, Segment, SegmentEntry, StorageTier,
};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn lmql(args: &[&str]) -> (bool, String) {
    // No server listens here: commands open the data directory directly.
    lmql_with_server(args, "http://127.0.0.1:9", None)
}

fn lmql_with_server(args: &[&str], server: &str, api_key: Option<&str>) -> (bool, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lmstore"));
    cmd.args(args)
        .env("LMQL_SERVER", server)
        .env_remove("LMQL_API_KEY");
    if let Some(key) = api_key {
        cmd.env("LMQL_API_KEY", key);
    }
    let out = cmd.output().expect("run lmql");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn spans(project: &str, n: i64, age_days: i64) -> Vec<Span> {
    let t = Utc::now() - Duration::days(age_days);
    (0..n)
        .map(|i| {
            Span::new(format!("op{}", i), project)
                .with_start_time(t - Duration::seconds(i))
                .with_end_time(t)
        })
        .collect()
}

async fn build_store(dir: &Path) {
    let storage: Arc<dyn ObjectStorage> = Arc::new(LocalFsBackend::new(dir).await.unwrap());
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    // Legacy v1, mixed projects.
    let mut mixed = spans("alpha", 10, 30);
    mixed.extend(spans("beta", 5, 30));
    for (segment, legacy) in [
        (Segment::new(mixed), true),
        (Segment::new(spans("alpha", 20, 1)), true),
        (Segment::new(spans("beta", 7, 2)), false),
    ] {
        let (key, data) = if legacy {
            (
                segment.metadata.legacy_storage_key(),
                segment.serialize_v1().unwrap(),
            )
        } else {
            (segment.metadata.storage_key(), segment.serialize().unwrap())
        };
        storage.put(&key, Bytes::from(data.clone())).await.unwrap();
        manifest
            .commit_segment(SegmentEntry::for_segment(&segment, key, &data))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_commands_end_to_end() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().to_str().unwrap();
    build_store(temp.path()).await;

    let (ok, out) = lmql(&["storage", "verify", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(
        out.contains("Checked 3 segments (2 v1, 1 v2): 3 ok, 0 failed"),
        "{}",
        out
    );

    let (ok, out) = lmql(&["storage", "migrate", "--dry-run", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(out.contains("Would migrate 2 segment(s)"), "{}", out);

    let (ok, out) = lmql(&["storage", "migrate", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(out.contains("Migrated 2 segment(s)"), "{}", out);

    let (ok, out) = lmql(&["storage", "verify", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(
        out.contains("Checked 4 segments (0 v1, 4 v2): 4 ok, 0 failed"),
        "{}",
        out
    );
    assert!(
        !out.contains("lack v2 range or footer checksums"),
        "{}",
        out
    );

    // Every file now has range and footer checksums.
    let (ok, out) = lmql(&["storage", "migrate", "--checksums", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(out.contains("nothing to migrate"), "{}", out);

    // Verify a single file by path.
    let storage = LocalFsBackend::new(temp.path()).await.unwrap();
    let key = storage
        .list("segments/")
        .await
        .unwrap()
        .into_iter()
        .find(|k| k.ends_with(".vortex"))
        .unwrap();
    let path = temp.path().join(&key);
    let (ok, out) = lmql(&["storage", "verify", "--segment", path.to_str().unwrap()]);
    assert!(ok && out.contains("OK"), "{}", out);

    // The query engine reads the migrated store.
    let (ok, out) = lmql(&[
        "query",
        "-d",
        dir,
        "-f",
        "json",
        "from spans() | summarize count(*)",
    ]);
    assert!(ok && out.contains("42"), "{}", out);

    let (ok, out) = lmql(&[
        "storage",
        "retention",
        "apply",
        "--hot-days",
        "7",
        "--dry-run",
        "-d",
        dir,
    ]);
    assert!(ok, "{}", out);
    assert!(
        out.contains("[dry run] 2 segment(s) archived, 0 deleted"),
        "{}",
        out
    );

    let (ok, out) = lmql(&[
        "storage",
        "retention",
        "apply",
        "--hot-days",
        "7",
        "-d",
        dir,
    ]);
    assert!(ok, "{}", out);
    let manifest = ManifestManager::new(Arc::new(LocalFsBackend::new(temp.path()).await.unwrap()))
        .await
        .unwrap();
    let archived = manifest
        .current()
        .await
        .segments()
        .iter()
        .filter(|e| e.tier == StorageTier::Archive)
        .count();
    assert_eq!(archived, 2);

    let (ok, out) = lmql(&["storage", "delete-project", "beta", "-d", dir]);
    assert!(ok, "{}", out);
    let (ok, out) = lmql(&["storage", "list", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(!out.contains("beta"), "{}", out);
    assert!(out.contains("alpha"), "{}", out);
    let (ok, out) = lmql(&["storage", "verify", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(out.contains("Checked 2 segments"), "{}", out);

    // Orphan blob GC: an old unreferenced blob goes, a fresh one (span not
    // flushed yet) stays.
    let storage: Arc<dyn ObjectStorage> = Arc::new(LocalFsBackend::new(temp.path()).await.unwrap());
    let old = lmql_storage::put_blob(&*storage, "alpha", Bytes::from_static(b"old"), "image/png")
        .await
        .unwrap();
    let fresh = lmql_storage::put_blob(&*storage, "alpha", Bytes::from_static(b"new"), "image/png")
        .await
        .unwrap();
    let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    std::fs::File::options()
        .write(true)
        .open(temp.path().join(&old.key))
        .unwrap()
        .set_modified(two_days_ago)
        .unwrap();
    let (ok, out) = lmql(&["storage", "gc-blobs", "--dry-run", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(
        out.contains(&old.key) && !out.contains(&fresh.key),
        "{}",
        out
    );
    assert!(storage.exists(&old.key).await.unwrap());
    let (ok, out) = lmql(&["storage", "gc-blobs", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(out.contains("1 deleted"), "{}", out);
    assert!(!storage.exists(&old.key).await.unwrap());
    assert!(storage.exists(&fresh.key).await.unwrap());

    // Repair after a crash before a manifest commit: the written segment
    // and the journal are removed, the manifest is untouched.
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    let before = manifest.current().await.segment_count();
    let orphan = Segment::new(spans("alpha", 3, 0));
    let orphan_key = orphan.metadata.storage_key();
    let journal = lmql_storage::lifecycle::JournaledCommit::begin(
        storage.as_ref(),
        &lmql_storage::NoopHook,
        "compact",
        vec![lmql_storage::lifecycle::JournalSegment {
            id: orphan.metadata.id,
            storage_key: orphan_key.clone(),
        }],
        Vec::new(),
        Vec::new(),
    )
    .await
    .unwrap();
    storage
        .put(&orphan_key, Bytes::from(orphan.serialize().unwrap()))
        .await
        .unwrap();
    drop(journal);
    let (ok, out) = lmql(&["storage", "repair-indexes", "-d", dir]);
    assert!(ok, "{}", out);
    assert!(out.contains("1 rolled back"), "{}", out);
    assert!(!storage.exists(&orphan_key).await.unwrap());
    let manifest = ManifestManager::new(storage.clone()).await.unwrap();
    assert_eq!(manifest.current().await.segment_count(), before);
}

/// With a server running on the data directory (holding its sled indexes),
/// the commands run through its admin API; with the server unreachable they
/// refuse to touch the directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_commands_go_through_a_running_server() {
    let temp = tempfile::TempDir::new().unwrap();
    let dir = temp.path().to_str().unwrap().to_string();
    build_store(temp.path()).await;

    let mut config = lmql_core::Config::default();
    config.storage.data_dir = temp.path().to_path_buf();
    config.auth.api_keys = vec!["k3y".into()];
    config.maintenance.lease_wait = std::time::Duration::from_millis(100);
    let state = Arc::new(tokio::sync::RwLock::new(
        lmql_server::state::ServerState::new(config.clone())
            .await
            .unwrap(),
    ));
    let app = lmql_server::api::router_with_config(
        state.clone(),
        lmql_server::middleware::RateLimitConfig::default(),
        config.auth.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let run = |args: Vec<String>, key: Option<&'static str>| {
        let url = url.clone();
        tokio::task::spawn_blocking(move || {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            lmql_with_server(&args, &url, key)
        })
    };
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();

    // Without the API key the server refuses, with a clear message.
    let (ok, out) = run(args(&["storage", "verify", "-d", &dir]), None)
        .await
        .unwrap();
    assert!(!ok && out.contains("--api-key"), "{}", out);

    let (ok, out) = run(args(&["storage", "verify", "-d", &dir]), Some("k3y"))
        .await
        .unwrap();
    assert!(ok, "{}", out);
    assert!(out.contains("through the server"), "{}", out);
    assert!(out.contains("Checked 3 segments"), "{}", out);

    let (ok, out) = run(args(&["storage", "migrate", "-d", &dir]), Some("k3y"))
        .await
        .unwrap();
    assert!(ok, "{}", out);
    assert!(out.contains("Migrated 2 segment(s)"), "{}", out);

    // The migrated segments were indexed by the server's own trace index.
    let (ok, out) = run(
        args(&["storage", "backfill-trace-index", "-d", &dir]),
        Some("k3y"),
    )
    .await
    .unwrap();
    assert!(ok, "{}", out);
    assert!(out.contains("Indexed 1 segment(s)"), "{}", out);
    {
        let state = state.read().await;
        assert_eq!(state.trace_index.indexed_segment_ids().len(), 4);
    }

    let (ok, out) = run(
        args(&["storage", "gc-blobs", "--dry-run", "-d", &dir]),
        Some("k3y"),
    )
    .await
    .unwrap();
    assert!(ok && out.contains("[dry run]"), "{}", out);

    // Server gone (but its indexes still open in this process): the CLI must
    // not open the directory behind its back.
    server.abort();
    let _ = server.await;
    let (ok, out) = run(
        args(&["storage", "repair-indexes", "-d", &dir]),
        Some("k3y"),
    )
    .await
    .unwrap();
    assert!(!ok, "{}", out);
    assert!(
        out.contains("holds the indexes") && out.contains("LMQL_SERVER"),
        "{}",
        out
    );
    // Read-only commands still work directly.
    let (ok, out) = run(args(&["storage", "verify", "-d", &dir]), None)
        .await
        .unwrap();
    assert!(ok && out.contains("Checked 4 segments"), "{}", out);
    drop(state);
}
