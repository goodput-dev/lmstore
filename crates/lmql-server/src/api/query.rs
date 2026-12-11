//! Query API handlers

use axum::{extract::State, http::HeaderMap, Extension, Json};
use lmql_core::metrics;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

use crate::api::error::ApiError;
use crate::middleware::Principal;
use crate::state::ServerState;
use lmql_query::exec::ProjectScope;
use lmql_query::{Parser, Planner, TypeChecker};

/// Query request body
#[derive(Debug, Deserialize)]
pub struct QueryRequest {
    /// The LMQL query string
    pub query: String,
    /// Timeout in milliseconds (default: 30000)
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// Project that sources naming none read (also `x-lmql-project`)
    #[serde(default)]
    pub project: Option<String>,
}

fn default_timeout() -> u64 {
    30000
}

/// Query response body
#[derive(Debug, Serialize)]
pub struct QueryResponse {
    /// Result rows
    pub rows: Vec<serde_json::Value>,
    /// Execution statistics
    pub stats: QueryStats,
}

/// Query execution statistics
#[derive(Debug, Serialize)]
pub struct QueryStats {
    /// Number of rows returned
    pub rows_returned: usize,
    /// Number of segments scanned
    pub segments_scanned: usize,
    /// Execution time in milliseconds
    pub execution_time_ms: u64,
}

/// Execute a query
pub async fn query_handler(
    State(state): State<Arc<RwLock<ServerState>>>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    Json(request): Json<QueryRequest>,
) -> Result<Json<QueryResponse>, ApiError> {
    let timeout = Duration::from_millis(request.timeout_ms);
    let Some(Extension(principal)) = principal else {
        return Err(ApiError::unauthorized("Missing credentials."));
    };
    let requested = request
        .project
        .as_deref()
        .or_else(|| {
            headers
                .get(lmql_ingest::otlp::PROJECT_HEADER)
                .and_then(|v| v.to_str().ok())
        })
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let scope = {
        let state = state.read().await;
        let store = state.auth_store.as_deref();
        let scope = principal.query_scope(store, requested.as_deref())?;
        principal.consume_query(store, scope.as_ref())?;
        scope
    };

    // Execute with timeout
    let result = tokio::time::timeout(timeout, execute_query(state, request.query, scope)).await;

    match result {
        Ok(Ok(response)) => Ok(Json(response)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(ApiError::Timeout {
            timeout_ms: timeout.as_millis() as u64,
        }),
    }
}

/// Execute the query without timeout
async fn execute_query(
    state: Arc<RwLock<ServerState>>,
    query_str: String,
    scope: Option<ProjectScope>,
) -> Result<QueryResponse, ApiError> {
    let start = Instant::now();

    // Increment in-flight queries counter
    metrics::QUERY_IN_FLIGHT.inc();

    // Determine query type from the query string
    let query_type = if query_str.to_lowercase().starts_with("select") {
        "sql"
    } else {
        "lmql"
    };

    let state = state.read().await;

    // Check if executor is available (not in IngestOnly mode)
    let executor = match &state.executor {
        Some(exec) => exec,
        None => {
            metrics::QUERY_IN_FLIGHT.dec();
            return Err(ApiError::Internal {
                message: "Query execution not available in ingest-only mode".to_string(),
            });
        }
    };

    // Execute the query, within the caller's projects
    let scoped;
    let executor = if scope.is_some() {
        scoped = executor.scoped(scope);
        &scoped
    } else {
        executor
    };
    let result = match executor.execute(&query_str).await {
        Ok(r) => r,
        Err(e) => {
            // Record error metrics
            metrics::QUERY_IN_FLIGHT.dec();
            let latency = start.elapsed().as_secs_f64();
            metrics::record_query_error(query_type, latency);
            return Err(e.into());
        }
    };

    // Decrement in-flight queries counter
    metrics::QUERY_IN_FLIGHT.dec();

    // Record success metrics
    let latency = start.elapsed().as_secs_f64();
    metrics::record_query_success(
        query_type,
        latency,
        result.rows.len(),
        result.stats.segments_scanned,
    );

    // Convert rows to JSON
    let rows: Vec<serde_json::Value> = result
        .rows
        .into_iter()
        .map(|row| {
            let map: serde_json::Map<String, serde_json::Value> = row
                .into_iter()
                .filter(|(k, _)| !k.starts_with('_')) // Filter internal fields
                .map(|(k, v)| (k.into_owned(), value_to_json(v)))
                .collect();
            serde_json::Value::Object(map)
        })
        .collect();

    Ok(QueryResponse {
        stats: QueryStats {
            rows_returned: rows.len(),
            segments_scanned: result.stats.segments_scanned,
            execution_time_ms: result.stats.execution_time_ms,
        },
        rows,
    })
}

/// Convert a query value to JSON
fn value_to_json(value: lmql_query::exec::Value) -> serde_json::Value {
    use lmql_query::exec::Value;

    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(b),
        Value::Int(n) => serde_json::Value::Number(n.into()),
        Value::Float(f) => serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        Value::String(s) => serde_json::Value::String(s),
        Value::Duration(ns) => serde_json::Value::Number(ns.into()),
        Value::Timestamp(ts) => serde_json::Value::String(ts.to_rfc3339()),
        Value::Span(_) => serde_json::Value::String("<span>".to_string()),
        Value::Trace(trace) => serde_json::Value::String(format!("<trace:{}>", trace.trace_id)),
    }
}

/// Query explain request
#[derive(Debug, Deserialize)]
pub struct ExplainRequest {
    /// The LMQL query string
    pub query: String,
}

/// Query explain response
#[derive(Debug, Serialize)]
pub struct ExplainResponse {
    /// Human-readable query plan
    pub plan: String,
    /// Raw AST (for debugging)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ast: Option<String>,
}

/// Explain a query without executing it
pub async fn explain_handler(
    Json(request): Json<ExplainRequest>,
) -> Result<Json<ExplainResponse>, ApiError> {
    // Parse the query
    let query = Parser::parse(&request.query).map_err(|e| ApiError::ParseError {
        message: e.to_string(),
    })?;

    // Type check
    TypeChecker::check(&query).map_err(|e| ApiError::TypeError {
        message: e.to_string(),
    })?;

    // Generate plan
    let plan = Planner::plan(&query);
    let plan_str = plan.explain();

    // Generate AST representation (debug format)
    let ast_str = format!("{:?}", query);

    Ok(Json(ExplainResponse {
        plan: plan_str,
        ast: Some(ast_str),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_query_request_deserialization() {
        let json = r#"{"query": "from spans() | limit 10"}"#;
        let req: QueryRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.query, "from spans() | limit 10");
        assert_eq!(req.timeout_ms, 30000); // default
    }

    #[test]
    fn test_query_request_with_timeout() {
        let json = r#"{"query": "from spans()", "timeout_ms": 5000}"#;
        let req: QueryRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.timeout_ms, 5000);
    }
}
