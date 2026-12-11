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
    /// Not signed in, or a bad key (401)
    Unauthorized { message: String },
    /// Signed in, but not allowed (403)
    Forbidden { message: String },
    /// No such resource (404)
    NotFound { message: String },
    /// Invalid request (400)
    BadRequest { message: String },
    /// Already exists (409)
    Conflict { message: String },
    /// A daily quota is used up (429)
    QuotaExceeded { message: String },
    /// Not available in this build or configuration (501)
    NotImplemented { message: String },
}

impl ApiError {
    pub fn unauthorized(message: impl Into<String>) -> Self {
        ApiError::Unauthorized {
            message: message.into(),
        }
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        ApiError::Forbidden {
            message: message.into(),
        }
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        ApiError::NotFound {
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        ApiError::BadRequest {
            message: message.into(),
        }
    }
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
            ApiError::Unauthorized { message } => {
                simple(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", message)
            }
            ApiError::Forbidden { message } => simple(StatusCode::FORBIDDEN, "FORBIDDEN", message),
            ApiError::NotFound { message } => simple(StatusCode::NOT_FOUND, "NOT_FOUND", message),
            ApiError::BadRequest { message } => {
                simple(StatusCode::BAD_REQUEST, "BAD_REQUEST", message)
            }
            ApiError::Conflict { message } => simple(StatusCode::CONFLICT, "CONFLICT", message),
            ApiError::QuotaExceeded { message } => {
                simple(StatusCode::TOO_MANY_REQUESTS, "QUOTA_EXCEEDED", message)
            }
            ApiError::NotImplemented { message } => {
                simple(StatusCode::NOT_IMPLEMENTED, "NOT_IMPLEMENTED", message)
            }
        };

        (status, Json(error_response)).into_response()
    }
}

/// Errors whose message is the whole story: `error` carries it.
fn simple(status: StatusCode, code: &str, message: String) -> (StatusCode, ErrorResponse) {
    (
        status,
        ErrorResponse {
            error: message,
            code: code.to_string(),
            details: None,
        },
    )
}

impl From<lmql_auth::AuthError> for ApiError {
    fn from(err: lmql_auth::AuthError) -> Self {
        use lmql_auth::AuthError as E;
        let message = err.to_string();
        match err {
            E::NotFound(_) => ApiError::NotFound { message },
            E::Conflict(_) => ApiError::Conflict { message },
            E::Invalid(_) => ApiError::BadRequest { message },
            E::QuotaExceeded { .. } => ApiError::QuotaExceeded { message },
            E::NotSupported(_) => ApiError::NotImplemented { message },
            E::Storage(_) => ApiError::Internal { message },
        }
    }
}

impl From<lmql_core::Error> for ApiError {
    fn from(err: lmql_core::Error) -> Self {
        match &err {
            lmql_core::Error::PermissionDenied { reason } => ApiError::Forbidden {
                message: format!("Permission denied: {}", reason),
            },
            lmql_core::Error::Query { reason } => ApiError::ParseError {
                message: reason.clone(),
            },
            _ => ApiError::ExecutionError {
                message: err.to_string(),
            },
        }
    }
}
