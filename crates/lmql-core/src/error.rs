//! Error types for LMQL
//!
//! Error codes follow the convention:
//! - E_PARSE_*: Syntax and tokenization failures
//! - E_TYPE_*: Shape/type mismatch
//! - E_PLAN_*: Impossible or disallowed plan
//! - E_RUNTIME_*: Execution-time failures
//! - E_STORAGE_*: Storage layer failures
//! - E_INDEX_*: Index layer failures
//! - E_INGEST_*: Ingest pipeline failures

use thiserror::Error;

/// Result type alias using LMQL Error
pub type Result<T> = std::result::Result<T, Error>;

/// LMQL Error types
#[derive(Error, Debug)]
pub enum Error {
    // Parse errors
    #[error("E_PARSE_001: Unexpected token '{token}' at line {line}, column {column}")]
    UnexpectedToken {
        token: String,
        line: usize,
        column: usize,
    },

    #[error("E_PARSE_002: Unexpected end of input at line {line}, column {column}")]
    UnexpectedEof { line: usize, column: usize },

    #[error("E_PARSE_003: Invalid syntax: {message}")]
    InvalidSyntax { message: String },

    // Type errors
    #[error("E_TYPE_001: Expected {expected} stream, got {actual}")]
    StreamTypeMismatch { expected: String, actual: String },

    #[error("E_TYPE_002: Unknown field '{field}' in scope '{scope}'")]
    UnknownField { field: String, scope: String },

    #[error("E_TYPE_003: Type mismatch: expected {expected}, got {actual}")]
    TypeMismatch { expected: String, actual: String },

    // Planning errors
    #[error("E_PLAN_001: Invalid operator sequence: {message}")]
    InvalidOperatorSequence { message: String },

    #[error("E_PLAN_002: Missing required index for query")]
    MissingIndex,

    // Runtime errors
    #[error("E_RUNTIME_001: Query timeout after {duration_ms}ms")]
    QueryTimeout { duration_ms: u64 },

    #[error("E_RUNTIME_002: Resource limit exceeded: {resource}")]
    ResourceLimitExceeded { resource: String },

    // Storage errors
    #[error("E_STORAGE_001: Segment not found: {segment_id}")]
    SegmentNotFound { segment_id: String },

    #[error("E_STORAGE_002: Segment corrupted: {segment_id}: {reason}")]
    SegmentCorrupted { segment_id: String, reason: String },

    #[error("E_STORAGE_003: Object storage error: {message}")]
    ObjectStorageError { message: String },

    #[error("E_STORAGE_004: IO error: {0}")]
    IoError(#[from] std::io::Error),

    // Index errors
    #[error("E_INDEX_001: Index corrupted: {reason}")]
    IndexCorrupted { reason: String },

    #[error("E_INDEX_002: Index recovery failed: {reason}")]
    IndexRecoveryFailed { reason: String },

    // Ingest errors
    #[error("E_INGEST_001: Invalid span: {reason}")]
    InvalidSpan { reason: String },

    #[error("E_INGEST_002: WAL write failed: {reason}")]
    WalWriteFailed { reason: String },

    #[error("E_INGEST_003: Backpressure: ingest queue full")]
    IngestBackpressure,

    // Query errors
    #[error("E_QUERY_001: Query error: {reason}")]
    Query { reason: String },

    // Generic errors
    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    /// A concurrent writer changed state this operation depended on (for
    /// example compaction inputs removed by retention); nothing was committed.
    #[error("E_STORAGE_005: Concurrent modification: {reason}")]
    Conflict { reason: String },

    /// The caller may not read or write what the request names (for example
    /// a project outside an API key's scope).
    #[error("E_AUTH_001: Permission denied: {reason}")]
    PermissionDenied { reason: String },
}

impl Error {
    /// Returns the error code (e.g., "E_PARSE_001")
    pub fn code(&self) -> &'static str {
        match self {
            Error::UnexpectedToken { .. } => "E_PARSE_001",
            Error::UnexpectedEof { .. } => "E_PARSE_002",
            Error::InvalidSyntax { .. } => "E_PARSE_003",
            Error::StreamTypeMismatch { .. } => "E_TYPE_001",
            Error::UnknownField { .. } => "E_TYPE_002",
            Error::TypeMismatch { .. } => "E_TYPE_003",
            Error::InvalidOperatorSequence { .. } => "E_PLAN_001",
            Error::MissingIndex => "E_PLAN_002",
            Error::QueryTimeout { .. } => "E_RUNTIME_001",
            Error::ResourceLimitExceeded { .. } => "E_RUNTIME_002",
            Error::SegmentNotFound { .. } => "E_STORAGE_001",
            Error::SegmentCorrupted { .. } => "E_STORAGE_002",
            Error::ObjectStorageError { .. } => "E_STORAGE_003",
            Error::IoError(_) => "E_STORAGE_004",
            Error::Conflict { .. } => "E_STORAGE_005",
            Error::IndexCorrupted { .. } => "E_INDEX_001",
            Error::IndexRecoveryFailed { .. } => "E_INDEX_002",
            Error::InvalidSpan { .. } => "E_INGEST_001",
            Error::WalWriteFailed { .. } => "E_INGEST_002",
            Error::IngestBackpressure => "E_INGEST_003",
            Error::Query { .. } => "E_QUERY_001",
            Error::Internal(_) => "E_INTERNAL",
            Error::Config(_) => "E_CONFIG",
            Error::Serialization(_) => "E_SERIALIZATION",
            Error::PermissionDenied { .. } => "E_AUTH_001",
        }
    }

    /// Returns true if this is a retriable error
    pub fn is_retriable(&self) -> bool {
        matches!(
            self,
            Error::QueryTimeout { .. }
                | Error::IngestBackpressure
                | Error::ObjectStorageError { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_codes() {
        let err = Error::UnexpectedToken {
            token: "foo".into(),
            line: 1,
            column: 5,
        };
        assert_eq!(err.code(), "E_PARSE_001");
        assert!(err.to_string().contains("E_PARSE_001"));
    }
}
