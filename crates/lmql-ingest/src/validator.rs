//! Span validation and normalization
//!
//! Validates incoming spans and normalizes them before writing to WAL.
//! Uses rayon for parallel validation of large batches.

use lmql_core::{Error, Result, Span};
use rayon::prelude::*;
use tracing::instrument;

/// Statistics from validation
#[derive(Debug, Default, Clone)]
pub struct ValidationStats {
    /// Total spans validated
    pub total: usize,
    /// Spans that passed validation
    pub valid: usize,
    /// Spans rejected
    pub rejected: usize,
    /// Spans that were normalized/fixed
    pub normalized: usize,
}

/// Span validator and normalizer
pub struct SpanValidator {
    /// Whether to reject invalid spans or try to fix them
    strict: bool,
}

impl Default for SpanValidator {
    fn default() -> Self {
        Self::new()
    }
}

impl SpanValidator {
    /// Create a new validator with default settings
    pub fn new() -> Self {
        Self { strict: false }
    }

    /// Create a strict validator that rejects invalid spans
    pub fn strict() -> Self {
        Self { strict: true }
    }

    /// Validate and normalize a batch of spans in parallel
    ///
    /// Returns the valid/normalized spans and validation statistics.
    /// Uses rayon for parallel validation when batch size is large enough.
    #[instrument(skip(self, spans), fields(count = spans.len()))]
    pub fn validate_batch(&self, spans: Vec<Span>) -> (Vec<Span>, ValidationStats) {
        let total = spans.len();

        // Use parallel validation for batches larger than threshold
        const PARALLEL_THRESHOLD: usize = 100;

        let results: Vec<std::result::Result<(Span, bool), Error>> = if total >= PARALLEL_THRESHOLD
        {
            // Parallel validation using rayon
            spans
                .into_par_iter()
                .map(|span| self.validate_and_normalize(span))
                .collect()
        } else {
            // Sequential validation for small batches (avoid rayon overhead)
            spans
                .into_iter()
                .map(|span| self.validate_and_normalize(span))
                .collect()
        };

        // Aggregate results
        let mut valid_spans = Vec::with_capacity(total);
        let mut stats = ValidationStats {
            total,
            ..Default::default()
        };

        for result in results {
            match result {
                Ok((span, was_normalized)) => {
                    if was_normalized {
                        stats.normalized += 1;
                    }
                    stats.valid += 1;
                    valid_spans.push(span);
                }
                Err(e) => {
                    stats.rejected += 1;
                    tracing::warn!("rejected span: {}", e);
                }
            }
        }

        (valid_spans, stats)
    }

    /// Validate a single span
    pub fn validate(&self, span: &Span) -> Result<()> {
        span.validate()
    }

    /// Validate and optionally normalize a span
    ///
    /// Returns the (possibly modified) span and whether it was normalized.
    fn validate_and_normalize(&self, mut span: Span) -> Result<(Span, bool)> {
        let mut normalized = false;

        // Validate first in strict mode
        if self.strict {
            span.validate()?;
            return Ok((span, false));
        }

        // Non-strict mode: try to fix issues

        // Fix end_time < start_time
        if span.end_time < span.start_time {
            span.end_time = span.start_time;
            normalized = true;
        }

        // Trim whitespace from name
        let trimmed_name = span.name.trim();
        if trimmed_name != span.name {
            span.name = trimmed_name.to_string();
            normalized = true;
        }

        // Ensure name is not empty
        if span.name.is_empty() {
            if self.strict {
                return Err(Error::InvalidSpan {
                    reason: "empty span name".into(),
                });
            }
            span.name = "unknown".to_string();
            normalized = true;
        }

        // Trim whitespace from project
        let trimmed_project = span.project.trim();
        if trimmed_project != span.project {
            span.project = trimmed_project.to_string();
            normalized = true;
        }

        // Ensure project is not empty
        if span.project.is_empty() {
            return Err(Error::InvalidSpan {
                reason: "empty project".into(),
            });
        }

        // Validate trace_id and span_id (cannot be fixed)
        if !span.context.trace_id.is_valid() {
            return Err(Error::InvalidSpan {
                reason: "invalid trace_id".into(),
            });
        }
        if !span.context.span_id.is_valid() {
            return Err(Error::InvalidSpan {
                reason: "invalid span_id".into(),
            });
        }

        Ok((span, normalized))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn test_valid_span() {
        let validator = SpanValidator::new();
        let span = Span::new("test.operation", "test-project");

        let (spans, stats) = validator.validate_batch(vec![span]);

        assert_eq!(spans.len(), 1);
        assert_eq!(stats.valid, 1);
        assert_eq!(stats.rejected, 0);
        assert_eq!(stats.normalized, 0);
    }

    #[test]
    fn test_normalize_end_time() {
        let validator = SpanValidator::new();
        let mut span = Span::new("test.operation", "test-project");

        // Set end_time before start_time
        span.start_time = Utc::now();
        span.end_time = span.start_time - chrono::Duration::seconds(10);

        let (spans, stats) = validator.validate_batch(vec![span]);

        assert_eq!(spans.len(), 1);
        assert_eq!(stats.normalized, 1);
        assert!(spans[0].end_time >= spans[0].start_time);
    }

    #[test]
    fn test_normalize_whitespace() {
        let validator = SpanValidator::new();
        let span = Span::new("  test.operation  ", "test-project");

        let (spans, stats) = validator.validate_batch(vec![span.clone()]);

        assert_eq!(spans.len(), 1);
        assert_eq!(stats.normalized, 1);
        assert_eq!(spans[0].name, "test.operation");
    }

    #[test]
    fn test_normalize_empty_name() {
        let validator = SpanValidator::new();
        let mut span = Span::new("test", "test-project");
        span.name = "   ".to_string(); // Whitespace only

        let (spans, stats) = validator.validate_batch(vec![span]);

        assert_eq!(spans.len(), 1);
        assert_eq!(stats.normalized, 1);
        assert_eq!(spans[0].name, "unknown");
    }

    #[test]
    fn test_reject_empty_project() {
        let validator = SpanValidator::new();
        let mut span = Span::new("test", "project");
        span.project = "".to_string();

        let (spans, stats) = validator.validate_batch(vec![span]);

        assert_eq!(spans.len(), 0);
        assert_eq!(stats.rejected, 1);
    }

    #[test]
    fn test_strict_mode() {
        let validator = SpanValidator::strict();
        let mut span = Span::new("test.operation", "test-project");

        // Set end_time before start_time (would be normalized in non-strict)
        span.start_time = Utc::now();
        span.end_time = span.start_time - chrono::Duration::seconds(10);

        let (spans, stats) = validator.validate_batch(vec![span]);

        // Strict mode rejects instead of normalizing
        assert_eq!(spans.len(), 0);
        assert_eq!(stats.rejected, 1);
    }

    #[test]
    fn test_mixed_batch() {
        let validator = SpanValidator::new();

        let valid = Span::new("valid.op", "project");

        let mut invalid_project = Span::new("test", "project");
        invalid_project.project = "".to_string();

        let needs_normalize = Span::new("  needs.trim  ", "project");

        let (spans, stats) =
            validator.validate_batch(vec![valid, invalid_project, needs_normalize]);

        assert_eq!(spans.len(), 2); // valid + normalized
        assert_eq!(stats.total, 3);
        assert_eq!(stats.valid, 2);
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.normalized, 1);
    }
}
