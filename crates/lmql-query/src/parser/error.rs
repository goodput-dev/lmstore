//! Parser error types

use crate::lexer::Span;
use std::fmt;

/// A parse error with location information
#[derive(Clone, Debug)]
pub struct ParseError {
    /// Error message
    pub message: String,
    /// Source location
    pub span: Span,
}

impl ParseError {
    pub fn new(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "parse error at line {}, column {}: {}",
            self.span.line, self.span.column, self.message
        )
    }
}

impl std::error::Error for ParseError {}
