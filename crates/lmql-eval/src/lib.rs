//! Scorers over LMStore spans.
//!
//! A scorer is a [Rhai](https://rhai.rs) script with a `score(span)`
//! function. It gets one span (see [`Subject`]) and returns:
//!
//! - `()` when the span has nothing to score (for example no output);
//! - a number, the score (0 to 1, higher is better); or
//! - a map with `score` and optionally `passed`, `label`, `reason` and any
//!   other fields, which are kept as metadata.
//!
//! An optional `info()` returns `#{ name, description, threshold }`;
//! `passed` defaults to `score >= threshold` when a threshold is set.
//!
//! ```rhai
//! fn info() { #{ name: "short_answers", threshold: 0.5 } }
//!
//! fn score(span) {
//!     if span.output == "" { return (); }
//!     if span.output.len() < 400 { 1.0 } else { 0.0 }
//! }
//! ```
//!
//! Scripts run in a sandbox: no file, network or module access, and limits
//! on operations, call depth and sizes. The built-in scorers ([`builtin`])
//! are length, relevance, safety, coherence, errors and latency.
//!
//! This is the groundwork for scores attached to traces: `lmstore eval`
//! runs scorers over the spans of a query and can send the scores back to
//! LMStore as `lmstore.score` events.

use rhai::{Dynamic, Engine, Scope, AST};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error("{scorer}: {message}")]
    Script { scorer: String, message: String },
    #[error("cannot read {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("two scorers are named {0:?}")]
    Duplicate(String),
}

/// The built-in scorers, as (file name, source).
pub const BUILTIN: &[(&str, &str)] = &[
    ("length", include_str!("../scorers/length.rhai")),
    ("relevance", include_str!("../scorers/relevance.rhai")),
    ("safety", include_str!("../scorers/safety.rhai")),
    ("coherence", include_str!("../scorers/coherence.rhai")),
    ("errors", include_str!("../scorers/errors.rhai")),
    ("latency", include_str!("../scorers/latency.rhai")),
];

/// What a scorer sees of a span, built from an LMQL row (`span.*` fields).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Subject {
    pub trace_id: String,
    pub span_id: String,
    pub name: String,
    pub kind: String,
    pub service: String,
    /// The raw status: `ok`, `unset` or `error: <message>`
    pub status: String,
    pub is_error: bool,
    /// The error message ("" when the span did not fail)
    pub error: String,
    /// -1 when unknown
    pub duration_ms: f64,
    pub model: String,
    /// The request: `input.value`, `gen_ai.prompt`, `gen_ai.input.messages`, …
    pub input: String,
    /// The response: `output.value`, `gen_ai.completion`, `gen_ai.output.messages`, …
    pub output: String,
    pub tokens_in: i64,
    pub tokens_out: i64,
    /// Every `span.attributes.*` field, by attribute name
    pub attributes: Map<String, Value>,
}

const INPUT_KEYS: &[&str] = &[
    "input.value",
    "gen_ai.prompt",
    "gen_ai.input.messages",
    "langfuse.observation.input",
    "llm.input_messages",
];
const OUTPUT_KEYS: &[&str] = &[
    "output.value",
    "gen_ai.completion",
    "gen_ai.output.messages",
    "langfuse.observation.output",
    "llm.output_messages",
];

fn as_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn as_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

impl Subject {
    /// From a query row with `span.*` columns (as `from spans()` returns).
    pub fn from_row(row: &Map<String, Value>) -> Self {
        let text = |k: &str| row.get(k).map(as_text).unwrap_or_default();
        let mut attributes = Map::new();
        for (k, v) in row {
            if let Some(name) = k.strip_prefix("span.attributes.") {
                if !v.is_null() {
                    attributes.insert(name.to_string(), v.clone());
                }
            }
        }
        let first = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| attributes.get(*k).map(as_text).filter(|s| !s.is_empty()))
                .unwrap_or_default()
        };
        let status = text("span.status");
        let error = status
            .strip_prefix("error")
            .map(|rest| rest.trim_start_matches(':').trim().to_string());
        Subject {
            trace_id: text("span.trace_id"),
            span_id: text("span.span_id"),
            name: text("span.name"),
            kind: text("span.kind"),
            service: text("span.resource.service_name"),
            is_error: error.is_some(),
            error: error
                .map(|e| if e.is_empty() { "error".into() } else { e })
                .unwrap_or_default(),
            status,
            duration_ms: row
                .get("span.duration_ms")
                .and_then(Value::as_f64)
                .unwrap_or(-1.0),
            model: first(&["gen_ai.request.model", "gen_ai.response.model"]),
            input: first(INPUT_KEYS),
            output: first(OUTPUT_KEYS),
            tokens_in: as_i64(attributes.get("gen_ai.usage.input_tokens")),
            tokens_out: as_i64(attributes.get("gen_ai.usage.output_tokens")),
            attributes,
        }
    }
}

/// One score of one span.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Score {
    pub scorer: String,
    pub trace_id: String,
    pub span_id: String,
    pub span_name: String,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub metadata: Map<String, Value>,
}

/// A sandboxed engine for scorers.
fn engine() -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(2_000_000);
    engine.set_max_call_levels(64);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_string_size(4 * 1024 * 1024);
    engine.set_max_array_size(100_000);
    engine.set_max_map_size(10_000);
    engine.set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new());
    engine.disable_symbol("eval");
    engine.on_print(|s| tracing::debug!(target: "lmstore::scorer", "{s}"));
    engine.on_debug(|s, _, _| tracing::debug!(target: "lmstore::scorer", "{s}"));
    engine
}

/// A compiled scorer.
pub struct Scorer {
    pub name: String,
    pub description: String,
    pub threshold: Option<f64>,
    engine: Arc<Engine>,
    ast: AST,
}

impl std::fmt::Debug for Scorer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scorer")
            .field("name", &self.name)
            .field("threshold", &self.threshold)
            .finish()
    }
}

impl Scorer {
    /// Compile a scorer; `default_name` is used when it has no `info()`.
    pub fn compile(default_name: &str, source: &str) -> Result<Self, EvalError> {
        let engine = Arc::new(engine());
        let err = |message: String| EvalError::Script {
            scorer: default_name.to_string(),
            message,
        };
        let ast = engine.compile(source).map_err(|e| err(e.to_string()))?;
        if !ast
            .iter_functions()
            .any(|f| f.name == "score" && f.params.len() == 1)
        {
            return Err(err("defines no `score(span)` function".into()));
        }
        let mut scorer = Scorer {
            name: default_name.to_string(),
            description: String::new(),
            threshold: None,
            engine,
            ast,
        };
        if scorer
            .ast
            .iter_functions()
            .any(|f| f.name == "info" && f.params.is_empty())
        {
            let info: Dynamic = scorer
                .engine
                .call_fn(&mut Scope::new(), &scorer.ast, "info", ())
                .map_err(|e| err(format!("info(): {e}")))?;
            let info: Value =
                rhai::serde::from_dynamic(&info).map_err(|e| err(format!("info(): {e}")))?;
            if let Some(name) = info.get("name").and_then(Value::as_str) {
                scorer.name = name.to_string();
            }
            if let Some(d) = info.get("description").and_then(Value::as_str) {
                scorer.description = d.to_string();
            }
            scorer.threshold = info.get("threshold").and_then(Value::as_f64);
        }
        Ok(scorer)
    }

    /// Score one span: `None` when the scorer does not apply.
    pub fn score(&self, subject: &Subject) -> Result<Option<Score>, EvalError> {
        let err = |message: String| EvalError::Script {
            scorer: self.name.clone(),
            message,
        };
        let arg = rhai::serde::to_dynamic(subject).map_err(|e| err(e.to_string()))?;
        let result: Dynamic = self
            .engine
            .call_fn(&mut Scope::new(), &self.ast, "score", (arg,))
            .map_err(|e| err(e.to_string()))?;
        if result.is_unit() {
            return Ok(None);
        }
        let value: Value = rhai::serde::from_dynamic(&result).map_err(|e| err(e.to_string()))?;
        let mut score = Score {
            scorer: self.name.clone(),
            trace_id: subject.trace_id.clone(),
            span_id: subject.span_id.clone(),
            span_name: subject.name.clone(),
            value: 0.0,
            passed: None,
            label: None,
            reason: None,
            metadata: Map::new(),
        };
        match value {
            Value::Number(n) => score.value = n.as_f64().unwrap_or(f64::NAN),
            Value::Object(mut map) => {
                score.value = map
                    .remove("score")
                    .and_then(|v| v.as_f64())
                    .ok_or_else(|| err("the returned map has no numeric `score`".into()))?;
                score.passed = map.remove("passed").and_then(|v| v.as_bool());
                score.label = map
                    .remove("label")
                    .map(|v| as_text(&v))
                    .filter(|s| !s.is_empty());
                score.reason = map
                    .remove("reason")
                    .map(|v| as_text(&v))
                    .filter(|s| !s.is_empty());
                score.metadata = map;
            }
            other => {
                return Err(err(format!(
                    "score() returned {other}, expected (), a number or a map"
                )))
            }
        }
        if !score.value.is_finite() {
            return Err(err("the score is not a finite number".into()));
        }
        if score.passed.is_none() {
            score.passed = self.threshold.map(|t| score.value >= t);
        }
        Ok(Some(score))
    }
}

/// The built-in scorers.
pub fn builtin() -> Vec<Scorer> {
    BUILTIN
        .iter()
        .map(|(name, src)| Scorer::compile(name, src).expect("built-in scorers compile"))
        .collect()
}

/// Every `*.rhai` file of a directory (or one file), sorted by name.
pub fn load(path: &Path) -> Result<Vec<Scorer>, EvalError> {
    let io = |source| EvalError::Io {
        path: path.display().to_string(),
        source,
    };
    let mut files = Vec::new();
    if path.is_dir() {
        for entry in std::fs::read_dir(path).map_err(io)? {
            let p = entry.map_err(io)?.path();
            if p.extension().is_some_and(|e| e == "rhai") {
                files.push(p);
            }
        }
        files.sort();
    } else {
        files.push(path.to_path_buf());
    }
    files
        .into_iter()
        .map(|p| {
            let source = std::fs::read_to_string(&p).map_err(|source| EvalError::Io {
                path: p.display().to_string(),
                source,
            })?;
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("scorer");
            Scorer::compile(stem, &source)
        })
        .collect()
}

/// Scores of a run, and the scorer errors met on the way.
#[derive(Debug, Default)]
pub struct Run {
    pub scores: Vec<Score>,
    pub errors: Vec<String>,
}

/// Run every scorer over every row.
pub fn run(scorers: &[Scorer], rows: &[Map<String, Value>]) -> Result<Run, EvalError> {
    let mut names = std::collections::HashSet::new();
    for s in scorers {
        if !names.insert(&s.name) {
            return Err(EvalError::Duplicate(s.name.clone()));
        }
    }
    let mut out = Run::default();
    for row in rows {
        let subject = Subject::from_row(row);
        for scorer in scorers {
            match scorer.score(&subject) {
                Ok(Some(score)) => out.scores.push(score),
                Ok(None) => {}
                Err(e) => out.errors.push(format!("span {}: {e}", subject.span_id)),
            }
        }
    }
    Ok(out)
}

/// Per scorer: spans scored, mean score and pass rate.
pub fn summary(scores: &[Score]) -> Vec<Value> {
    let mut by: Vec<(String, Vec<&Score>)> = Vec::new();
    for s in scores {
        match by.iter_mut().find(|(n, _)| *n == s.scorer) {
            Some((_, list)) => list.push(s),
            None => by.push((s.scorer.clone(), vec![s])),
        }
    }
    by.into_iter()
        .map(|(name, list)| {
            let n = list.len() as f64;
            let judged: Vec<bool> = list.iter().filter_map(|s| s.passed).collect();
            json!({
                "scorer": name,
                "spans": list.len(),
                "mean": list.iter().map(|s| s.value).sum::<f64>() / n,
                "pass_rate": if judged.is_empty() {
                    Value::Null
                } else {
                    json!(judged.iter().filter(|p| **p).count() as f64 / judged.len() as f64)
                },
            })
        })
        .collect()
}

/// The event name of scores sent to LMStore.
pub const SCORE_EVENT: &str = "lmstore.score";

fn otlp_attr(key: &str, value: &Value) -> Option<Value> {
    let v = match value {
        Value::Null => return None,
        Value::Bool(b) => json!({ "boolValue": b }),
        Value::Number(n) if n.is_i64() => json!({ "intValue": n.to_string() }),
        Value::Number(n) => json!({ "doubleValue": n.as_f64() }),
        Value::String(s) => json!({ "stringValue": s }),
        other => json!({ "stringValue": other.to_string() }),
    };
    Some(json!({ "key": key, "value": v }))
}

/// Scores as an OTLP/HTTP JSON logs request: one `lmstore.score` event per
/// score, linked to its span by trace and span id, with `score.*`
/// attributes. Query them with
/// `from events() | where event.name = "lmstore.score"`.
pub fn otlp_logs(scores: &[Score], time_unix_nano: u128) -> Value {
    let records: Vec<Value> = scores
        .iter()
        .map(|s| {
            let mut attrs = vec![
                otlp_attr("event.name", &json!(SCORE_EVENT)),
                otlp_attr("score.name", &json!(s.scorer)),
                otlp_attr("score.value", &json!(s.value)),
                otlp_attr("span.name", &json!(s.span_name)),
                otlp_attr("score.passed", &json!(s.passed)),
                otlp_attr("score.label", &json!(s.label)),
                otlp_attr("score.reason", &json!(s.reason)),
            ];
            for (k, v) in &s.metadata {
                attrs.push(otlp_attr(&format!("score.metadata.{k}"), v));
            }
            let hex = |id: &str, len: usize| {
                if id.len() == len && id.chars().all(|c| c.is_ascii_hexdigit()) {
                    id.to_ascii_lowercase()
                } else {
                    String::new()
                }
            };
            json!({
                "timeUnixNano": time_unix_nano.to_string(),
                "observedTimeUnixNano": time_unix_nano.to_string(),
                "severityNumber": 9,
                "body": { "stringValue": SCORE_EVENT },
                "traceId": hex(&s.trace_id, 32),
                "spanId": hex(&s.span_id, 16),
                "attributes": attrs.into_iter().flatten().collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "resourceLogs": [{
        "resource": { "attributes": [ { "key": "service.name", "value": { "stringValue": "lmstore-eval" } } ] },
        "scopeLogs": [{ "scope": { "name": "lmstore.eval" }, "logRecords": records }],
    }]})
}

#[cfg(test)]
mod tests;
