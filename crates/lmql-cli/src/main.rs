//! LMQL Command-Line Interface

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::{Parser, Subcommand, ValueEnum};
use comfy_table::{Cell, Table};
use lmql_query::exec::{ExecutionContext, QueryExecutor, Row, Value};
use lmql_query::{Parser as LmqlParser, Planner, TypeChecker};
use lmql_storage::LocalFsBackend;
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(name = "lmql")]
#[command(about = "LMQL - Trace-native query language for AI observability")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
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

        /// Output format
        #[arg(long, short = 'f', default_value = "table")]
        format: OutputFormat,

        /// Maximum rows to display
        #[arg(long, default_value = "100")]
        max_rows: usize,
    },

    /// Storage operations
    Storage {
        #[command(subcommand)]
        command: StorageCommands,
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

    /// Verify segment integrity
    Verify {
        /// Segment path/pattern
        #[arg(long)]
        segment: String,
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
}

/// Get the default data directory
fn default_data_dir() -> PathBuf {
    dirs::home_dir()
        .map(|h| h.join(".lmql").join("data"))
        .unwrap_or_else(|| PathBuf::from("./data"))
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
    let result = executor.execute(query_str).await.map_err(|e| {
        anyhow::anyhow!("{}", format_error(&e))
    })?;

    // Format and print results
    match format {
        OutputFormat::Table => print_table(&result.rows, max_rows),
        OutputFormat::Json => print_json(&result.rows, max_rows)?,
        OutputFormat::Csv => print_csv(&result.rows, max_rows),
    }

    // Print stats to stderr so they don't interfere with output
    eprintln!(
        "\n{} rows in {}ms ({} segments scanned)",
        result.stats.rows_output,
        result.stats.execution_time_ms,
        result.stats.segments_scanned
    );

    Ok(())
}

/// Show query plan without executing
fn explain_query(query_str: &str) -> anyhow::Result<()> {
    // Parse
    let query = LmqlParser::parse(query_str).map_err(|e| {
        anyhow::anyhow!("Parse error: {}", e)
    })?;

    // Type check
    TypeChecker::check(&query).map_err(|e| {
        anyhow::anyhow!("Type error: {}", e)
    })?;

    // Plan
    let plan = Planner::plan(&query);

    // Print plan
    println!("Query Plan:");
    println!("===========");
    println!("{}", plan.explain());

    Ok(())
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
            "  {} ({} spans, {} bytes)",
            entry.storage_key,
            entry.span_count,
            entry.size_bytes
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

            println!("LMQL Server Status");
            println!("==================");
            println!();
            println!("Status:   {}", status["status"].as_str().unwrap_or("unknown"));
            println!("Version:  {}", status["version"].as_str().unwrap_or("unknown"));
            println!("Role:     {}", status["role"].as_str().unwrap_or("unknown"));
            println!("Uptime:   {}s", status["uptime_seconds"].as_u64().unwrap_or(0));
            println!();
            println!("Node Information:");
            if let Some(node) = status.get("node") {
                println!("  ID:       {}", node["id"].as_str().unwrap_or("unknown"));
                println!("  Hostname: {}", node["hostname"].as_str().unwrap_or("unknown"));
                println!("  HTTP:     {}", node["http_address"].as_str().unwrap_or("unknown"));
                println!("  OTLP:     {}", node["otlp_address"].as_str().unwrap_or("unknown"));
            }
            println!();
            println!("Summary:");
            if let Some(summary) = status.get("summary") {
                println!("  Segments:      {}", summary["segments"].as_u64().unwrap_or(0));
                println!("  Total Spans:   {}", summary["spans_total"].as_u64().unwrap_or(0));
                println!("  Index Entries: {}", summary["index_entries"].as_u64().unwrap_or(0));
                println!("  Storage:       {} bytes", summary["storage_bytes"].as_u64().unwrap_or(0));
            }
        }
        Ok(resp) => {
            anyhow::bail!("Server returned error: {} {}", resp.status(), resp.text().await.unwrap_or_default());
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

            println!("LMQL Workers");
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
            anyhow::bail!("Server returned error: {} {}", resp.status(), resp.text().await.unwrap_or_default());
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

            println!("LMQL Server Statistics");
            println!("======================");
            println!();

            // Query stats
            println!("Query Statistics:");
            if let Some(query) = stats.get("query") {
                println!("  In Flight:       {}", query["in_flight"].as_i64().unwrap_or(0));
                println!("  Total Executed:  {}", query["total_executed"].as_u64().unwrap_or(0));
                println!("  Successful:      {}", query["successful"].as_u64().unwrap_or(0));
                println!("  Failed:          {}", query["failed"].as_u64().unwrap_or(0));
            }
            println!();

            // Ingest stats
            println!("Ingest Statistics:");
            if let Some(ingest) = stats.get("ingest") {
                println!("  Spans Received:  {}", ingest["spans_received"].as_u64().unwrap_or(0));
                println!("  Spans Valid:     {}", ingest["spans_valid"].as_u64().unwrap_or(0));
                println!("  Spans Rejected:  {}", ingest["spans_rejected"].as_u64().unwrap_or(0));
                println!("  Segments Created:{}", ingest["segments_created"].as_u64().unwrap_or(0));
                println!("  Bytes Written:   {}", format_bytes(ingest["bytes_written"].as_u64().unwrap_or(0)));
            }
            println!();

            // Storage stats
            println!("Storage Statistics:");
            if let Some(storage) = stats.get("storage") {
                println!("  Segment Count:   {}", storage["segment_count"].as_u64().unwrap_or(0));
                println!("  Total Size:      {}", format_bytes(storage["total_bytes"].as_u64().unwrap_or(0)));
                println!("  WAL Entries:     {}", storage["wal_entries"].as_u64().unwrap_or(0));
            }
            println!();

            // Index stats
            println!("Index Statistics:");
            if let Some(index) = stats.get("index") {
                println!("  Trace Entries:   {}", index["trace_entries"].as_u64().unwrap_or(0));
                println!("  Trace Lookups:   {}", index["trace_lookups"].as_u64().unwrap_or(0));
                println!("  Trace Hits:      {}", index["trace_hits"].as_u64().unwrap_or(0));
                println!("  Hit Ratio:       {:.2}%", index["hit_ratio"].as_f64().unwrap_or(0.0) * 100.0);
                println!("  Partition Buckets: {}", index["partition_buckets"].as_u64().unwrap_or(0));
            }
        }
        Ok(resp) => {
            anyhow::bail!("Server returned error: {} {}", resp.status(), resp.text().await.unwrap_or_default());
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

            println!("LMQL Server Configuration");
            println!("=========================");
            println!();

            println!("Server:");
            if let Some(srv) = config.get("server") {
                println!("  HTTP Address:    {}", srv["http_address"].as_str().unwrap_or("-"));
                println!("  OTLP Address:    {}", srv["otlp_address"].as_str().unwrap_or("-"));
                println!("  Metrics Address: {}", srv["metrics_address"].as_str().unwrap_or("-"));
            }
            println!();

            println!("Ingest:");
            if let Some(ingest) = config.get("ingest") {
                println!("  Max Batch Size:     {}", ingest["max_batch_size"].as_u64().unwrap_or(0));
                println!("  Channel Buffer:     {}", ingest["channel_buffer_size"].as_u64().unwrap_or(0));
                println!("  Max WAL Size:       {}", format_bytes(ingest["max_wal_size_bytes"].as_u64().unwrap_or(0)));
            }
            println!();

            println!("Storage:");
            if let Some(storage) = config.get("storage") {
                println!("  Data Directory:     {}", storage["data_dir"].as_str().unwrap_or("-"));
                println!("  Max Segment Size:   {}", format_bytes(storage["max_segment_size_bytes"].as_u64().unwrap_or(0)));
                println!("  Flush Interval:     {}s", storage["segment_flush_interval_secs"].as_u64().unwrap_or(0));
            }
        }
        Ok(resp) => {
            anyhow::bail!("Server returned error: {} {}", resp.status(), resp.text().await.unwrap_or_default());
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
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Query {
            query,
            data_dir,
            explain,
            profile,
            format,
            max_rows,
        } => {
            let data_dir = data_dir.unwrap_or_else(default_data_dir);

            if explain {
                explain_query(&query)?;
            } else if profile {
                // Profile mode: execute with detailed timing
                eprintln!("Executing with profiling...");
                let start = std::time::Instant::now();
                execute_query(&data_dir, &query, format, max_rows).await?;
                eprintln!("Total wall time: {:?}", start.elapsed());
            } else {
                execute_query(&data_dir, &query, format, max_rows).await?;
            }
        }

        Commands::Storage { command } => match command {
            StorageCommands::List { data_dir } => {
                let data_dir = data_dir.unwrap_or_else(default_data_dir);
                list_segments(&data_dir).await?;
            }
            StorageCommands::Verify { segment } => {
                println!("Storage verify not yet implemented (segment: {})", segment);
            }
        },

        Commands::Index { command } => match command {
            IndexCommands::Lookup { trace_id } => {
                println!(
                    "Index lookup not yet implemented (trace_id: {})",
                    trace_id
                );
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
        },
    }

    Ok(())
}
