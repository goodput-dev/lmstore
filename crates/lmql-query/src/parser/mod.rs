//! LMQL Parser
//!
//! Recursive descent parser for LMQL queries.
//! Supports both LMQL and SQL syntax with auto-detection.

mod error;
mod sql;

pub use error::ParseError;
pub use sql::SqlParser;

use crate::ast::{
    AggregateExpr, AggregateKind, AggregateProjection, AnomalyStage, BetweenExpr, BinaryOp,
    CaseExpr, DiffQuery, ExistsExpr, Expr, FieldRef, HavingStage, LetBinding, LetBindingValue,
    LimitStage, Literal, MatchStage, Projection, Query, QueryMode, SelectStage, SequenceOp,
    SortKey, SortOrder, SortStage, Source, SourceKind, SpanPattern, Stage, StructuralPattern,
    SummarizeStage, ToTracesStage, UnaryOp, WhereStage, WindowStage, WindowType,
};
use crate::lexer::{Lexer, Span, Token, TokenKind};

/// Result of parsing - either a regular query or a diff query
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum QueryOrDiff {
    Query(Query),
    Diff(DiffQuery),
}

/// LMQL Parser
pub struct Parser {
    /// Tokens to parse
    tokens: Vec<Token>,
    /// Current position
    pos: usize,
}

impl Parser {
    /// Create a new parser for the given tokens
    pub fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    /// Parse a query from a string (auto-detects SQL vs LMQL syntax)
    pub fn parse(input: &str) -> Result<Query, ParseError> {
        // Auto-detect SQL syntax
        if SqlParser::looks_like_sql(input) {
            return SqlParser::parse(input);
        }

        // Otherwise parse as LMQL
        let tokens = Lexer::tokenize(input);
        let mut parser = Parser::new(tokens);
        parser.parse_query()
    }

    /// Parse a diff query from a string
    pub fn parse_diff(input: &str) -> Result<DiffQuery, ParseError> {
        let tokens = Lexer::tokenize(input);
        let mut parser = Parser::new(tokens);
        parser.parse_diff_query()
    }

    /// Check if input looks like a diff query
    pub fn looks_like_diff(input: &str) -> bool {
        let trimmed = input.trim().to_lowercase();
        trimmed.starts_with("diff")
    }

    /// Parse as either regular query or diff query based on content
    pub fn parse_any(input: &str) -> Result<QueryOrDiff, ParseError> {
        if Self::looks_like_diff(input) {
            let diff = Self::parse_diff(input)?;
            Ok(QueryOrDiff::Diff(diff))
        } else {
            let query = Self::parse(input)?;
            Ok(QueryOrDiff::Query(query))
        }
    }

    /// Parse explicitly as LMQL (no SQL auto-detection)
    pub fn parse_lmql(input: &str) -> Result<Query, ParseError> {
        let tokens = Lexer::tokenize(input);
        let mut parser = Parser::new(tokens);
        parser.parse_query()
    }

    /// Parse a diff query
    ///
    /// Syntax:
    /// ```text
    /// diff (
    ///   from spans() | summarize ... by ...
    /// ) vs (
    ///   from spans() | summarize ... by ...
    /// )
    /// | where delta_pct > 50
    /// ```
    pub fn parse_diff_query(&mut self) -> Result<DiffQuery, ParseError> {
        let start_span = self.current_span();

        // Expect 'diff'
        self.expect(&TokenKind::Diff)?;

        // Expect '(' for baseline query
        self.expect(&TokenKind::LParen)?;

        // Parse baseline query
        let baseline = self.parse_query_inner()?;

        // Expect ')'
        self.expect(&TokenKind::RParen)?;

        // Expect 'vs'
        self.expect(&TokenKind::Vs)?;

        // Expect '(' for comparison query
        self.expect(&TokenKind::LParen)?;

        // Parse comparison query
        let comparison = self.parse_query_inner()?;

        // Expect ')'
        self.expect(&TokenKind::RParen)?;

        // Parse optional post-diff pipeline stages
        let mut stages = Vec::new();
        while self.check(&TokenKind::Pipe) {
            self.advance(); // consume '|'
            let stage = self.parse_stage()?;
            stages.push(stage);
        }

        // Expect EOF
        if !self.is_at_end() {
            return Err(self.error(format!(
                "expected end of query, found {}",
                self.current().kind
            )));
        }

        let end_span = if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            start_span
        };

        Ok(DiffQuery::new(
            baseline,
            comparison,
            stages,
            Span::merge(start_span, end_span),
        ))
    }

    /// Parse the inner part of a query (without checking for EOF)
    fn parse_query_inner(&mut self) -> Result<Query, ParseError> {
        let start_span = self.current_span();

        // Parse let bindings (zero or more)
        let let_bindings = self.parse_let_bindings()?;

        // Parse optional mode
        let mode = self.parse_mode()?;

        // Parse source
        let source = self.parse_source()?;

        // Parse pipeline stages (stop at ')' for diff queries)
        let mut stages = Vec::new();
        while self.check(&TokenKind::Pipe) {
            self.advance(); // consume '|'
            let stage = self.parse_stage()?;
            stages.push(stage);
        }

        let end_span = self.previous_span();

        let mut query = Query::new(source, stages, Span::merge(start_span, end_span));
        query = query.with_let_bindings(let_bindings);
        if let Some(m) = mode {
            query = query.with_mode(m);
        }

        Ok(query)
    }

    /// Parse a complete query
    pub fn parse_query(&mut self) -> Result<Query, ParseError> {
        let start_span = self.current_span();

        // Parse let bindings (zero or more)
        let let_bindings = self.parse_let_bindings()?;

        // Parse optional mode
        let mode = self.parse_mode()?;

        // Parse source
        let source = self.parse_source()?;

        // Parse pipeline stages
        let mut stages = Vec::new();
        while self.check(&TokenKind::Pipe) {
            self.advance(); // consume '|'
            let stage = self.parse_stage()?;
            stages.push(stage);
        }

        // Expect EOF
        if !self.is_at_end() {
            return Err(self.error(format!(
                "expected end of query, found {}",
                self.current().kind
            )));
        }

        let end_span = if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            start_span
        };

        let mut query = Query::new(source, stages, Span::merge(start_span, end_span));
        query = query.with_let_bindings(let_bindings);
        if let Some(m) = mode {
            query = query.with_mode(m);
        }

        Ok(query)
    }

    /// Parse optional query mode
    fn parse_mode(&mut self) -> Result<Option<QueryMode>, ParseError> {
        if self.check(&TokenKind::Batch) {
            self.advance();
            Ok(Some(QueryMode::Batch))
        } else if self.check(&TokenKind::Streaming) {
            self.advance();
            Ok(Some(QueryMode::Streaming))
        } else {
            Ok(None)
        }
    }

    /// Parse zero or more let bindings
    ///
    /// ```text
    /// let slow_span = span(duration_ms > 1000);
    /// let error_span = span(status = "error");
    /// ```
    fn parse_let_bindings(&mut self) -> Result<Vec<LetBinding>, ParseError> {
        let mut bindings = Vec::new();

        while self.check(&TokenKind::Let) {
            let binding = self.parse_let_binding()?;
            bindings.push(binding);
        }

        Ok(bindings)
    }

    /// Parse a single let binding: `let name = span(predicate);`
    fn parse_let_binding(&mut self) -> Result<LetBinding, ParseError> {
        let start = self.current_span();

        // Expect 'let'
        self.expect(&TokenKind::Let)?;

        // Parse binding name
        let name = if let TokenKind::Ident(name) = &self.current().kind.clone() {
            let n = name.clone();
            self.advance();
            n
        } else {
            return Err(self.error("expected identifier after 'let'".to_string()));
        };

        // Expect '='
        self.expect(&TokenKind::Eq)?;

        // Parse the value (span pattern or expression)
        let value = self.parse_let_binding_value()?;

        // Expect ';'
        self.expect(&TokenKind::Semicolon)?;

        let end = self.previous_span();
        Ok(LetBinding::new(name, value, Span::merge(start, end)))
    }

    /// Parse the value of a let binding: `span(predicate)` or expression
    fn parse_let_binding_value(&mut self) -> Result<LetBindingValue, ParseError> {
        // Check for 'span' keyword as identifier for span pattern
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            if name == "span" {
                // Parse standalone span pattern: span(predicate)
                let pattern = self.parse_standalone_span_pattern()?;
                return Ok(LetBindingValue::SpanPattern(pattern));
            }
        }

        // Otherwise, parse as expression
        let expr = self.parse_expression()?;
        Ok(LetBindingValue::Expression(expr))
    }

    /// The current token as a field path segment (after a `.`): an
    /// identifier, or a keyword spelled like one (`metric.sum`,
    /// `span.attributes.count`).
    fn path_segment(&self) -> Option<String> {
        let token = self.current();
        match &token.kind {
            TokenKind::Ident(name) => Some(name.clone()),
            _ => {
                let text = token.text.as_str();
                let mut chars = text.chars();
                let ident_like = chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
                ident_like.then(|| text.to_string())
            }
        }
    }

    /// Parse a standalone span pattern: `span(predicate)`
    fn parse_standalone_span_pattern(&mut self) -> Result<SpanPattern, ParseError> {
        let start = self.current_span();

        // Expect 'span' identifier
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            if name != "span" {
                return Err(self.error("expected 'span'".to_string()));
            }
            self.advance();
        } else {
            return Err(self.error("expected 'span'".to_string()));
        }

        // Expect '('
        self.expect(&TokenKind::LParen)?;

        // Parse predicate (optional - empty parens allowed)
        let predicate = if self.check(&TokenKind::RParen) {
            None
        } else {
            Some(self.parse_expression()?)
        };

        // Expect ')'
        self.expect(&TokenKind::RParen)?;

        let end = self.previous_span();
        Ok(SpanPattern::new(predicate, Span::merge(start, end)))
    }

    /// Parse a data source
    fn parse_source(&mut self) -> Result<Source, ParseError> {
        let start = self.current_span();

        // Expect 'from'
        self.expect(&TokenKind::From)?;

        // Parse source kind
        let kind = if self.check(&TokenKind::Spans) {
            self.advance();
            SourceKind::Spans
        } else if self.check(&TokenKind::Traces) {
            self.advance();
            SourceKind::Traces
        } else if self.check_ident("events") {
            self.advance();
            SourceKind::Events
        } else if self.check_ident("metrics") {
            self.advance();
            SourceKind::Metrics
        } else {
            return Err(self.error(
                "expected 'spans', 'traces', 'events' or 'metrics' after 'from'".to_string(),
            ));
        };

        // Parse optional arguments: (project = "...", ...)
        let mut project = None;
        if self.check(&TokenKind::LParen) {
            self.advance();

            while !self.check(&TokenKind::RParen) && !self.is_at_end() {
                // Parse key = value
                if let TokenKind::Ident(key) = &self.current().kind.clone() {
                    let key = key.clone();
                    self.advance();
                    self.expect(&TokenKind::Eq)?;

                    match key.as_str() {
                        "project" => {
                            if let TokenKind::String(s) = &self.current().kind.clone() {
                                project = Some(s.clone());
                                self.advance();
                            } else {
                                return Err(self.error("expected string for project".to_string()));
                            }
                        }
                        _ => {
                            return Err(self.error(format!("unknown source argument '{}'", key)));
                        }
                    }

                    if self.check(&TokenKind::Comma) {
                        self.advance();
                    }
                } else {
                    return Err(self.error("expected argument name".to_string()));
                }
            }

            self.expect(&TokenKind::RParen)?;
        }

        let end = self.previous_span();
        let mut source = match kind {
            SourceKind::Spans => Source::spans(Span::merge(start, end)),
            SourceKind::Traces => Source::traces(Span::merge(start, end)),
            SourceKind::Events => Source::events(Span::merge(start, end)),
            SourceKind::Metrics => Source::metrics(Span::merge(start, end)),
            SourceKind::CsvFile { path } => Source::csv(path, Span::merge(start, end)),
            SourceKind::ParquetFile { path } => Source::parquet(path, Span::merge(start, end)),
            SourceKind::VortexFile { path } => Source::vortex(path, Span::merge(start, end)),
            SourceKind::Table { name } => Source::table(name, Span::merge(start, end)),
        };

        if let Some(p) = project {
            source = source.with_project(p);
        }

        Ok(source)
    }

    /// Parse a pipeline stage
    fn parse_stage(&mut self) -> Result<Stage, ParseError> {
        let start = self.current_span();

        if self.check(&TokenKind::Where) {
            self.advance();
            let predicate = self.parse_expression()?;
            let end = predicate.span();
            Ok(Stage::Where(WhereStage::new(
                predicate,
                Span::merge(start, end),
            )))
        } else if self.check(&TokenKind::Select) {
            self.advance();

            // Check for DISTINCT
            let distinct = if self.check(&TokenKind::Distinct) {
                self.advance();
                true
            } else {
                false
            };

            let projections = self.parse_projections()?;
            let end = if let Some(last) = projections.last() {
                last.span
            } else {
                start
            };
            let mut select = SelectStage::new(projections, Span::merge(start, end));
            if distinct {
                select = select.with_distinct(true);
            }
            Ok(Stage::Select(select))
        } else if self.check(&TokenKind::Limit) {
            self.advance();
            let count = self.parse_limit_count()?;
            let end = self.previous_span();
            Ok(Stage::Limit(LimitStage::new(
                count,
                Span::merge(start, end),
            )))
        } else if self.check(&TokenKind::Sort) {
            self.advance();

            // Optional 'by'
            if self.check(&TokenKind::By) {
                self.advance();
            }

            let keys = self.parse_sort_keys()?;
            let end = self.previous_span();
            Ok(Stage::Sort(SortStage::new(keys, Span::merge(start, end))))
        } else if self.check(&TokenKind::Summarize) {
            self.advance();
            let (aggregates, group_by) = self.parse_summarize()?;
            let end = self.previous_span();
            Ok(Stage::Summarize(SummarizeStage::new(
                aggregates,
                group_by,
                Span::merge(start, end),
            )))
        } else if self.check(&TokenKind::ToTraces) {
            self.advance();
            let end = self.previous_span();
            Ok(Stage::ToTraces(ToTracesStage::new(Span::merge(start, end))))
        } else if self.check(&TokenKind::Having) {
            self.advance();
            let predicate = self.parse_expression()?;
            let end = predicate.span();
            Ok(Stage::Having(HavingStage::new(
                predicate,
                Span::merge(start, end),
            )))
        } else if self.check(&TokenKind::Match) {
            self.advance();
            self.expect(&TokenKind::LBrace)?;
            let pattern = self.parse_structural_pattern()?;
            self.expect(&TokenKind::RBrace)?;
            let end = self.previous_span();
            Ok(Stage::Match(MatchStage::new(
                pattern,
                Span::merge(start, end),
            )))
        } else if self.check(&TokenKind::Window) {
            self.advance();
            let window_stage = self.parse_window_stage(start)?;
            Ok(Stage::Window(window_stage))
        } else if self.check(&TokenKind::Anomaly) {
            self.advance();
            let anomaly_stage = self.parse_anomaly_stage(start)?;
            Ok(Stage::Anomaly(anomaly_stage))
        } else {
            Err(self.error(format!(
                "expected stage keyword (where, select, limit, sort, summarize, toTraces, having, match, window, anomaly), found {}",
                self.current().kind
            )))
        }
    }

    /// Parse projections for select
    fn parse_projections(&mut self) -> Result<Vec<Projection>, ParseError> {
        let mut projections = Vec::new();

        // Handle select *
        if self.check(&TokenKind::Star) {
            let span = self.current_span();
            self.advance();
            projections.push(Projection::new(
                Expr::FieldRef(FieldRef::new(vec!["*".to_string()], span)),
                span,
            ));
            return Ok(projections);
        }

        loop {
            let start = self.current_span();
            let expr = self.parse_expression()?;
            let end = expr.span();

            let mut projection = Projection::new(expr, Span::merge(start, end));

            // Check for alias
            if self.check(&TokenKind::As) {
                self.advance();
                if let TokenKind::Ident(alias) = &self.current().kind.clone() {
                    projection = projection.with_alias(alias.clone());
                    self.advance();
                } else {
                    return Err(self.error("expected identifier after 'as'".to_string()));
                }
            }

            projections.push(projection);

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(projections)
    }

    /// Parse limit count
    fn parse_limit_count(&mut self) -> Result<u64, ParseError> {
        if let TokenKind::Int(n) = &self.current().kind {
            let n = *n;
            if n < 0 {
                return Err(self.error("limit must be non-negative".to_string()));
            }
            self.advance();
            Ok(n as u64)
        } else {
            Err(self.error("expected integer for limit".to_string()))
        }
    }

    /// Parse sort keys
    fn parse_sort_keys(&mut self) -> Result<Vec<SortKey>, ParseError> {
        let mut keys = Vec::new();

        loop {
            let expr = self.parse_expression()?;

            // Check for asc/desc
            let order = if self.check(&TokenKind::Asc) {
                self.advance();
                SortOrder::Ascending
            } else if self.check(&TokenKind::Desc) {
                self.advance();
                SortOrder::Descending
            } else {
                SortOrder::Ascending // default
            };

            keys.push(SortKey { expr, order });

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(keys)
    }

    /// Parse window stage: tumble(duration) on field or hop(duration, slide) on field
    fn parse_window_stage(&mut self, start: Span) -> Result<WindowStage, ParseError> {
        // Parse window type and parameters
        let (window_type, duration, slide) = if self.check(&TokenKind::Tumble) {
            self.advance();
            self.expect(&TokenKind::LParen)?;
            let duration = self.parse_duration_nanos()?;
            self.expect(&TokenKind::RParen)?;
            (WindowType::Tumble, duration, None)
        } else if self.check(&TokenKind::Hop) {
            self.advance();
            self.expect(&TokenKind::LParen)?;
            let duration = self.parse_duration_nanos()?;
            self.expect(&TokenKind::Comma)?;
            let slide = self.parse_duration_nanos()?;
            self.expect(&TokenKind::RParen)?;
            (WindowType::Hop, duration, Some(slide))
        } else {
            return Err(self.error("expected 'tumble' or 'hop' after 'window'".to_string()));
        };

        // Parse 'on' clause
        self.expect(&TokenKind::On)?;
        let time_field = self.parse_field_ref()?;

        let end = self.previous_span();

        Ok(WindowStage {
            window_type,
            duration,
            slide,
            time_field,
            span: Span::merge(start, end),
        })
    }

    /// Parse an anomaly detection stage
    ///
    /// Syntax:
    /// ```text
    /// | anomaly <field> [threshold <n>]
    /// ```
    fn parse_anomaly_stage(&mut self, start: Span) -> Result<AnomalyStage, ParseError> {
        // Parse the field to analyze
        let field = self.parse_expression()?;

        // Parse optional threshold
        let threshold = if self.check_ident("threshold") {
            self.advance();
            match &self.current().kind {
                TokenKind::Int(n) => {
                    let val = *n as f64;
                    self.advance();
                    val
                }
                TokenKind::Float(f) => {
                    let val = *f;
                    self.advance();
                    val
                }
                _ => {
                    return Err(self
                        .error("expected numeric threshold value after 'threshold'".to_string()));
                }
            }
        } else {
            2.0 // Default threshold: 2 standard deviations
        };

        let end = self.previous_span();

        Ok(AnomalyStage::new(field, threshold, Span::merge(start, end)))
    }

    /// Check if current token is a specific identifier
    fn check_ident(&self, name: &str) -> bool {
        match &self.current().kind {
            TokenKind::Ident(s) => s.eq_ignore_ascii_case(name),
            _ => false,
        }
    }

    /// Parse a duration value and convert to nanoseconds
    fn parse_duration_nanos(&mut self) -> Result<i64, ParseError> {
        match &self.current().kind {
            TokenKind::Duration(value, unit) => {
                let nanos = unit.to_nanos(*value);
                self.advance();
                Ok(nanos)
            }
            TokenKind::Int(n) => {
                // Interpret bare integers as milliseconds for convenience
                let nanos = *n * 1_000_000;
                self.advance();
                Ok(nanos)
            }
            _ => Err(self.error("expected duration (e.g., 1m, 30s, 100ms)".to_string())),
        }
    }

    /// Parse a field reference (e.g., span.start_time)
    fn parse_field_ref(&mut self) -> Result<FieldRef, ParseError> {
        let start = self.current_span();
        let mut parts = Vec::new();

        // First identifier
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            parts.push(name.clone());
            self.advance();
        } else {
            return Err(self.error("expected field reference".to_string()));
        }

        // Parse dotted path
        while self.check(&TokenKind::Dot) {
            self.advance();
            if let Some(name) = self.path_segment() {
                parts.push(name);
                self.advance();
            } else {
                return Err(self.error("expected identifier after '.'".to_string()));
            }
        }

        let end = self.previous_span();
        Ok(FieldRef::new(parts, Span::merge(start, end)))
    }

    /// Parse summarize clause: aggregates [by group_keys]
    fn parse_summarize(&mut self) -> Result<(Vec<AggregateProjection>, Vec<Expr>), ParseError> {
        let aggregates = self.parse_aggregate_list()?;

        let group_by = if self.check(&TokenKind::By) {
            self.advance();
            self.parse_group_by_keys()?
        } else {
            Vec::new()
        };

        Ok((aggregates, group_by))
    }

    /// Parse a list of aggregate projections
    fn parse_aggregate_list(&mut self) -> Result<Vec<AggregateProjection>, ParseError> {
        let mut aggregates = Vec::new();

        loop {
            let agg = self.parse_aggregate_projection()?;
            aggregates.push(agg);

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(aggregates)
    }

    /// Parse a single aggregate projection: [alias=]agg_func(expr)
    fn parse_aggregate_projection(&mut self) -> Result<AggregateProjection, ParseError> {
        let start = self.current_span();

        // Check if we have alias=aggregate pattern
        // We need to look ahead to see if there's an = sign
        // Handle both identifiers and keywords that can be used as aliases (like p50, count, etc.)
        let potential_alias = self.token_as_alias_name();
        if let Some(name) = potential_alias {
            let saved_pos = self.pos;
            self.advance();

            if self.check(&TokenKind::Eq) {
                // alias=aggregate syntax
                self.advance();
                let agg_expr = self.parse_aggregate_expr()?;
                let end = self.previous_span();
                return Ok(AggregateProjection::new(
                    agg_expr,
                    name,
                    Span::merge(start, end),
                ));
            } else {
                // Backtrack - wasn't alias=, might be expression in aggregate
                self.pos = saved_pos;
            }
        }

        // No alias, parse aggregate directly
        let agg_expr = self.parse_aggregate_expr()?;
        let alias = self.derive_alias_from_aggregate(&agg_expr);
        let end = self.previous_span();

        Ok(AggregateProjection::new(
            agg_expr,
            alias,
            Span::merge(start, end),
        ))
    }

    /// Try to get a name from the current token that can be used as an alias
    /// Handles identifiers and keywords that might be used as alias names
    fn token_as_alias_name(&self) -> Option<String> {
        match &self.current().kind {
            TokenKind::Ident(name) => Some(name.clone()),
            // Allow aggregate function keywords to be used as aliases
            TokenKind::Count => Some("count".to_string()),
            TokenKind::Sum => Some("sum".to_string()),
            TokenKind::Avg => Some("avg".to_string()),
            TokenKind::Min => Some("min".to_string()),
            TokenKind::Max => Some("max".to_string()),
            TokenKind::P50 => Some("p50".to_string()),
            TokenKind::P90 => Some("p90".to_string()),
            TokenKind::P95 => Some("p95".to_string()),
            TokenKind::P99 => Some("p99".to_string()),
            _ => None,
        }
    }

    /// Parse aggregate function expression: count(), sum(field), avg(field), etc.
    fn parse_aggregate_expr(&mut self) -> Result<AggregateExpr, ParseError> {
        let start = self.current_span();

        let kind =
            match &self.current().kind {
                TokenKind::Count => AggregateKind::Count,
                TokenKind::Sum => AggregateKind::Sum,
                TokenKind::Avg => AggregateKind::Avg,
                TokenKind::Min => AggregateKind::Min,
                TokenKind::Max => AggregateKind::Max,
                TokenKind::P50 => AggregateKind::P50,
                TokenKind::P90 => AggregateKind::P90,
                TokenKind::P95 => AggregateKind::P95,
                TokenKind::P99 => AggregateKind::P99,
                _ => return Err(self.error(
                    "expected aggregate function (count, sum, avg, min, max, p50, p90, p95, p99)"
                        .to_string(),
                )),
            };
        self.advance();

        self.expect(&TokenKind::LParen)?;

        // Check for DISTINCT
        let distinct = if self.check(&TokenKind::Distinct) {
            self.advance();
            true
        } else {
            false
        };

        // Parse argument
        let arg = if self.check(&TokenKind::Star) {
            self.advance();
            None // count(*)
        } else if self.check(&TokenKind::RParen) {
            None // count()
        } else {
            Some(self.parse_expression()?)
        };

        self.expect(&TokenKind::RParen)?;
        let end = self.previous_span();

        // Validate: DISTINCT only allowed with count
        if distinct && kind != AggregateKind::Count {
            return Err(self.error("DISTINCT is only supported with count()".to_string()));
        }

        // Transform count with distinct to CountDistinct
        let final_kind = if distinct {
            AggregateKind::CountDistinct
        } else {
            kind
        };

        Ok(AggregateExpr::new(
            final_kind,
            arg,
            distinct,
            Span::merge(start, end),
        ))
    }

    /// Parse group by keys
    fn parse_group_by_keys(&mut self) -> Result<Vec<Expr>, ParseError> {
        let mut keys = Vec::new();

        loop {
            // Parse expression (usually a field reference)
            keys.push(self.parse_expression()?);

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(keys)
    }

    /// Derive default alias from aggregate expression
    fn derive_alias_from_aggregate(&self, agg: &AggregateExpr) -> String {
        let func_name = agg.kind.name();

        if let Some(arg) = &agg.arg {
            if let Expr::FieldRef(field) = arg.as_ref() {
                if let Some(last) = field.parts.last() {
                    return format!("{}_{}", func_name, last);
                }
            }
        }

        func_name.to_string()
    }

    /// Parse an expression with operator precedence
    fn parse_expression(&mut self) -> Result<Expr, ParseError> {
        self.parse_or_expr()
    }

    /// Parse OR expression (lowest precedence)
    fn parse_or_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_and_expr()?;

        while self.check(&TokenKind::Or) {
            self.advance();
            let right = self.parse_and_expr()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::binary(left, BinaryOp::Or, right, span);
        }

        Ok(left)
    }

    /// Parse AND expression
    fn parse_and_expr(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_not_expr()?;

        while self.check(&TokenKind::And) {
            self.advance();
            let right = self.parse_not_expr()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::binary(left, BinaryOp::And, right, span);
        }

        Ok(left)
    }

    /// Parse NOT expression
    fn parse_not_expr(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::Not) {
            let start = self.current_span();
            self.advance();
            let operand = self.parse_not_expr()?;
            let span = Span::merge(start, operand.span());
            Ok(Expr::unary(UnaryOp::Not, operand, span))
        } else {
            self.parse_comparison()
        }
    }

    /// Parse comparison expression
    fn parse_comparison(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_additive()?;

        // Handle IS NULL / IS NOT NULL
        if self.check(&TokenKind::Is) {
            let start = left.span();
            self.advance();

            let negated = if self.check(&TokenKind::Not) {
                self.advance();
                true
            } else {
                false
            };

            self.expect(&TokenKind::Null)?;
            let end = self.previous_span();

            return Ok(Expr::IsNull(Box::new(crate::ast::expr::IsNullExpr::new(
                left,
                negated,
                Span::merge(start, end),
            ))));
        }

        // Handle IN / NOT IN
        if self.check(&TokenKind::In)
            || (self.check(&TokenKind::Not) && self.peek_is(&TokenKind::In))
        {
            let start = left.span();
            let negated = if self.check(&TokenKind::Not) {
                self.advance();
                true
            } else {
                false
            };

            self.expect(&TokenKind::In)?;
            self.expect(&TokenKind::LParen)?;

            let mut values = Vec::new();
            loop {
                values.push(self.parse_additive()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }

            self.expect(&TokenKind::RParen)?;
            let end = self.previous_span();

            return Ok(Expr::In(Box::new(crate::ast::expr::InExpr::new(
                left,
                values,
                negated,
                Span::merge(start, end),
            ))));
        }

        // Handle BETWEEN / NOT BETWEEN
        if self.check(&TokenKind::Between)
            || (self.check(&TokenKind::Not) && self.peek_is(&TokenKind::Between))
        {
            let start = left.span();
            let negated = if self.check(&TokenKind::Not) {
                self.advance();
                true
            } else {
                false
            };

            self.expect(&TokenKind::Between)?;
            let low = self.parse_additive()?;
            self.expect(&TokenKind::And)?;
            let high = self.parse_additive()?;
            let end = high.span();

            return Ok(Expr::Between(Box::new(BetweenExpr::new(
                left,
                low,
                high,
                negated,
                Span::merge(start, end),
            ))));
        }

        // Handle comparison operators
        if let Some(op) = self.comparison_op() {
            self.advance();
            let right = self.parse_additive()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::binary(left, op, right, span);
        }

        Ok(left)
    }

    /// Get comparison operator from current token
    fn comparison_op(&self) -> Option<BinaryOp> {
        match &self.current().kind {
            TokenKind::Eq => Some(BinaryOp::Eq),
            TokenKind::Neq => Some(BinaryOp::Neq),
            TokenKind::Lt => Some(BinaryOp::Lt),
            TokenKind::Lte => Some(BinaryOp::Lte),
            TokenKind::Gt => Some(BinaryOp::Gt),
            TokenKind::Gte => Some(BinaryOp::Gte),
            TokenKind::Matches => Some(BinaryOp::Matches),
            TokenKind::Match => Some(BinaryOp::Match), // Full-text search
            _ => None,
        }
    }

    /// Parse additive expression (+ -)
    fn parse_additive(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_multiplicative()?;

        while self.check(&TokenKind::Plus) || self.check(&TokenKind::Minus) {
            let op = if self.check(&TokenKind::Plus) {
                BinaryOp::Add
            } else {
                BinaryOp::Sub
            };
            self.advance();
            let right = self.parse_multiplicative()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::binary(left, op, right, span);
        }

        Ok(left)
    }

    /// Parse multiplicative expression (* / %)
    fn parse_multiplicative(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_unary()?;

        while self.check(&TokenKind::Star)
            || self.check(&TokenKind::Slash)
            || self.check(&TokenKind::Percent)
        {
            let op = if self.check(&TokenKind::Star) {
                BinaryOp::Mul
            } else if self.check(&TokenKind::Slash) {
                BinaryOp::Div
            } else {
                BinaryOp::Mod
            };
            self.advance();
            let right = self.parse_unary()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::binary(left, op, right, span);
        }

        Ok(left)
    }

    /// Parse unary expression
    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::Minus) {
            let start = self.current_span();
            self.advance();
            let operand = self.parse_unary()?;
            let span = Span::merge(start, operand.span());
            Ok(Expr::unary(UnaryOp::Neg, operand, span))
        } else {
            self.parse_primary()
        }
    }

    /// Parse primary expression (literals, field refs, function calls, parens)
    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        let span = self.current_span();
        let token = self.current().clone();

        match &token.kind {
            // Literals
            TokenKind::Int(n) => {
                let n = *n;
                self.advance();
                Ok(Expr::Literal(Literal::int(n, span)))
            }
            TokenKind::Float(n) => {
                let n = *n;
                self.advance();
                Ok(Expr::Literal(Literal::float(n, span)))
            }
            TokenKind::String(s) => {
                let s = s.clone();
                self.advance();
                Ok(Expr::Literal(Literal::string(s, span)))
            }
            TokenKind::True => {
                self.advance();
                Ok(Expr::Literal(Literal::bool(true, span)))
            }
            TokenKind::False => {
                self.advance();
                Ok(Expr::Literal(Literal::bool(false, span)))
            }
            TokenKind::Null => {
                self.advance();
                Ok(Expr::Literal(Literal::null(span)))
            }
            TokenKind::Duration(n, unit) => {
                let nanos = unit.to_nanos(*n);
                self.advance();
                Ok(Expr::Literal(Literal::duration(nanos, span)))
            }

            // Identifier (field ref or function call)
            TokenKind::Ident(_) => self.parse_ident_or_call(),

            // Aggregate functions
            TokenKind::Count
            | TokenKind::Sum
            | TokenKind::Avg
            | TokenKind::Min
            | TokenKind::Max
            | TokenKind::P50
            | TokenKind::P90
            | TokenKind::P95
            | TokenKind::P99 => self.parse_aggregate_call(),

            // CASE expression
            TokenKind::Case => self.parse_case_expr(),

            // EXISTS expression
            TokenKind::Exists => self.parse_exists_expr(),

            // Parenthesized expression
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_expression()?;
                self.expect(&TokenKind::RParen)?;
                Ok(expr)
            }

            // Star (for count(*))
            TokenKind::Star => {
                self.advance();
                Ok(Expr::FieldRef(FieldRef::new(vec!["*".to_string()], span)))
            }

            _ => Err(self.error(format!("unexpected token: {}", token.kind))),
        }
    }

    /// Parse identifier, field reference, or function call
    fn parse_ident_or_call(&mut self) -> Result<Expr, ParseError> {
        let start = self.current_span();
        let mut parts = Vec::new();

        // First identifier
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            parts.push(name.clone());
            self.advance();
        } else {
            return Err(self.error("expected identifier".to_string()));
        }

        // Check for function call
        if self.check(&TokenKind::LParen) {
            return self.parse_function_call(parts.pop().unwrap(), start);
        }

        // Parse dotted path
        while self.check(&TokenKind::Dot) {
            self.advance();
            if let Some(name) = self.path_segment() {
                parts.push(name);
                self.advance();
            } else {
                return Err(self.error("expected identifier after '.'".to_string()));
            }
        }

        // Check for colon (trace intrinsic like trace:duration)
        if self.check(&TokenKind::Colon) {
            self.advance();
            if let TokenKind::Ident(name) = &self.current().kind.clone() {
                parts.push(format!(":{}", name));
                self.advance();
            } else {
                return Err(self.error("expected identifier after ':'".to_string()));
            }
        }

        let end = self.previous_span();
        Ok(Expr::FieldRef(FieldRef::new(
            parts,
            Span::merge(start, end),
        )))
    }

    /// Parse a function call
    fn parse_function_call(&mut self, name: String, start: Span) -> Result<Expr, ParseError> {
        self.expect(&TokenKind::LParen)?;

        let mut args = Vec::new();
        if !self.check(&TokenKind::RParen) {
            loop {
                args.push(self.parse_expression()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        self.expect(&TokenKind::RParen)?;
        let end = self.previous_span();

        Ok(Expr::Call(crate::ast::expr::CallExpr::new(
            name,
            args,
            Span::merge(start, end),
        )))
    }

    /// Parse aggregate function call (count, sum, avg, min, max, p50, p90, p95, p99)
    fn parse_aggregate_call(&mut self) -> Result<Expr, ParseError> {
        let start = self.current_span();
        let name = match &self.current().kind {
            TokenKind::Count => "count",
            TokenKind::Sum => "sum",
            TokenKind::Avg => "avg",
            TokenKind::Min => "min",
            TokenKind::Max => "max",
            TokenKind::P50 => "p50",
            TokenKind::P90 => "p90",
            TokenKind::P95 => "p95",
            TokenKind::P99 => "p99",
            _ => return Err(self.error("expected aggregate function".to_string())),
        }
        .to_string();

        self.advance();
        self.parse_function_call(name, start)
    }

    /// Parse CASE expression: CASE WHEN cond THEN result ... [ELSE default] END
    fn parse_case_expr(&mut self) -> Result<Expr, ParseError> {
        let start = self.current_span();
        self.expect(&TokenKind::Case)?;

        let mut branches = Vec::new();

        // Parse WHEN/THEN branches
        while self.check(&TokenKind::When) {
            self.advance();
            let condition = self.parse_expression()?;
            self.expect(&TokenKind::Then)?;
            let result = self.parse_expression()?;
            branches.push((condition, result));
        }

        if branches.is_empty() {
            return Err(self.error("CASE expression requires at least one WHEN clause".to_string()));
        }

        // Parse optional ELSE
        let else_branch = if self.check(&TokenKind::Else) {
            self.advance();
            Some(self.parse_expression()?)
        } else {
            None
        };

        self.expect(&TokenKind::End)?;
        let end = self.previous_span();

        Ok(Expr::Case(Box::new(CaseExpr::new(
            branches,
            else_branch,
            Span::merge(start, end),
        ))))
    }

    /// Parse EXISTS expression: `exists binding_name`
    fn parse_exists_expr(&mut self) -> Result<Expr, ParseError> {
        let start = self.current_span();
        self.expect(&TokenKind::Exists)?;

        // Parse the binding name
        let binding_name = if let TokenKind::Ident(name) = &self.current().kind.clone() {
            let n = name.clone();
            self.advance();
            n
        } else {
            return Err(self.error("expected binding name after 'exists'".to_string()));
        };

        let end = self.previous_span();
        Ok(Expr::Exists(Box::new(ExistsExpr::new(
            binding_name,
            Span::merge(start, end),
        ))))
    }

    // ============ Structural Pattern Parsing ============

    /// Parse a structural pattern for the match stage
    fn parse_structural_pattern(&mut self) -> Result<StructuralPattern, ParseError> {
        let start = self.current_span();

        // Check for function-style hierarchy operators: parent_of(...), child_of(...), etc.
        let hierarchy_op = match &self.current().kind {
            TokenKind::ParentOf => Some(SequenceOp::ParentOf),
            TokenKind::ChildOf => Some(SequenceOp::ChildOf),
            TokenKind::AncestorOf => Some(SequenceOp::AncestorOf),
            TokenKind::DescendantOf => Some(SequenceOp::DescendantOf),
            _ => None,
        };

        if let Some(op) = hierarchy_op {
            return self.parse_hierarchy_operator(op, start);
        }

        // Check for NOT
        let negated = if self.check(&TokenKind::Not) {
            self.advance();
            true
        } else {
            false
        };

        // Parse base pattern (span(...))
        let mut pattern = self.parse_span_pattern()?;

        if negated {
            let span = Span::merge(start, pattern.span());
            pattern = StructuralPattern::Not {
                pattern: Box::new(pattern),
                span,
            };
        }

        // Check for sequence operator: ->
        while self.check(&TokenKind::Arrow) {
            self.advance();

            // Parse the right-hand pattern (may be negated)
            let right_start = self.current_span();
            let right_negated = if self.check(&TokenKind::Not) {
                self.advance();
                true
            } else {
                false
            };

            let mut right = self.parse_span_pattern()?;

            if right_negated {
                let span = Span::merge(right_start, right.span());
                right = StructuralPattern::Not {
                    pattern: Box::new(right),
                    span,
                };
            }

            // Check for WITHIN constraint
            let within = if self.check(&TokenKind::Within) {
                self.advance();
                Some(self.parse_duration_value()?)
            } else {
                None
            };

            let end = self.previous_span();
            pattern = StructuralPattern::Sequence {
                left: Box::new(pattern),
                op: SequenceOp::FollowedBy,
                right: Box::new(right),
                within,
                span: Span::merge(start, end),
            };
        }

        Ok(pattern)
    }

    /// Parse a hierarchy operator: parent_of(span(...), span(...)), child_of(...), etc.
    fn parse_hierarchy_operator(
        &mut self,
        op: SequenceOp,
        start: Span,
    ) -> Result<StructuralPattern, ParseError> {
        // Consume the operator keyword (parent_of, child_of, etc.)
        self.advance();

        // Expect opening parenthesis
        self.expect(&TokenKind::LParen)?;

        // Parse the first span pattern
        let left = self.parse_span_pattern()?;

        // Expect comma
        self.expect(&TokenKind::Comma)?;

        // Parse the second span pattern
        let right = self.parse_span_pattern()?;

        // Expect closing parenthesis
        self.expect(&TokenKind::RParen)?;

        let end = self.previous_span();

        Ok(StructuralPattern::Sequence {
            left: Box::new(left),
            op,
            right: Box::new(right),
            within: None,
            span: Span::merge(start, end),
        })
    }

    /// Parse a single span pattern: span() or span(predicate) or a: span(predicate)
    fn parse_span_pattern(&mut self) -> Result<StructuralPattern, ParseError> {
        let start = self.current_span();

        // Check for optional binding prefix: `identifier ':'`
        let binding = self.try_parse_binding()?;

        // Expect "span" identifier
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            if name.to_lowercase() != "span" {
                return Err(self.error(format!("expected 'span' in pattern, found '{}'", name)));
            }
            self.advance();
        } else {
            return Err(self.error(format!(
                "expected 'span' in pattern, found {}",
                self.current().kind
            )));
        }

        // Parse optional predicate: span(predicate) or span()
        let predicate = if self.check(&TokenKind::LParen) {
            self.advance();
            if self.check(&TokenKind::RParen) {
                self.advance();
                None
            } else {
                let pred = self.parse_expression()?;
                self.expect(&TokenKind::RParen)?;
                Some(pred)
            }
        } else {
            None
        };

        let end = self.previous_span();
        let mut span_pattern = SpanPattern::new(predicate, Span::merge(start, end));

        // Apply binding if present
        if let Some(bind_name) = binding {
            span_pattern = span_pattern.with_binding(bind_name);
        }

        Ok(StructuralPattern::Single(span_pattern))
    }

    /// Parse a duration value (returns nanoseconds)
    fn parse_duration_value(&mut self) -> Result<i64, ParseError> {
        if let TokenKind::Duration(value, unit) = &self.current().kind.clone() {
            let nanos = unit.to_nanos(*value);
            self.advance();
            Ok(nanos)
        } else {
            Err(self.error(format!(
                "expected duration (e.g., 5s, 100ms), found {}",
                self.current().kind
            )))
        }
    }

    /// Try to parse an optional binding prefix: `identifier ':'`
    /// Returns Some(name) if a binding is found, None otherwise.
    fn try_parse_binding(&mut self) -> Result<Option<String>, ParseError> {
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            let name = name.clone();

            // Don't consume if this is the "span" keyword
            if name.to_lowercase() == "span" {
                return Ok(None);
            }

            // Save position for potential backtrack
            let saved_pos = self.pos;
            self.advance();

            if self.check(&TokenKind::Colon) {
                self.advance(); // consume ':'
                Ok(Some(name))
            } else {
                // Not a binding, restore position
                self.pos = saved_pos;
                Ok(None)
            }
        } else {
            Ok(None)
        }
    }

    // Helper methods

    /// Get the current token
    fn current(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    /// Get the current span
    fn current_span(&self) -> Span {
        self.current().span
    }

    /// Get the previous span
    fn previous_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            self.current_span()
        }
    }

    /// Check if current token matches
    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.current().kind) == std::mem::discriminant(kind)
    }

    /// Check if next token matches
    fn peek_is(&self, kind: &TokenKind) -> bool {
        if self.pos + 1 < self.tokens.len() {
            std::mem::discriminant(&self.tokens[self.pos + 1].kind) == std::mem::discriminant(kind)
        } else {
            false
        }
    }

    /// Advance to the next token
    fn advance(&mut self) -> &Token {
        if !self.is_at_end() {
            self.pos += 1;
        }
        &self.tokens[self.pos - 1]
    }

    /// Check if we've reached the end
    fn is_at_end(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }

    /// Expect a specific token kind
    fn expect(&mut self, kind: &TokenKind) -> Result<&Token, ParseError> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(self.error(format!("expected {}, found {}", kind, self.current().kind)))
        }
    }

    /// Create a parse error at the current position
    fn error(&self, message: String) -> ParseError {
        ParseError::new(message, self.current_span())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::LiteralKind;

    #[test]
    fn test_parse_simple_query() {
        let query = Parser::parse("from spans()").unwrap();
        assert_eq!(query.source.kind, SourceKind::Spans);
        assert!(query.stages.is_empty());
    }

    #[test]
    fn test_parse_query_with_project() {
        let query = Parser::parse("from spans(project = \"test-project\")").unwrap();
        assert_eq!(query.source.kind, SourceKind::Spans);
        assert_eq!(query.source.project, Some("test-project".to_string()));
    }

    #[test]
    fn test_parse_traces_source() {
        let query = Parser::parse("from traces()").unwrap();
        assert_eq!(query.source.kind, SourceKind::Traces);
    }

    #[test]
    fn test_parse_where_clause() {
        let query = Parser::parse("from spans() | where span.name = \"test\"").unwrap();
        assert_eq!(query.stages.len(), 1);
        assert!(matches!(query.stages[0], Stage::Where(_)));
    }

    #[test]
    fn test_parse_limit() {
        let query = Parser::parse("from spans() | limit 10").unwrap();
        assert_eq!(query.stages.len(), 1);
        if let Stage::Limit(limit) = &query.stages[0] {
            assert_eq!(limit.count, 10);
        } else {
            panic!("expected limit stage");
        }
    }

    #[test]
    fn test_parse_select() {
        let query = Parser::parse("from spans() | select span.name, span.duration_ms").unwrap();
        assert_eq!(query.stages.len(), 1);
        if let Stage::Select(select) = &query.stages[0] {
            assert_eq!(select.projections.len(), 2);
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_select_with_alias() {
        let query = Parser::parse("from spans() | select span.name as name").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert_eq!(select.projections[0].alias, Some("name".to_string()));
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_sort() {
        let query = Parser::parse("from spans() | sort by span.duration_ms desc").unwrap();
        if let Stage::Sort(sort) = &query.stages[0] {
            assert_eq!(sort.keys.len(), 1);
            assert_eq!(sort.keys[0].order, SortOrder::Descending);
        } else {
            panic!("expected sort stage");
        }
    }

    #[test]
    fn test_parse_complex_where() {
        let query =
            Parser::parse("from spans() | where span.name = \"test\" and span.duration_ms > 100")
                .unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            assert!(matches!(where_stage.predicate, Expr::Binary(_)));
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_in_expression() {
        let query =
            Parser::parse("from spans() | where span.status in (\"ok\", \"error\")").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            assert!(matches!(where_stage.predicate, Expr::In(_)));
        } else {
            panic!("expected where stage with in expression");
        }
    }

    #[test]
    fn test_parse_is_null() {
        let query = Parser::parse("from spans() | where span.parent_id is null").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            assert!(matches!(where_stage.predicate, Expr::IsNull(_)));
        } else {
            panic!("expected where stage with is null");
        }
    }

    #[test]
    fn test_parse_is_not_null() {
        let query = Parser::parse("from spans() | where span.parent_id is not null").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::IsNull(is_null) = &where_stage.predicate {
                assert!(is_null.negated);
            } else {
                panic!("expected is null expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_pipeline() {
        let query = Parser::parse(
            "from spans() | where span.name = \"test\" | select span.name | limit 10",
        )
        .unwrap();
        assert_eq!(query.stages.len(), 3);
        assert!(matches!(query.stages[0], Stage::Where(_)));
        assert!(matches!(query.stages[1], Stage::Select(_)));
        assert!(matches!(query.stages[2], Stage::Limit(_)));
    }

    #[test]
    fn test_parse_batch_mode() {
        let query = Parser::parse("batch from spans()").unwrap();
        assert_eq!(query.mode, Some(QueryMode::Batch));
    }

    #[test]
    fn test_parse_streaming_mode() {
        let query = Parser::parse("streaming from spans()").unwrap();
        assert_eq!(query.mode, Some(QueryMode::Streaming));
    }

    #[test]
    fn test_parse_field_reference() {
        let query =
            Parser::parse("from spans() | where span.attributes.http.method = \"GET\"").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Binary(bin) = &where_stage.predicate {
                if let Expr::FieldRef(field) = &bin.left {
                    assert_eq!(field.parts, vec!["span", "attributes", "http", "method"]);
                } else {
                    panic!("expected field reference");
                }
            } else {
                panic!("expected binary expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_function_call() {
        let query = Parser::parse("from spans() | select count(*)").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            if let Expr::Call(call) = &select.projections[0].expr {
                assert_eq!(call.name, "count");
                assert_eq!(call.args.len(), 1);
            } else {
                panic!("expected function call");
            }
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_duration_literal() {
        let query = Parser::parse("from spans() | where span.duration_ms > 100ms").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Binary(bin) = &where_stage.predicate {
                if let Expr::Literal(Literal {
                    kind: LiteralKind::Duration(ns),
                    ..
                }) = &bin.right
                {
                    assert_eq!(*ns, 100_000_000); // 100ms in nanos
                } else {
                    panic!("expected duration literal");
                }
            }
        }
    }

    #[test]
    fn test_parse_error_unexpected_token() {
        let result = Parser::parse("from spans() | 123");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.message.contains("expected stage keyword"));
    }

    #[test]
    fn test_parse_error_missing_rparen() {
        let result = Parser::parse("from spans(project = \"test\"");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_parenthesized_expr() {
        let query = Parser::parse("from spans() | where (span.a = 1 or span.b = 2) and span.c = 3")
            .unwrap();
        // Should parse successfully with correct precedence
        assert!(matches!(query.stages[0], Stage::Where(_)));
    }

    #[test]
    fn test_parse_arithmetic() {
        let query = Parser::parse("from spans() | where span.a + span.b > 100").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Binary(outer) = &where_stage.predicate {
                assert!(matches!(outer.op, BinaryOp::Gt));
                if let Expr::Binary(inner) = &outer.left {
                    assert!(matches!(inner.op, BinaryOp::Add));
                } else {
                    panic!("expected binary add");
                }
            }
        }
    }

    #[test]
    fn test_parse_summarize_count() {
        let query = Parser::parse("from spans() | summarize total=count()").unwrap();
        assert_eq!(query.stages.len(), 1);
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates.len(), 1);
            assert_eq!(s.aggregates[0].alias, "total");
            assert_eq!(s.aggregates[0].expr.kind, AggregateKind::Count);
            assert!(s.group_by.is_empty());
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_summarize_with_group_by() {
        let query = Parser::parse(
            "from spans() | summarize cnt=count(), avg_dur=avg(span.duration_ms) by span.resource.service_name"
        ).unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates.len(), 2);
            assert_eq!(s.aggregates[0].alias, "cnt");
            assert_eq!(s.aggregates[1].alias, "avg_dur");
            assert_eq!(s.group_by.len(), 1);
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_count_star() {
        let query = Parser::parse("from spans() | summarize total=count(*)").unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates[0].expr.kind, AggregateKind::Count);
            assert!(s.aggregates[0].expr.arg.is_none());
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_count_distinct() {
        let query =
            Parser::parse("from spans() | summarize unique_traces=count(distinct span.trace_id)")
                .unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates[0].expr.kind, AggregateKind::CountDistinct);
            assert!(s.aggregates[0].expr.distinct);
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_multiple_group_by_keys() {
        let query = Parser::parse(
            "from spans() | summarize cnt=count() by span.resource.service_name, span.name",
        )
        .unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.group_by.len(), 2);
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_min_max() {
        let query = Parser::parse(
            "from spans() | summarize min_dur=min(span.duration_ms), max_dur=max(span.duration_ms)",
        )
        .unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates.len(), 2);
            assert_eq!(s.aggregates[0].expr.kind, AggregateKind::Min);
            assert_eq!(s.aggregates[1].expr.kind, AggregateKind::Max);
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_summarize_default_alias() {
        let query = Parser::parse("from spans() | summarize count()").unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates[0].alias, "count");
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_summarize_default_alias_with_field() {
        let query = Parser::parse("from spans() | summarize sum(span.duration_ms)").unwrap();
        if let Stage::Summarize(s) = &query.stages[0] {
            assert_eq!(s.aggregates[0].alias, "sum_duration_ms");
        } else {
            panic!("expected summarize stage");
        }
    }

    #[test]
    fn test_parse_summarize_with_filter() {
        let query = Parser::parse(
            "from spans() | where span.status = \"error\" | summarize error_count=count()",
        )
        .unwrap();
        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::Where(_)));
        assert!(matches!(query.stages[1], Stage::Summarize(_)));
    }

    #[test]
    fn test_parse_distinct_only_with_count() {
        let result = Parser::parse("from spans() | summarize sum(distinct span.value)");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err
            .message
            .contains("DISTINCT is only supported with count()"));
    }

    #[test]
    fn test_parse_matches_operator() {
        let query = Parser::parse(r#"from spans() | where span.name matches "GET.*""#).unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Binary(bin) = &where_stage.predicate {
                assert!(matches!(bin.op, BinaryOp::Matches));
            } else {
                panic!("expected binary expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_match_fulltext_operator() {
        let query =
            Parser::parse(r#"from spans() | where span.message match "error timeout""#).unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Binary(bin) = &where_stage.predicate {
                assert!(matches!(bin.op, BinaryOp::Match));
            } else {
                panic!("expected binary expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_match_fulltext_with_field() {
        let query = Parser::parse(
            r#"from spans() | where span.attributes.error_message match "connection refused""#,
        )
        .unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Binary(bin) = &where_stage.predicate {
                assert!(matches!(bin.op, BinaryOp::Match));
                // Verify the field reference
                if let Expr::FieldRef(field) = &bin.left {
                    assert_eq!(field.parts, vec!["span", "attributes", "error_message"]);
                } else {
                    panic!("expected field reference on left");
                }
            } else {
                panic!("expected binary expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_match_fulltext_combined() {
        // Test that match (full-text) can be combined with other operators
        let query = Parser::parse(
            r#"from spans() | where span.message match "error" and span.status = "error""#,
        )
        .unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            // Should be an AND expression
            if let Expr::Binary(bin) = &where_stage.predicate {
                assert!(matches!(bin.op, BinaryOp::And));
            } else {
                panic!("expected binary expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_match_stage_vs_operator() {
        // Test that match stage and match operator don't interfere
        // First: structural match stage
        let query1 = Parser::parse("from traces() | match { span() }").unwrap();
        assert!(matches!(query1.stages[0], Stage::Match(_)));

        // Second: full-text match operator in where
        let query2 = Parser::parse(r#"from spans() | where span.message match "test""#).unwrap();
        if let Stage::Where(where_stage) = &query2.stages[0] {
            if let Expr::Binary(bin) = &where_stage.predicate {
                assert!(matches!(bin.op, BinaryOp::Match));
            }
        }
    }

    #[test]
    fn test_parse_regex_match_function() {
        let query = Parser::parse(
            r#"from spans() | where regex_match(span.attributes.http.path, "^/api/v[0-9]+")"#,
        )
        .unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Call(call) = &where_stage.predicate {
                assert_eq!(call.name, "regex_match");
                assert_eq!(call.args.len(), 2);
            } else {
                panic!("expected function call");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_trim_in_select() {
        let query = Parser::parse("from spans() | select trim(span.name) as name").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert_eq!(select.projections.len(), 1);
            if let Expr::Call(call) = &select.projections[0].expr {
                assert_eq!(call.name, "trim");
            } else {
                panic!("expected function call");
            }
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_concat_function() {
        let query = Parser::parse(
            r#"from spans() | select concat(span.service, ":", span.name) as full_name"#,
        )
        .unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            if let Expr::Call(call) = &select.projections[0].expr {
                assert_eq!(call.name, "concat");
                assert_eq!(call.args.len(), 3);
            } else {
                panic!("expected function call");
            }
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_between() {
        let query =
            Parser::parse("from spans() | where span.duration_ms between 100 and 500").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            assert!(matches!(where_stage.predicate, Expr::Between(_)));
            if let Expr::Between(between) = &where_stage.predicate {
                assert!(!between.negated);
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_not_between() {
        let query =
            Parser::parse("from spans() | where span.duration_ms not between 0 and 10").unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Between(between) = &where_stage.predicate {
                assert!(between.negated);
            } else {
                panic!("expected between expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_case_simple() {
        let query = Parser::parse(
            r#"from spans() | select case when span.status = "error" then "bad" else "ok" end as result"#
        ).unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert!(matches!(select.projections[0].expr, Expr::Case(_)));
            if let Expr::Case(case) = &select.projections[0].expr {
                assert_eq!(case.branches.len(), 1);
                assert!(case.else_branch.is_some());
            }
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_case_multiple_when() {
        let query = Parser::parse(
            r#"from spans() | select case when span.duration_ms > 1000 then "slow" when span.duration_ms > 100 then "medium" else "fast" end as speed"#
        ).unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            if let Expr::Case(case) = &select.projections[0].expr {
                assert_eq!(case.branches.len(), 2);
                assert!(case.else_branch.is_some());
            } else {
                panic!("expected case expression");
            }
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_case_no_else() {
        let query = Parser::parse(
            r#"from spans() | select case when span.status = "error" then "bad" end as result"#,
        )
        .unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            if let Expr::Case(case) = &select.projections[0].expr {
                assert_eq!(case.branches.len(), 1);
                assert!(case.else_branch.is_none());
            } else {
                panic!("expected case expression");
            }
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_case_in_where() {
        let query = Parser::parse(
            r#"from spans() | where case when span.status = "error" then true else false end"#,
        )
        .unwrap();
        if let Stage::Where(where_stage) = &query.stages[0] {
            assert!(matches!(where_stage.predicate, Expr::Case(_)));
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_case_requires_when() {
        let result = Parser::parse("from spans() | select case end");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err
            .message
            .contains("CASE expression requires at least one WHEN clause"));
    }

    #[test]
    fn test_parse_select_distinct() {
        let query = Parser::parse("from spans() | select distinct span.service").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert!(select.distinct);
            assert_eq!(select.projections.len(), 1);
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_select_distinct_multiple_columns() {
        let query =
            Parser::parse("from spans() | select distinct span.service, span.status").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert!(select.distinct);
            assert_eq!(select.projections.len(), 2);
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_select_without_distinct() {
        let query = Parser::parse("from spans() | select span.service").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert!(!select.distinct);
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_having() {
        let query = Parser::parse(
            "from spans() | summarize cnt=count() by span.service | having cnt > 100",
        )
        .unwrap();
        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::Summarize(_)));
        assert!(matches!(query.stages[1], Stage::Having(_)));
    }

    #[test]
    fn test_parse_having_complex_predicate() {
        let query = Parser::parse(
            "from spans() | summarize cnt=count(), avg_dur=avg(span.duration_ms) by span.service | having cnt > 10 and avg_dur > 500"
        ).unwrap();
        if let Stage::Having(having) = &query.stages[1] {
            assert!(matches!(having.predicate, Expr::Binary(_)));
        } else {
            panic!("expected having stage");
        }
    }

    #[test]
    fn test_parse_having_between() {
        let query = Parser::parse(
            "from spans() | summarize cnt=count() by span.service | having cnt between 10 and 100",
        )
        .unwrap();
        if let Stage::Having(having) = &query.stages[1] {
            assert!(matches!(having.predicate, Expr::Between(_)));
        } else {
            panic!("expected having stage");
        }
    }

    // ============ Structural Pattern Matching Tests ============

    #[test]
    fn test_parse_match_simple() {
        let query = Parser::parse("from traces() | match { span() }").unwrap();
        assert_eq!(query.stages.len(), 1);
        assert!(matches!(query.stages[0], Stage::Match(_)));
    }

    #[test]
    fn test_parse_match_with_predicate() {
        let query =
            Parser::parse("from traces() | match { span(span.name = \"api.call\") }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Single(sp) = &match_stage.pattern {
                assert!(sp.predicate.is_some());
            } else {
                panic!("expected single pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_sequence() {
        let query = Parser::parse("from traces() | match { span() -> span() }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence {
                left,
                right,
                within,
                ..
            } = &match_stage.pattern
            {
                assert!(matches!(left.as_ref(), StructuralPattern::Single(_)));
                assert!(matches!(right.as_ref(), StructuralPattern::Single(_)));
                assert!(within.is_none());
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_sequence_with_within() {
        let query = Parser::parse("from traces() | match { span() -> span() within 5s }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence { within, .. } = &match_stage.pattern {
                assert_eq!(*within, Some(5_000_000_000)); // 5s in nanos
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_sequence_with_predicates() {
        let query = Parser::parse(
            "from traces() | match { span(span.name = \"api.call\") -> span(span.name = \"db.query\") within 1s }"
        ).unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence {
                left,
                right,
                within,
                ..
            } = &match_stage.pattern
            {
                // Check left predicate
                if let StructuralPattern::Single(sp) = left.as_ref() {
                    assert!(sp.predicate.is_some());
                } else {
                    panic!("expected single pattern on left");
                }
                // Check right predicate
                if let StructuralPattern::Single(sp) = right.as_ref() {
                    assert!(sp.predicate.is_some());
                } else {
                    panic!("expected single pattern on right");
                }
                assert_eq!(*within, Some(1_000_000_000)); // 1s in nanos
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_milliseconds() {
        let query =
            Parser::parse("from traces() | match { span() -> span() within 100ms }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence { within, .. } = &match_stage.pattern {
                assert_eq!(*within, Some(100_000_000)); // 100ms in nanos
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_not_pattern() {
        let query =
            Parser::parse("from traces() | match { not span(span.status = \"error\") }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            assert!(matches!(match_stage.pattern, StructuralPattern::Not { .. }));
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_with_not_in_sequence() {
        let query = Parser::parse(
            "from traces() | match { span(span.name = \"request\") -> not span(span.name = \"response\") within 30s }"
        ).unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence { left, right, .. } = &match_stage.pattern {
                assert!(matches!(left.as_ref(), StructuralPattern::Single(_)));
                assert!(matches!(right.as_ref(), StructuralPattern::Not { .. }));
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_after_totraces() {
        let query = Parser::parse("from spans() | toTraces | match { span() -> span() within 1s }")
            .unwrap();
        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::ToTraces(_)));
        assert!(matches!(query.stages[1], Stage::Match(_)));
    }

    #[test]
    fn test_parse_match_in_pipeline() {
        let query = Parser::parse(
            "from traces() | where trace.span_count > 1 | match { span() -> span() } | limit 10",
        )
        .unwrap();
        assert_eq!(query.stages.len(), 3);
        assert!(matches!(query.stages[0], Stage::Where(_)));
        assert!(matches!(query.stages[1], Stage::Match(_)));
        assert!(matches!(query.stages[2], Stage::Limit(_)));
    }

    #[test]
    fn test_parse_match_with_binding() {
        let query = Parser::parse("from traces() | match { a: span() }").unwrap();
        assert_eq!(query.stages.len(), 1);
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Single(sp) = &match_stage.pattern {
                assert_eq!(sp.binding, Some("a".to_string()));
            } else {
                panic!("expected single pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_binding_with_predicate() {
        let query =
            Parser::parse("from traces() | match { mySpan: span(span.name = \"api.call\") }")
                .unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Single(sp) = &match_stage.pattern {
                assert_eq!(sp.binding, Some("mySpan".to_string()));
                assert!(sp.predicate.is_some());
            } else {
                panic!("expected single pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_sequence_with_bindings() {
        let query =
            Parser::parse("from traces() | match { a: span() -> b: span() within 5s }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence {
                left,
                right,
                within,
                ..
            } = &match_stage.pattern
            {
                // Check left binding
                if let StructuralPattern::Single(l) = left.as_ref() {
                    assert_eq!(l.binding, Some("a".to_string()));
                } else {
                    panic!("expected single pattern on left");
                }
                // Check right binding
                if let StructuralPattern::Single(r) = right.as_ref() {
                    assert_eq!(r.binding, Some("b".to_string()));
                } else {
                    panic!("expected single pattern on right");
                }
                // Check within
                assert!(within.is_some());
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_match_mixed_bindings() {
        // Test that we can mix bound and unbound patterns
        let query = Parser::parse(
            "from traces() | match { a: span(span.name = \"start\") -> span() within 1s }",
        )
        .unwrap();
        if let Stage::Match(match_stage) = &query.stages[0] {
            if let StructuralPattern::Sequence { left, right, .. } = &match_stage.pattern {
                // Left should have binding
                if let StructuralPattern::Single(l) = left.as_ref() {
                    assert_eq!(l.binding, Some("a".to_string()));
                }
                // Right should have no binding
                if let StructuralPattern::Single(r) = right.as_ref() {
                    assert_eq!(r.binding, None);
                }
            }
        }
    }

    // ============ Let Binding Tests ============

    #[test]
    fn test_parse_let_binding_simple() {
        let query = Parser::parse(
            "let slow = span(span.duration_ms > 1000); from traces() | where exists slow",
        )
        .unwrap();

        // Should have one let binding
        assert_eq!(query.let_bindings.len(), 1);
        assert_eq!(query.let_bindings[0].name, "slow");

        // Value should be a span pattern
        if let LetBindingValue::SpanPattern(pattern) = &query.let_bindings[0].value {
            assert!(pattern.predicate.is_some());
        } else {
            panic!("expected span pattern binding");
        }

        // Query should have where clause with exists
        assert_eq!(query.stages.len(), 1);
        if let Stage::Where(where_stage) = &query.stages[0] {
            assert!(matches!(where_stage.predicate, Expr::Exists(_)));
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_let_binding_multiple() {
        let query = Parser::parse(
            "let slow = span(span.duration_ms > 1000); \
             let error = span(span.status = \"error\"); \
             from traces() | where exists slow and exists error",
        )
        .unwrap();

        // Should have two let bindings
        assert_eq!(query.let_bindings.len(), 2);
        assert_eq!(query.let_bindings[0].name, "slow");
        assert_eq!(query.let_bindings[1].name, "error");
    }

    #[test]
    fn test_parse_exists_expression() {
        let query =
            Parser::parse("let x = span(span.name = \"test\"); from traces() | where exists x")
                .unwrap();

        if let Stage::Where(where_stage) = &query.stages[0] {
            if let Expr::Exists(exists) = &where_stage.predicate {
                assert_eq!(exists.binding_name, "x");
            } else {
                panic!("expected exists expression");
            }
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_let_binding_empty_span_pattern() {
        let query =
            Parser::parse("let any_span = span(); from traces() | where exists any_span").unwrap();

        assert_eq!(query.let_bindings.len(), 1);
        if let LetBindingValue::SpanPattern(pattern) = &query.let_bindings[0].value {
            assert!(pattern.predicate.is_none());
        } else {
            panic!("expected span pattern binding");
        }
    }

    #[test]
    fn test_parse_exists_in_complex_predicate() {
        let query = Parser::parse(
            "let slow = span(span.duration_ms > 1000); \
             let error = span(span.status = \"error\"); \
             from traces() | where (exists slow or exists error) and trace.span_count > 5",
        )
        .unwrap();

        assert_eq!(query.let_bindings.len(), 2);
        if let Stage::Where(where_stage) = &query.stages[0] {
            // Should be a complex binary expression
            assert!(matches!(where_stage.predicate, Expr::Binary(_)));
        } else {
            panic!("expected where stage");
        }
    }

    #[test]
    fn test_parse_no_let_bindings() {
        let query = Parser::parse("from spans() | limit 10").unwrap();
        assert!(query.let_bindings.is_empty());
    }

    // ============ Window Operator Tests ============

    #[test]
    fn test_parse_window_tumble() {
        let query = Parser::parse("from spans() | window tumble(1m) on span.start_time").unwrap();

        assert_eq!(query.stages.len(), 1);
        if let Stage::Window(window) = &query.stages[0] {
            assert!(matches!(window.window_type, WindowType::Tumble));
            assert_eq!(window.duration, 60_000_000_000); // 1 minute in nanoseconds
            assert!(window.slide.is_none());
            assert_eq!(window.time_field.parts, vec!["span", "start_time"]);
        } else {
            panic!("expected window stage");
        }
    }

    #[test]
    fn test_parse_window_tumble_seconds() {
        let query = Parser::parse("from spans() | window tumble(30s) on span.start_time").unwrap();

        if let Stage::Window(window) = &query.stages[0] {
            assert!(matches!(window.window_type, WindowType::Tumble));
            assert_eq!(window.duration, 30_000_000_000); // 30 seconds in nanoseconds
        } else {
            panic!("expected window stage");
        }
    }

    #[test]
    fn test_parse_window_hop() {
        let query = Parser::parse("from spans() | window hop(1m, 30s) on span.start_time").unwrap();

        if let Stage::Window(window) = &query.stages[0] {
            assert!(matches!(window.window_type, WindowType::Hop));
            assert_eq!(window.duration, 60_000_000_000); // 1 minute
            assert_eq!(window.slide, Some(30_000_000_000)); // 30 seconds
        } else {
            panic!("expected window stage");
        }
    }

    #[test]
    fn test_parse_window_hop_milliseconds() {
        let query =
            Parser::parse("from spans() | window hop(500ms, 100ms) on span.end_time").unwrap();

        if let Stage::Window(window) = &query.stages[0] {
            assert!(matches!(window.window_type, WindowType::Hop));
            assert_eq!(window.duration, 500_000_000); // 500ms in nanoseconds
            assert_eq!(window.slide, Some(100_000_000)); // 100ms
            assert_eq!(window.time_field.parts, vec!["span", "end_time"]);
        } else {
            panic!("expected window stage");
        }
    }

    #[test]
    fn test_parse_window_with_summarize() {
        let query = Parser::parse(
            "from spans() | window tumble(1m) on span.start_time | summarize cnt=count() by span.service"
        ).unwrap();

        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::Window(_)));
        assert!(matches!(query.stages[1], Stage::Summarize(_)));
    }

    #[test]
    fn test_parse_window_requires_on_clause() {
        let result = Parser::parse("from spans() | window tumble(1m)");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_window_requires_valid_type() {
        let result = Parser::parse("from spans() | window invalid(1m) on span.start_time");
        assert!(result.is_err());
    }

    // ============ SQL Auto-Detection Tests ============

    #[test]
    fn test_auto_detect_sql_select() {
        // Parser::parse should auto-detect and parse SQL
        let query = Parser::parse("SELECT * FROM spans").unwrap();
        assert!(matches!(query.source.kind, SourceKind::Spans));
    }

    #[test]
    fn test_auto_detect_lmql() {
        // Parser::parse should handle LMQL syntax
        let query = Parser::parse("from spans() | select span.name").unwrap();
        assert!(matches!(query.source.kind, SourceKind::Spans));
        assert_eq!(query.stages.len(), 1);
        assert!(matches!(query.stages[0], Stage::Select(_)));
    }

    #[test]
    fn test_auto_detect_sql_with_aggregates() {
        let query =
            Parser::parse("SELECT span.service, COUNT(*) as cnt FROM spans GROUP BY span.service")
                .unwrap();
        let has_summarize = query
            .stages
            .iter()
            .any(|s| matches!(s, Stage::Summarize(_)));
        assert!(has_summarize);
    }

    #[test]
    fn test_auto_detect_sql_full_query() {
        let query = Parser::parse(
            "SELECT span.name FROM spans WHERE span.duration_ms > 100 ORDER BY span.name LIMIT 10",
        )
        .unwrap();

        let has_where = query.stages.iter().any(|s| matches!(s, Stage::Where(_)));
        let has_sort = query.stages.iter().any(|s| matches!(s, Stage::Sort(_)));
        let has_limit = query.stages.iter().any(|s| matches!(s, Stage::Limit(_)));

        assert!(has_where);
        assert!(has_sort);
        assert!(has_limit);
    }

    // ============ Diff Query Tests ============

    #[test]
    fn test_parse_diff_simple() {
        let diff = Parser::parse_diff(
            "diff (from spans() | summarize count() by span.name) vs (from spans() | summarize count() by span.name)"
        ).unwrap();

        // Check baseline query
        assert!(matches!(diff.baseline.source.kind, SourceKind::Spans));
        assert!(diff
            .baseline
            .stages
            .iter()
            .any(|s| matches!(s, Stage::Summarize(_))));

        // Check comparison query
        assert!(matches!(diff.comparison.source.kind, SourceKind::Spans));
        assert!(diff
            .comparison
            .stages
            .iter()
            .any(|s| matches!(s, Stage::Summarize(_))));

        // No post-diff stages
        assert!(diff.stages.is_empty());
    }

    #[test]
    fn test_parse_diff_with_post_stages() {
        let diff = Parser::parse_diff(
            "diff (from spans() | summarize cnt=count() by span.name) vs (from spans() | summarize cnt=count() by span.name) | where delta_pct > 50"
        ).unwrap();

        // Should have one post-diff stage
        assert_eq!(diff.stages.len(), 1);
        assert!(matches!(diff.stages[0], Stage::Where(_)));
    }

    #[test]
    fn test_parse_diff_with_filter_and_sort() {
        let diff = Parser::parse_diff(
            "diff (from spans() | where span.status = \"error\" | summarize cnt=count() by span.name) \
             vs (from spans() | where span.status = \"error\" | summarize cnt=count() by span.name) \
             | where delta_pct > 20 | sort delta_pct desc | limit 10"
        ).unwrap();

        // Both sub-queries should have where and summarize
        assert_eq!(diff.baseline.stages.len(), 2);
        assert_eq!(diff.comparison.stages.len(), 2);

        // Should have three post-diff stages
        assert_eq!(diff.stages.len(), 3);
        assert!(matches!(diff.stages[0], Stage::Where(_)));
        assert!(matches!(diff.stages[1], Stage::Sort(_)));
        assert!(matches!(diff.stages[2], Stage::Limit(_)));
    }

    #[test]
    fn test_looks_like_diff() {
        assert!(Parser::looks_like_diff(
            "diff (from spans()) vs (from spans())"
        ));
        assert!(Parser::looks_like_diff(
            "DIFF (from spans()) vs (from spans())"
        ));
        assert!(Parser::looks_like_diff(
            "  diff (from spans()) vs (from spans())"
        ));
        assert!(!Parser::looks_like_diff("from spans()"));
        assert!(!Parser::looks_like_diff("SELECT * FROM spans"));
    }

    #[test]
    fn test_parse_any_query() {
        let result = Parser::parse_any("from spans() | limit 10").unwrap();
        assert!(matches!(result, QueryOrDiff::Query(_)));
    }

    #[test]
    fn test_parse_any_diff() {
        let result = Parser::parse_any(
            "diff (from spans() | summarize count()) vs (from spans() | summarize count())",
        )
        .unwrap();
        assert!(matches!(result, QueryOrDiff::Diff(_)));
    }

    #[test]
    fn test_parse_anomaly_simple() {
        let query = Parser::parse("from spans() | anomaly span.duration_ms").unwrap();
        assert_eq!(query.stages.len(), 1);
        if let Stage::Anomaly(anomaly) = &query.stages[0] {
            // Default threshold should be 2.0
            assert!((anomaly.threshold - 2.0).abs() < f64::EPSILON);
        } else {
            panic!("expected anomaly stage");
        }
    }

    #[test]
    fn test_parse_anomaly_with_threshold() {
        let query = Parser::parse("from spans() | anomaly span.duration_ms threshold 3").unwrap();
        if let Stage::Anomaly(anomaly) = &query.stages[0] {
            assert!((anomaly.threshold - 3.0).abs() < f64::EPSILON);
        } else {
            panic!("expected anomaly stage");
        }
    }

    #[test]
    fn test_parse_anomaly_with_float_threshold() {
        let query = Parser::parse("from spans() | anomaly span.duration_ms threshold 2.5").unwrap();
        if let Stage::Anomaly(anomaly) = &query.stages[0] {
            assert!((anomaly.threshold - 2.5).abs() < f64::EPSILON);
        } else {
            panic!("expected anomaly stage");
        }
    }

    #[test]
    fn test_parse_anomaly_with_filter() {
        let query = Parser::parse(
            "from spans() | where span.status = \"ok\" | anomaly span.duration_ms threshold 3",
        )
        .unwrap();
        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::Where(_)));
        assert!(matches!(query.stages[1], Stage::Anomaly(_)));
    }

    #[test]
    fn test_parse_parent_of_pattern() {
        let query =
            Parser::parse("from spans() | toTraces | match { parent_of(span(), span()) }").unwrap();
        assert_eq!(query.stages.len(), 2);
        if let Stage::Match(match_stage) = &query.stages[1] {
            if let StructuralPattern::Sequence { op, .. } = &match_stage.pattern {
                assert_eq!(*op, crate::ast::SequenceOp::ParentOf);
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_child_of_pattern() {
        let query =
            Parser::parse("from spans() | toTraces | match { child_of(span(), span()) }").unwrap();
        if let Stage::Match(match_stage) = &query.stages[1] {
            if let StructuralPattern::Sequence { op, .. } = &match_stage.pattern {
                assert_eq!(*op, crate::ast::SequenceOp::ChildOf);
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_ancestor_of_pattern() {
        let query = Parser::parse(
            "from spans() | toTraces | match { ancestor_of(span(name = \"root\"), span(name = \"leaf\")) }"
        ).unwrap();
        if let Stage::Match(match_stage) = &query.stages[1] {
            if let StructuralPattern::Sequence {
                op, left, right, ..
            } = &match_stage.pattern
            {
                assert_eq!(*op, crate::ast::SequenceOp::AncestorOf);
                // Verify left and right are single patterns with predicates
                assert!(matches!(**left, StructuralPattern::Single(_)));
                assert!(matches!(**right, StructuralPattern::Single(_)));
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }

    #[test]
    fn test_parse_descendant_of_pattern() {
        let query =
            Parser::parse("from spans() | toTraces | match { descendant_of(span(), span()) }")
                .unwrap();
        if let Stage::Match(match_stage) = &query.stages[1] {
            if let StructuralPattern::Sequence { op, .. } = &match_stage.pattern {
                assert_eq!(*op, crate::ast::SequenceOp::DescendantOf);
            } else {
                panic!("expected sequence pattern");
            }
        } else {
            panic!("expected match stage");
        }
    }
}
