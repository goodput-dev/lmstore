//! Structural pattern types for pattern matching

use serde::{Deserialize, Serialize};

use super::expr::Expr;
use crate::lexer::Span;

/// A span pattern with predicates
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpanPattern {
    /// Predicates that must match the span
    pub predicate: Option<Expr>,
    /// Optional binding name for this span (for future use)
    pub binding: Option<String>,
    /// Source span
    pub span: Span,
}

impl SpanPattern {
    /// Create a new span pattern
    pub fn new(predicate: Option<Expr>, span: Span) -> Self {
        Self {
            predicate,
            binding: None,
            span,
        }
    }

    /// Create a span pattern with a binding
    pub fn with_binding(mut self, binding: impl Into<String>) -> Self {
        self.binding = Some(binding.into());
        self
    }
}

/// Sequence operator between patterns
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SequenceOp {
    /// A -> B: A followed by B (parent-child or sequential in time)
    FollowedBy,
    /// parent_of(A, B): A is the direct parent of B
    ParentOf,
    /// child_of(A, B): A is the direct child of B
    ChildOf,
    /// ancestor_of(A, B): A is an ancestor of B
    AncestorOf,
    /// descendant_of(A, B): A is a descendant of B
    DescendantOf,
}

impl std::fmt::Display for SequenceOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SequenceOp::FollowedBy => write!(f, "->"),
            SequenceOp::ParentOf => write!(f, "parent_of"),
            SequenceOp::ChildOf => write!(f, "child_of"),
            SequenceOp::AncestorOf => write!(f, "ancestor_of"),
            SequenceOp::DescendantOf => write!(f, "descendant_of"),
        }
    }
}

/// A structural pattern for matching sequences of spans
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StructuralPattern {
    /// Match a single span
    Single(SpanPattern),

    /// Sequence: pattern -> pattern [within duration]
    Sequence {
        /// Left-hand pattern
        left: Box<StructuralPattern>,
        /// Sequence operator
        op: SequenceOp,
        /// Right-hand pattern
        right: Box<StructuralPattern>,
        /// Optional timing constraint in nanoseconds
        within: Option<i64>,
        /// Source span
        span: Span,
    },

    /// Negated pattern: not span(...)
    Not {
        /// The pattern to negate
        pattern: Box<StructuralPattern>,
        /// Source span
        span: Span,
    },
}

impl StructuralPattern {
    /// Create a single span pattern
    pub fn single(pattern: SpanPattern) -> Self {
        StructuralPattern::Single(pattern)
    }

    /// Create a sequence pattern
    pub fn sequence(
        left: StructuralPattern,
        right: StructuralPattern,
        within: Option<i64>,
        span: Span,
    ) -> Self {
        StructuralPattern::Sequence {
            left: Box::new(left),
            op: SequenceOp::FollowedBy,
            right: Box::new(right),
            within,
            span,
        }
    }

    /// Create a negated pattern
    pub fn not(pattern: StructuralPattern, span: Span) -> Self {
        StructuralPattern::Not {
            pattern: Box::new(pattern),
            span,
        }
    }

    /// Get the source span of this pattern
    pub fn span(&self) -> Span {
        match self {
            StructuralPattern::Single(p) => p.span,
            StructuralPattern::Sequence { span, .. } => *span,
            StructuralPattern::Not { span, .. } => *span,
        }
    }
}
