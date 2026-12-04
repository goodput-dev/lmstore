//! SQL Parser for LMQL
//!
//! Parses SQL queries and converts them to the common LMQL AST.
//!
//! Supported SQL syntax:
//! ```sql
//! SELECT span.name, COUNT(*) as cnt
//! FROM spans
//! WHERE project = 'demo' AND span.duration_ms > 100
//! GROUP BY span.name
//! HAVING cnt > 10
//! ORDER BY cnt DESC
//! LIMIT 10
//! ```

use crate::ast::{
    AggregateExpr, AggregateKind, AggregateProjection, BinaryOp, Cte, ExistsSubqueryExpr, Expr,
    FieldRef, FrameBound, FrameMode, HavingStage, InExpr, InSubqueryExpr, IsNullExpr, JoinClause,
    JoinCondition, JoinType, LimitStage, Literal, Projection, Query, ScalarSubqueryExpr,
    SelectStage, SetOperation, SetOperationType, SortKey, SortOrder, SortStage, Source, Stage,
    SummarizeStage, TableRef, UnaryExpr, UnaryOp, WhereStage, WindowFrame, WindowFunctionExpr,
    WindowFunctionKind,
};
use crate::lexer::{Lexer, Span, Token, TokenKind};
use crate::parser::ParseError;

/// Parsed select list: (projections, named aggregates, has_aggregates)
type SelectList = (Vec<Projection>, Vec<(String, AggregateExpr)>, bool);
/// SQL Parser
pub struct SqlParser {
    tokens: Vec<Token>,
    pos: usize,
}

impl SqlParser {
    /// Create a new SQL parser
    pub fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, pos: 0 }
    }

    /// Parse a SQL query from a string
    pub fn parse(input: &str) -> Result<Query, ParseError> {
        let tokens = Lexer::tokenize(input);
        let mut parser = SqlParser::new(tokens);
        parser.parse_query()
    }

    /// Check if input looks like SQL (for auto-detection)
    pub fn looks_like_sql(input: &str) -> bool {
        let trimmed = input.trim();
        let upper = trimmed.to_uppercase();
        upper.starts_with("SELECT") || upper.starts_with("WITH")
    }

    /// Parse a complete SQL query
    fn parse_query(&mut self) -> Result<Query, ParseError> {
        let query = self.parse_query_inner()?;

        // Expect end of input
        if !self.is_at_end() {
            return Err(self.error(format!(
                "unexpected token at end of query: {}",
                self.current().kind
            )));
        }

        Ok(query)
    }

    /// Parse a SQL query (inner - doesn't check for EOF, used for subqueries)
    fn parse_query_inner(&mut self) -> Result<Query, ParseError> {
        let start_span = self.current_span();

        // Parse optional WITH clause (CTEs)
        let ctes = if self.check(&TokenKind::With) {
            self.parse_cte_list()?
        } else {
            Vec::new()
        };

        // Expect SELECT
        if !self.check(&TokenKind::Select) {
            return Err(self.error("expected SELECT".to_string()));
        }
        self.advance();

        // Check for DISTINCT
        let distinct = if self.check(&TokenKind::Distinct) {
            self.advance();
            true
        } else {
            false
        };

        // Parse select list
        let (projections, aggregates, has_aggregates) = self.parse_select_list()?;

        // Expect FROM
        if !self.check(&TokenKind::From) {
            return Err(self.error("expected FROM".to_string()));
        }
        self.advance();

        // Parse table reference (source with optional alias and JOINs)
        let (source, source_alias, joins) = self.parse_table_ref_with_joins()?;

        // Build stages
        let mut stages: Vec<Stage> = Vec::new();

        // Parse optional WHERE clause
        if self.check(&TokenKind::Where) {
            self.advance();
            let predicate = self.parse_expression()?;
            let span = predicate.span();
            stages.push(Stage::Where(WhereStage::new(predicate, span)));
        }

        // Parse optional GROUP BY clause
        let group_by = if self.check(&TokenKind::Group) {
            self.advance();
            self.expect(&TokenKind::By)?;
            self.parse_group_by_list()?
        } else {
            Vec::new()
        };

        // If we have aggregates or GROUP BY, add a Summarize stage
        if has_aggregates || !group_by.is_empty() {
            let agg_projections: Vec<AggregateProjection> = aggregates
                .into_iter()
                .map(|(alias, expr)| AggregateProjection::new(expr, alias, Span::default()))
                .collect();

            if !agg_projections.is_empty() || !group_by.is_empty() {
                stages.push(Stage::Summarize(SummarizeStage::new(
                    agg_projections,
                    group_by,
                    Span::default(),
                )));
            }
        }

        // Parse optional HAVING clause
        if self.check(&TokenKind::Having) {
            self.advance();
            let predicate = self.parse_expression()?;
            let span = predicate.span();
            stages.push(Stage::Having(HavingStage::new(predicate, span)));
        }

        // Parse optional ORDER BY clause
        if self.check(&TokenKind::Order) {
            self.advance();
            self.expect(&TokenKind::By)?;
            let keys = self.parse_order_by_list()?;
            stages.push(Stage::Sort(SortStage::new(keys, Span::default())));
        }

        // Parse optional LIMIT clause
        if self.check(&TokenKind::Limit) {
            self.advance();
            let count = self.parse_limit_count()?;
            stages.push(Stage::Limit(LimitStage::new(count, Span::default())));
        }

        // Add SELECT stage for non-aggregate projections if needed
        // (In SQL, SELECT comes first but in LMQL it comes after aggregation)
        if !projections.is_empty() {
            let mut select = SelectStage::new(projections, Span::default());
            if distinct {
                select = select.with_distinct(true);
            }
            // Insert select at the appropriate position
            // If we have summarize, select goes after it (to project the results)
            // Otherwise, it can be anywhere (but we'll put it last before sort/limit)
            let insert_pos = stages
                .iter()
                .position(|s| matches!(s, Stage::Sort(_) | Stage::Limit(_)))
                .unwrap_or(stages.len());
            stages.insert(insert_pos, Stage::Select(select));
        }

        let end_span = if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            start_span
        };

        let mut query = Query::new(source, stages, Span::merge(start_span, end_span));
        if !ctes.is_empty() {
            query = query.with_ctes(ctes);
        }
        if let Some(alias) = source_alias {
            query = query.with_source_alias(alias);
        }
        if !joins.is_empty() {
            query = query.with_joins(joins);
        }

        // Check for set operations (UNION, INTERSECT, EXCEPT)
        if let Some(set_op) = self.parse_optional_set_operation()? {
            query = query.with_set_operation(set_op);
        }

        Ok(query)
    }

    /// Parse an optional set operation (UNION, INTERSECT, EXCEPT)
    fn parse_optional_set_operation(&mut self) -> Result<Option<SetOperation>, ParseError> {
        let op_type = if self.check(&TokenKind::Union) {
            self.advance();
            SetOperationType::Union
        } else if self.check(&TokenKind::Intersect) {
            self.advance();
            SetOperationType::Intersect
        } else if self.check(&TokenKind::Except) {
            self.advance();
            SetOperationType::Except
        } else {
            return Ok(None);
        };

        let start = self.previous_span();

        // Check for ALL (keeps duplicates)
        let all = if self.check(&TokenKind::All) {
            self.advance();
            true
        } else {
            false
        };

        // Parse the right-hand query
        let right_query = self.parse_query_inner()?;
        let span = Span::merge(start, self.previous_span());

        // Serialize the right query to JSON
        let right_query_json = serde_json::to_value(&right_query)
            .map_err(|e| self.error(format!("failed to serialize set operation query: {}", e)))?;

        Ok(Some(SetOperation::new(
            op_type,
            all,
            right_query_json,
            span,
        )))
    }

    /// Parse WITH clause (Common Table Expressions)
    ///
    /// Syntax:
    /// ```sql
    /// WITH [RECURSIVE] cte_name [(column_list)] AS (query)
    /// [, cte_name [(column_list)] AS (query) ...]
    /// ```
    fn parse_cte_list(&mut self) -> Result<Vec<Cte>, ParseError> {
        // Consume WITH
        self.expect(&TokenKind::With)?;

        // Check for RECURSIVE (applies to all CTEs in this WITH clause)
        let recursive = if self.check(&TokenKind::Recursive) {
            self.advance();
            true
        } else {
            false
        };

        let mut ctes = Vec::new();

        loop {
            let cte = self.parse_single_cte(recursive)?;
            ctes.push(cte);

            // Check for comma (more CTEs)
            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(ctes)
    }

    /// Parse a single CTE definition
    fn parse_single_cte(&mut self, recursive: bool) -> Result<Cte, ParseError> {
        let start = self.current_span();

        // Parse CTE name
        let name = self.parse_identifier()?;

        // Parse optional column list
        let columns = if self.check(&TokenKind::LParen) {
            self.advance();
            let cols = self.parse_identifier_list()?;
            self.expect(&TokenKind::RParen)?;
            Some(cols)
        } else {
            None
        };

        // Expect AS
        self.expect(&TokenKind::As)?;

        // Expect (
        self.expect(&TokenKind::LParen)?;

        // Parse the CTE query
        let cte_query = self.parse_query_inner()?;

        // Expect )
        self.expect(&TokenKind::RParen)?;

        let span = Span::merge(start, self.previous_span());

        // Serialize the query to JSON
        let query_json = serde_json::to_value(&cte_query)
            .map_err(|e| self.error(format!("failed to serialize CTE query: {}", e)))?;

        Ok(Cte::new(name, columns, query_json, recursive, span))
    }

    /// Parse select list, separating regular projections from aggregates
    fn parse_select_list(&mut self) -> Result<SelectList, ParseError> {
        let mut projections = Vec::new();
        let mut aggregates = Vec::new();
        let mut has_aggregates = false;

        loop {
            let start = self.current_span();

            // Check for * (select all)
            if self.check(&TokenKind::Star) {
                let span = self.current_span();
                self.advance();
                projections.push(Projection::new(
                    Expr::FieldRef(FieldRef::new(vec!["*".to_string()], span)),
                    span,
                ));
            } else if self.is_aggregate_function() {
                // Parse aggregate function
                has_aggregates = true;
                let (alias, agg_expr) = self.parse_aggregate_with_alias()?;
                aggregates.push((alias, agg_expr));
            } else {
                // Parse regular expression
                let expr = self.parse_expression()?;
                let end = expr.span();
                let mut projection = Projection::new(expr, Span::merge(start, end));

                // Check for AS alias
                if self.check(&TokenKind::As) {
                    self.advance();
                    let alias = self.parse_identifier()?;
                    projection = projection.with_alias(alias);
                }

                projections.push(projection);
            }

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok((projections, aggregates, has_aggregates))
    }

    /// Check if current position is an aggregate function (but NOT a window function)
    fn is_aggregate_function(&self) -> bool {
        let is_agg = matches!(
            self.current().kind,
            TokenKind::Count
                | TokenKind::Sum
                | TokenKind::Avg
                | TokenKind::Min
                | TokenKind::Max
                | TokenKind::P50
                | TokenKind::P90
                | TokenKind::P95
                | TokenKind::P99
        );

        if !is_agg {
            return false;
        }

        // Check if this looks like a window function (has OVER after the call)
        // We need to look ahead past the function call to see if OVER follows
        if self.looks_like_window_function() {
            return false; // Not a simple aggregate, it's a window function
        }

        true
    }

    /// Look ahead to check if this aggregate call is followed by OVER (making it a window function)
    fn looks_like_window_function(&self) -> bool {
        let mut lookahead_pos = self.pos;

        // Skip function name
        lookahead_pos += 1;

        // Check for LParen
        if let Some(token) = self.tokens.get(lookahead_pos) {
            if !matches!(token.kind, TokenKind::LParen) {
                return false;
            }
            lookahead_pos += 1;
        } else {
            return false;
        }

        // Skip to matching RParen (handle nested parens)
        let mut paren_depth = 1;
        while paren_depth > 0 {
            if let Some(token) = self.tokens.get(lookahead_pos) {
                match token.kind {
                    TokenKind::LParen => paren_depth += 1,
                    TokenKind::RParen => paren_depth -= 1,
                    TokenKind::Eof => return false,
                    _ => {}
                }
                lookahead_pos += 1;
            } else {
                return false;
            }
        }

        // Now check if OVER follows
        if let Some(token) = self.tokens.get(lookahead_pos) {
            matches!(token.kind, TokenKind::Over)
        } else {
            false
        }
    }

    /// Parse aggregate function with optional alias
    fn parse_aggregate_with_alias(&mut self) -> Result<(String, AggregateExpr), ParseError> {
        let start = self.current_span();

        let kind = match &self.current().kind {
            TokenKind::Count => AggregateKind::Count,
            TokenKind::Sum => AggregateKind::Sum,
            TokenKind::Avg => AggregateKind::Avg,
            TokenKind::Min => AggregateKind::Min,
            TokenKind::Max => AggregateKind::Max,
            TokenKind::P50 => AggregateKind::P50,
            TokenKind::P90 => AggregateKind::P90,
            TokenKind::P95 => AggregateKind::P95,
            TokenKind::P99 => AggregateKind::P99,
            _ => return Err(self.error("expected aggregate function".to_string())),
        };
        let kind_name = self.current().kind.to_string();
        self.advance();

        self.expect(&TokenKind::LParen)?;

        // Parse argument (or *)
        let arg = if self.check(&TokenKind::Star) {
            self.advance();
            None
        } else if self.check(&TokenKind::RParen) {
            None
        } else {
            // Check for DISTINCT in count(distinct ...)
            let is_distinct = if kind == AggregateKind::Count && self.check(&TokenKind::Distinct) {
                self.advance();
                true
            } else {
                false
            };

            let expr = self.parse_expression()?;

            if is_distinct {
                // Return CountDistinct instead
                self.expect(&TokenKind::RParen)?;

                // Check for AS alias
                let alias = if self.check(&TokenKind::As) {
                    self.advance();
                    self.parse_identifier()?
                } else {
                    "count_distinct".to_string()
                };

                return Ok((
                    alias,
                    AggregateExpr {
                        kind: AggregateKind::CountDistinct,
                        arg: Some(Box::new(expr)),
                        distinct: true,
                        span: Span::merge(start, self.previous_span()),
                    },
                ));
            }

            Some(Box::new(expr))
        };

        self.expect(&TokenKind::RParen)?;

        // Check for AS alias
        let alias = if self.check(&TokenKind::As) {
            self.advance();
            self.parse_identifier()?
        } else {
            // Generate default alias
            match &arg {
                Some(expr) => {
                    let field_name = match expr.as_ref() {
                        Expr::FieldRef(f) => f.parts.last().cloned().unwrap_or_default(),
                        _ => "value".to_string(),
                    };
                    format!("{}_{}", kind_name, field_name)
                }
                None => kind_name,
            }
        };

        Ok((
            alias,
            AggregateExpr {
                kind,
                arg,
                distinct: false,
                span: Span::merge(start, self.previous_span()),
            },
        ))
    }

    /// Parse source (spans, traces, csv, parquet, vortex, or named table)
    fn parse_source(&mut self) -> Result<Source, ParseError> {
        let span = self.current_span();

        if self.check(&TokenKind::Spans) {
            self.advance();
            // Optional parentheses
            if self.check(&TokenKind::LParen) {
                self.advance();
                self.expect(&TokenKind::RParen)?;
            }
            Ok(Source::spans(span))
        } else if self.check(&TokenKind::Traces) {
            self.advance();
            // Optional parentheses
            if self.check(&TokenKind::LParen) {
                self.advance();
                self.expect(&TokenKind::RParen)?;
            }
            Ok(Source::traces(span))
        } else if self.check(&TokenKind::Csv) {
            // csv('path/to/file.csv')
            self.advance();
            self.expect(&TokenKind::LParen)?;
            let path = self.parse_string_literal()?;
            self.expect(&TokenKind::RParen)?;
            Ok(Source::csv(path, span))
        } else if self.check(&TokenKind::Parquet) {
            // parquet('path/to/file.parquet')
            self.advance();
            self.expect(&TokenKind::LParen)?;
            let path = self.parse_string_literal()?;
            self.expect(&TokenKind::RParen)?;
            Ok(Source::parquet(path, span))
        } else if self.check(&TokenKind::Vortex) {
            // vortex('path/to/file.vortex')
            self.advance();
            self.expect(&TokenKind::LParen)?;
            let path = self.parse_string_literal()?;
            self.expect(&TokenKind::RParen)?;
            Ok(Source::vortex(path, span))
        } else if let TokenKind::Ident(name) = &self.current().kind.clone() {
            // Handle table names (spans, traces, or named tables)
            let lower = name.to_lowercase();
            let name_owned = name.clone();
            self.advance();

            // Check for function call syntax: tablename()
            if self.check(&TokenKind::LParen) {
                self.advance();
                self.expect(&TokenKind::RParen)?;
            }

            match lower.as_str() {
                "spans" => Ok(Source::spans(span)),
                "traces" => Ok(Source::traces(span)),
                _ => Ok(Source::table(name_owned, span)),
            }
        } else {
            Err(self.error("expected table name after FROM".to_string()))
        }
    }

    /// Parse a string literal
    fn parse_string_literal(&mut self) -> Result<String, ParseError> {
        if let TokenKind::String(s) = &self.current().kind.clone() {
            let s = s.clone();
            self.advance();
            Ok(s)
        } else {
            Err(self.error("expected string literal".to_string()))
        }
    }

    // ==================== JOIN Parsing ====================

    /// Parse a table reference with optional alias and JOINs
    /// Returns (source, alias, joins)
    fn parse_table_ref_with_joins(
        &mut self,
    ) -> Result<(Source, Option<String>, Vec<JoinClause>), ParseError> {
        // Parse the initial source
        let source = self.parse_source()?;

        // Parse optional alias (AS alias or just alias)
        let alias = self.parse_optional_alias()?;

        // Parse any JOIN clauses
        let joins = self.parse_joins()?;

        Ok((source, alias, joins))
    }

    /// Parse optional table alias
    fn parse_optional_alias(&mut self) -> Result<Option<String>, ParseError> {
        // Check for AS keyword
        if self.check(&TokenKind::As) {
            self.advance();
            let alias = self.parse_identifier()?;
            return Ok(Some(alias));
        }

        // Check for implicit alias (identifier that's not a keyword)
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            // Make sure it's not a SQL keyword that could follow FROM
            let lower = name.to_lowercase();
            if !self.is_clause_keyword(&lower) {
                let alias = name.clone();
                self.advance();
                return Ok(Some(alias));
            }
        }

        Ok(None)
    }

    /// Check if an identifier is a SQL clause keyword
    fn is_clause_keyword(&self, name: &str) -> bool {
        matches!(
            name,
            "where"
                | "group"
                | "having"
                | "order"
                | "limit"
                | "join"
                | "inner"
                | "left"
                | "right"
                | "full"
                | "cross"
                | "natural"
                | "on"
                | "using"
                | "union"
                | "intersect"
                | "except"
        )
    }

    /// Parse zero or more JOIN clauses
    fn parse_joins(&mut self) -> Result<Vec<JoinClause>, ParseError> {
        let mut joins = Vec::new();

        while self.is_join_keyword() {
            let join = self.parse_join_clause()?;
            joins.push(join);
        }

        Ok(joins)
    }

    /// Check if current token starts a JOIN clause
    fn is_join_keyword(&self) -> bool {
        self.check(&TokenKind::Join)
            || self.check(&TokenKind::Inner)
            || self.check(&TokenKind::Left)
            || self.check(&TokenKind::Right)
            || self.check(&TokenKind::Full)
            || self.check(&TokenKind::Cross)
            || self.check(&TokenKind::Natural)
    }

    /// Parse a single JOIN clause
    fn parse_join_clause(&mut self) -> Result<JoinClause, ParseError> {
        let start = self.current_span();

        // Parse join type
        let (join_type, is_natural) = self.parse_join_type()?;

        // Expect JOIN keyword if not already consumed
        if !self.check(&TokenKind::Join) {
            // For CROSS JOIN, the keyword might have been consumed as part of type parsing
            if join_type != JoinType::Cross || !self.previous_is_join() {
                self.expect(&TokenKind::Join)?;
            }
        } else {
            self.advance();
        }

        // Parse the right-side table
        let right_source = self.parse_source()?;
        let right_alias = self.parse_optional_alias()?;

        // Create TableRef for right side
        let right_span = right_source.span;
        let mut right = TableRef::simple(right_source, right_span);
        if let Some(alias) = right_alias {
            right = right.with_alias(alias);
        }

        // Parse join condition (unless CROSS JOIN or NATURAL)
        let condition = if join_type == JoinType::Cross {
            None
        } else if is_natural {
            Some(JoinCondition::Natural)
        } else {
            Some(self.parse_join_condition()?)
        };

        let end = self.previous_span();
        Ok(JoinClause::new(
            join_type,
            right,
            condition,
            Span::merge(start, end),
        ))
    }

    /// Parse the join type (INNER, LEFT, RIGHT, FULL, CROSS)
    /// Returns (JoinType, is_natural)
    fn parse_join_type(&mut self) -> Result<(JoinType, bool), ParseError> {
        let mut is_natural = false;

        // Check for NATURAL
        if self.check(&TokenKind::Natural) {
            self.advance();
            is_natural = true;
        }

        // Parse the join type
        let join_type = if self.check(&TokenKind::Inner) {
            self.advance();
            JoinType::Inner
        } else if self.check(&TokenKind::Left) {
            self.advance();
            // Optional OUTER
            if self.check(&TokenKind::Outer) {
                self.advance();
            }
            JoinType::LeftOuter
        } else if self.check(&TokenKind::Right) {
            self.advance();
            // Optional OUTER
            if self.check(&TokenKind::Outer) {
                self.advance();
            }
            JoinType::RightOuter
        } else if self.check(&TokenKind::Full) {
            self.advance();
            // Optional OUTER
            if self.check(&TokenKind::Outer) {
                self.advance();
            }
            JoinType::FullOuter
        } else if self.check(&TokenKind::Cross) {
            self.advance();
            JoinType::Cross
        } else if self.check(&TokenKind::Join) {
            // Plain JOIN is INNER JOIN
            JoinType::Inner
        } else {
            return Err(self.error("expected JOIN type".to_string()));
        };

        Ok((join_type, is_natural))
    }

    /// Check if the previous token was JOIN
    fn previous_is_join(&self) -> bool {
        if self.pos > 0 {
            matches!(self.tokens[self.pos - 1].kind, TokenKind::Join)
        } else {
            false
        }
    }

    /// Parse JOIN condition (ON or USING)
    fn parse_join_condition(&mut self) -> Result<JoinCondition, ParseError> {
        if self.check(&TokenKind::On) {
            self.advance();
            let expr = self.parse_expression()?;
            Ok(JoinCondition::On(expr))
        } else if self.check(&TokenKind::Using) {
            self.advance();
            self.expect(&TokenKind::LParen)?;
            let columns = self.parse_identifier_list()?;
            self.expect(&TokenKind::RParen)?;
            Ok(JoinCondition::Using(columns))
        } else {
            Err(self.error("expected ON or USING after JOIN".to_string()))
        }
    }

    /// Parse comma-separated list of identifiers
    fn parse_identifier_list(&mut self) -> Result<Vec<String>, ParseError> {
        let mut names = Vec::new();

        loop {
            let name = self.parse_identifier()?;
            names.push(name);

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(names)
    }

    /// Parse GROUP BY list
    fn parse_group_by_list(&mut self) -> Result<Vec<Expr>, ParseError> {
        let mut exprs = Vec::new();

        loop {
            let expr = self.parse_expression()?;
            exprs.push(expr);

            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        Ok(exprs)
    }

    /// Parse ORDER BY list
    fn parse_order_by_list(&mut self) -> Result<Vec<SortKey>, ParseError> {
        let mut keys = Vec::new();

        loop {
            let expr = self.parse_expression()?;

            let order = if self.check(&TokenKind::Asc) {
                self.advance();
                SortOrder::Ascending
            } else if self.check(&TokenKind::Desc) {
                self.advance();
                SortOrder::Descending
            } else {
                SortOrder::Ascending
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

    /// Parse LIMIT count
    fn parse_limit_count(&mut self) -> Result<u64, ParseError> {
        if let TokenKind::Int(n) = &self.current().kind {
            let n = *n;
            if n < 0 {
                return Err(self.error("LIMIT must be non-negative".to_string()));
            }
            self.advance();
            Ok(n as u64)
        } else {
            Err(self.error("expected integer after LIMIT".to_string()))
        }
    }

    /// Parse an identifier
    fn parse_identifier(&mut self) -> Result<String, ParseError> {
        if let TokenKind::Ident(name) = &self.current().kind.clone() {
            let name = name.clone();
            self.advance();
            Ok(name)
        } else {
            Err(self.error("expected identifier".to_string()))
        }
    }

    // ==================== Expression Parsing ====================
    // (Reuse similar logic to main parser)

    fn parse_expression(&mut self) -> Result<Expr, ParseError> {
        self.parse_or_expression()
    }

    fn parse_or_expression(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_and_expression()?;

        while self.check(&TokenKind::Or) {
            self.advance();
            let right = self.parse_and_expression()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::Binary(Box::new(crate::ast::BinaryExpr {
                left,
                op: BinaryOp::Or,
                right,
                span,
            }));
        }

        Ok(left)
    }

    fn parse_and_expression(&mut self) -> Result<Expr, ParseError> {
        let mut left = self.parse_not_expression()?;

        while self.check(&TokenKind::And) {
            self.advance();
            let right = self.parse_not_expression()?;
            let span = Span::merge(left.span(), right.span());
            left = Expr::Binary(Box::new(crate::ast::BinaryExpr {
                left,
                op: BinaryOp::And,
                right,
                span,
            }));
        }

        Ok(left)
    }

    fn parse_not_expression(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::Not) {
            let start = self.current_span();
            self.advance();
            let operand = self.parse_not_expression()?;
            let end = operand.span();
            Ok(Expr::Unary(Box::new(UnaryExpr {
                op: UnaryOp::Not,
                operand,
                span: Span::merge(start, end),
            })))
        } else {
            self.parse_comparison()
        }
    }

    fn parse_comparison(&mut self) -> Result<Expr, ParseError> {
        let left = self.parse_additive()?;

        if self.current().kind.is_comparison() {
            let start = left.span();
            let op = match &self.current().kind {
                TokenKind::Eq => BinaryOp::Eq,
                TokenKind::Neq => BinaryOp::Neq,
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Lte => BinaryOp::Lte,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Gte => BinaryOp::Gte,
                _ => unreachable!(),
            };
            self.advance();

            // Check for ANY/ALL quantified comparison
            if self.check(&TokenKind::Any) || self.check(&TokenKind::Some) {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let subquery = self.parse_query_inner()?;
                self.expect(&TokenKind::RParen)?;
                let span = Span::merge(start, self.previous_span());
                let query_json = serde_json::to_value(&subquery)
                    .map_err(|e| self.error(format!("failed to serialize subquery: {}", e)))?;
                return Ok(Expr::QuantifiedComparison(Box::new(
                    crate::ast::QuantifiedComparisonExpr::new(
                        left,
                        op,
                        crate::ast::Quantifier::Any,
                        query_json,
                        span,
                    ),
                )));
            } else if self.check(&TokenKind::All) {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let subquery = self.parse_query_inner()?;
                self.expect(&TokenKind::RParen)?;
                let span = Span::merge(start, self.previous_span());
                let query_json = serde_json::to_value(&subquery)
                    .map_err(|e| self.error(format!("failed to serialize subquery: {}", e)))?;
                return Ok(Expr::QuantifiedComparison(Box::new(
                    crate::ast::QuantifiedComparisonExpr::new(
                        left,
                        op,
                        crate::ast::Quantifier::All,
                        query_json,
                        span,
                    ),
                )));
            }

            let right = self.parse_additive()?;
            let span = Span::merge(left.span(), right.span());
            Ok(Expr::Binary(Box::new(crate::ast::BinaryExpr {
                left,
                op,
                right,
                span,
            })))
        } else if self.check(&TokenKind::In) {
            let start = left.span();
            self.advance();
            self.expect(&TokenKind::LParen)?;
            // Check for IN subquery: x IN (SELECT ...)
            if self.check(&TokenKind::Select) {
                let subquery = self.parse_query_inner()?;
                self.expect(&TokenKind::RParen)?;
                let span = Span::merge(start, self.previous_span());
                let query_json = serde_json::to_value(&subquery)
                    .map_err(|e| self.error(format!("failed to serialize subquery: {}", e)))?;
                Ok(Expr::InSubquery(Box::new(InSubqueryExpr::new(
                    left, query_json, false, span,
                ))))
            } else {
                // Regular IN (value list)
                let mut values = Vec::new();
                loop {
                    values.push(self.parse_expression()?);
                    if self.check(&TokenKind::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen)?;
                let span = Span::merge(start, self.previous_span());
                Ok(Expr::In(Box::new(InExpr::new(left, values, false, span))))
            }
        } else if self.check(&TokenKind::Is) {
            let start = left.span();
            self.advance();
            let negated = if self.check(&TokenKind::Not) {
                self.advance();
                true
            } else {
                false
            };
            self.expect(&TokenKind::Null)?;
            let span = Span::merge(start, self.previous_span());
            Ok(Expr::IsNull(Box::new(IsNullExpr::new(left, negated, span))))
        } else {
            Ok(left)
        }
    }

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
            left = Expr::Binary(Box::new(crate::ast::BinaryExpr {
                left,
                op,
                right,
                span,
            }));
        }

        Ok(left)
    }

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
            left = Expr::Binary(Box::new(crate::ast::BinaryExpr {
                left,
                op,
                right,
                span,
            }));
        }

        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        if self.check(&TokenKind::Minus) {
            let start = self.current_span();
            self.advance();
            let operand = self.parse_unary()?;
            let end = operand.span();
            Ok(Expr::Unary(Box::new(UnaryExpr {
                op: UnaryOp::Neg,
                operand,
                span: Span::merge(start, end),
            })))
        } else {
            self.parse_primary()
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        let token = self.current().clone();

        match &token.kind {
            TokenKind::Int(n) => {
                let n = *n;
                self.advance();
                Ok(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::Int(n),
                    span: token.span,
                }))
            }
            TokenKind::Float(f) => {
                let f = *f;
                self.advance();
                Ok(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::Float(f),
                    span: token.span,
                }))
            }
            TokenKind::String(s) => {
                let s = s.clone();
                self.advance();
                Ok(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::String(s),
                    span: token.span,
                }))
            }
            TokenKind::True => {
                self.advance();
                Ok(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::Bool(true),
                    span: token.span,
                }))
            }
            TokenKind::False => {
                self.advance();
                Ok(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::Bool(false),
                    span: token.span,
                }))
            }
            TokenKind::Null => {
                self.advance();
                Ok(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::Null,
                    span: token.span,
                }))
            }
            TokenKind::LParen => {
                let start = token.span;
                self.advance();
                // Check for scalar subquery: (SELECT ...)
                if self.check(&TokenKind::Select) {
                    let subquery = self.parse_query_inner()?;
                    self.expect(&TokenKind::RParen)?;
                    let span = Span::merge(start, self.previous_span());
                    let query_json = serde_json::to_value(&subquery)
                        .map_err(|e| self.error(format!("failed to serialize subquery: {}", e)))?;
                    Ok(Expr::ScalarSubquery(Box::new(ScalarSubqueryExpr::new(
                        query_json, span,
                    ))))
                } else {
                    let expr = self.parse_expression()?;
                    self.expect(&TokenKind::RParen)?;
                    Ok(expr)
                }
            }
            TokenKind::Exists => {
                // EXISTS (SELECT ...)
                let start = token.span;
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let subquery = self.parse_query_inner()?;
                self.expect(&TokenKind::RParen)?;
                let span = Span::merge(start, self.previous_span());
                let query_json = serde_json::to_value(&subquery)
                    .map_err(|e| self.error(format!("failed to serialize subquery: {}", e)))?;
                Ok(Expr::ExistsSubquery(Box::new(ExistsSubqueryExpr::new(
                    query_json, false, span,
                ))))
            }
            TokenKind::Ident(_)
            | TokenKind::Spans
            | TokenKind::Traces
            // Window function keywords
            | TokenKind::RowNumber
            | TokenKind::Rank
            | TokenKind::DenseRank
            | TokenKind::Ntile
            | TokenKind::Lead
            | TokenKind::Lag
            | TokenKind::FirstValue
            | TokenKind::LastValue
            | TokenKind::NthValue
            // Aggregate keywords
            | TokenKind::Count
            | TokenKind::Sum
            | TokenKind::Avg
            | TokenKind::Min
            | TokenKind::Max => {
                self.parse_ident_or_call()
            }
            _ => Err(self.error(format!("unexpected token: {}", token.kind))),
        }
    }

    /// Try to extract an identifier string from the current token.
    /// This handles both regular identifiers and keywords that can be used as table/column names.
    fn try_extract_ident(&self) -> Option<String> {
        match &self.current().kind {
            TokenKind::Ident(name) => Some(name.clone()),
            // Keywords that can also be used as table/column names
            TokenKind::Spans => Some("spans".to_string()),
            TokenKind::Traces => Some("traces".to_string()),
            // Window function keywords
            TokenKind::RowNumber => Some("row_number".to_string()),
            TokenKind::Rank => Some("rank".to_string()),
            TokenKind::DenseRank => Some("dense_rank".to_string()),
            TokenKind::Ntile => Some("ntile".to_string()),
            TokenKind::Lead => Some("lead".to_string()),
            TokenKind::Lag => Some("lag".to_string()),
            TokenKind::FirstValue => Some("first_value".to_string()),
            TokenKind::LastValue => Some("last_value".to_string()),
            TokenKind::NthValue => Some("nth_value".to_string()),
            // Aggregate keywords that can be function names
            TokenKind::Count => Some("count".to_string()),
            TokenKind::Sum => Some("sum".to_string()),
            TokenKind::Avg => Some("avg".to_string()),
            TokenKind::Min => Some("min".to_string()),
            TokenKind::Max => Some("max".to_string()),
            _ => None,
        }
    }

    fn parse_ident_or_call(&mut self) -> Result<Expr, ParseError> {
        let start = self.current_span();
        let mut parts = Vec::new();

        // First identifier (can be a keyword used as table/column name)
        if let Some(name) = self.try_extract_ident() {
            parts.push(name);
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
            if let Some(name) = self.try_extract_ident() {
                parts.push(name);
                self.advance();
            } else {
                return Err(self.error("expected identifier after '.'".to_string()));
            }
        }

        let end = self.previous_span();
        Ok(Expr::FieldRef(FieldRef::new(
            parts,
            Span::merge(start, end),
        )))
    }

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

        // Check for OVER clause (window function)
        if self.check(&TokenKind::Over) {
            return self.parse_window_function(name, args, start);
        }

        let end = self.previous_span();

        Ok(Expr::Call(crate::ast::CallExpr::new(
            name,
            args,
            Span::merge(start, end),
        )))
    }

    /// Parse a window function after OVER keyword
    fn parse_window_function(
        &mut self,
        name: String,
        args: Vec<Expr>,
        start: Span,
    ) -> Result<Expr, ParseError> {
        // Consume OVER
        self.expect(&TokenKind::Over)?;
        self.expect(&TokenKind::LParen)?;

        // Parse PARTITION BY (optional)
        let mut partition_by = Vec::new();
        if self.check(&TokenKind::Partition) {
            self.advance();
            self.expect(&TokenKind::By)?;
            loop {
                partition_by.push(self.parse_expression()?);
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        // Parse ORDER BY (optional)
        let mut order_by = Vec::new();
        if self.check(&TokenKind::Order) {
            self.advance();
            self.expect(&TokenKind::By)?;
            loop {
                let expr = self.parse_expression()?;
                let order = if self.check(&TokenKind::Desc) {
                    self.advance();
                    SortOrder::Descending
                } else if self.check(&TokenKind::Asc) {
                    self.advance();
                    SortOrder::Ascending
                } else {
                    SortOrder::Ascending
                };
                order_by.push(SortKey { expr, order });
                if self.check(&TokenKind::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        // Parse frame specification (optional)
        let frame = self.parse_window_frame()?;

        self.expect(&TokenKind::RParen)?;
        let end = self.previous_span();

        // Convert function name to WindowFunctionKind
        let function = self.parse_window_function_kind(&name, &args)?;

        let order_by_json = serde_json::to_value(&order_by).unwrap_or(serde_json::Value::Null);

        Ok(Expr::WindowFunction(Box::new(WindowFunctionExpr::new(
            function,
            args,
            partition_by,
            order_by_json,
            frame,
            Span::merge(start, end),
        ))))
    }

    /// Parse window frame specification (ROWS/RANGE/GROUPS BETWEEN ... AND ...)
    fn parse_window_frame(&mut self) -> Result<Option<WindowFrame>, ParseError> {
        // Check for frame mode (ROWS, RANGE, or GROUPS)
        let mode = if self.check(&TokenKind::Rows) {
            self.advance();
            FrameMode::Rows
        } else if self.check(&TokenKind::Range) {
            self.advance();
            FrameMode::Range
        } else if self.check(&TokenKind::Groups) {
            self.advance();
            FrameMode::Groups
        } else {
            return Ok(None);
        };

        // Check for BETWEEN or single bound
        if self.check(&TokenKind::Between) {
            self.advance();
            let frame_start = self.parse_frame_bound()?;
            self.expect(&TokenKind::And)?;
            let frame_end = self.parse_frame_bound()?;
            Ok(Some(WindowFrame::new(mode, frame_start, Some(frame_end))))
        } else {
            // Single bound (just start)
            let frame_start = self.parse_frame_bound()?;
            Ok(Some(WindowFrame::new(mode, frame_start, None)))
        }
    }

    /// Parse a frame bound (UNBOUNDED PRECEDING, n PRECEDING, CURRENT ROW, n FOLLOWING, UNBOUNDED FOLLOWING)
    fn parse_frame_bound(&mut self) -> Result<FrameBound, ParseError> {
        if self.check(&TokenKind::Unbounded) {
            self.advance();
            if self.check(&TokenKind::Preceding) {
                self.advance();
                Ok(FrameBound::UnboundedPreceding)
            } else if self.check(&TokenKind::Following) {
                self.advance();
                Ok(FrameBound::UnboundedFollowing)
            } else {
                Err(self.error("expected PRECEDING or FOLLOWING after UNBOUNDED".to_string()))
            }
        } else if self.check(&TokenKind::Current) {
            self.advance();
            // Expect ROW (we use Rows token for this)
            if let TokenKind::Ident(s) = &self.current().kind {
                if s.to_lowercase() == "row" {
                    self.advance();
                    return Ok(FrameBound::CurrentRow);
                }
            }
            // Also accept ROWS token
            if self.check(&TokenKind::Rows) {
                self.advance();
                return Ok(FrameBound::CurrentRow);
            }
            Err(self.error("expected ROW after CURRENT".to_string()))
        } else if let TokenKind::Int(n) = self.current().kind {
            let offset = n as u64;
            self.advance();
            if self.check(&TokenKind::Preceding) {
                self.advance();
                Ok(FrameBound::Preceding(offset))
            } else if self.check(&TokenKind::Following) {
                self.advance();
                Ok(FrameBound::Following(offset))
            } else {
                Err(self.error("expected PRECEDING or FOLLOWING after number".to_string()))
            }
        } else {
            Err(self.error("expected frame bound".to_string()))
        }
    }

    /// Parse window function kind from name
    fn parse_window_function_kind(
        &self,
        name: &str,
        args: &[Expr],
    ) -> Result<WindowFunctionKind, ParseError> {
        match name.to_lowercase().as_str() {
            "row_number" => Ok(WindowFunctionKind::RowNumber),
            "rank" => Ok(WindowFunctionKind::Rank),
            "dense_rank" => Ok(WindowFunctionKind::DenseRank),
            "ntile" => {
                if let Some(Expr::Literal(Literal {
                    kind: crate::ast::LiteralKind::Int(n),
                    ..
                })) = args.first()
                {
                    Ok(WindowFunctionKind::Ntile(*n as u64))
                } else {
                    Err(self.error("NTILE requires an integer argument".to_string()))
                }
            }
            "lead" => Ok(WindowFunctionKind::Lead),
            "lag" => Ok(WindowFunctionKind::Lag),
            "first_value" => Ok(WindowFunctionKind::FirstValue),
            "last_value" => Ok(WindowFunctionKind::LastValue),
            "nth_value" => {
                if args.len() >= 2 {
                    if let Expr::Literal(Literal {
                        kind: crate::ast::LiteralKind::Int(n),
                        ..
                    }) = &args[1]
                    {
                        return Ok(WindowFunctionKind::NthValue(*n as u64));
                    }
                }
                Err(self.error("NTH_VALUE requires expression and integer argument".to_string()))
            }
            // Aggregate functions used as window functions
            "count" | "sum" | "avg" | "min" | "max" | "p50" | "p90" | "p95" | "p99" => {
                if let Some(kind) = AggregateKind::from_name(name) {
                    Ok(WindowFunctionKind::Aggregate(kind))
                } else {
                    Err(self.error(format!("unknown aggregate function: {}", name)))
                }
            }
            _ => Err(self.error(format!("unknown window function: {}", name))),
        }
    }

    // ==================== Helper Methods ====================

    fn current(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("empty token stream"))
    }

    fn current_span(&self) -> Span {
        self.current().span
    }

    fn previous_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            self.current_span()
        }
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.current().kind) == std::mem::discriminant(kind)
    }

    fn advance(&mut self) {
        if !self.is_at_end() {
            self.pos += 1;
        }
    }

    fn is_at_end(&self) -> bool {
        matches!(self.current().kind, TokenKind::Eof)
    }

    fn expect(&mut self, kind: &TokenKind) -> Result<(), ParseError> {
        if self.check(kind) {
            self.advance();
            Ok(())
        } else {
            Err(self.error(format!(
                "expected '{}', found '{}'",
                kind,
                self.current().kind
            )))
        }
    }

    fn error(&self, message: String) -> ParseError {
        ParseError::new(message, self.current_span())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::SourceKind;

    #[test]
    fn test_looks_like_sql() {
        assert!(SqlParser::looks_like_sql("SELECT * FROM spans"));
        assert!(SqlParser::looks_like_sql("  SELECT span.name FROM spans"));
        assert!(SqlParser::looks_like_sql("select * from spans"));
        assert!(!SqlParser::looks_like_sql("from spans()"));
        assert!(!SqlParser::looks_like_sql("let x = span(); from traces()"));
    }

    #[test]
    fn test_parse_simple_select() {
        let query = SqlParser::parse("SELECT * FROM spans").unwrap();
        assert!(matches!(query.source.kind, SourceKind::Spans));
        assert_eq!(query.stages.len(), 1);
        assert!(matches!(query.stages[0], Stage::Select(_)));
    }

    #[test]
    fn test_parse_select_with_columns() {
        let query = SqlParser::parse("SELECT span.name, span.duration_ms FROM spans").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert_eq!(select.projections.len(), 2);
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_select_with_alias() {
        let query = SqlParser::parse("SELECT span.duration_ms as duration FROM spans").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert_eq!(select.projections[0].alias, Some("duration".to_string()));
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_select_where() {
        let query =
            SqlParser::parse("SELECT span.name FROM spans WHERE span.duration_ms > 100").unwrap();
        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::Where(_)));
        assert!(matches!(query.stages[1], Stage::Select(_)));
    }

    #[test]
    fn test_parse_select_with_aggregates() {
        let query = SqlParser::parse("SELECT COUNT(*) as cnt FROM spans").unwrap();
        // Should have Summarize and Select stages
        let has_summarize = query
            .stages
            .iter()
            .any(|s| matches!(s, Stage::Summarize(_)));
        assert!(has_summarize);
    }

    #[test]
    fn test_parse_select_group_by() {
        let query = SqlParser::parse(
            "SELECT span.service, COUNT(*) as cnt FROM spans GROUP BY span.service",
        )
        .unwrap();
        let summarize = query
            .stages
            .iter()
            .find(|s| matches!(s, Stage::Summarize(_)));
        assert!(summarize.is_some());
        if let Some(Stage::Summarize(s)) = summarize {
            assert_eq!(s.group_by.len(), 1);
            assert_eq!(s.aggregates.len(), 1);
        }
    }

    #[test]
    fn test_parse_select_having() {
        let query = SqlParser::parse(
            "SELECT span.service, COUNT(*) as cnt FROM spans GROUP BY span.service HAVING cnt > 10",
        )
        .unwrap();
        let has_having = query.stages.iter().any(|s| matches!(s, Stage::Having(_)));
        assert!(has_having);
    }

    #[test]
    fn test_parse_select_order_by() {
        let query =
            SqlParser::parse("SELECT span.name FROM spans ORDER BY span.duration_ms DESC").unwrap();
        let sort = query.stages.iter().find(|s| matches!(s, Stage::Sort(_)));
        assert!(sort.is_some());
        if let Some(Stage::Sort(s)) = sort {
            assert_eq!(s.keys.len(), 1);
            assert_eq!(s.keys[0].order, SortOrder::Descending);
        }
    }

    #[test]
    fn test_parse_select_limit() {
        let query = SqlParser::parse("SELECT span.name FROM spans LIMIT 10").unwrap();
        let limit = query.stages.iter().find(|s| matches!(s, Stage::Limit(_)));
        assert!(limit.is_some());
        if let Some(Stage::Limit(l)) = limit {
            assert_eq!(l.count, 10);
        }
    }

    #[test]
    fn test_parse_full_query() {
        let query = SqlParser::parse(
            "SELECT span.service, COUNT(*) as cnt \
             FROM spans \
             WHERE span.duration_ms > 100 \
             GROUP BY span.service \
             HAVING cnt > 5 \
             ORDER BY cnt DESC \
             LIMIT 10",
        )
        .unwrap();

        assert!(matches!(query.source.kind, SourceKind::Spans));

        let has_where = query.stages.iter().any(|s| matches!(s, Stage::Where(_)));
        let has_summarize = query
            .stages
            .iter()
            .any(|s| matches!(s, Stage::Summarize(_)));
        let has_having = query.stages.iter().any(|s| matches!(s, Stage::Having(_)));
        let has_sort = query.stages.iter().any(|s| matches!(s, Stage::Sort(_)));
        let has_limit = query.stages.iter().any(|s| matches!(s, Stage::Limit(_)));

        assert!(has_where);
        assert!(has_summarize);
        assert!(has_having);
        assert!(has_sort);
        assert!(has_limit);
    }

    #[test]
    fn test_parse_select_distinct() {
        let query = SqlParser::parse("SELECT DISTINCT span.service FROM spans").unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            assert!(select.distinct);
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_traces_source() {
        let query = SqlParser::parse("SELECT * FROM traces").unwrap();
        assert!(matches!(query.source.kind, SourceKind::Traces));
    }

    #[test]
    fn test_parse_csv_source() {
        let query = SqlParser::parse("SELECT * FROM csv('users.csv')").unwrap();
        match &query.source.kind {
            SourceKind::CsvFile { path } => assert_eq!(path, "users.csv"),
            _ => panic!("expected CsvFile source"),
        }
    }

    #[test]
    fn test_parse_vortex_source() {
        let query = SqlParser::parse("SELECT * FROM vortex('data.vortex')").unwrap();
        match &query.source.kind {
            SourceKind::VortexFile { path } => assert_eq!(path, "data.vortex"),
            _ => panic!("expected VortexFile source"),
        }
    }

    #[test]
    fn test_parse_parquet_source() {
        let query = SqlParser::parse("SELECT * FROM parquet('data.parquet')").unwrap();
        match &query.source.kind {
            SourceKind::ParquetFile { path } => assert_eq!(path, "data.parquet"),
            _ => panic!("expected ParquetFile source"),
        }
    }

    #[test]
    fn test_parse_named_table_source() {
        let query = SqlParser::parse("SELECT * FROM users").unwrap();
        match &query.source.kind {
            SourceKind::Table { name } => assert_eq!(name, "users"),
            _ => panic!("expected Table source"),
        }
    }

    #[test]
    fn test_parse_csv_with_where() {
        let query =
            SqlParser::parse("SELECT id, name FROM csv('/data/users.csv') WHERE active = true")
                .unwrap();
        match &query.source.kind {
            SourceKind::CsvFile { path } => assert_eq!(path, "/data/users.csv"),
            _ => panic!("expected CsvFile source"),
        }
        assert!(query.stages.iter().any(|s| matches!(s, Stage::Where(_))));
    }

    // ==================== JOIN Tests ====================

    #[test]
    fn test_parse_inner_join() {
        let query = SqlParser::parse(
            "SELECT s.name, u.username FROM spans s INNER JOIN csv('users.csv') u ON s.user_id = u.id"
        ).unwrap();
        assert_eq!(query.joins.len(), 1);
        assert_eq!(query.joins[0].join_type, JoinType::Inner);
        assert!(matches!(
            &query.joins[0].condition,
            Some(JoinCondition::On(_))
        ));
    }

    #[test]
    fn test_parse_left_join() {
        let query = SqlParser::parse(
            "SELECT * FROM spans LEFT JOIN csv('metadata.csv') ON spans.id = metadata.span_id",
        )
        .unwrap();
        assert_eq!(query.joins.len(), 1);
        assert_eq!(query.joins[0].join_type, JoinType::LeftOuter);
    }

    #[test]
    fn test_parse_right_outer_join() {
        let query = SqlParser::parse(
            "SELECT * FROM spans RIGHT OUTER JOIN users ON spans.user_id = users.id",
        )
        .unwrap();
        assert_eq!(query.joins.len(), 1);
        assert_eq!(query.joins[0].join_type, JoinType::RightOuter);
    }

    #[test]
    fn test_parse_full_join() {
        let query =
            SqlParser::parse("SELECT * FROM spans FULL JOIN traces ON spans.trace_id = traces.id")
                .unwrap();
        assert_eq!(query.joins.len(), 1);
        assert_eq!(query.joins[0].join_type, JoinType::FullOuter);
    }

    #[test]
    fn test_parse_cross_join() {
        let query = SqlParser::parse("SELECT * FROM spans CROSS JOIN csv('tags.csv')").unwrap();
        assert_eq!(query.joins.len(), 1);
        assert_eq!(query.joins[0].join_type, JoinType::Cross);
        assert!(query.joins[0].condition.is_none());
    }

    #[test]
    fn test_parse_join_using() {
        let query = SqlParser::parse("SELECT * FROM spans JOIN users USING (user_id)").unwrap();
        assert_eq!(query.joins.len(), 1);
        if let Some(JoinCondition::Using(cols)) = &query.joins[0].condition {
            assert_eq!(cols.len(), 1);
            assert_eq!(cols[0], "user_id");
        } else {
            panic!("expected USING condition");
        }
    }

    #[test]
    fn test_parse_join_using_multiple_columns() {
        let query =
            SqlParser::parse("SELECT * FROM spans JOIN users USING (user_id, project_id)").unwrap();
        if let Some(JoinCondition::Using(cols)) = &query.joins[0].condition {
            assert_eq!(cols.len(), 2);
            assert_eq!(cols[0], "user_id");
            assert_eq!(cols[1], "project_id");
        } else {
            panic!("expected USING condition");
        }
    }

    #[test]
    fn test_parse_multiple_joins() {
        let query = SqlParser::parse(
            "SELECT * FROM spans s \
             JOIN csv('users.csv') u ON s.user_id = u.id \
             LEFT JOIN csv('projects.csv') p ON s.project_id = p.id",
        )
        .unwrap();
        assert_eq!(query.joins.len(), 2);
        assert_eq!(query.joins[0].join_type, JoinType::Inner);
        assert_eq!(query.joins[1].join_type, JoinType::LeftOuter);
    }

    #[test]
    fn test_parse_join_with_alias() {
        let query = SqlParser::parse(
            "SELECT s.name FROM spans s JOIN csv('users.csv') u ON s.user_id = u.id",
        )
        .unwrap();
        assert_eq!(query.source_alias, Some("s".to_string()));
        assert_eq!(query.joins[0].right.alias, Some("u".to_string()));
    }

    #[test]
    fn test_parse_join_with_where() {
        let query = SqlParser::parse(
            "SELECT * FROM spans s \
             JOIN csv('users.csv') u ON s.user_id = u.id \
             WHERE s.status = 'error'",
        )
        .unwrap();
        assert_eq!(query.joins.len(), 1);
        assert!(query.stages.iter().any(|s| matches!(s, Stage::Where(_))));
    }

    // ==========================================================================
    // Subquery parsing tests
    // ==========================================================================

    #[test]
    fn test_parse_in_subquery() {
        let query = SqlParser::parse(
            "SELECT * FROM spans \
             WHERE trace_id IN (SELECT trace_id FROM spans WHERE status = 'error')",
        )
        .unwrap();
        // Should parse successfully and have a WHERE stage
        assert!(query.stages.iter().any(|s| matches!(s, Stage::Where(_))));
        // Extract the WHERE stage and check it contains an InSubquery
        if let Some(Stage::Where(WhereStage { predicate, .. })) = query.stages.first() {
            assert!(matches!(predicate, Expr::InSubquery(_)));
        } else {
            panic!("expected WHERE stage with InSubquery");
        }
    }

    #[test]
    fn test_parse_exists_subquery() {
        let query = SqlParser::parse(
            "SELECT * FROM spans \
             WHERE EXISTS (SELECT 1 FROM spans WHERE status = 'error')",
        )
        .unwrap();
        // Should parse successfully and have a WHERE stage with ExistsSubquery
        if let Some(Stage::Where(WhereStage { predicate, .. })) = query.stages.first() {
            assert!(matches!(predicate, Expr::ExistsSubquery(_)));
        } else {
            panic!("expected WHERE stage with ExistsSubquery");
        }
    }

    #[test]
    fn test_parse_scalar_subquery() {
        let query = SqlParser::parse(
            "SELECT * FROM spans \
             WHERE duration_ms > (SELECT AVG(duration_ms) FROM spans)",
        )
        .unwrap();
        // Should parse successfully and have a WHERE stage
        if let Some(Stage::Where(WhereStage { predicate, .. })) = query.stages.first() {
            // The right side of the comparison should be a scalar subquery
            if let Expr::Binary(bin) = predicate {
                assert!(matches!(bin.right, Expr::ScalarSubquery(_)));
            } else {
                panic!("expected Binary expression");
            }
        } else {
            panic!("expected WHERE stage");
        }
    }

    #[test]
    fn test_parse_nested_subquery() {
        let query = SqlParser::parse(
            "SELECT * FROM spans \
             WHERE trace_id IN (SELECT trace_id FROM spans WHERE duration_ms > \
                 (SELECT AVG(duration_ms) FROM spans))",
        )
        .unwrap();
        // Should parse the nested subquery structure
        assert!(query.stages.iter().any(|s| matches!(s, Stage::Where(_))));
    }

    #[test]
    fn test_parse_subquery_with_limit() {
        let query = SqlParser::parse(
            "SELECT * FROM spans \
             WHERE trace_id IN (SELECT trace_id FROM spans LIMIT 10)",
        )
        .unwrap();
        assert!(query.stages.iter().any(|s| matches!(s, Stage::Where(_))));
    }

    // ==========================================================================
    // CTE (WITH clause) parsing tests
    // ==========================================================================

    #[test]
    fn test_parse_simple_cte() {
        let query = SqlParser::parse(
            "WITH error_traces AS (SELECT trace_id FROM spans WHERE status = 'error') \
             SELECT * FROM spans WHERE trace_id IN (SELECT trace_id FROM error_traces)",
        )
        .unwrap();
        // Should have one CTE
        assert_eq!(query.ctes.len(), 1);
        assert_eq!(query.ctes[0].name, "error_traces");
        assert!(!query.ctes[0].recursive);
        assert!(query.ctes[0].columns.is_none());
    }

    #[test]
    fn test_parse_cte_with_columns() {
        let query = SqlParser::parse(
            "WITH slow_spans (id, duration) AS (SELECT trace_id, duration_ms FROM spans WHERE duration_ms > 1000) \
             SELECT * FROM slow_spans"
        ).unwrap();
        assert_eq!(query.ctes.len(), 1);
        assert_eq!(query.ctes[0].name, "slow_spans");
        assert_eq!(
            query.ctes[0].columns,
            Some(vec!["id".to_string(), "duration".to_string()])
        );
    }

    #[test]
    fn test_parse_multiple_ctes() {
        let query = SqlParser::parse(
            "WITH \
               error_spans AS (SELECT * FROM spans WHERE status = 'error'), \
               slow_spans AS (SELECT * FROM spans WHERE duration_ms > 1000) \
             SELECT * FROM spans WHERE trace_id IN (SELECT trace_id FROM error_spans)",
        )
        .unwrap();
        assert_eq!(query.ctes.len(), 2);
        assert_eq!(query.ctes[0].name, "error_spans");
        assert_eq!(query.ctes[1].name, "slow_spans");
    }

    #[test]
    fn test_parse_recursive_cte() {
        let query = SqlParser::parse(
            "WITH RECURSIVE nested AS (SELECT * FROM spans WHERE parent_id IS NULL) \
             SELECT * FROM nested",
        )
        .unwrap();
        assert_eq!(query.ctes.len(), 1);
        assert_eq!(query.ctes[0].name, "nested");
        assert!(query.ctes[0].recursive);
    }

    #[test]
    fn test_parse_cte_used_in_join() {
        let query = SqlParser::parse(
            "WITH user_spans AS (SELECT * FROM spans WHERE user_id IS NOT NULL) \
             SELECT s.name, u.name FROM spans s \
             JOIN csv('users.csv') u ON s.user_id = u.id \
             WHERE s.trace_id IN (SELECT trace_id FROM user_spans)",
        )
        .unwrap();
        assert_eq!(query.ctes.len(), 1);
        assert_eq!(query.joins.len(), 1);
    }

    // ==========================================================================
    // Set Operations (UNION, INTERSECT, EXCEPT) parsing tests
    // ==========================================================================

    #[test]
    fn test_parse_union() {
        let query = SqlParser::parse(
            "SELECT * FROM spans WHERE status = 'error' \
             UNION \
             SELECT * FROM spans WHERE duration_ms > 1000",
        )
        .unwrap();
        assert!(query.set_operation.is_some());
        let set_op = query.set_operation.as_ref().unwrap();
        assert_eq!(set_op.op_type, crate::ast::SetOperationType::Union);
        assert!(!set_op.all);
    }

    #[test]
    fn test_parse_union_all() {
        let query = SqlParser::parse(
            "SELECT trace_id FROM spans WHERE status = 'error' \
             UNION ALL \
             SELECT trace_id FROM spans WHERE duration_ms > 1000",
        )
        .unwrap();
        assert!(query.set_operation.is_some());
        let set_op = query.set_operation.as_ref().unwrap();
        assert_eq!(set_op.op_type, crate::ast::SetOperationType::Union);
        assert!(set_op.all);
    }

    #[test]
    fn test_parse_intersect() {
        let query = SqlParser::parse(
            "SELECT trace_id FROM spans WHERE status = 'error' \
             INTERSECT \
             SELECT trace_id FROM spans WHERE duration_ms > 1000",
        )
        .unwrap();
        assert!(query.set_operation.is_some());
        let set_op = query.set_operation.as_ref().unwrap();
        assert_eq!(set_op.op_type, crate::ast::SetOperationType::Intersect);
    }

    #[test]
    fn test_parse_except() {
        let query = SqlParser::parse(
            "SELECT trace_id FROM spans WHERE status = 'error' \
             EXCEPT \
             SELECT trace_id FROM spans WHERE duration_ms > 1000",
        )
        .unwrap();
        assert!(query.set_operation.is_some());
        let set_op = query.set_operation.as_ref().unwrap();
        assert_eq!(set_op.op_type, crate::ast::SetOperationType::Except);
    }

    #[test]
    fn test_parse_union_with_order_by() {
        let query = SqlParser::parse(
            "SELECT name, duration_ms FROM spans WHERE status = 'error' \
             UNION \
             SELECT name, duration_ms FROM spans WHERE duration_ms > 1000 \
             ORDER BY duration_ms DESC",
        )
        .unwrap();
        // The outer query should have the set operation
        assert!(query.set_operation.is_some());
        // The right query (in set_operation) should have the ORDER BY
        // Note: In standard SQL, ORDER BY applies to the combined result
    }

    #[test]
    fn test_parse_chained_unions() {
        let query = SqlParser::parse(
            "SELECT * FROM spans WHERE status = 'error' \
             UNION \
             SELECT * FROM spans WHERE status = 'warning' \
             UNION \
             SELECT * FROM spans WHERE duration_ms > 1000",
        )
        .unwrap();
        // First UNION
        assert!(query.set_operation.is_some());
        // The right side should also have a UNION (chained)
        // This tests that set operations can be chained
    }

    #[test]
    fn test_parse_union_with_cte() {
        let query = SqlParser::parse(
            "WITH errors AS (SELECT * FROM spans WHERE status = 'error') \
             SELECT * FROM errors \
             UNION \
             SELECT * FROM spans WHERE duration_ms > 1000",
        )
        .unwrap();
        assert_eq!(query.ctes.len(), 1);
        assert!(query.set_operation.is_some());
    }

    // ==================== Window Function Tests ====================

    #[test]
    fn test_parse_row_number_window_function() {
        let query = SqlParser::parse(
            "SELECT name, ROW_NUMBER() OVER (PARTITION BY service ORDER BY duration_ms DESC) as rn FROM spans"
        ).unwrap();
        // Check that we have a select stage with window function
        if let Stage::Select(select) = &query.stages[0] {
            // Find the window function in projections
            let has_window_fn = select
                .projections
                .iter()
                .any(|p| matches!(p.expr, Expr::WindowFunction(_)));
            assert!(has_window_fn, "Expected window function in projections");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_rank_window_function() {
        let query = SqlParser::parse(
            "SELECT name, RANK() OVER (ORDER BY duration_ms DESC) as rnk FROM spans",
        )
        .unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_window_fn = select
                .projections
                .iter()
                .any(|p| matches!(p.expr, Expr::WindowFunction(_)));
            assert!(has_window_fn, "Expected window function in projections");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_dense_rank_window_function() {
        let query = SqlParser::parse(
            "SELECT name, DENSE_RANK() OVER (PARTITION BY service ORDER BY duration_ms) as dr FROM spans"
        ).unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_window_fn = select.projections.iter().any(|p| {
                if let Expr::WindowFunction(wf) = &p.expr {
                    matches!(wf.function, crate::ast::WindowFunctionKind::DenseRank)
                } else {
                    false
                }
            });
            assert!(has_window_fn, "Expected DENSE_RANK window function");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_aggregate_as_window_function() {
        let query = SqlParser::parse(
            "SELECT name, SUM(duration_ms) OVER (PARTITION BY service) as total FROM spans",
        )
        .unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_window_fn = select.projections.iter().any(|p| {
                if let Expr::WindowFunction(wf) = &p.expr {
                    matches!(wf.function, crate::ast::WindowFunctionKind::Aggregate(_))
                } else {
                    false
                }
            });
            assert!(has_window_fn, "Expected aggregate window function");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_window_function_with_frame() {
        let query = SqlParser::parse(
            "SELECT name, AVG(duration_ms) OVER (ORDER BY ts ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) as avg_window FROM spans"
        ).unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_window_with_frame = select.projections.iter().any(|p| {
                if let Expr::WindowFunction(wf) = &p.expr {
                    wf.frame.is_some()
                } else {
                    false
                }
            });
            assert!(has_window_with_frame, "Expected window function with frame");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_lag_window_function() {
        let query = SqlParser::parse(
            "SELECT name, LAG(duration_ms) OVER (PARTITION BY service ORDER BY ts) as prev_duration FROM spans"
        ).unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_lag = select.projections.iter().any(|p| {
                if let Expr::WindowFunction(wf) = &p.expr {
                    matches!(wf.function, crate::ast::WindowFunctionKind::Lag)
                } else {
                    false
                }
            });
            assert!(has_lag, "Expected LAG window function");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_lead_window_function() {
        let query = SqlParser::parse(
            "SELECT name, LEAD(duration_ms) OVER (ORDER BY ts) as next_duration FROM spans",
        )
        .unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_lead = select.projections.iter().any(|p| {
                if let Expr::WindowFunction(wf) = &p.expr {
                    matches!(wf.function, crate::ast::WindowFunctionKind::Lead)
                } else {
                    false
                }
            });
            assert!(has_lead, "Expected LEAD window function");
        } else {
            panic!("expected select stage");
        }
    }

    #[test]
    fn test_parse_window_function_unbounded_frame() {
        let query = SqlParser::parse(
            "SELECT name, SUM(duration_ms) OVER (PARTITION BY service ORDER BY ts ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) as running_total FROM spans"
        ).unwrap();
        if let Stage::Select(select) = &query.stages[0] {
            let has_unbounded_frame = select.projections.iter().any(|p| {
                if let Expr::WindowFunction(wf) = &p.expr {
                    if let Some(frame) = &wf.frame {
                        matches!(frame.start, crate::ast::FrameBound::UnboundedPreceding)
                            && matches!(frame.end, Some(crate::ast::FrameBound::CurrentRow))
                    } else {
                        false
                    }
                } else {
                    false
                }
            });
            assert!(
                has_unbounded_frame,
                "Expected window with UNBOUNDED PRECEDING frame"
            );
        } else {
            panic!("expected select stage");
        }
    }
}
