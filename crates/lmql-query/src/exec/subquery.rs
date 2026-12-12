//! Subquery execution support
//!
//! This module provides support for executing subqueries (scalar, EXISTS, IN).
//! Subqueries are pre-executed before the main query and their results are
//! cached for use during expression evaluation.
//!
//! Correlated subqueries (those referencing outer query columns) are handled
//! differently - they must be re-executed for each row of the outer query.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::ast::{Expr, Query};
use crate::exec::Value;

thread_local! {
    /// Thread-local cache for subquery results
    static SUBQUERY_CACHE: RefCell<SubqueryCache> = RefCell::new(SubqueryCache::new());
}

/// Cached results for subqueries
#[derive(Debug, Default)]
pub struct SubqueryCache {
    /// Scalar subquery results: query_json string -> result value
    scalar_results: HashMap<String, Value>,
    /// EXISTS subquery results: query_json string -> exists (true/false)
    exists_results: HashMap<String, bool>,
    /// IN subquery results: query_json string -> set of values (as strings for comparison)
    in_results: HashMap<String, HashSet<String>>,
}

impl SubqueryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store a scalar subquery result
    pub fn store_scalar(&mut self, query_json: &str, value: Value) {
        self.scalar_results.insert(query_json.to_string(), value);
    }

    /// Get a cached scalar subquery result
    pub fn get_scalar(&self, query_json: &str) -> Option<&Value> {
        self.scalar_results.get(query_json)
    }

    /// Store an EXISTS subquery result
    pub fn store_exists(&mut self, query_json: &str, exists: bool) {
        self.exists_results.insert(query_json.to_string(), exists);
    }

    /// Get a cached EXISTS subquery result
    pub fn get_exists(&self, query_json: &str) -> Option<bool> {
        self.exists_results.get(query_json).copied()
    }

    /// Store an IN subquery result (set of values)
    pub fn store_in(&mut self, query_json: &str, values: HashSet<String>) {
        self.in_results.insert(query_json.to_string(), values);
    }

    /// Get a cached IN subquery result
    pub fn get_in(&self, query_json: &str) -> Option<&HashSet<String>> {
        self.in_results.get(query_json)
    }

    /// Clear the cache
    pub fn clear(&mut self) {
        self.scalar_results.clear();
        self.exists_results.clear();
        self.in_results.clear();
    }
}

/// Reset the thread-local subquery cache
pub fn reset_subquery_cache() {
    SUBQUERY_CACHE.with(|cache| {
        cache.borrow_mut().clear();
    });
}

/// Store a scalar subquery result in the cache
pub fn cache_scalar_result(query_json: &str, value: Value) {
    SUBQUERY_CACHE.with(|cache| {
        cache.borrow_mut().store_scalar(query_json, value);
    });
}

/// Get a cached scalar subquery result
pub fn get_cached_scalar(query_json: &str) -> Option<Value> {
    SUBQUERY_CACHE.with(|cache| cache.borrow().get_scalar(query_json).cloned())
}

/// Store an EXISTS subquery result in the cache
pub fn cache_exists_result(query_json: &str, exists: bool) {
    SUBQUERY_CACHE.with(|cache| {
        cache.borrow_mut().store_exists(query_json, exists);
    });
}

/// Get a cached EXISTS subquery result
pub fn get_cached_exists(query_json: &str) -> Option<bool> {
    SUBQUERY_CACHE.with(|cache| cache.borrow().get_exists(query_json))
}

/// Store an IN subquery result in the cache
pub fn cache_in_result(query_json: &str, values: HashSet<String>) {
    SUBQUERY_CACHE.with(|cache| {
        cache.borrow_mut().store_in(query_json, values);
    });
}

/// Get a cached IN subquery result
pub fn get_cached_in(query_json: &str) -> Option<HashSet<String>> {
    SUBQUERY_CACHE.with(|cache| cache.borrow().get_in(query_json).cloned())
}

/// Convert a Value to a string for IN comparison
pub fn value_to_in_key(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::String(s) => s.to_string(),
        Value::Duration(d) => format!("{:?}", d),
        Value::Timestamp(t) => t.to_rfc3339(),
        Value::Span(s) => format!("{:?}", s.span_id()),
        Value::Trace(t) => format!("{:?}", t.trace_id),
    }
}

// =============================================================================
// Correlated Subquery Support
// =============================================================================

/// Information about correlation in a subquery
#[derive(Debug, Clone)]
pub struct CorrelationInfo {
    /// Column names that are referenced from the outer query
    pub outer_refs: Vec<String>,
}

impl CorrelationInfo {
    pub fn new() -> Self {
        Self {
            outer_refs: Vec::new(),
        }
    }

    /// Check if this subquery is correlated (has outer references)
    pub fn is_correlated(&self) -> bool {
        !self.outer_refs.is_empty()
    }
}

impl Default for CorrelationInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// Detect correlation in a subquery by finding field references that
/// reference columns not defined within the subquery itself.
///
/// This is a simplified detection that looks for qualified field references
/// like `outer.column` where `outer` is not a table defined in the subquery.
pub fn detect_correlation(
    subquery_json: &serde_json::Value,
    outer_columns: &HashSet<String>,
) -> CorrelationInfo {
    let mut info = CorrelationInfo::new();

    // Try to parse the subquery
    if let Ok(query) = serde_json::from_value::<Query>(subquery_json.clone()) {
        // Collect tables defined in this subquery
        let mut subquery_tables = HashSet::new();
        collect_subquery_tables(&query, &mut subquery_tables);

        // Find field references in the WHERE clause that reference outer tables
        for stage in &query.stages {
            if let crate::ast::Stage::Where(where_stage) = stage {
                find_outer_refs(
                    &where_stage.predicate,
                    &subquery_tables,
                    outer_columns,
                    &mut info.outer_refs,
                );
            }
        }
    }

    info
}

/// Collect table names/aliases defined in a subquery
fn collect_subquery_tables(query: &Query, tables: &mut HashSet<String>) {
    // Add the source table
    match &query.source.kind {
        crate::ast::SourceKind::Table { name } => {
            tables.insert(name.clone());
        }
        crate::ast::SourceKind::CsvFile { path } => {
            // Use filename as table name
            if let Some(name) = std::path::Path::new(path).file_stem() {
                tables.insert(name.to_string_lossy().to_string());
            }
        }
        crate::ast::SourceKind::ParquetFile { path }
        | crate::ast::SourceKind::VortexFile { path } => {
            // Use filename as table name
            if let Some(name) = std::path::Path::new(path).file_stem() {
                tables.insert(name.to_string_lossy().to_string());
            }
        }
        crate::ast::SourceKind::Spans => {
            // Built-in sources - add as "span" for field refs
            tables.insert("span".to_string());
        }
        crate::ast::SourceKind::Traces => {
            // Built-in sources - add as "trace" for field refs
            tables.insert("trace".to_string());
        }
        crate::ast::SourceKind::Events => {
            tables.insert("event".to_string());
        }
        crate::ast::SourceKind::Metrics => {
            tables.insert("metric".to_string());
        }
    }

    // Add joined tables from the TableRef structure
    // For queries using FROM with joins, we need to handle TableRef's joins
}

/// Recursively find field references that reference outer query columns
fn find_outer_refs(
    expr: &Expr,
    subquery_tables: &HashSet<String>,
    outer_columns: &HashSet<String>,
    refs: &mut Vec<String>,
) {
    match expr {
        Expr::FieldRef(field) => {
            if field.parts.len() >= 2 {
                let table_part = &field.parts[0];
                // If the table part is not a subquery table, it might be an outer ref
                if !subquery_tables.contains(table_part) && outer_columns.contains(table_part) {
                    let full_ref = field.parts.join(".");
                    if !refs.contains(&full_ref) {
                        refs.push(full_ref);
                    }
                }
            }
        }
        Expr::Binary(bin) => {
            find_outer_refs(&bin.left, subquery_tables, outer_columns, refs);
            find_outer_refs(&bin.right, subquery_tables, outer_columns, refs);
        }
        Expr::Unary(un) => {
            find_outer_refs(&un.operand, subquery_tables, outer_columns, refs);
        }
        Expr::Call(call) => {
            for arg in &call.args {
                find_outer_refs(arg, subquery_tables, outer_columns, refs);
            }
        }
        Expr::In(in_expr) => {
            find_outer_refs(&in_expr.expr, subquery_tables, outer_columns, refs);
            for v in &in_expr.values {
                find_outer_refs(v, subquery_tables, outer_columns, refs);
            }
        }
        Expr::Between(between) => {
            find_outer_refs(&between.expr, subquery_tables, outer_columns, refs);
            find_outer_refs(&between.low, subquery_tables, outer_columns, refs);
            find_outer_refs(&between.high, subquery_tables, outer_columns, refs);
        }
        Expr::IsNull(is_null) => {
            find_outer_refs(&is_null.expr, subquery_tables, outer_columns, refs);
        }
        Expr::Case(case) => {
            for (cond, result) in &case.branches {
                find_outer_refs(cond, subquery_tables, outer_columns, refs);
                find_outer_refs(result, subquery_tables, outer_columns, refs);
            }
            if let Some(else_branch) = &case.else_branch {
                find_outer_refs(else_branch, subquery_tables, outer_columns, refs);
            }
        }
        // Leaf expressions or subqueries (don't recurse into nested subqueries)
        Expr::Literal(_)
        | Expr::Exists(_)
        | Expr::ScalarSubquery(_)
        | Expr::ExistsSubquery(_)
        | Expr::InSubquery(_)
        | Expr::QuantifiedComparison(_)
        | Expr::WindowFunction(_) => {}
    }
}

/// Collector for subquery expressions in a query
pub struct SubqueryCollector {
    pub scalar_subqueries: Vec<serde_json::Value>,
    pub exists_subqueries: Vec<(serde_json::Value, bool)>, // (query_json, negated)
    pub in_subqueries: Vec<(serde_json::Value, bool)>,     // (query_json, negated)
    pub quantified_subqueries: Vec<serde_json::Value>, // ANY/ALL subqueries (use same cache as IN)
}

impl SubqueryCollector {
    pub fn new() -> Self {
        Self {
            scalar_subqueries: Vec::new(),
            exists_subqueries: Vec::new(),
            in_subqueries: Vec::new(),
            quantified_subqueries: Vec::new(),
        }
    }

    /// Collect all subqueries from a query
    pub fn collect_from_query(&mut self, query: &Query) {
        // Collect from WHERE stages
        for stage in &query.stages {
            if let crate::ast::Stage::Where(where_stage) = stage {
                self.collect_from_expr(&where_stage.predicate);
            }
            // Also check SELECT projections
            if let crate::ast::Stage::Select(select_stage) = stage {
                for proj in &select_stage.projections {
                    self.collect_from_expr(&proj.expr);
                }
            }
            // HAVING clauses
            if let crate::ast::Stage::Having(having_stage) = stage {
                self.collect_from_expr(&having_stage.predicate);
            }
        }
    }

    /// Recursively collect subqueries from an expression
    fn collect_from_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::ScalarSubquery(sq) => {
                self.scalar_subqueries.push(sq.query_json.clone());
            }
            Expr::ExistsSubquery(eq) => {
                self.exists_subqueries
                    .push((eq.query_json.clone(), eq.negated));
            }
            Expr::InSubquery(iq) => {
                // Also collect from the expression being checked
                self.collect_from_expr(&iq.expr);
                self.in_subqueries.push((iq.query_json.clone(), iq.negated));
            }
            // Recursively search compound expressions
            Expr::Binary(bin) => {
                self.collect_from_expr(&bin.left);
                self.collect_from_expr(&bin.right);
            }
            Expr::Unary(un) => {
                self.collect_from_expr(&un.operand);
            }
            Expr::Call(call) => {
                for arg in &call.args {
                    self.collect_from_expr(arg);
                }
            }
            Expr::Case(case) => {
                for (cond, result) in &case.branches {
                    self.collect_from_expr(cond);
                    self.collect_from_expr(result);
                }
                if let Some(else_branch) = &case.else_branch {
                    self.collect_from_expr(else_branch);
                }
            }
            Expr::Between(between) => {
                self.collect_from_expr(&between.expr);
                self.collect_from_expr(&between.low);
                self.collect_from_expr(&between.high);
            }
            Expr::In(in_expr) => {
                self.collect_from_expr(&in_expr.expr);
                for value in &in_expr.values {
                    self.collect_from_expr(value);
                }
            }
            Expr::IsNull(is_null) => {
                self.collect_from_expr(&is_null.expr);
            }
            Expr::QuantifiedComparison(qc) => {
                // Collect from the expression being compared
                self.collect_from_expr(&qc.expr);
                // Add to quantified subqueries (we'll reuse the IN cache for values)
                self.quantified_subqueries.push(qc.query_json.clone());
            }
            // Leaf expressions - no recursion needed
            Expr::Literal(_) | Expr::FieldRef(_) | Expr::Exists(_) | Expr::WindowFunction(_) => {}
        }
    }
}

impl Default for SubqueryCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cache_scalar_result() {
        reset_subquery_cache();

        let query_json = r#"{"source":"spans"}"#;
        cache_scalar_result(query_json, Value::Int(42));

        let result = get_cached_scalar(query_json);
        assert_eq!(result, Some(Value::Int(42)));
    }

    #[test]
    fn test_cache_exists_result() {
        reset_subquery_cache();

        let query_json = r#"{"source":"spans"}"#;
        cache_exists_result(query_json, true);

        let result = get_cached_exists(query_json);
        assert_eq!(result, Some(true));
    }

    #[test]
    fn test_cache_in_result() {
        reset_subquery_cache();

        let query_json = r#"{"source":"spans"}"#;
        let mut values = HashSet::new();
        values.insert("a".to_string());
        values.insert("b".to_string());

        cache_in_result(query_json, values);

        let result = get_cached_in(query_json);
        assert!(result.is_some());
        let result = result.unwrap();
        assert!(result.contains("a"));
        assert!(result.contains("b"));
        assert!(!result.contains("c"));
    }

    #[test]
    fn test_value_to_in_key() {
        assert_eq!(value_to_in_key(&Value::Int(42)), "42");
        assert_eq!(value_to_in_key(&Value::String("test".into())), "test");
        assert_eq!(value_to_in_key(&Value::Bool(true)), "true");
        assert_eq!(value_to_in_key(&Value::Null), "NULL");
    }

    #[test]
    fn test_correlation_info() {
        let info = CorrelationInfo::new();
        assert!(!info.is_correlated());

        let mut info = CorrelationInfo::new();
        info.outer_refs.push("parent.id".to_string());
        assert!(info.is_correlated());
    }
}
