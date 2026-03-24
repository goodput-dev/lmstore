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
    AggregateExpr, AggregateKind, AggregateProjection, BinaryOp, Expr, FieldRef,
    HavingStage, InExpr, IsNullExpr, LimitStage, Literal, Projection, Query, SelectStage,
    SortKey, SortOrder, SortStage, Source, Stage, SummarizeStage, UnaryExpr, UnaryOp,
    WhereStage,
};
use crate::lexer::{Lexer, Span, Token, TokenKind};
use crate::parser::ParseError;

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
        let start_span = self.current_span();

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

        // Parse source (spans or traces)
        let source = self.parse_source()?;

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
                .map(|(alias, expr)| {
                    AggregateProjection::new(expr, alias, Span::default())
                })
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
            let insert_pos = stages.iter().position(|s| {
                matches!(s, Stage::Sort(_) | Stage::Limit(_))
            }).unwrap_or(stages.len());
            stages.insert(insert_pos, Stage::Select(select));
        }

        // Expect end of input
        if !self.is_at_end() {
            return Err(self.error(format!(
                "unexpected token at end of query: {}",
                self.current().kind
            )));
        }

        let end_span = if self.pos > 0 {
            self.tokens[self.pos - 1].span
        } else {
            start_span
        };

        Ok(Query::new(source, stages, Span::merge(start_span, end_span)))
    }

    /// Parse select list, separating regular projections from aggregates
    fn parse_select_list(&mut self) -> Result<(Vec<Projection>, Vec<(String, AggregateExpr)>, bool), ParseError> {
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

    /// Check if current position is an aggregate function
    fn is_aggregate_function(&self) -> bool {
        matches!(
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
        )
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

                return Ok((alias, AggregateExpr {
                    kind: AggregateKind::CountDistinct,
                    arg: Some(Box::new(expr)),
                    distinct: true,
                    span: Span::merge(start, self.previous_span()),
                }));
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

        Ok((alias, AggregateExpr {
            kind,
            arg,
            distinct: false,
            span: Span::merge(start, self.previous_span()),
        }))
    }

    /// Parse source (spans or traces)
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
        } else if let TokenKind::Ident(name) = &self.current().kind.clone() {
            // Handle unquoted table names like "spans" or "traces"
            let lower = name.to_lowercase();
            self.advance();
            if lower == "spans" {
                Ok(Source::spans(span))
            } else if lower == "traces" {
                Ok(Source::traces(span))
            } else {
                Err(self.error(format!("unknown source '{}', expected 'spans' or 'traces'", name)))
            }
        } else {
            Err(self.error("expected 'spans' or 'traces' after FROM".to_string()))
        }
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
            Ok(Expr::In(Box::new(InExpr::new(
                left,
                values,
                false,
                span,
            ))))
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
            Ok(Expr::IsNull(Box::new(IsNullExpr::new(
                left,
                negated,
                span,
            ))))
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

        while self.check(&TokenKind::Star) || self.check(&TokenKind::Slash) || self.check(&TokenKind::Percent) {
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
                self.advance();
                let expr = self.parse_expression()?;
                self.expect(&TokenKind::RParen)?;
                Ok(expr)
            }
            TokenKind::Ident(_) => self.parse_ident_or_call(),
            _ => Err(self.error(format!("unexpected token: {}", token.kind))),
        }
    }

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
            if let TokenKind::Ident(name) = &self.current().kind.clone() {
                parts.push(name.clone());
                self.advance();
            } else {
                return Err(self.error("expected identifier after '.'".to_string()));
            }
        }

        let end = self.previous_span();
        Ok(Expr::FieldRef(FieldRef::new(parts, Span::merge(start, end))))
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
        let end = self.previous_span();

        Ok(Expr::Call(crate::ast::CallExpr::new(
            name,
            args,
            Span::merge(start, end),
        )))
    }

    // ==================== Helper Methods ====================

    fn current(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or_else(|| {
            self.tokens.last().expect("empty token stream")
        })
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
            Err(self.error(format!("expected '{}', found '{}'", kind, self.current().kind)))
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
        let query = SqlParser::parse(
            "SELECT span.name FROM spans WHERE span.duration_ms > 100"
        ).unwrap();
        assert_eq!(query.stages.len(), 2);
        assert!(matches!(query.stages[0], Stage::Where(_)));
        assert!(matches!(query.stages[1], Stage::Select(_)));
    }

    #[test]
    fn test_parse_select_with_aggregates() {
        let query = SqlParser::parse(
            "SELECT COUNT(*) as cnt FROM spans"
        ).unwrap();
        // Should have Summarize and Select stages
        let has_summarize = query.stages.iter().any(|s| matches!(s, Stage::Summarize(_)));
        assert!(has_summarize);
    }

    #[test]
    fn test_parse_select_group_by() {
        let query = SqlParser::parse(
            "SELECT span.service, COUNT(*) as cnt FROM spans GROUP BY span.service"
        ).unwrap();
        let summarize = query.stages.iter().find(|s| matches!(s, Stage::Summarize(_)));
        assert!(summarize.is_some());
        if let Some(Stage::Summarize(s)) = summarize {
            assert_eq!(s.group_by.len(), 1);
            assert_eq!(s.aggregates.len(), 1);
        }
    }

    #[test]
    fn test_parse_select_having() {
        let query = SqlParser::parse(
            "SELECT span.service, COUNT(*) as cnt FROM spans GROUP BY span.service HAVING cnt > 10"
        ).unwrap();
        let has_having = query.stages.iter().any(|s| matches!(s, Stage::Having(_)));
        assert!(has_having);
    }

    #[test]
    fn test_parse_select_order_by() {
        let query = SqlParser::parse(
            "SELECT span.name FROM spans ORDER BY span.duration_ms DESC"
        ).unwrap();
        let sort = query.stages.iter().find(|s| matches!(s, Stage::Sort(_)));
        assert!(sort.is_some());
        if let Some(Stage::Sort(s)) = sort {
            assert_eq!(s.keys.len(), 1);
            assert_eq!(s.keys[0].order, SortOrder::Descending);
        }
    }

    #[test]
    fn test_parse_select_limit() {
        let query = SqlParser::parse(
            "SELECT span.name FROM spans LIMIT 10"
        ).unwrap();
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
             LIMIT 10"
        ).unwrap();

        assert!(matches!(query.source.kind, SourceKind::Spans));

        let has_where = query.stages.iter().any(|s| matches!(s, Stage::Where(_)));
        let has_summarize = query.stages.iter().any(|s| matches!(s, Stage::Summarize(_)));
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
}
