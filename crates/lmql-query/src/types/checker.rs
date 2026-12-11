//! Type checker for LMQL queries

use crate::ast::{AggregateKind, Expr, Query, SourceKind, Stage};
use crate::types::{Column, DataType, StreamType};

/// Type checking errors
#[derive(Clone, Debug)]
pub struct TypeError {
    pub message: String,
    pub stage: Option<String>,
}

impl TypeError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            stage: None,
        }
    }

    pub fn with_stage(message: impl Into<String>, stage: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            stage: Some(stage.into()),
        }
    }
}

impl std::fmt::Display for TypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(stage) = &self.stage {
            write!(f, "type error in '{}' stage: {}", stage, self.message)
        } else {
            write!(f, "type error: {}", self.message)
        }
    }
}

impl std::error::Error for TypeError {}

/// Type checker for LMQL queries
pub struct TypeChecker {
    /// Current stream type
    current_type: StreamType,
}

impl TypeChecker {
    /// Create a new type checker
    pub fn new() -> Self {
        Self {
            current_type: StreamType::SpanStream,
        }
    }

    /// Check a query for type errors
    pub fn check(query: &Query) -> Result<(), TypeError> {
        let mut checker = TypeChecker::new();

        // Initialize type from source
        checker.current_type = match &query.source.kind {
            SourceKind::Spans => StreamType::SpanStream,
            SourceKind::Traces => StreamType::TraceStream,
            SourceKind::Events => StreamType::records("events"),
            SourceKind::Metrics => StreamType::records("metrics"),
            // External tables produce table streams with unknown schema
            SourceKind::CsvFile { .. }
            | SourceKind::ParquetFile { .. }
            | SourceKind::VortexFile { .. }
            | SourceKind::Table { .. } => StreamType::table(vec![]),
        };

        // Check each stage
        for stage in &query.stages {
            checker.check_stage(stage)?;
        }

        Ok(())
    }

    /// Check a single stage
    fn check_stage(&mut self, stage: &Stage) -> Result<(), TypeError> {
        let stage_name = stage.name();

        // Check if stage is allowed for current stream type
        if !self.current_type.allows_stage(stage_name) {
            return Err(TypeError::with_stage(
                format!(
                    "stage '{}' is not allowed on {} (allowed: {})",
                    stage_name,
                    self.current_type,
                    self.current_type.allowed_stages().join(", ")
                ),
                stage_name,
            ));
        }

        // Update type for type-changing stages (to_traces, summarize)
        match stage {
            Stage::Where(_)
            | Stage::Select(_)
            | Stage::Limit(_)
            | Stage::Sort(_)
            | Stage::Having(_) => {
                // These stages preserve the current stream type
            }
            Stage::Summarize(summarize) => {
                // Summarize transforms the stream to a TableStream
                let mut columns = Vec::new();

                // Add group by columns
                for expr in &summarize.group_by {
                    let col_name = expr_to_column_name(expr);
                    columns.push(Column::new(col_name, DataType::Any));
                }

                // Add aggregate columns
                for agg_proj in &summarize.aggregates {
                    let data_type = infer_aggregate_type(&agg_proj.expr.kind);
                    columns.push(Column::new(agg_proj.alias.clone(), data_type));
                }

                self.current_type = StreamType::table(columns);
            }
            Stage::ToTraces(_) => {
                // ToTraces transforms SpanStream to TraceStream
                if !self.current_type.is_span_stream() {
                    return Err(TypeError::with_stage(
                        "toTraces can only be applied to SpanStream",
                        stage_name,
                    ));
                }
                self.current_type = StreamType::TraceStream;
            }
            Stage::Match(_) => {
                // Match stage requires TraceStream
                if !self.current_type.is_trace_stream() {
                    return Err(TypeError::with_stage(
                        "match can only be applied to TraceStream (use toTraces first or query from traces())",
                        stage_name,
                    ));
                }
                // Output remains TraceStream (filtered traces)
            }
            Stage::Window(_) => {
                // Window stage requires SpanStream (streaming aggregation)
                if !self.current_type.is_span_stream() {
                    return Err(TypeError::with_stage(
                        "window can only be applied to SpanStream",
                        stage_name,
                    ));
                }
                // Output remains SpanStream (windowed spans ready for aggregation)
            }
            Stage::Anomaly(_) => {
                // Anomaly stage can be applied to any stream type
                // It adds _anomaly_score and _is_anomaly columns but preserves the stream type
            }
        }

        Ok(())
    }

    /// Get the final stream type after checking
    pub fn final_type(&self) -> &StreamType {
        &self.current_type
    }
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}

/// Infer data type from aggregate kind
fn infer_aggregate_type(kind: &AggregateKind) -> DataType {
    match kind {
        AggregateKind::Count | AggregateKind::CountDistinct => DataType::Int,
        AggregateKind::Sum | AggregateKind::Avg => DataType::Float,
        AggregateKind::Min | AggregateKind::Max => DataType::Any,
        AggregateKind::P50 | AggregateKind::P90 | AggregateKind::P95 | AggregateKind::P99 => {
            DataType::Float
        }
    }
}

/// Extract column name from expression
fn expr_to_column_name(expr: &Expr) -> String {
    match expr {
        Expr::FieldRef(field) => field.to_string(),
        Expr::Literal(lit) => format!("{}", lit),
        _ => "column".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Parser;

    #[test]
    fn test_valid_span_pipeline() {
        let query = Parser::parse("from spans() | where span.name = \"test\" | limit 10").unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_valid_trace_pipeline() {
        let query = Parser::parse("from traces() | where trace:duration > 100ms").unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_span_stream_allows_sort() {
        let query = Parser::parse("from spans() | sort by span.start_time").unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_span_stream_allows_select() {
        let query = Parser::parse("from spans() | select span.name, span.duration_ms").unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_summarize_on_span_stream() {
        let query = Parser::parse("from spans() | summarize cnt=count()").unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_summarize_produces_table_stream() {
        let query =
            Parser::parse("from spans() | summarize cnt=count() by span.resource.service_name")
                .unwrap();

        let mut checker = TypeChecker::new();
        checker.current_type = StreamType::SpanStream;

        for stage in &query.stages {
            checker.check_stage(stage).unwrap();
        }

        assert!(checker.final_type().is_table_stream());
    }

    #[test]
    fn test_table_stream_allows_sort() {
        let query =
            Parser::parse("from spans() | summarize cnt=count() by span.name | sort by cnt")
                .unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_table_stream_allows_limit() {
        let query =
            Parser::parse("from spans() | summarize cnt=count() by span.name | limit 10").unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }

    #[test]
    fn test_record_streams() {
        for q in [
            r#"from events() | where event.name = "x" | summarize n=count() by event.service_name | sort by n | limit 5"#,
            "from metrics() | where metric.kind = \"sum\" | select metric.name, metric.value",
            "from metrics() | summarize total=sum(metric.value), points=count() by metric.name",
        ] {
            let query = Parser::parse(q).unwrap();
            assert!(TypeChecker::check(&query).is_ok(), "{}", q);
        }
        for q in [
            "from events() | to_traces",
            "from metrics() | window tumble(1m) by metric.time",
        ] {
            if let Ok(query) = Parser::parse(q) {
                assert!(TypeChecker::check(&query).is_err(), "{}", q);
            }
        }
    }

    #[test]
    fn test_summarize_with_filter_before() {
        let query = Parser::parse(
            "from spans() | where span.status = \"error\" | summarize error_count=count()",
        )
        .unwrap();
        assert!(TypeChecker::check(&query).is_ok());
    }
}
