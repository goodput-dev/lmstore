//! `lmstore eval`: run scorers over the spans of a query.

use comfy_table::{Cell, Table};
use lmql_eval::{Score, Scorer};
use lmql_query::exec::{ExecutionContext, QueryExecutor};
use lmql_storage::LocalFsBackend;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Arc;

use crate::OutputFormat;

/// Spans scored when no query is given: model calls of the last day.
pub const DEFAULT_QUERY: &str = "from spans()\n| where span.start_time > ago(24h) and span.attributes.gen_ai.request.model is not null\n| limit 1000";

#[derive(clap::Args)]
pub struct EvalArgs {
    /// LMQL selecting the spans to score (`from spans() | ...`). Default:
    /// spans with a model of the last 24 hours, at most 1000
    #[arg(long, short = 'q')]
    pub query: Option<String>,

    /// Scorer files or directories of `*.rhai` scorers (repeatable)
    #[arg(long, short = 's')]
    pub scorers: Vec<PathBuf>,

    /// Run only these scorers (by name, repeatable)
    #[arg(long)]
    pub only: Vec<String>,

    /// Leave out the built-in scorers (length, relevance, safety,
    /// coherence, errors, latency)
    #[arg(long)]
    pub no_builtin: bool,

    /// List the scorers and exit
    #[arg(long)]
    pub list: bool,

    /// Data directory to query (default: ~/.lmql/data); ignored with --server
    #[arg(long, short = 'd')]
    pub data_dir: Option<PathBuf>,

    /// Query a running server instead of the data directory
    #[arg(long)]
    pub server: Option<String>,

    /// API key for --server
    #[arg(long, env = "LMSTORE_API_KEY")]
    pub api_key: Option<String>,

    /// Project to query (with --server) and to send scores to (with an
    /// admin key)
    #[arg(long, short = 'p')]
    pub project: Option<String>,

    /// Send the scores to this OTLP/HTTP endpoint (e.g.
    /// http://localhost:4318) as `lmstore.score` events
    #[arg(long)]
    pub emit: Option<String>,

    /// Ingest key for --emit
    #[arg(long, env = "LMSTORE_INGEST_KEY")]
    pub ingest_key: Option<String>,

    /// Output format of the scores
    #[arg(long, short = 'f', default_value = "table")]
    pub format: OutputFormat,

    /// Maximum score rows to print (the summary covers all)
    #[arg(long, default_value = "50")]
    pub max_rows: usize,
}

fn scorers(args: &EvalArgs) -> anyhow::Result<Vec<Scorer>> {
    let mut list = if args.no_builtin {
        Vec::new()
    } else {
        lmql_eval::builtin()
    };
    for path in &args.scorers {
        list.extend(lmql_eval::load(path)?);
    }
    if !args.only.is_empty() {
        for name in &args.only {
            if !list.iter().any(|s| &s.name == name) {
                anyhow::bail!("no scorer named {name:?}");
            }
        }
        list.retain(|s| args.only.contains(&s.name));
    }
    if list.is_empty() {
        anyhow::bail!("no scorers: drop --no-builtin or pass --scorers");
    }
    Ok(list)
}

async fn rows(args: &EvalArgs, query: &str) -> anyhow::Result<Vec<Map<String, Value>>> {
    if let Some(server) = &args.server {
        let mut body = json!({ "query": query });
        if let Some(p) = &args.project {
            body["project"] = json!(p);
        }
        let mut request = reqwest::Client::new()
            .post(format!("{}/query", server.trim_end_matches('/')))
            .json(&body);
        if let Some(key) = &args.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await?;
        let status = response.status();
        let body: Value = response.json().await?;
        if !status.is_success() {
            anyhow::bail!(
                "query failed ({status}): {}",
                body.get("details")
                    .or_else(|| body.get("error"))
                    .unwrap_or(&body)
            );
        }
        return Ok(body["rows"]
            .as_array()
            .map(|rows| rows.iter().filter_map(|r| r.as_object().cloned()).collect())
            .unwrap_or_default());
    }
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(crate::default_data_dir);
    if !data_dir.exists() {
        anyhow::bail!("Data directory not found: {}", data_dir.display());
    }
    let storage = Arc::new(LocalFsBackend::new(&data_dir).await?);
    let executor = QueryExecutor::new(Arc::new(ExecutionContext::new(storage)));
    let result = executor
        .execute(query)
        .await
        .map_err(|e| anyhow::anyhow!("{}", crate::format_error(&e)))?;
    Ok(result
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|(k, v)| (k.to_string(), crate::value_to_json(v)))
                .collect()
        })
        .collect())
}

async fn emit(args: &EvalArgs, endpoint: &str, scores: &[Score]) -> anyhow::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let client = reqwest::Client::new();
    for chunk in scores.chunks(500) {
        let mut request = client
            .post(format!("{}/v1/logs", endpoint.trim_end_matches('/')))
            .json(&lmql_eval::otlp_logs(chunk, now));
        if let Some(key) = &args.ingest_key {
            request = request.bearer_auth(key);
        }
        if let Some(p) = &args.project {
            request = request.header("x-lmql-project", p);
        }
        let response = request.send().await?;
        if !response.status().is_success() {
            let status = response.status();
            anyhow::bail!(
                "sending scores failed ({status}): {}",
                response.text().await?
            );
        }
    }
    Ok(())
}

fn fmt_value(v: f64) -> String {
    format!("{v:.2}")
}

pub async fn run(args: EvalArgs) -> anyhow::Result<()> {
    let scorers = scorers(&args)?;
    if args.list {
        let mut table = Table::new();
        table.set_header(vec!["Scorer", "Threshold", "Description"]);
        for s in &scorers {
            table.add_row(vec![
                Cell::new(&s.name),
                Cell::new(s.threshold.map(fmt_value).unwrap_or_else(|| "-".into())),
                Cell::new(&s.description),
            ]);
        }
        println!("{table}");
        return Ok(());
    }

    let query = args
        .query
        .clone()
        .unwrap_or_else(|| DEFAULT_QUERY.to_string());
    let rows = rows(&args, &query).await?;
    let out = lmql_eval::run(&scorers, &rows)?;
    for e in out.errors.iter().take(20) {
        eprintln!("warning: {e}");
    }
    if out.errors.len() > 20 {
        eprintln!("warning: ... {} more scorer errors", out.errors.len() - 20);
    }

    match args.format {
        OutputFormat::Json => {
            let value = json!({
                "summary": lmql_eval::summary(&out.scores),
                "scores": out.scores.iter().take(args.max_rows).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string_pretty(&value)?);
        }
        OutputFormat::Csv => {
            println!("trace_id,span_id,span_name,scorer,value,passed,label");
            for s in out.scores.iter().take(args.max_rows) {
                let q = |v: &str| format!("\"{}\"", v.replace('"', "\"\""));
                println!(
                    "{},{},{},{},{},{},{}",
                    s.trace_id,
                    s.span_id,
                    q(&s.span_name),
                    q(&s.scorer),
                    s.value,
                    s.passed.map(|p| p.to_string()).unwrap_or_default(),
                    q(s.label.as_deref().unwrap_or(""))
                );
            }
        }
        OutputFormat::Table => {
            let mut table = Table::new();
            table.set_header(vec!["Trace", "Span", "Scorer", "Score", "Pass", "Label"]);
            for s in out.scores.iter().take(args.max_rows) {
                table.add_row(vec![
                    Cell::new(s.trace_id.get(..12).unwrap_or(&s.trace_id)),
                    Cell::new(&s.span_name),
                    Cell::new(&s.scorer),
                    Cell::new(fmt_value(s.value)),
                    Cell::new(match s.passed {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "-",
                    }),
                    Cell::new(s.label.as_deref().unwrap_or("")),
                ]);
            }
            println!("{table}");
            let mut summary = Table::new();
            summary.set_header(vec!["Scorer", "Spans", "Mean", "Pass rate"]);
            for s in lmql_eval::summary(&out.scores) {
                summary.add_row(vec![
                    Cell::new(s["scorer"].as_str().unwrap_or("")),
                    Cell::new(s["spans"].to_string()),
                    Cell::new(fmt_value(s["mean"].as_f64().unwrap_or(0.0))),
                    Cell::new(
                        s["pass_rate"]
                            .as_f64()
                            .map(|r| format!("{:.0}%", r * 100.0))
                            .unwrap_or_else(|| "-".into()),
                    ),
                ]);
            }
            println!("{summary}");
        }
    }
    eprintln!(
        "\n{} spans, {} scores from {} scorers",
        rows.len(),
        out.scores.len(),
        scorers.len()
    );

    if let Some(endpoint) = &args.emit {
        emit(&args, endpoint, &out.scores).await?;
        eprintln!(
            "sent {} scores to {endpoint} as `{}` events",
            out.scores.len(),
            lmql_eval::SCORE_EVENT
        );
    }
    Ok(())
}
