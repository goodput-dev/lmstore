//! `lmstore storage ...` maintenance commands: verify, migrate, retention, blob
//! GC, index repair and backfill, compaction and project deletion.
//!
//! When a server is reachable (`--server`, `LMQL_SERVER`, default
//! `http://localhost:8080`) the command runs inside it through its admin API
//! (`POST /admin/storage/maintenance`), authenticated with `--api-key` /
//! `LMQL_API_KEY`: the server holds the sled indexes the operations update.
//! Otherwise the command opens the data directory directly, which works only
//! if no server holds its indexes; if one does but cannot be reached, the
//! command stops with an error instead of guessing. Mutating operations take
//! the maintenance lease either way, so they never overlap with a server's
//! scheduled maintenance or another CLI.

use clap::{Args, Subcommand};
use lmql_index::maintenance::{Maintenance, MaintenanceOp, MaintenanceOutcome};
use lmql_index::IndexSet;
use lmql_storage::lifecycle;
use lmql_storage::retention::{RetentionAction, RetentionConfig};
use lmql_storage::{LocalFsBackend, ObjectStorage, StorageTier};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How to reach a running server.
#[derive(Args, Clone, Debug)]
pub struct RemoteArgs {
    /// Server whose admin API runs the command when it is reachable
    #[arg(
        long,
        global = true,
        env = "LMQL_SERVER",
        default_value = "http://localhost:8080"
    )]
    pub server: String,

    /// API key for the server's admin API
    #[arg(long, global = true, env = "LMQL_API_KEY", hide_env_values = true)]
    pub api_key: Option<String>,

    /// Do not contact a server; open the data directory directly
    #[arg(long, global = true)]
    pub offline: bool,
}

#[derive(Args)]
pub struct BackfillArgs {
    /// Data directory
    #[arg(long, short = 'd')]
    pub data_dir: Option<PathBuf>,

    /// Index at most this many segments
    #[arg(long)]
    pub max_segments: Option<usize>,

    /// Only count the segments that need indexing
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args)]
pub struct RetentionArgs {
    /// Data directory
    #[arg(long, short = 'd')]
    pub data_dir: Option<PathBuf>,

    /// Show what would happen without changing anything
    #[arg(long)]
    pub dry_run: bool,

    /// JSON policy file: {"default": {...}, "overrides": {"project": {...}},
    /// "archive_storage_class": "GLACIER_IR"}
    #[arg(long)]
    pub policy: Option<PathBuf>,

    /// Default: days a segment stays hot before it is archived
    #[arg(long)]
    pub hot_days: Option<u32>,

    /// Default: days a segment stays archived before it is deleted
    #[arg(long)]
    pub archive_days: Option<u32>,

    /// Default: total age in days after which segments are deleted
    #[arg(long)]
    pub delete_after_days: Option<u32>,

    /// Storage class for archived objects (S3 backends)
    #[arg(long)]
    pub storage_class: Option<String>,

    /// Grace period of the orphan blob GC that ends each run (hours, default 24)
    #[arg(long)]
    pub blob_gc_grace_hours: Option<u64>,

    /// Print the audit list as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct GcBlobsArgs {
    /// Data directory
    #[arg(long, short = 'd')]
    pub data_dir: Option<PathBuf>,

    /// List what would be deleted without deleting anything
    #[arg(long)]
    pub dry_run: bool,

    /// Keep unreferenced blobs younger than this many hours (default 24):
    /// their spans may not be flushed yet
    #[arg(long)]
    pub grace_hours: Option<u64>,

    /// Only collect this project's blobs
    #[arg(long)]
    pub project: Option<String>,

    /// Print the report as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum RetentionCommands {
    /// Archive and delete segments (and their media blobs) per policy
    Apply(RetentionArgs),
}

/// Where a command runs.
pub struct Target {
    pub data_dir: PathBuf,
    /// `--data-dir` was given (so a server must be using the same directory).
    pub explicit_dir: bool,
    pub remote: RemoteArgs,
}

enum Route {
    Server(reqwest::Client),
    Direct,
}

fn client(remote: &RemoteArgs) -> anyhow::Result<reqwest::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(key) = &remote.api_key {
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", key).parse()?,
        );
    }
    Ok(reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(std::time::Duration::from_secs(2))
        .build()?)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Decide whether the command goes through a running server.
async fn route(target: &Target) -> anyhow::Result<Route> {
    if target.remote.offline {
        return Ok(Route::Direct);
    }
    let client = client(&target.remote)?;
    let base = target.remote.server.trim_end_matches('/');
    let reachable = client
        .get(format!("{}/health", base))
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());
    if !reachable {
        return Ok(Route::Direct);
    }
    if target.explicit_dir {
        // Only use the server if it serves the directory asked for.
        let response = client.get(format!("{}/admin/config", base)).send().await?;
        check_auth(&response, base)?;
        let config: serde_json::Value = response.error_for_status()?.json().await?;
        let served = config["storage"]["data_dir"].as_str().unwrap_or_default();
        if !same_dir(Path::new(served), &target.data_dir) {
            eprintln!(
                "note: the server at {} uses {}, not {}; opening the directory directly",
                base,
                served,
                target.data_dir.display()
            );
            return Ok(Route::Direct);
        }
    }
    Ok(Route::Server(client))
}

fn check_auth(response: &reqwest::Response, base: &str) -> anyhow::Result<()> {
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::bail!(
            "the server at {} rejected the request: pass its API key with --api-key or LMQL_API_KEY",
            base
        );
    }
    Ok(())
}

/// Run `op` through the server if one is reachable, else directly.
pub async fn execute(op: MaintenanceOp, target: &Target) -> anyhow::Result<MaintenanceOutcome> {
    match route(target).await? {
        Route::Server(client) => {
            let base = target.remote.server.trim_end_matches('/');
            eprintln!("(running through the server at {})", base);
            let response = client
                .post(format!("{}/admin/storage/maintenance", base))
                .json(&op)
                .send()
                .await?;
            check_auth(&response, base)?;
            let status = response.status();
            if !status.is_success() {
                let body: serde_json::Value = response.json().await.unwrap_or_default();
                let details = body["details"]
                    .as_str()
                    .or(body["error"].as_str())
                    .unwrap_or("no details")
                    .to_string();
                anyhow::bail!("server refused the operation ({}): {}", status, details);
            }
            Ok(response.json().await?)
        }
        Route::Direct => execute_direct(op, &target.data_dir).await,
    }
}

async fn execute_direct(op: MaintenanceOp, data_dir: &Path) -> anyhow::Result<MaintenanceOutcome> {
    if !data_dir.exists() {
        anyhow::bail!("Data directory not found: {}", data_dir.display());
    }
    let indexes = match IndexSet::open_persistent(data_dir) {
        Ok(set) => set,
        // Read-only work does not need the indexes.
        Err(_) if !op.mutates() => IndexSet::default(),
        Err(e) => anyhow::bail!(
            "a running server holds the indexes under {}/indexes ({}), but no server answered; \
             make it reachable with --server/LMQL_SERVER (and --api-key), or stop it",
            data_dir.display(),
            e
        ),
    };
    let storage: Arc<dyn ObjectStorage> = Arc::new(LocalFsBackend::new(data_dir).await?);
    let holder = format!("cli:{}:{}", hostname_or_unknown(), std::process::id());
    let mut maintenance = Maintenance::new(storage, indexes, holder);
    // No server uses this directory (its indexes opened), so no journal can
    // belong to an operation still in flight.
    maintenance.journal_min_age = chrono::Duration::zero();
    Ok(maintenance.run(op).await?)
}

fn hostname_or_unknown() -> String {
    std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into())
}

fn unexpected(outcome: MaintenanceOutcome) -> anyhow::Error {
    anyhow::anyhow!("unexpected response: {:?}", outcome)
}

/// `lmstore storage verify`
pub async fn verify(target: &Target, segment: Option<&str>) -> anyhow::Result<()> {
    // A path to a segment file is verified directly, without a manifest.
    if let Some(path) = segment.map(Path::new).filter(|p| p.is_file()) {
        let data = std::fs::read(path)?;
        let check = lifecycle::verify_segment_bytes(&path.display().to_string(), &data, None);
        print_check(&check);
        if !check.is_ok() {
            anyhow::bail!("segment verification failed");
        }
        return Ok(());
    }

    let op = MaintenanceOp::Verify {
        segment: segment.map(str::to_string),
    };
    let report = match execute(op, target).await? {
        MaintenanceOutcome::Verify(r) => r,
        other => return Err(unexpected(other)),
    };
    if report.checked() == 0 {
        println!("No segments matched.");
        return Ok(());
    }
    for check in &report.checks {
        print_check(check);
    }
    println!(
        "\nChecked {} segments ({} v1, {} v2): {} ok, {} failed",
        report.checked(),
        report.count_format(1),
        report.count_format(2),
        report.checked() - report.failed(),
        report.failed()
    );
    if report.needs_upgrade() > 0 {
        println!(
            "{} segment(s) lack v2 range or footer checksums; `lmstore storage migrate` upgrades them",
            report.needs_upgrade()
        );
    }
    if report.failed() > 0 {
        anyhow::bail!("{} segment(s) failed verification", report.failed());
    }
    Ok(())
}

fn print_check(check: &lifecycle::SegmentCheck) {
    let format = check
        .format_version
        .map(|v| format!("v{}", v))
        .unwrap_or_else(|| "?".into());
    let spans = check
        .span_count
        .map(|n| format!("{} spans", n))
        .unwrap_or_default();
    match &check.error {
        None => println!(
            "  OK    {} [{}] {} ({})",
            check.storage_key,
            format,
            spans,
            check.integrity.as_deref().unwrap_or("?")
        ),
        Some(e) => println!("  FAIL  {} [{}] {}", check.storage_key, format, e),
    }
}

/// `lmstore storage migrate`
pub async fn migrate(target: &Target, dry_run: bool, checksums: bool) -> anyhow::Result<()> {
    let op = MaintenanceOp::Migrate { dry_run, checksums };
    let report = match execute(op, target).await? {
        MaintenanceOutcome::Migrate(r) => r,
        other => return Err(unexpected(other)),
    };

    if report.migrated.is_empty() && report.failed.is_empty() && report.footers_recorded.is_empty()
    {
        println!("Every segment is up to date; nothing to migrate.");
        return Ok(());
    }
    let verb = if dry_run { "Would migrate" } else { "Migrated" };
    for m in &report.migrated {
        if dry_run {
            println!(
                "  {} -> v2 ({} project(s): {:?})",
                m.old_key,
                m.projects.len(),
                m.projects
            );
        } else {
            for e in &m.new_entries {
                println!("  {} -> {} ({})", m.old_key, e.storage_key, m.reason);
            }
        }
    }
    for (key, err) in &report.failed {
        println!("  FAIL  {}: {}", key, err);
    }
    for key in &report.skipped {
        println!("  SKIP  {} (removed from the manifest concurrently)", key);
    }
    for key in &report.footers_recorded {
        println!(
            "  {} footer checksum: {}",
            if dry_run { "record" } else { "recorded" },
            key
        );
    }
    if !report.footers_recorded.is_empty() {
        println!(
            "\n{} footer checksum for {} segment(s) (no rewrite needed)",
            if dry_run {
                "Would record the"
            } else {
                "Recorded the"
            },
            report.footers_recorded.len()
        );
    }
    print!("\n{} {} segment(s)", verb, report.migrated.len());
    if dry_run {
        println!(", {} bytes", report.bytes_before());
    } else {
        println!(
            ": {} -> {} bytes",
            report.bytes_before(),
            report.bytes_after()
        );
    }
    if !report.failed.is_empty() {
        anyhow::bail!("{} segment(s) could not be migrated", report.failed.len());
    }
    Ok(())
}

/// `lmstore storage retention apply`
pub async fn retention_apply(args: RetentionArgs, target: &Target) -> anyhow::Result<()> {
    let mut config: RetentionConfig = match &args.policy {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)?,
        None => RetentionConfig::default(),
    };
    if args.hot_days.is_some() {
        config.default.hot_days = args.hot_days;
    }
    if args.archive_days.is_some() {
        config.default.archive_days = args.archive_days;
    }
    if args.delete_after_days.is_some() {
        config.default.delete_after_days = args.delete_after_days;
    }
    if args.storage_class.is_some() {
        config.archive_storage_class = args.storage_class.clone();
    }
    if args.blob_gc_grace_hours.is_some() {
        config.blob_gc_grace_hours = args.blob_gc_grace_hours;
    }

    let op = MaintenanceOp::Retention {
        config,
        dry_run: args.dry_run,
    };
    let report = match execute(op, target).await? {
        MaintenanceOutcome::Retention(r) => r,
        other => return Err(unexpected(other)),
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.entries.is_empty() {
        println!("Nothing to do.");
        return Ok(());
    }
    for e in &report.entries {
        let action = match e.action {
            RetentionAction::ArchiveSegment => "archive segment",
            RetentionAction::DeleteSegment => "delete segment",
            RetentionAction::ArchiveBlob => "archive blob",
            RetentionAction::DeleteBlob => "delete blob",
        };
        match &e.dest_key {
            Some(dest) => println!("  {:<16} {} -> {} ({})", action, e.key, dest, e.reason),
            None => println!("  {:<16} {} ({})", action, e.key, e.reason),
        }
    }
    println!(
        "\n{}{} segment(s) archived, {} deleted; {} blob(s) archived, {} deleted",
        if args.dry_run { "[dry run] " } else { "" },
        report.count(RetentionAction::ArchiveSegment),
        report.count(RetentionAction::DeleteSegment),
        report.count(RetentionAction::ArchiveBlob),
        report.count(RetentionAction::DeleteBlob),
    );
    Ok(())
}

/// `lmstore storage gc-blobs`
pub async fn gc_blobs(args: GcBlobsArgs, target: &Target) -> anyhow::Result<()> {
    let grace_hours = args.grace_hours.unwrap_or(24);
    let op = MaintenanceOp::GcBlobs {
        grace_hours: Some(grace_hours),
        project: args.project.clone(),
        dry_run: args.dry_run,
    };
    let report = match execute(op, target).await? {
        MaintenanceOutcome::GcBlobs(r) => r,
        other => return Err(unexpected(other)),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    for e in &report.entries {
        println!(
            "  {}delete blob {} ({})",
            if args.dry_run { "would " } else { "" },
            e.key,
            e.reason
        );
    }
    println!(
        "\n{}{} blob(s) examined: {} referenced, {} pinned by unflushed spans, {} younger than {}h (kept), {} {}",
        if args.dry_run { "[dry run] " } else { "" },
        report.examined,
        report.referenced,
        report.kept_pinned,
        report.kept_young,
        grace_hours,
        report.entries.len(),
        if args.dry_run { "to delete" } else { "deleted" },
    );
    if report.restored > 0 {
        println!(
            "{} blob(s) were pinned while being deleted and were put back",
            report.restored
        );
    }
    Ok(())
}

/// `lmstore storage repair-indexes`
pub async fn repair_indexes(target: &Target) -> anyhow::Result<()> {
    let report = match execute(MaintenanceOp::RepairIndexes, target).await? {
        MaintenanceOutcome::RepairIndexes(r) => r,
        other => return Err(unexpected(other)),
    };
    for id in &report.completed {
        println!("  completed interrupted operation {}", id);
    }
    for id in &report.rolled_back {
        println!("  rolled back interrupted operation {}", id);
    }
    for id in &report.in_flight {
        println!("  left recent operation {} (may still be running)", id);
    }
    for id in &report.finished_after_grace {
        println!(
            "  deleted the files operation {} replaced (grace period over)",
            id
        );
    }
    for id in &report.awaiting_grace {
        println!(
            "  kept the files operation {} replaced (still in its grace period for running queries)",
            id
        );
    }
    println!(
        "\n{} operation(s) completed, {} rolled back",
        report.completed.len(),
        report.rolled_back.len()
    );
    Ok(())
}

/// `lmstore storage backfill-trace-index`
pub async fn backfill_trace_index(args: BackfillArgs, target: &Target) -> anyhow::Result<()> {
    let op = MaintenanceOp::BackfillTraceIndex {
        max_segments: args.max_segments,
        dry_run: args.dry_run,
    };
    let report = match execute(op, target).await? {
        MaintenanceOutcome::BackfillTraceIndex(r) => r,
        other => return Err(unexpected(other)),
    };
    for (key, err) in &report.failed {
        println!("  FAIL  {}: {}", key, err);
    }
    if args.dry_run {
        println!(
            "[dry run] {} segment(s) not covered by the trace index, {} covered",
            report.remaining, report.already_covered
        );
    } else {
        println!(
            "Indexed {} segment(s) ({} spans); {} already covered, {} left",
            report.segments_indexed, report.spans_indexed, report.already_covered, report.remaining
        );
    }
    if !report.failed.is_empty() {
        anyhow::bail!("{} segment(s) could not be read", report.failed.len());
    }
    Ok(())
}

/// `lmstore storage compact`
pub async fn compact(target: &Target) -> anyhow::Result<()> {
    let stats = match execute(MaintenanceOp::Compact, target).await? {
        MaintenanceOutcome::Compact(s) => s,
        other => return Err(unexpected(other)),
    };
    println!(
        "Compaction: {} task(s), {} segment(s) merged into {}, {} spans, {} bytes freed",
        stats.tasks_completed,
        stats.segments_merged,
        stats.segments_created,
        stats.spans_processed,
        stats.bytes_freed
    );
    Ok(())
}

/// `lmstore storage delete-project`
pub async fn delete_project(target: &Target, project: &str, dry_run: bool) -> anyhow::Result<()> {
    let op = MaintenanceOp::DeleteProject {
        project: project.to_string(),
        dry_run,
    };
    let report = match execute(op, target).await? {
        MaintenanceOutcome::DeleteProject(r) => r,
        other => return Err(unexpected(other)),
    };

    let prefix = if dry_run { "[dry run] would " } else { "" };
    for key in &report.objects_deleted {
        println!("  {}delete {}", prefix, key);
    }
    for id in &report.segments_rewritten {
        println!(
            "  {}rewrite shared legacy segment {} without the project",
            prefix, id
        );
    }
    println!(
        "\n{}remove {} segment(s) and {} object(s) of project {:?}",
        if dry_run {
            "[dry run] would "
        } else {
            "Done: "
        },
        report.segments_removed.len(),
        report.objects_deleted.len(),
        project
    );
    Ok(())
}

/// Tier label for `lmstore storage list`.
pub fn tier_label(tier: StorageTier) -> &'static str {
    match tier {
        StorageTier::Hot => "hot",
        StorageTier::Archive => "archive",
    }
}
