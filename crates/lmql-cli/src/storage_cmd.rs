//! `lmql storage ...` maintenance commands: verify, migrate, retention, blob
//! GC, index repair and project deletion. They operate on a local data directory (the layout the
//! server uses with `LocalFsBackend`) and must run while the server is
//! stopped: the persistent indexes under `{data_dir}/indexes` are sled
//! databases that only one process can open.

use clap::{Args, Subcommand};
use lmql_index::IndexSet;
use lmql_storage::lifecycle::{self, SegmentLifecycleHook};
use lmql_storage::retention::{self, RetentionAction, RetentionConfig};
use lmql_storage::{LocalFsBackend, ManifestManager, NoopHook, ObjectStorage, StorageTier};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

async fn open_store(data_dir: &Path) -> anyhow::Result<(Arc<dyn ObjectStorage>, ManifestManager)> {
    if !data_dir.exists() {
        anyhow::bail!("Data directory not found: {}", data_dir.display());
    }
    let storage: Arc<dyn ObjectStorage> = Arc::new(LocalFsBackend::new(data_dir).await?);
    let manifest = ManifestManager::new(storage.clone()).await?;
    Ok((storage, manifest))
}

/// Persistent indexes for a mutating command (none for a dry run).
struct Indexes(Option<IndexSet>);

impl Indexes {
    fn open(data_dir: &Path, dry_run: bool) -> anyhow::Result<Self> {
        if dry_run {
            return Ok(Indexes(None));
        }
        match IndexSet::open_persistent(data_dir) {
            Ok(set) => Ok(Indexes(Some(set))),
            Err(e) => anyhow::bail!(
                "cannot open indexes under {}/indexes ({}). Stop the server first.",
                data_dir.display(),
                e
            ),
        }
    }

    fn hook(&self) -> &dyn SegmentLifecycleHook {
        match &self.0 {
            Some(set) => set,
            None => &NoopHook,
        }
    }

    fn flush(&self) -> anyhow::Result<()> {
        if let Some(set) = &self.0 {
            set.flush()?;
        }
        Ok(())
    }
}

/// `lmql storage verify`
pub async fn verify(data_dir: &Path, segment: Option<&str>) -> anyhow::Result<()> {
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

    let (storage, manifest) = open_store(data_dir).await?;
    let report = lifecycle::verify_segments(&*storage, &manifest, segment).await?;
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
        None => println!("  OK    {} [{}] {}", check.storage_key, format, spans),
        Some(e) => println!("  FAIL  {} [{}] {}", check.storage_key, format, e),
    }
}

/// `lmql storage migrate`
pub async fn migrate(data_dir: &Path, dry_run: bool) -> anyhow::Result<()> {
    let (storage, manifest) = open_store(data_dir).await?;
    let indexes = Indexes::open(data_dir, dry_run)?;
    let report =
        lifecycle::migrate_legacy_segments(storage, &manifest, dry_run, indexes.hook()).await?;
    indexes.flush()?;

    if report.migrated.is_empty() && report.failed.is_empty() {
        println!("No legacy (v1) segments found; nothing to migrate.");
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
                println!("  {} -> {}", m.old_key, e.storage_key);
            }
        }
    }
    for (key, err) in &report.failed {
        println!("  FAIL  {}: {}", key, err);
    }
    for key in &report.skipped {
        println!("  SKIP  {} (removed from the manifest concurrently)", key);
    }
    print!("\n{} {} legacy segment(s)", verb, report.migrated.len());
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

/// `lmql storage retention apply`
pub async fn retention_apply(args: RetentionArgs, data_dir: &Path) -> anyhow::Result<()> {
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

    let (storage, manifest) = open_store(data_dir).await?;
    let indexes = Indexes::open(data_dir, args.dry_run)?;
    let report = retention::apply_retention(
        storage,
        &manifest,
        &config,
        chrono::Utc::now(),
        args.dry_run,
        indexes.hook(),
    )
    .await?;
    indexes.flush()?;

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

/// `lmql storage gc-blobs`
pub async fn gc_blobs(args: GcBlobsArgs, data_dir: &Path) -> anyhow::Result<()> {
    let (storage, manifest) = open_store(data_dir).await?;
    let options = retention::BlobGcOptions {
        grace: args
            .grace_hours
            .map(|h| chrono::Duration::hours(h as i64))
            .unwrap_or(retention::DEFAULT_BLOB_GC_GRACE),
        project: args.project.clone(),
        dry_run: args.dry_run,
        now: chrono::Utc::now(),
    };
    let report = retention::gc_blobs(storage, &manifest, &options).await?;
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
        "\n{}{} blob(s) examined: {} referenced, {} younger than {}h (kept), {} {}",
        if args.dry_run { "[dry run] " } else { "" },
        report.examined,
        report.referenced,
        report.kept_young,
        options.grace.num_hours(),
        report.entries.len(),
        if args.dry_run { "to delete" } else { "deleted" },
    );
    Ok(())
}

/// `lmql storage repair-indexes`
pub async fn repair_indexes(data_dir: &Path) -> anyhow::Result<()> {
    let (storage, manifest) = open_store(data_dir).await?;
    let indexes = Indexes::open(data_dir, false)?;
    // The server is stopped (the indexes opened), so no journal is in flight.
    let report = lifecycle::recover_index_journal(
        storage.as_ref(),
        &manifest,
        indexes.hook(),
        chrono::Duration::zero(),
    )
    .await?;
    indexes.flush()?;
    for id in &report.completed {
        println!("  completed interrupted operation {}", id);
    }
    for id in &report.rolled_back {
        println!("  rolled back interrupted operation {}", id);
    }
    println!(
        "\n{} operation(s) completed, {} rolled back",
        report.completed.len(),
        report.rolled_back.len()
    );
    Ok(())
}

/// `lmql storage delete-project`
pub async fn delete_project(data_dir: &Path, project: &str, dry_run: bool) -> anyhow::Result<()> {
    let (storage, manifest) = open_store(data_dir).await?;
    let indexes = Indexes::open(data_dir, dry_run)?;
    let report =
        retention::delete_project(storage, &manifest, project, dry_run, indexes.hook()).await?;
    indexes.flush()?;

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

/// Tier label for `lmql storage list`.
pub fn tier_label(tier: StorageTier) -> &'static str {
    match tier {
        StorageTier::Hot => "hot",
        StorageTier::Archive => "archive",
    }
}
