//! LMQL Command-Line Interface

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::{Parser, Subcommand, ValueEnum};
use comfy_table::{Cell, Table};
use lmql_query::exec::{ExecutionContext, QueryExecutor, Row, Value};
use lmql_query::{Parser as LmqlParser, Planner, QueryOrDiff, TypeChecker};
use lmql_storage::LocalFsBackend;
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

mod connect_cmd;
mod eval_cmd;
mod storage_cmd;

#[derive(Parser)]
#[command(name = "lmstore")]
#[command(about = "LMStore - trace store and query engine for AI observability (query with LMQL)")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the LMStore server: HTTP query API and web UI, OTLP gRPC and
    /// OTLP/HTTP ingest, metrics
    ///
    /// Configuration comes from the config file (if any), then `LMQL_*`
    /// environment variables (`LMQL_<SECTION>_<KEY>`, e.g.
    /// LMQL_SERVER_HTTP_ADDRESS, LMQL_AUTH_API_KEYS), then these flags.
    /// Stops gracefully on SIGINT/SIGTERM.
    Server(ServerArgs),

    /// Run a query
    Query {
        /// The LMQL query to execute
        query: String,

        /// Data directory (default: ~/.lmql/data)
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,

        /// Show EXPLAIN output (don't execute)
        #[arg(long)]
        explain: bool,

        /// Show PROFILE output (execute with detailed timing)
        #[arg(long)]
        profile: bool,

        /// Estimate query cost without executing
        #[arg(long)]
        estimate: bool,

        /// Output format
        #[arg(long, short = 'f', default_value = "table")]
        format: OutputFormat,

        /// Maximum rows to display
        #[arg(long, default_value = "100")]
        max_rows: usize,
    },

    /// Score spans with Rhai scorers (built-in or your own)
    ///
    /// Runs every scorer over the spans of a query and prints the scores
    /// and a summary per scorer. With --emit, sends them back to LMStore as
    /// `lmstore.score` events linked to their spans.
    Eval(eval_cmd::EvalArgs),

    /// Point a coding agent's OpenTelemetry export at LMStore
    ///
    /// Prints the exact settings for the agent; with --write, updates its
    /// config file (keeping a .bak copy) or writes an environment file.
    /// Content (prompts, responses) stays off unless --content says
    /// otherwise.
    Connect(connect_cmd::ConnectArgs),

    /// Storage operations
    ///
    /// Maintenance commands run through a running server's admin API when
    /// one is reachable, otherwise directly on the data directory.
    Storage {
        #[command(subcommand)]
        command: StorageCommands,

        #[command(flatten)]
        remote: storage_cmd::RemoteArgs,
    },

    /// Index operations
    Index {
        #[command(subcommand)]
        command: IndexCommands,
    },

    /// Admin operations
    Admin {
        #[command(subcommand)]
        command: AdminCommands,
    },
}

#[derive(clap::Args)]
struct ServerArgs {
    /// Config file (TOML, or JSON with a .json extension); see
    /// config/example.toml
    #[arg(long, short = 'c', env = "LMQL_CONFIG")]
    config: Option<PathBuf>,

    /// Data directory for WAL, indexes and local segments (default: the
    /// config file's storage.data_dir, else LMQL_STORAGE_DATA_DIR, else
    /// ~/.lmql/data, the directory `lmstore query` reads)
    #[arg(long, short = 'd')]
    data_dir: Option<PathBuf>,

    /// HTTP API listen address [default: 0.0.0.0:8080]
    #[arg(long)]
    http_address: Option<String>,

    /// OTLP gRPC listen address [default: 0.0.0.0:4317]
    #[arg(long)]
    otlp_address: Option<String>,

    /// OTLP/HTTP listen address for /v1/traces, /v1/logs and /v1/metrics
    /// ("" to disable) [default: 0.0.0.0:4318]
    #[arg(long)]
    otlp_http_address: Option<String>,

    /// Separate Prometheus metrics listen address ("" to disable; /metrics
    /// is also served on the HTTP API) [default: 0.0.0.0:9090]
    #[arg(long)]
    metrics_address: Option<String>,

    /// API key accepted by the HTTP API (repeatable; added to
    /// auth.api_keys / LMQL_AUTH_API_KEYS)
    #[arg(long = "api-key", value_name = "KEY")]
    api_keys: Vec<String>,

    /// Project-scoped OTLP ingest key, as PROJECT=KEY or
    /// PROJECT=sha256:<hex> (repeatable; added to auth.ingest_keys /
    /// LMQL_AUTH_INGEST_KEYS). Data sent with it always lands in PROJECT.
    #[arg(long = "ingest-key", value_name = "PROJECT=KEY", value_parser = parse_ingest_key)]
    ingest_keys: Vec<lmql_core::IngestKeyConfig>,

    /// Disable authentication of the HTTP API and of OTLP ingest (local
    /// development only)
    #[arg(long, conflicts_with_all = ["api_keys", "ingest_keys"])]
    no_auth: bool,

    /// Let queries read files in this directory with csv(...), parquet(...)
    /// and vortex(...) (repeatable; added to query.file_source_roots /
    /// LMQL_QUERY_FILE_SOURCE_ROOTS). Without it the server reads no files.
    #[arg(long = "file-source-root", value_name = "DIR")]
    file_source_roots: Vec<PathBuf>,

    /// Create this server administrator on start if missing (with an
    /// organization and project named "default"); the password comes from
    /// LMQL_AUTH_ADMIN_PASSWORD. Sign in to the UI with it.
    #[arg(long, value_name = "EMAIL")]
    admin_email: Option<String>,

    /// Let anyone create an account in the UI (each new user gets their own
    /// organization). The first account of an empty server can always be
    /// created.
    #[arg(long)]
    allow_signup: bool,
}

fn parse_ingest_key(spec: &str) -> Result<lmql_core::IngestKeyConfig, String> {
    lmql_core::IngestKeyConfig::parse(spec)
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum OutputFormat {
    #[default]
    Table,
    Json,
    Csv,
}

#[derive(Subcommand)]
enum StorageCommands {
    /// List segments
    List {
        /// Data directory
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,
    },

    /// Verify segment integrity (both formats; all segments by default)
    Verify {
        /// Segment file path, or a storage key / segment id substring
        #[arg(long)]
        segment: Option<String>,

        /// Data directory
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,
    },

    /// Upgrade segments: rewrite legacy v1 (.seg) segments as v2 (.vortex),
    /// one per project, and v2 files without range checksums; record the
    /// footer checksum of the others
    Migrate {
        /// Show what would be migrated without changing anything
        #[arg(long)]
        dry_run: bool,

        /// Only the integrity upgrades (leave v1 segments alone)
        #[arg(long)]
        checksums: bool,

        /// Data directory
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,
    },

    /// Retention: move old segments to the archive tier and delete expired ones
    Retention {
        #[command(subcommand)]
        command: storage_cmd::RetentionCommands,
    },

    /// Delete media blobs no live segment references (mark and sweep)
    GcBlobs(storage_cmd::GcBlobsArgs),

    /// Finish or undo segment operations interrupted by a crash, so the
    /// indexes match the manifest again
    RepairIndexes {
        /// Data directory
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,
    },

    /// Index segments the trace index does not cover yet (written before
    /// coverage was tracked), so trace lookups can skip them
    BackfillTraceIndex(storage_cmd::BackfillArgs),

    /// Merge small segments (the compaction policy of the default config)
    Compact {
        /// Data directory
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,
    },

    /// Delete all data of a project (segments, blobs, index entries)
    DeleteProject {
        /// Project name
        project: String,

        /// Show what would be deleted without changing anything
        #[arg(long)]
        dry_run: bool,

        /// Data directory
        #[arg(long, short = 'd')]
        data_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum IndexCommands {
    /// Lookup a trace by ID
    Lookup {
        /// Trace ID to look up
        #[arg(long)]
        trace_id: String,
    },
}

#[derive(Subcommand)]
enum AdminCommands {
    /// Show cluster/server status
    Status {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,
    },

    /// List workers
    ListWorkers {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,
    },

    /// Show detailed statistics
    Stats {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,
    },

    /// Show server configuration
    Config {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,
    },

    /// Drain a worker for rolling restart
    DrainWorker {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,

        /// Drain timeout in seconds
        #[arg(long, short = 't', default_value = "60")]
        timeout: u64,

        /// Wait for drain to complete before returning
        #[arg(long, short = 'w')]
        wait: bool,
    },

    /// Check if a worker is ready to accept requests
    Ready {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,
    },

    /// Show scale status and trigger evaluation
    ScaleStatus {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,
    },

    /// Get scaling recommendations
    Recommend {
        /// Server URL (default: http://localhost:8080)
        #[arg(long, short = 's', default_value = "http://localhost:8080")]
        server: String,

        /// Show detailed output including CLI commands
        #[arg(long, short = 'd')]
        detailed: bool,
    },
}

/// Get the default data directory
fn default_data_dir() -> PathBuf {
    dirs::home_dir()
        .map(|h| h.join(".lmql").join("data"))
        .unwrap_or_else(|| PathBuf::from("./data"))
}

/// Build the server configuration (file, then env, then flags) and run the
/// server until SIGINT/SIGTERM.
async fn run_server(args: ServerArgs) -> anyhow::Result<()> {
    let mut config = match &args.config {
        Some(path) => lmql_server::config_from_file(path)?,
        None => {
            let mut config = lmql_core::Config::default();
            config.storage.data_dir = default_data_dir();
            config
        }
    };
    let applied = lmql_server::apply_env_overrides(&mut config, std::env::vars())?;
    if !applied.is_empty() {
        tracing::info!(variables = ?applied, "Applied environment overrides");
    }

    if let Some(dir) = args.data_dir {
        config.storage.data_dir = dir;
    }
    if let Some(addr) = args.http_address {
        config.server.http_address = addr;
    }
    if let Some(addr) = args.otlp_address {
        config.server.otlp_address = addr;
    }
    if let Some(addr) = args.otlp_http_address {
        config.server.otlp_http_address = addr;
    }
    if let Some(addr) = args.metrics_address {
        config.server.metrics_address = addr;
    }
    if !args.api_keys.is_empty() {
        config.auth.enabled = true;
        config.auth.api_keys.extend(args.api_keys);
    }
    if !args.ingest_keys.is_empty() {
        config.auth.enabled = true;
        config.auth.ingest_keys.extend(args.ingest_keys);
    }
    if args.no_auth {
        config.auth.enabled = false;
    }
    config
        .query
        .file_source_roots
        .extend(args.file_source_roots);
    if let Some(email) = args.admin_email {
        config.auth.admin_email = Some(email);
    }
    if args.allow_signup {
        config.auth.allow_signup = true;
    }

    std::fs::create_dir_all(&config.storage.data_dir).map_err(|e| {
        anyhow::anyhow!(
            "cannot create data directory {}: {}",
            config.storage.data_dir.display(),
            e
        )
    })?;

    let bound = lmql_server::Server::new(config).bind().await?;
    let addr = |a: Option<std::net::SocketAddr>| a.map_or("-".to_string(), |a| a.to_string());
    tracing::info!(
        http = %addr(bound.http_addr()),
        otlp_grpc = %addr(bound.otlp_addr()),
        otlp_http = %addr(bound.otlp_http_addr()),
        metrics = %addr(bound.metrics_addr()),
        "LMStore server ready"
    );
    bound.run(lmql_server::shutdown_signal()).await?;
    Ok(())
}

/// Execute a query against local storage
async fn execute_query(
    data_dir: &std::path::Path,
    query_str: &str,
    format: OutputFormat,
    max_rows: usize,
) -> anyhow::Result<()> {
    // Check if data directory exists
    if !data_dir.exists() {
        anyhow::bail!(
            "Data directory not found: {}\nCreate it or use --data-dir to specify a different location.",
            data_dir.display()
        );
    }

    // Initialize storage backend
    let storage = Arc::new(LocalFsBackend::new(data_dir).await?);

    // Create execution context
    let ctx = Arc::new(ExecutionContext::new(storage));

    // Create executor and run query
    let executor = QueryExecutor::new(ctx);
    let result = executor
        .execute(query_str)
        .await
        .map_err(|e| anyhow::anyhow!("{}", format_error(&e)))?;

    // Format and print results
    match format {
        OutputFormat::Table => print_table(&result.rows, max_rows),
        OutputFormat::Json => print_json(&result.rows, max_rows)?,
        OutputFormat::Csv => print_csv(&result.rows, max_rows),
    }

    // Print stats to stderr so they don't interfere with output
    eprintln!(
        "\n{} rows in {}ms ({} segments scanned)",
        result.stats.rows_output, result.stats.execution_time_ms, result.stats.segments_scanned
    );

    Ok(())
}

/// Execute a query with profiling and display detailed statistics
async fn execute_query_with_profile(
    data_dir: &std::path::Path,
    query_str: &str,
    format: OutputFormat,
    max_rows: usize,
) -> anyhow::Result<()> {
    // Check if data directory exists
    if !data_dir.exists() {
        anyhow::bail!(
            "Data directory not found: {}\nCreate it or use --data-dir to specify a different location.",
            data_dir.display()
        );
    }

    // Initialize storage backend
    let storage = Arc::new(LocalFsBackend::new(data_dir).await?);

    // Create execution context
    let ctx = Arc::new(ExecutionContext::new(storage));

    // Create executor and run query with profiling
    let executor = QueryExecutor::new(ctx);
    let start = std::time::Instant::now();
    let result = executor
        .execute_with_profile(query_str)
        .await
        .map_err(|e| anyhow::anyhow!("{}", format_error(&e)))?;
    let wall_time = start.elapsed();

    // Format and print results
    match format {
        OutputFormat::Table => print_table(&result.rows, max_rows),
        OutputFormat::Json => print_json(&result.rows, max_rows)?,
        OutputFormat::Csv => print_csv(&result.rows, max_rows),
    }

    // Print profile output
    println!();
    println!("PROFILE");
    println!("{}", "=".repeat(70));
    println!();

    // Summary statistics
    println!("Summary:");
    println!("  Rows Output:      {}", result.stats.rows_output);
    println!("  Rows Processed:   {}", result.stats.spans_processed);
    println!("  Segments Scanned: {}", result.stats.segments_scanned);
    println!("  Segments Skipped: {}", result.stats.segments_skipped);
    println!("  Execution Time:   {}ms", result.stats.execution_time_ms);
    println!(
        "  Wall Time:        {:.2}ms",
        wall_time.as_secs_f64() * 1000.0
    );
    println!();

    // Calculate selectivity if we have processed rows
    if result.stats.spans_processed > 0 {
        let selectivity =
            (result.stats.rows_output as f64 / result.stats.spans_processed as f64) * 100.0;
        println!("Efficiency:");
        println!("  Overall Selectivity: {:.1}%", selectivity);
        if result.stats.segments_scanned + result.stats.segments_skipped > 0 {
            let segment_hit_ratio = result.stats.segments_scanned as f64
                / (result.stats.segments_scanned + result.stats.segments_skipped) as f64
                * 100.0;
            println!("  Segment Hit Ratio:   {:.1}%", segment_hit_ratio);
        }
    }

    // If we have detailed profile stats, show them
    if let Some(ref profile) = result.stats.profile {
        if !profile.operators.is_empty() {
            println!();
            println!("Operator Breakdown:");
            println!("{:-<70}", "");
            println!(
                "{:<15} {:>10} {:>10} {:>10} Details",
                "Operator", "Rows In", "Rows Out", "Time (ms)"
            );
            println!("{:-<70}", "");

            for op in &profile.operators {
                println!(
                    "{:<15} {:>10} {:>10} {:>10.2} {}",
                    op.name,
                    op.rows_in,
                    op.rows_out,
                    op.time_ms,
                    op.details.as_deref().unwrap_or("")
                );
            }
            println!("{:-<70}", "");
        }

        if profile.index_hit_ratio > 0.0 {
            println!("  Index Hit Ratio: {:.1}%", profile.index_hit_ratio * 100.0);
        }
    }

    Ok(())
}

/// Show query plan without executing
fn explain_query(query_str: &str) -> anyhow::Result<()> {
    // Parse (could be regular query or diff query)
    let parsed =
        LmqlParser::parse_any(query_str).map_err(|e| anyhow::anyhow!("Parse error: {}", e))?;

    match parsed {
        QueryOrDiff::Query(query) => {
            // Type check
            TypeChecker::check(&query).map_err(|e| anyhow::anyhow!("Type error: {}", e))?;

            // Plan
            let plan = Planner::plan(&query);

            // Print formatted plan
            println!();
            println!("EXPLAIN");
            println!("{}", "=".repeat(70));
            println!();
            println!("Logical Plan:");
            println!("{:-<70}", "");

            // Print the plan tree with nice formatting
            print_plan_tree(&plan.explain());

            println!();
            println!("Optimizations Applied:");
            println!("  - Filter pushdown: enabled");
            println!("  - Consecutive filter combining: enabled");
            println!("  - Time range extraction: enabled");
        }
        QueryOrDiff::Diff(diff) => {
            println!();
            println!("EXPLAIN DIFF QUERY");
            println!("{}", "=".repeat(70));

            // Explain baseline query
            println!();
            println!("Baseline Query:");
            println!("{:-<70}", "");
            TypeChecker::check(&diff.baseline)
                .map_err(|e| anyhow::anyhow!("Type error in baseline: {}", e))?;
            let baseline_plan = Planner::plan(&diff.baseline);
            print_plan_tree(&baseline_plan.explain());

            // Explain comparison query
            println!();
            println!("Comparison Query:");
            println!("{:-<70}", "");
            TypeChecker::check(&diff.comparison)
                .map_err(|e| anyhow::anyhow!("Type error in comparison: {}", e))?;
            let comparison_plan = Planner::plan(&diff.comparison);
            print_plan_tree(&comparison_plan.explain());

            // Explain post-diff stages
            if !diff.stages.is_empty() {
                println!();
                println!("Post-Diff Stages:");
                println!("{:-<70}", "");
                for stage in &diff.stages {
                    println!("  - {}", stage.name());
                }
            }

            println!();
            println!("Diff Operations:");
            println!("  - Join on common string columns");
            println!("  - Compute delta and delta_pct for numeric columns");
        }
    }

    Ok(())
}

/// Print the plan tree with nice ASCII formatting
fn print_plan_tree(plan_str: &str) {
    for line in plan_str.lines() {
        // Count leading spaces to determine depth
        let depth = line.len() - line.trim_start().len();
        let content = line.trim();

        if content.is_empty() {
            continue;
        }

        // Build tree connectors
        let prefix = if depth == 0 {
            String::new()
        } else {
            let indent_level = depth / 2;
            let mut prefix = String::new();
            for _ in 0..indent_level.saturating_sub(1) {
                prefix.push_str("  |");
            }
            if indent_level > 0 {
                prefix.push_str("  +-- ");
            }
            prefix
        };

        println!("{}{}", prefix, content);
    }
}

/// Estimate query cost without executing
async fn estimate_query(data_dir: &std::path::Path, query_str: &str) -> anyhow::Result<()> {
    // Check if data directory exists
    if !data_dir.exists() {
        anyhow::bail!(
            "Data directory not found: {}\nCreate it or use --data-dir to specify a different location.",
            data_dir.display()
        );
    }

    // Parse the query
    let parsed =
        LmqlParser::parse_any(query_str).map_err(|e| anyhow::anyhow!("Parse error: {}", e))?;

    let query = match parsed {
        QueryOrDiff::Query(q) => q,
        QueryOrDiff::Diff(_) => {
            println!();
            println!("ESTIMATE");
            println!("{}", "=".repeat(70));
            println!();
            println!("Note: Cost estimation for diff queries is not yet supported.");
            println!("Diff queries execute two sub-queries and join the results.");
            println!("Use --explain to see the plan for each sub-query.");
            return Ok(());
        }
    };

    TypeChecker::check(&query).map_err(|e| anyhow::anyhow!("Type error: {}", e))?;

    let plan = Planner::plan(&query);

    // Load manifest to get segment metadata
    let storage = Arc::new(LocalFsBackend::new(data_dir).await?);
    let manifest = lmql_storage::ManifestManager::new(storage).await?;
    let current = manifest.current().await;

    // Count segments and estimate costs
    let mut total_segments = 0usize;
    let mut total_spans = 0usize;
    let mut total_bytes = 0u64;
    let mut matching_segments = 0usize;
    let mut matching_spans = 0usize;
    let mut matching_bytes = 0u64;

    // Extract project and time range from plan
    let (project_filter, time_range) = extract_scan_params(&plan.root);

    for entry in current.segments() {
        total_segments += 1;
        total_spans += entry.span_count;
        total_bytes += entry.size_bytes as u64;

        // Check if segment matches filters
        let mut matches = true;

        // Time range filter
        if let Some(ref tr) = time_range {
            if entry.min_timestamp > tr.end || entry.max_timestamp < tr.start {
                matches = false;
            }
        }

        // Project filter
        if matches {
            if let Some(ref proj) = project_filter {
                if !entry.projects.contains(proj) {
                    matches = false;
                }
            }
        }

        if matches {
            matching_segments += 1;
            matching_spans += entry.span_count;
            matching_bytes += entry.size_bytes as u64;
        }
    }

    // Estimate execution time based on segment count and typical performance
    let estimated_time_ms = estimate_execution_time(matching_segments, matching_spans);

    // Print estimation
    println!();
    println!("ESTIMATE");
    println!("{}", "=".repeat(70));
    println!();
    println!("Query Analysis:");
    println!(
        "  Project Filter:   {}",
        project_filter.as_deref().unwrap_or("(none)")
    );
    println!(
        "  Time Range:       {}",
        if time_range.is_some() {
            "specified"
        } else {
            "(none)"
        }
    );
    println!();
    println!("Storage Statistics:");
    println!("  Total Segments:   {}", total_segments);
    println!("  Total Spans:      {}", total_spans);
    println!("  Total Size:       {}", format_bytes(total_bytes));
    println!();
    println!("Estimated Scan:");
    println!(
        "  Segments to Scan: {} ({:.1}% of total)",
        matching_segments,
        if total_segments > 0 {
            matching_segments as f64 / total_segments as f64 * 100.0
        } else {
            0.0
        }
    );
    println!(
        "  Spans to Process: {} ({:.1}% of total)",
        matching_spans,
        if total_spans > 0 {
            matching_spans as f64 / total_spans as f64 * 100.0
        } else {
            0.0
        }
    );
    println!(
        "  Data to Read:     {} ({:.1}% of total)",
        format_bytes(matching_bytes),
        if total_bytes > 0 {
            matching_bytes as f64 / total_bytes as f64 * 100.0
        } else {
            0.0
        }
    );
    println!();
    println!("Estimated Performance:");
    println!(
        "  Execution Time:   {}",
        if estimated_time_ms < 1000 {
            format!("{}ms", estimated_time_ms)
        } else {
            format!("{:.1}s", estimated_time_ms as f64 / 1000.0)
        }
    );
    println!(
        "  Confidence:       {}",
        estimate_confidence(matching_segments)
    );
    println!();

    // Recommendations
    if matching_segments == total_segments && time_range.is_none() {
        println!("Recommendations:");
        println!("  - Add a time range filter (e.g., 'where span.start_time > ago(1h)')");
        println!("    to reduce scan scope and improve performance.");
    }

    Ok(())
}

/// Extract scan parameters from plan node
fn extract_scan_params(
    node: &lmql_query::plan::PlanNode,
) -> (Option<String>, Option<lmql_query::plan::TimeRange>) {
    match node {
        lmql_query::plan::PlanNode::SpanScan {
            project,
            time_range,
            ..
        } => (project.clone(), time_range.clone()),
        lmql_query::plan::PlanNode::TraceScan {
            project,
            time_range,
        } => (project.clone(), time_range.clone()),
        // External table scans don't have project or time_range
        lmql_query::plan::PlanNode::CsvScan { .. }
        | lmql_query::plan::PlanNode::ParquetScan { .. }
        | lmql_query::plan::PlanNode::VortexScan { .. }
        | lmql_query::plan::PlanNode::TableScan { .. }
        | lmql_query::plan::PlanNode::CTEScan { .. } => (None, None),
        lmql_query::plan::PlanNode::RecordScan {
            project,
            time_range,
            ..
        } => (project.clone(), time_range.clone()),
        // For joins and set operations, extract from the left input
        lmql_query::plan::PlanNode::Join { left, .. }
        | lmql_query::plan::PlanNode::Union { left, .. }
        | lmql_query::plan::PlanNode::Intersect { left, .. }
        | lmql_query::plan::PlanNode::Except { left, .. } => extract_scan_params(left),
        lmql_query::plan::PlanNode::Filter { input, .. }
        | lmql_query::plan::PlanNode::Project { input, .. }
        | lmql_query::plan::PlanNode::Limit { input, .. }
        | lmql_query::plan::PlanNode::Sort { input, .. }
        | lmql_query::plan::PlanNode::Aggregate { input, .. }
        | lmql_query::plan::PlanNode::ToTraces { input }
        | lmql_query::plan::PlanNode::Distinct { input }
        | lmql_query::plan::PlanNode::HavingFilter { input, .. }
        | lmql_query::plan::PlanNode::PatternMatch { input, .. }
        | lmql_query::plan::PlanNode::Window { input, .. }
        | lmql_query::plan::PlanNode::Anomaly { input, .. }
        | lmql_query::plan::PlanNode::WindowFunction { input, .. } => extract_scan_params(input),
    }
}

/// Estimate execution time based on segments and spans
fn estimate_execution_time(segments: usize, spans: usize) -> u64 {
    // Base cost per segment (I/O overhead)
    let segment_cost_ms = 10u64;
    // Cost per 1000 spans (processing overhead)
    let span_cost_per_1k_ms = 1u64;

    let segment_time = segments as u64 * segment_cost_ms;
    let span_time = (spans as u64 / 1000) * span_cost_per_1k_ms;

    // Minimum 10ms
    (segment_time + span_time).max(10)
}

/// Estimate confidence level based on available data
fn estimate_confidence(segments: usize) -> &'static str {
    if segments == 0 {
        "Unknown (no matching segments)"
    } else if segments < 5 {
        "High (small dataset)"
    } else if segments < 50 {
        "Medium"
    } else {
        "Low (large scan - consider adding filters)"
    }
}

/// Format an error message for display
fn format_error(err: &lmql_core::Error) -> String {
    match err {
        lmql_core::Error::Query { reason } => format!("Query error: {}", reason),
        lmql_core::Error::InvalidSpan { reason } => format!("Invalid span: {}", reason),
        lmql_core::Error::SegmentNotFound { segment_id } => {
            format!("Segment not found: {}", segment_id)
        }
        _ => format!("{}", err),
    }
}

/// Print results as a formatted table
fn print_table(rows: &[Row], max_rows: usize) {
    if rows.is_empty() {
        println!("(no results)");
        return;
    }

    // Collect all column names from first row (excluding internal fields)
    let columns: Vec<&str> = rows[0]
        .keys()
        .filter(|k| !k.starts_with('_'))
        .map(|k| k.as_ref())
        .collect();

    if columns.is_empty() {
        println!("(no columns to display)");
        return;
    }

    // Sort columns for consistent ordering
    let mut columns: Vec<&str> = columns;
    columns.sort();

    // Create table
    let mut table = Table::new();
    table.set_header(columns.iter().map(|c| Cell::new(*c)));

    // Add rows
    let display_count = rows.len().min(max_rows);
    for row in rows.iter().take(display_count) {
        let cells: Vec<Cell> = columns
            .iter()
            .map(|col| {
                let value = row.get(*col).map(format_value).unwrap_or_default();
                Cell::new(value)
            })
            .collect();
        table.add_row(cells);
    }

    println!("{table}");

    if rows.len() > max_rows {
        println!(
            "... {} more rows (use --max-rows to show more)",
            rows.len() - max_rows
        );
    }
}

/// Print results as JSON
fn print_json(rows: &[Row], max_rows: usize) -> anyhow::Result<()> {
    let display_rows: Vec<serde_json::Value> = rows
        .iter()
        .take(max_rows)
        .map(|row| {
            let map: serde_json::Map<String, serde_json::Value> = row
                .iter()
                .filter(|(k, _)| !k.starts_with('_'))
                .map(|(k, v)| (k.to_string(), value_to_json(v)))
                .collect();
            serde_json::Value::Object(map)
        })
        .collect();

    let json = serde_json::to_string_pretty(&display_rows)?;
    println!("{}", json);

    if rows.len() > max_rows {
        eprintln!(
            "... {} more rows (use --max-rows to show more)",
            rows.len() - max_rows
        );
    }

    Ok(())
}

/// Print results as CSV
fn print_csv(rows: &[Row], max_rows: usize) {
    if rows.is_empty() {
        return;
    }

    // Collect columns
    let mut columns: Vec<&str> = rows[0]
        .keys()
        .filter(|k| !k.starts_with('_'))
        .map(|k| k.as_ref())
        .collect();
    columns.sort();

    // Print header
    println!("{}", columns.join(","));

    // Print rows
    for row in rows.iter().take(max_rows) {
        let values: Vec<String> = columns
            .iter()
            .map(|col| {
                let value = row.get(*col).map(format_value).unwrap_or_default();
                // Escape CSV values
                if value.contains(',') || value.contains('"') || value.contains('\n') {
                    format!("\"{}\"", value.replace('"', "\"\""))
                } else {
                    value
                }
            })
            .collect();
        println!("{}", values.join(","));
    }

    if rows.len() > max_rows {
        eprintln!(
            "... {} more rows (use --max-rows to show more)",
            rows.len() - max_rows
        );
    }
}

/// Format a value for display
fn format_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Int(n) => n.to_string(),
        Value::Float(f) => format!("{:.3}", f),
        Value::String(s) => s.clone(),
        Value::Duration(ns) => format_duration(*ns),
        Value::Timestamp(ts) => ts.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
        Value::Span(span) => format!("<span:{}>", span.name),
        Value::Trace(trace) => format!("<trace:{}>", trace.trace_id),
    }
}

/// Format a duration in nanoseconds to a human-readable string
fn format_duration(ns: i64) -> String {
    if ns < 1_000 {
        format!("{}ns", ns)
    } else if ns < 1_000_000 {
        format!("{:.2}us", ns as f64 / 1_000.0)
    } else if ns < 1_000_000_000 {
        format!("{:.2}ms", ns as f64 / 1_000_000.0)
    } else {
        format!("{:.2}s", ns as f64 / 1_000_000_000.0)
    }
}

/// Convert a Value to a JSON value
fn value_to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Int(n) => serde_json::Value::Number((*n).into()),
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        Value::String(s) => serde_json::Value::String(s.clone()),
        Value::Duration(ns) => serde_json::Value::Number((*ns).into()),
        Value::Timestamp(ts) => serde_json::Value::String(ts.to_rfc3339()),
        Value::Span(_) => serde_json::Value::String("<span>".to_string()),
        Value::Trace(trace) => serde_json::Value::String(format!("<trace:{}>", trace.trace_id)),
    }
}

/// List segments in storage
async fn list_segments(data_dir: &std::path::Path) -> anyhow::Result<()> {
    if !data_dir.exists() {
        anyhow::bail!("Data directory not found: {}", data_dir.display());
    }

    let storage = Arc::new(LocalFsBackend::new(data_dir).await?);
    let manifest = lmql_storage::ManifestManager::new(storage).await?;
    let current = manifest.current().await;

    if current.segments().is_empty() {
        println!("No segments found.");
        return Ok(());
    }

    println!("Segments ({}):", current.segment_count());
    println!("{:-<80}", "");

    for entry in current.segments() {
        println!(
            "  {} ({} spans, {} bytes, {}, {})",
            entry.storage_key,
            entry.span_count,
            entry.size_bytes,
            if entry.is_legacy_format() { "v1" } else { "v2" },
            storage_cmd::tier_label(entry.tier)
        );
        if !entry.projects.is_empty() {
            println!("    Projects: {:?}", entry.projects);
        }
    }

    Ok(())
}

// ============================================================================
// Admin Commands
// ============================================================================

/// Show server status
async fn admin_status(server: &str) -> anyhow::Result<()> {
    let url = format!("{}/admin/status", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let status: serde_json::Value = resp.json().await?;

            println!("LMStore Server Status");
            println!("==================");
            println!();
            println!(
                "Status:   {}",
                status["status"].as_str().unwrap_or("unknown")
            );
            println!(
                "Version:  {}",
                status["version"].as_str().unwrap_or("unknown")
            );
            println!("Role:     {}", status["role"].as_str().unwrap_or("unknown"));
            println!(
                "Uptime:   {}s",
                status["uptime_seconds"].as_u64().unwrap_or(0)
            );
            println!();
            println!("Node Information:");
            if let Some(node) = status.get("node") {
                println!("  ID:       {}", node["id"].as_str().unwrap_or("unknown"));
                println!(
                    "  Hostname: {}",
                    node["hostname"].as_str().unwrap_or("unknown")
                );
                println!(
                    "  HTTP:     {}",
                    node["http_address"].as_str().unwrap_or("unknown")
                );
                println!(
                    "  OTLP:     {}",
                    node["otlp_address"].as_str().unwrap_or("unknown")
                );
            }
            println!();
            println!("Summary:");
            if let Some(summary) = status.get("summary") {
                println!(
                    "  Segments:      {}",
                    summary["segments"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Total Spans:   {}",
                    summary["spans_total"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Index Entries: {}",
                    summary["index_entries"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Storage:       {} bytes",
                    summary["storage_bytes"].as_u64().unwrap_or(0)
                );
            }
        }
        Ok(resp) => {
            anyhow::bail!(
                "Server returned error: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// List workers
async fn admin_list_workers(server: &str) -> anyhow::Result<()> {
    let url = format!("{}/admin/workers", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let workers: serde_json::Value = resp.json().await?;

            println!("LMStore Workers");
            println!("============");
            println!();
            println!("Total workers: {}", workers["total"].as_u64().unwrap_or(0));
            println!();

            if let Some(worker_list) = workers["workers"].as_array() {
                let mut table = Table::new();
                table.set_header(vec!["ID", "Role", "Status", "Address", "Uptime"]);

                for worker in worker_list {
                    let uptime = worker["uptime_seconds"].as_u64().unwrap_or(0);
                    let uptime_str = format_uptime(uptime);

                    table.add_row(vec![
                        Cell::new(worker["id"].as_str().unwrap_or("-")),
                        Cell::new(worker["role"].as_str().unwrap_or("-")),
                        Cell::new(worker["status"].as_str().unwrap_or("-")),
                        Cell::new(worker["address"].as_str().unwrap_or("-")),
                        Cell::new(&uptime_str),
                    ]);
                }

                println!("{table}");
            }
        }
        Ok(resp) => {
            anyhow::bail!(
                "Server returned error: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Show detailed statistics
async fn admin_stats(server: &str) -> anyhow::Result<()> {
    let url = format!("{}/admin/stats", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let stats: serde_json::Value = resp.json().await?;

            println!("LMStore Server Statistics");
            println!("======================");
            println!();

            // Query stats
            println!("Query Statistics:");
            if let Some(query) = stats.get("query") {
                println!(
                    "  In Flight:       {}",
                    query["in_flight"].as_i64().unwrap_or(0)
                );
                println!(
                    "  Total Executed:  {}",
                    query["total_executed"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Successful:      {}",
                    query["successful"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Failed:          {}",
                    query["failed"].as_u64().unwrap_or(0)
                );
            }
            println!();

            // Ingest stats
            println!("Ingest Statistics:");
            if let Some(ingest) = stats.get("ingest") {
                println!(
                    "  Spans Received:  {}",
                    ingest["spans_received"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Spans Valid:     {}",
                    ingest["spans_valid"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Spans Rejected:  {}",
                    ingest["spans_rejected"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Segments Created:{}",
                    ingest["segments_created"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Bytes Written:   {}",
                    format_bytes(ingest["bytes_written"].as_u64().unwrap_or(0))
                );
            }
            println!();

            // Storage stats
            println!("Storage Statistics:");
            if let Some(storage) = stats.get("storage") {
                println!(
                    "  Segment Count:   {}",
                    storage["segment_count"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Total Size:      {}",
                    format_bytes(storage["total_bytes"].as_u64().unwrap_or(0))
                );
                println!(
                    "  WAL Entries:     {}",
                    storage["wal_entries"].as_u64().unwrap_or(0)
                );
            }
            println!();

            // Index stats
            println!("Index Statistics:");
            if let Some(index) = stats.get("index") {
                println!(
                    "  Trace Entries:   {}",
                    index["trace_entries"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Trace Lookups:   {}",
                    index["trace_lookups"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Trace Hits:      {}",
                    index["trace_hits"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Hit Ratio:       {:.2}%",
                    index["hit_ratio"].as_f64().unwrap_or(0.0) * 100.0
                );
                println!(
                    "  Partition Buckets: {}",
                    index["partition_buckets"].as_u64().unwrap_or(0)
                );
            }
        }
        Ok(resp) => {
            anyhow::bail!(
                "Server returned error: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Show server configuration
async fn admin_config(server: &str) -> anyhow::Result<()> {
    let url = format!("{}/admin/config", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let config: serde_json::Value = resp.json().await?;

            println!("LMStore Server Configuration");
            println!("=========================");
            println!();

            println!("Server:");
            if let Some(srv) = config.get("server") {
                println!(
                    "  HTTP Address:    {}",
                    srv["http_address"].as_str().unwrap_or("-")
                );
                println!(
                    "  OTLP Address:    {}",
                    srv["otlp_address"].as_str().unwrap_or("-")
                );
                println!(
                    "  Metrics Address: {}",
                    srv["metrics_address"].as_str().unwrap_or("-")
                );
            }
            println!();

            println!("Ingest:");
            if let Some(ingest) = config.get("ingest") {
                println!(
                    "  Max Batch Size:     {}",
                    ingest["max_batch_size"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Channel Buffer:     {}",
                    ingest["channel_buffer_size"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Max WAL Size:       {}",
                    format_bytes(ingest["max_wal_size_bytes"].as_u64().unwrap_or(0))
                );
            }
            println!();

            println!("Storage:");
            if let Some(storage) = config.get("storage") {
                println!(
                    "  Data Directory:     {}",
                    storage["data_dir"].as_str().unwrap_or("-")
                );
                println!(
                    "  Max Segment Size:   {}",
                    format_bytes(storage["max_segment_size_bytes"].as_u64().unwrap_or(0))
                );
                println!(
                    "  Flush Interval:     {}s",
                    storage["segment_flush_interval_secs"].as_u64().unwrap_or(0)
                );
            }
        }
        Ok(resp) => {
            anyhow::bail!(
                "Server returned error: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Drain a worker for rolling restart
async fn admin_drain_worker(server: &str, timeout_secs: u64, wait: bool) -> anyhow::Result<()> {
    let url = format!("{}/admin/drain", server);
    let client = reqwest::Client::new();

    let request_body = serde_json::json!({
        "timeout_secs": timeout_secs,
        "wait": wait
    });

    println!("Initiating drain on {}...", server);
    println!("  Timeout: {}s", timeout_secs);
    println!("  Wait: {}", wait);
    println!();

    let response = client.post(&url).json(&request_body).send().await;

    match response {
        Ok(resp) => {
            let status = resp.status();
            let body: serde_json::Value = resp.json().await?;

            if status.is_success() || status == reqwest::StatusCode::ACCEPTED {
                println!("Drain Status:");
                println!(
                    "  Success:     {}",
                    body["success"].as_bool().unwrap_or(false)
                );
                println!(
                    "  State:       {}",
                    body["state"].as_str().unwrap_or("unknown")
                );
                println!("  Message:     {}", body["message"].as_str().unwrap_or("-"));
                println!(
                    "  In-flight:   {} requests at start",
                    body["in_flight_at_start"].as_u64().unwrap_or(0)
                );

                if let Some(result) = body.get("result") {
                    println!();
                    println!("Drain Result:");
                    println!(
                        "  Completed:   {} requests",
                        result["in_flight_completed"].as_u64().unwrap_or(0)
                    );
                    println!(
                        "  Timed out:   {} requests",
                        result["in_flight_timed_out"].as_u64().unwrap_or(0)
                    );
                    println!(
                        "  Duration:    {}ms",
                        result["drain_duration_ms"].as_u64().unwrap_or(0)
                    );
                }

                if !wait && body["state"].as_str() == Some("draining") {
                    println!();
                    println!("Note: Drain is in progress. Use --wait to block until complete.");
                    println!("Check status with: lmstore admin ready --server {}", server);
                }
            } else {
                println!("Drain failed:");
                println!("  State:   {}", body["state"].as_str().unwrap_or("unknown"));
                println!("  Message: {}", body["message"].as_str().unwrap_or("-"));
                anyhow::bail!(
                    "Drain failed: {}",
                    body["message"].as_str().unwrap_or("unknown error")
                );
            }
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Check if a worker is ready
async fn admin_ready(server: &str) -> anyhow::Result<()> {
    let url = format!("{}/admin/ready", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) => {
            let status = resp.status();
            let body: serde_json::Value = resp.json().await?;

            let ready = body["ready"].as_bool().unwrap_or(false);
            let state = body["state"].as_str().unwrap_or("unknown");
            let in_flight = body["in_flight"].as_u64().unwrap_or(0);

            println!("Worker Readiness: {}", server);
            println!("=================={}", "=".repeat(server.len()));
            println!();
            println!("  Ready:     {}", if ready { "yes" } else { "no" });
            println!("  State:     {}", state);
            println!("  In-flight: {} requests", in_flight);
            println!();

            if status == reqwest::StatusCode::OK {
                println!("Status: READY (accepting requests)");
            } else if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                println!("Status: NOT READY (draining or drained)");
                std::process::exit(1);
            }
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Show scale status
async fn admin_scale_status(server: &str) -> anyhow::Result<()> {
    let url = format!("{}/admin/scale-status", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let status: serde_json::Value = resp.json().await?;

            println!("LMStore Scale Status");
            println!("=================");
            println!();

            // Current stage
            if let Some(stage) = status.get("current_stage") {
                println!("Current Stage: {}", stage.as_str().unwrap_or("unknown"));
            }

            // Assessment
            if let Some(assessment) = status.get("assessment") {
                let assessment_str = assessment.as_str().unwrap_or("unknown");
                let indicator = match assessment_str {
                    "stable" => "[OK]",
                    "scale_up_recommended" => "[WARN]",
                    "scale_up_urgent" => "[CRITICAL]",
                    "scale_down_possible" => "[INFO]",
                    _ => "",
                };
                println!("Assessment:    {} {}", indicator, assessment_str);
            }

            // Summary
            if let Some(summary) = status.get("summary") {
                println!();
                println!("Summary: {}", summary.as_str().unwrap_or("-"));
            }

            // Metrics
            println!();
            println!("Current Metrics:");
            if let Some(metrics) = status.get("metrics") {
                println!(
                    "  Memory Usage:     {:.1}%",
                    metrics["memory_usage"].as_f64().unwrap_or(0.0) * 100.0
                );
                println!(
                    "  Query P95:        {}ms",
                    metrics["query_latency_p95_ms"].as_u64().unwrap_or(0)
                );
                println!(
                    "  Ingest Queue:     {}",
                    metrics["ingest_queue_depth"].as_u64().unwrap_or(0)
                );
            }

            // Triggers
            println!();
            println!("Trigger Status:");
            if let Some(triggers) = status.get("triggers").and_then(|t| t.as_array()) {
                let mut table = Table::new();
                table.set_header(vec![
                    "Trigger",
                    "State",
                    "Current",
                    "Threshold",
                    "% of Threshold",
                ]);

                for trigger in triggers {
                    let state = trigger["state"].as_str().unwrap_or("-");
                    let state_indicator = match state {
                        "normal" => "OK",
                        "warning" => "WARN",
                        "active" => "ACTIVE",
                        "critical" => "CRIT",
                        _ => state,
                    };

                    table.add_row(vec![
                        Cell::new(trigger["name"].as_str().unwrap_or("-")),
                        Cell::new(state_indicator),
                        Cell::new(format!(
                            "{:.1}",
                            trigger["current_value"].as_f64().unwrap_or(0.0)
                        )),
                        Cell::new(format!(
                            "{:.1}",
                            trigger["threshold"].as_f64().unwrap_or(0.0)
                        )),
                        Cell::new(format!(
                            "{:.1}%",
                            trigger["percentage"].as_f64().unwrap_or(0.0)
                        )),
                    ]);
                }

                println!("{table}");
            }
        }
        Ok(resp) => {
            anyhow::bail!(
                "Server returned error: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Get scaling recommendations
async fn admin_recommend(server: &str, detailed: bool) -> anyhow::Result<()> {
    let url = format!("{}/admin/recommend", server);
    let client = reqwest::Client::new();

    let response = client.get(&url).send().await;

    match response {
        Ok(resp) if resp.status().is_success() => {
            let result: serde_json::Value = resp.json().await?;

            println!("LMStore Scaling Recommendations");
            println!("============================");
            println!();

            // Assessment
            if let Some(assessment) = result.get("assessment") {
                println!(
                    "Current Assessment: {}",
                    assessment.as_str().unwrap_or("unknown")
                );
            }
            println!(
                "Recommendations:    {}",
                result["count"].as_u64().unwrap_or(0)
            );
            println!();

            if let Some(recommendations) = result.get("recommendations").and_then(|r| r.as_array())
            {
                if recommendations.is_empty() {
                    println!("No recommendations at this time.");
                    return Ok(());
                }

                for (i, rec) in recommendations.iter().enumerate() {
                    println!("{}. {}", i + 1, rec["reason"].as_str().unwrap_or("-"));
                    println!("   Priority: {}", rec["priority"].as_str().unwrap_or("-"));
                    println!("   Impact:   {}", rec["impact"].as_str().unwrap_or("-"));

                    if detailed {
                        if let Some(commands) = rec.get("commands").and_then(|c| c.as_array()) {
                            if !commands.is_empty() {
                                println!();
                                println!("   Commands:");
                                for cmd in commands {
                                    println!("     {}", cmd.as_str().unwrap_or("-"));
                                }
                            }
                        }
                    }
                    println!();
                }

                if !detailed
                    && recommendations.iter().any(|r| {
                        r.get("commands")
                            .and_then(|c| c.as_array())
                            .map(|a| !a.is_empty())
                            .unwrap_or(false)
                    })
                {
                    println!("Tip: Use --detailed to see CLI commands for each recommendation.");
                }
            }
        }
        Ok(resp) => {
            anyhow::bail!(
                "Server returned error: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        Err(e) => {
            anyhow::bail!("Failed to connect to server at {}: {}", server, e);
        }
    }

    Ok(())
}

/// Format uptime in a human-readable format
fn format_uptime(seconds: u64) -> String {
    if seconds < 60 {
        format!("{}s", seconds)
    } else if seconds < 3600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else if seconds < 86400 {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    } else {
        format!("{}d {}h", seconds / 86400, (seconds % 86400) / 3600)
    }
}

/// Format bytes in a human-readable format
fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Initialize tracing: RUST_LOG wins; the server logs at info by default.
    let default_level = if matches!(cli.command, Commands::Server(_)) {
        "info"
    } else {
        "error"
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    match cli.command {
        Commands::Server(args) => run_server(args).await?,

        Commands::Query {
            query,
            data_dir,
            explain,
            profile,
            estimate,
            format,
            max_rows,
        } => {
            let data_dir = data_dir.unwrap_or_else(default_data_dir);

            if explain {
                explain_query(&query)?;
            } else if estimate {
                // Estimate query cost without executing
                estimate_query(&data_dir, &query).await?;
            } else if profile {
                // Profile mode: execute with detailed timing and show profile
                execute_query_with_profile(&data_dir, &query, format, max_rows).await?;
            } else {
                execute_query(&data_dir, &query, format, max_rows).await?;
            }
        }

        Commands::Eval(args) => eval_cmd::run(args).await?,
        Commands::Connect(args) => connect_cmd::run(args)?,

        Commands::Storage { command, remote } => {
            let target = |data_dir: Option<PathBuf>| storage_cmd::Target {
                explicit_dir: data_dir.is_some(),
                data_dir: data_dir.unwrap_or_else(default_data_dir),
                remote: remote.clone(),
            };
            match command {
                StorageCommands::List { data_dir } => {
                    let data_dir = data_dir.unwrap_or_else(default_data_dir);
                    list_segments(&data_dir).await?;
                }
                StorageCommands::Verify { segment, data_dir } => {
                    storage_cmd::verify(&target(data_dir), segment.as_deref()).await?;
                }
                StorageCommands::Migrate {
                    dry_run,
                    checksums,
                    data_dir,
                } => {
                    storage_cmd::migrate(&target(data_dir), dry_run, checksums).await?;
                }
                StorageCommands::Retention { command } => match command {
                    storage_cmd::RetentionCommands::Apply(args) => {
                        let t = target(args.data_dir.clone());
                        storage_cmd::retention_apply(args, &t).await?;
                    }
                },
                StorageCommands::GcBlobs(args) => {
                    let t = target(args.data_dir.clone());
                    storage_cmd::gc_blobs(args, &t).await?;
                }
                StorageCommands::RepairIndexes { data_dir } => {
                    storage_cmd::repair_indexes(&target(data_dir)).await?;
                }
                StorageCommands::BackfillTraceIndex(args) => {
                    let t = target(args.data_dir.clone());
                    storage_cmd::backfill_trace_index(args, &t).await?;
                }
                StorageCommands::Compact { data_dir } => {
                    storage_cmd::compact(&target(data_dir)).await?;
                }
                StorageCommands::DeleteProject {
                    project,
                    dry_run,
                    data_dir,
                } => {
                    storage_cmd::delete_project(&target(data_dir), &project, dry_run).await?;
                }
            }
        }

        Commands::Index { command } => match command {
            IndexCommands::Lookup { trace_id } => {
                println!("Index lookup not yet implemented (trace_id: {})", trace_id);
            }
        },

        Commands::Admin { command } => match command {
            AdminCommands::Status { server } => {
                admin_status(&server).await?;
            }
            AdminCommands::ListWorkers { server } => {
                admin_list_workers(&server).await?;
            }
            AdminCommands::Stats { server } => {
                admin_stats(&server).await?;
            }
            AdminCommands::Config { server } => {
                admin_config(&server).await?;
            }
            AdminCommands::DrainWorker {
                server,
                timeout,
                wait,
            } => {
                admin_drain_worker(&server, timeout, wait).await?;
            }
            AdminCommands::Ready { server } => {
                admin_ready(&server).await?;
            }
            AdminCommands::ScaleStatus { server } => {
                admin_scale_status(&server).await?;
            }
            AdminCommands::Recommend { server, detailed } => {
                admin_recommend(&server, detailed).await?;
            }
        },
    }

    Ok(())
}
