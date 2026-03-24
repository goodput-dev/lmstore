//! API error types

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

/// API error type
#[derive(Debug)]
pub enum ApiError {
    /// Query parse error
    ParseError { message: String },
    /// Query type error
    TypeError { message: String },
    /// Execution error
    ExecutionError { message: String },
    /// Timeout
    Timeout { timeout_ms: u64 },
    /// Internal server error
    Internal { message: String },
}

/// Error response body
#[derive(Serialize)]
pub struct ErrorResponse {
    pub error: String,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, error_response) = match self {
            ApiError::ParseError { message } => (
                StatusCode::BAD_REQUEST,
                ErrorResponse {
                    error: "Parse error".to_string(),
                    code: "PARSE_ERROR".to_string(),
                    details: Some(message),
                },
            ),
            ApiError::TypeError { message } => (
                StatusCode::BAD_REQUEST,
                ErrorResponse {
                    error: "Type error".to_string(),
                    code: "TYPE_ERROR".to_string(),
                    details: Some(message),
                },
            ),
            ApiError::ExecutionError { message } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorResponse {
                    error: "Execution error".to_string(),
                    code: "EXECUTION_ERROR".to_string(),
                    details: Some(message),
                },
            ),
            ApiError::Timeout { timeout_ms } => (
                StatusCode::REQUEST_TIMEOUT,
                ErrorResponse {
                    error: format!("Query timed out after {}ms", timeout_ms),
                    code: "TIMEOUT".to_string(),
                    details: None,
                },
            ),
            ApiError::Internal { message } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorResponse {
                    error: "Internal server error".to_string(),
                    code: "INTERNAL_ERROR".to_string(),
                    details: Some(message),
                },
            ),
        };

        (status, Json(error_response)).into_response()
    }
}

impl From<lmql_core::Error> for ApiError {
    fn from(err: lmql_core::Error) -> Self {
        match &err {
            lmql_core::Error::Query { reason } => ApiError::ParseError {
                message: reason.clone(),
            },
            _ => ApiError::ExecutionError {
                message: err.to_string(),
            },
        }
    }
}
