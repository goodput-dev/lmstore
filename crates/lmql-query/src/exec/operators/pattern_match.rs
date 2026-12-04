//! Pattern match operator for structural pattern matching

use async_trait::async_trait;
use lmql_core::{Result, Span as DataSpan};
use std::borrow::Cow;
use std::collections::HashMap;

use crate::ast::{SequenceOp, SpanPattern, StructuralPattern};
use crate::exec::eval::Evaluator;
use crate::exec::operators::Operator;
use crate::exec::{Row, Trace, Value};

/// Operator that matches structural patterns within traces
pub struct PatternMatchOperator {
    input: Box<dyn Operator>,
    pattern: StructuralPattern,
}

impl PatternMatchOperator {
    pub fn new(input: Box<dyn Operator>, pattern: StructuralPattern) -> Self {
        Self { input, pattern }
    }

    /// Match a structural pattern against a trace, returning all matches
    fn match_pattern(&self, trace: &Trace, pattern: &StructuralPattern) -> Vec<PatternMatchResult> {
        match pattern {
            StructuralPattern::Single(span_pattern) => {
                self.match_single_pattern(trace, span_pattern)
            }
            StructuralPattern::Sequence {
                left,
                op,
                right,
                within,
                ..
            } => self.match_sequence_pattern(trace, left, *op, right, *within),
            StructuralPattern::Not { pattern, .. } => {
                // For NOT, we return a match if the inner pattern does NOT match
                let inner_matches = self.match_pattern(trace, pattern);
                if inner_matches.is_empty() {
                    // Pattern didn't match, so NOT succeeds
                    vec![PatternMatchResult::empty()]
                } else {
                    vec![]
                }
            }
        }
    }

    /// Match a single span pattern
    fn match_single_pattern(
        &self,
        trace: &Trace,
        pattern: &SpanPattern,
    ) -> Vec<PatternMatchResult> {
        trace
            .spans
            .iter()
            .filter(|span| {
                pattern
                    .predicate
                    .as_ref()
                    .map(|pred| Evaluator::evaluate_bool(pred, span))
                    .unwrap_or(true)
            })
            .map(|span| PatternMatchResult::single(span.clone(), pattern.binding.as_deref()))
            .collect()
    }

    /// Match a sequence pattern: left op right [within duration]
    fn match_sequence_pattern(
        &self,
        trace: &Trace,
        left: &StructuralPattern,
        op: SequenceOp,
        right: &StructuralPattern,
        within: Option<i64>,
    ) -> Vec<PatternMatchResult> {
        let left_matches = self.match_pattern(trace, left);
        let right_matches = self.match_pattern(trace, right);

        let mut results = Vec::new();

        for l in &left_matches {
            for r in &right_matches {
                if let (Some(l_span), Some(r_span)) = (l.last_span(), r.first_span()) {
                    // Skip self-matches (same span cannot match with itself)
                    if l_span.span_id() == r_span.span_id() {
                        continue;
                    }

                    let matches = match op {
                        SequenceOp::FollowedBy => {
                            // Check timing: right starts after left starts
                            if r_span.start_time >= l_span.start_time {
                                // Check WITHIN constraint: time between end of left and start of right
                                let time_diff = (r_span.start_time - l_span.end_time)
                                    .num_nanoseconds()
                                    .unwrap_or(i64::MAX);

                                // If time_diff is negative, spans overlap which is fine
                                let effective_diff = time_diff.max(0);

                                within.map(|w| effective_diff <= w).unwrap_or(true)
                            } else {
                                false
                            }
                        }
                        SequenceOp::ParentOf => {
                            // l_span is the parent of r_span
                            trace.is_parent_of(l_span, r_span)
                        }
                        SequenceOp::ChildOf => {
                            // l_span is the child of r_span
                            trace.is_child_of(l_span, r_span)
                        }
                        SequenceOp::AncestorOf => {
                            // l_span is an ancestor of r_span
                            trace.is_ancestor_of(l_span, r_span)
                        }
                        SequenceOp::DescendantOf => {
                            // l_span is a descendant of r_span
                            trace.is_descendant_of(l_span, r_span)
                        }
                    };

                    if matches {
                        results.push(PatternMatchResult::sequence(l.clone(), r.clone()));
                    }
                }
            }
        }

        results
    }

    fn extract_trace(row: &Row) -> Option<Trace> {
        if let Some(Value::Trace(trace)) = row.get("_trace") {
            Some((**trace).clone())
        } else {
            None
        }
    }
}

/// Result of a pattern match (internal)
#[derive(Clone)]
struct PatternMatchResult {
    /// Matched spans in order
    spans: Vec<DataSpan>,
    /// Binding name -> span index mapping
    bindings: HashMap<String, usize>,
}

impl PatternMatchResult {
    fn empty() -> Self {
        Self {
            spans: Vec::new(),
            bindings: HashMap::new(),
        }
    }

    fn single(span: DataSpan, binding: Option<&str>) -> Self {
        let mut bindings = HashMap::new();
        if let Some(name) = binding {
            bindings.insert(name.to_string(), 0);
        }
        Self {
            spans: vec![span],
            bindings,
        }
    }

    fn sequence(left: Self, right: Self) -> Self {
        let left_len = left.spans.len();
        let mut spans = left.spans;
        spans.extend(right.spans);

        let mut bindings = left.bindings;
        // Adjust right binding indices by left span count
        for (name, idx) in right.bindings {
            bindings.insert(name, idx + left_len);
        }

        Self { spans, bindings }
    }

    fn first_span(&self) -> Option<&DataSpan> {
        self.spans.first()
    }

    fn last_span(&self) -> Option<&DataSpan> {
        self.spans.last()
    }
}

#[async_trait]
impl Operator for PatternMatchOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        loop {
            match self.input.next_batch().await? {
                None => return Ok(None),
                Some(batch) => {
                    let mut output_rows = Vec::new();

                    for row in batch {
                        if let Some(trace) = Self::extract_trace(&row) {
                            let matches = self.match_pattern(&trace, &self.pattern);

                            // For each match, create a row with bindings
                            for match_result in matches {
                                let mut new_row = row.clone();

                                // Add each binding to the row with special _binding: prefix
                                for (binding_name, &span_idx) in &match_result.bindings {
                                    if let Some(span) = match_result.spans.get(span_idx) {
                                        new_row.insert(
                                            Cow::Owned(format!("_binding:{}", binding_name)),
                                            Value::Span(Box::new(span.clone())),
                                        );
                                    }
                                }

                                output_rows.push(new_row);
                            }
                        }
                    }

                    if !output_rows.is_empty() {
                        return Ok(Some(output_rows));
                    }
                    // If no matches found, get next batch
                }
            }
        }
    }

    fn segments_scanned(&self) -> usize {
        self.input.segments_scanned()
    }

    fn children(&self) -> Vec<&dyn Operator> {
        vec![self.input.as_ref()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::SpanPattern;
    use crate::lexer::Span as LexerSpan;
    use chrono::Utc;
    use lmql_core::TraceId;

    fn make_span(name: &str, start_ms: i64, end_ms: i64) -> DataSpan {
        let now = Utc::now();
        let mut span = DataSpan::new(name, "test_project");
        span.start_time = now + chrono::Duration::milliseconds(start_ms);
        span.end_time = now + chrono::Duration::milliseconds(end_ms);
        span
    }

    fn make_trace(spans: Vec<DataSpan>) -> Trace {
        let trace_id = spans
            .first()
            .map(|s| s.trace_id())
            .unwrap_or_else(TraceId::new);
        Trace::new(trace_id, spans)
    }

    #[test]
    fn test_single_pattern_match() {
        let spans = vec![
            make_span("api.call", 0, 100),
            make_span("db.query", 50, 150),
        ];
        let trace = make_trace(spans);

        // Pattern: span() - matches any span
        let pattern = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));

        let op = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern,
        };

        let matches = op.match_pattern(&trace, &op.pattern);
        assert_eq!(matches.len(), 2); // Both spans match
    }

    #[test]
    fn test_sequence_pattern_match() {
        let spans = vec![
            make_span("api.call", 0, 100),
            make_span("db.query", 50, 150),
        ];
        let trace = make_trace(spans);

        // Pattern: span() -> span() (any span followed by any span)
        let left = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let right = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let pattern = StructuralPattern::sequence(left, right, None, LexerSpan::default());

        let op = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern,
        };

        let matches = op.match_pattern(&trace, &op.pattern);
        // api.call -> api.call (no - same span), api.call -> db.query (yes),
        // db.query -> db.query (no - same span), db.query -> api.call (no - wrong order)
        // Actually with any->any we get: api->db (yes because db starts after api starts)
        assert!(!matches.is_empty());
    }

    #[test]
    fn test_within_constraint() {
        let spans = vec![
            make_span("api.call", 0, 100),
            make_span("db.query", 500, 600), // 400ms after api.call ends
        ];
        let trace = make_trace(spans);

        // Pattern with 100ms constraint - should NOT match (400ms gap)
        let left = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let right = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let pattern_tight = StructuralPattern::sequence(
            left.clone(),
            right.clone(),
            Some(100_000_000), // 100ms in nanos
            LexerSpan::default(),
        );

        let op_tight = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern: pattern_tight,
        };

        let matches = op_tight.match_pattern(&trace, &op_tight.pattern);
        assert!(matches.is_empty()); // 400ms gap exceeds 100ms constraint

        // Pattern with 500ms constraint - should match
        let pattern_loose = StructuralPattern::sequence(
            left,
            right,
            Some(500_000_000), // 500ms in nanos
            LexerSpan::default(),
        );

        let op_loose = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern: pattern_loose,
        };

        let matches = op_loose.match_pattern(&trace, &op_loose.pattern);
        assert!(!matches.is_empty());
    }

    // Dummy operator for tests
    struct EmptyOperator;

    #[async_trait]
    impl Operator for EmptyOperator {
        async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
            Ok(None)
        }
    }

    fn make_span_with_parent(
        name: &str,
        start_ms: i64,
        end_ms: i64,
        parent_id: Option<lmql_core::SpanId>,
    ) -> DataSpan {
        let now = Utc::now();
        let mut span = DataSpan::new(name, "test_project");
        span.start_time = now + chrono::Duration::milliseconds(start_ms);
        span.end_time = now + chrono::Duration::milliseconds(end_ms);
        span.parent_span_id = parent_id;
        span
    }

    #[test]
    fn test_parent_of_pattern() {
        use crate::ast::SequenceOp;

        // Create parent span
        let parent = make_span("parent", 0, 100);
        let parent_span_id = parent.context.span_id.clone();

        // Create child span with parent reference
        let child = make_span_with_parent("child", 10, 90, Some(parent_span_id));

        let trace = make_trace(vec![parent, child]);

        // Pattern: parent_of(span(), span())
        let left = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let right = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let pattern = StructuralPattern::Sequence {
            left: Box::new(left),
            op: SequenceOp::ParentOf,
            right: Box::new(right),
            within: None,
            span: LexerSpan::default(),
        };

        let op = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern,
        };

        let matches = op.match_pattern(&trace, &op.pattern);
        // parent is parent_of child -> 1 match
        assert_eq!(matches.len(), 1);
    }

    #[test]
    fn test_child_of_pattern() {
        use crate::ast::SequenceOp;

        let parent = make_span("parent", 0, 100);
        let parent_span_id = parent.context.span_id.clone();
        let child = make_span_with_parent("child", 10, 90, Some(parent_span_id));

        let trace = make_trace(vec![parent, child]);

        // Pattern: child_of(span(), span())
        let left = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let right = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let pattern = StructuralPattern::Sequence {
            left: Box::new(left),
            op: SequenceOp::ChildOf,
            right: Box::new(right),
            within: None,
            span: LexerSpan::default(),
        };

        let op = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern,
        };

        let matches = op.match_pattern(&trace, &op.pattern);
        // child is child_of parent -> 1 match
        assert_eq!(matches.len(), 1);
    }

    #[test]
    fn test_ancestor_of_pattern() {
        use crate::ast::SequenceOp;

        // Create grandparent -> parent -> child hierarchy
        let grandparent = make_span("grandparent", 0, 100);
        let grandparent_id = grandparent.context.span_id.clone();

        let parent = make_span_with_parent("parent", 10, 90, Some(grandparent_id.clone()));
        let parent_id = parent.context.span_id.clone();

        let child = make_span_with_parent("child", 20, 80, Some(parent_id));

        let trace = make_trace(vec![grandparent, parent, child]);

        // Pattern: ancestor_of(span(), span())
        let left = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let right = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let pattern = StructuralPattern::Sequence {
            left: Box::new(left),
            op: SequenceOp::AncestorOf,
            right: Box::new(right),
            within: None,
            span: LexerSpan::default(),
        };

        let op = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern,
        };

        let matches = op.match_pattern(&trace, &op.pattern);
        // grandparent is ancestor_of parent (1), grandparent is ancestor_of child (1), parent is ancestor_of child (1)
        // Total = 3 ancestor relationships
        assert_eq!(matches.len(), 3);
    }

    #[test]
    fn test_descendant_of_pattern() {
        use crate::ast::SequenceOp;

        let grandparent = make_span("grandparent", 0, 100);
        let grandparent_id = grandparent.context.span_id.clone();

        let parent = make_span_with_parent("parent", 10, 90, Some(grandparent_id.clone()));
        let parent_id = parent.context.span_id.clone();

        let child = make_span_with_parent("child", 20, 80, Some(parent_id));

        let trace = make_trace(vec![grandparent, parent, child]);

        // Pattern: descendant_of(span(), span())
        let left = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let right = StructuralPattern::Single(SpanPattern::new(None, LexerSpan::default()));
        let pattern = StructuralPattern::Sequence {
            left: Box::new(left),
            op: SequenceOp::DescendantOf,
            right: Box::new(right),
            within: None,
            span: LexerSpan::default(),
        };

        let op = PatternMatchOperator {
            input: Box::new(EmptyOperator),
            pattern,
        };

        let matches = op.match_pattern(&trace, &op.pattern);
        // child is descendant_of parent (1), child is descendant_of grandparent (1), parent is descendant_of grandparent (1)
        // Total = 3 descendant relationships
        assert_eq!(matches.len(), 3);
    }
}
