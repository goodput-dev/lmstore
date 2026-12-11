//! Storage maintenance admin endpoints (`/admin/storage/...`).
//!
//! The CLI's `lmstore storage ...` commands call these when a server is running,
//! because the server holds the sled indexes the operations must update. They
//! sit behind the same API-key authentication as every non-public endpoint.
//!
//! - `POST /admin/storage/maintenance`: run one [`MaintenanceOp`] (JSON body,
//!   e.g. `{"op": "gc-blobs", "dry_run": true}`); returns its
//!   [`lmql_index::maintenance::MaintenanceOutcome`]. Mutating operations
//!   wait briefly for the maintenance lease and answer 409 if another process
//!   keeps it.
//! - `POST /admin/storage/maintenance/cycle`: run a scheduled cycle now.
//! - `GET /admin/storage/maintenance`: last cycle report and the lease state.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use lmql_index::maintenance::MaintenanceOp;
use std::sync::Arc;
use tokio::sync::RwLock;

use super::error::ErrorResponse;
use crate::maintenance::MaintenanceService;
use crate::state::ServerState;

pub fn storage_router() -> Router<Arc<RwLock<ServerState>>> {
    Router::new()
        .route("/maintenance", post(run_operation).get(maintenance_status))
        .route("/maintenance/cycle", post(run_cycle))
}

async fn service(state: &Arc<RwLock<ServerState>>) -> Arc<MaintenanceService> {
    // Do not hold the state lock for the length of an operation.
    state.read().await.maintenance.clone()
}

fn error_response(err: lmql_core::Error) -> Response {
    let (status, code) = match &err {
        lmql_core::Error::Conflict { .. } => (StatusCode::CONFLICT, "MAINTENANCE_BUSY"),
        lmql_core::Error::Config(_) => (StatusCode::BAD_REQUEST, "BAD_REQUEST"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "MAINTENANCE_FAILED"),
    };
    (
        status,
        Json(ErrorResponse {
            error: "Storage maintenance failed".into(),
            code: code.into(),
            details: Some(err.to_string()),
        }),
    )
        .into_response()
}

async fn run_operation(
    State(state): State<Arc<RwLock<ServerState>>>,
    Json(op): Json<MaintenanceOp>,
) -> Response {
    let service = service(&state).await;
    tracing::info!(op = ?op, "admin storage maintenance request");
    match service.runner.run(op).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(e) => error_response(e),
    }
}

async fn run_cycle(State(state): State<Arc<RwLock<ServerState>>>) -> Response {
    let service = service(&state).await;
    match service.run_cycle().await {
        Ok(report) => Json(report).into_response(),
        Err(e) => error_response(e),
    }
}

async fn maintenance_status(State(state): State<Arc<RwLock<ServerState>>>) -> Response {
    let service = service(&state).await;
    let lease = match lmql_storage::lease::current_record(
        &*service.runner.storage,
        lmql_storage::lease::MAINTENANCE_LEASE,
    )
    .await
    {
        Ok(lease) => lease,
        Err(e) => return error_response(e),
    };
    Json(serde_json::json!({
        "holder": service.runner.holder,
        "lease": lease,
        "last_cycle": service.last_cycle().await,
    }))
    .into_response()
}
