//! Token types for the LMQL lexer

use serde::{Deserialize, Serialize};
use std::fmt;

/// Source location span
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// Start byte offset (inclusive)
    pub start: usize,
    /// End byte offset (exclusive)
    pub end: usize,
    /// Line number (1-indexed)
    pub line: usize,
    /// Column number (1-indexed)
    pub column: usize,
}

impl Span {
    pub fn new(start: usize, end: usize, line: usize, column: usize) -> Self {
        Self {
            start,
            end,
            line,
            column,
        }
    }

    /// Create a span covering two spans
    pub fn merge(start: Span, end: Span) -> Self {
        Self {
            start: start.start,
            end: end.end,
            line: start.line,
            column: start.column,
        }
    }
}

impl Default for Span {
    fn default() -> Self {
        Self {
            start: 0,
            end: 0,
            line: 1,
            column: 1,
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// A token produced by the lexer
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Token {
    /// The kind of token
    pub kind: TokenKind,
    /// Source location
    pub span: Span,
    /// Original text
    pub text: String,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span, text: impl Into<String>) -> Self {
        Self {
            kind,
            span,
            text: text.into(),
        }
    }

    pub fn eof(span: Span) -> Self {
        Self::new(TokenKind::Eof, span, "")
    }

    pub fn error(message: impl Into<String>, span: Span, text: impl Into<String>) -> Self {
        Self::new(TokenKind::Error(message.into()), span, text)
    }
}

/// Token kinds
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TokenKind {
    // Keywords
    From,
    Spans,
    Traces,
    Where,
    Select,
    Limit,
    Sort,
    By,
    Asc,
    Desc,
    And,
    Or,
    Not,
    In,
    Is,
    Null,
    True,
    False,
    As,
    Batch,
    Streaming,
    ToTraces,
    Match,
    Matches,
    Summarize,
    Window,
    Watermark,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Distinct,
    P50,
    P90,
    P95,
    P99,
    Between,
    Case,
    When,
    Then,
    Else,
    End,
    Having,
    Within,
    Let,
    Exists,
    Tumble,
    Hop,
    On,
    Group,
    Order,

    // Operators
    Eq,       // =
    Neq,      // != or <>
    Lt,       // <
    Lte,      // <=
    Gt,       // >
    Gte,      // >=
    Plus,     // +
    Minus,    // -
    Star,     // *
    Slash,    // /
    Percent,  // %
    Pipe,     // |
    Dot,      // .
    Comma,    // ,
    Colon,    // :
    LParen,   // (
    RParen,   // )
    LBracket, // [
    RBracket, // ]
    LBrace,   // {
    RBrace,   // }
    Arrow,    // ->
    Semicolon, // ;

    // Literals
    Ident(String),
    String(String),
    Int(i64),
    Float(f64),
    Duration(i64, DurationUnit),

    // Special
    Eof,
    Error(String),
}

impl TokenKind {
    /// Check if this is a keyword
    pub fn is_keyword(&self) -> bool {
        matches!(
            self,
            TokenKind::From
                | TokenKind::Spans
                | TokenKind::Traces
                | TokenKind::Where
                | TokenKind::Select
                | TokenKind::Limit
                | TokenKind::Sort
                | TokenKind::By
                | TokenKind::Asc
                | TokenKind::Desc
                | TokenKind::And
                | TokenKind::Or
                | TokenKind::Not
                | TokenKind::In
                | TokenKind::Is
                | TokenKind::Null
                | TokenKind::True
                | TokenKind::False
                | TokenKind::As
                | TokenKind::Batch
                | TokenKind::Streaming
                | TokenKind::ToTraces
                | TokenKind::Match
                | TokenKind::Matches
                | TokenKind::Summarize
                | TokenKind::Window
                | TokenKind::Watermark
                | TokenKind::Count
                | TokenKind::Sum
                | TokenKind::Avg
                | TokenKind::Min
                | TokenKind::Max
                | TokenKind::Distinct
                | TokenKind::P50
                | TokenKind::P90
                | TokenKind::P95
                | TokenKind::P99
                | TokenKind::Between
                | TokenKind::Case
                | TokenKind::When
                | TokenKind::Then
                | TokenKind::Else
                | TokenKind::End
                | TokenKind::Having
                | TokenKind::Within
                | TokenKind::Let
                | TokenKind::Exists
                | TokenKind::Tumble
                | TokenKind::Hop
                | TokenKind::On
                | TokenKind::Group
                | TokenKind::Order
        )
    }

    /// Check if this is a comparison operator
    pub fn is_comparison(&self) -> bool {
        matches!(
            self,
            TokenKind::Eq
                | TokenKind::Neq
                | TokenKind::Lt
                | TokenKind::Lte
                | TokenKind::Gt
                | TokenKind::Gte
        )
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenKind::From => write!(f, "from"),
            TokenKind::Spans => write!(f, "spans"),
            TokenKind::Traces => write!(f, "traces"),
            TokenKind::Where => write!(f, "where"),
            TokenKind::Select => write!(f, "select"),
            TokenKind::Limit => write!(f, "limit"),
            TokenKind::Sort => write!(f, "sort"),
            TokenKind::By => write!(f, "by"),
            TokenKind::Asc => write!(f, "asc"),
            TokenKind::Desc => write!(f, "desc"),
            TokenKind::And => write!(f, "and"),
            TokenKind::Or => write!(f, "or"),
            TokenKind::Not => write!(f, "not"),
            TokenKind::In => write!(f, "in"),
            TokenKind::Is => write!(f, "is"),
            TokenKind::Null => write!(f, "null"),
            TokenKind::True => write!(f, "true"),
            TokenKind::False => write!(f, "false"),
            TokenKind::As => write!(f, "as"),
            TokenKind::Batch => write!(f, "batch"),
            TokenKind::Streaming => write!(f, "streaming"),
            TokenKind::ToTraces => write!(f, "toTraces"),
            TokenKind::Match => write!(f, "match"),
            TokenKind::Matches => write!(f, "matches"),
            TokenKind::Summarize => write!(f, "summarize"),
            TokenKind::Window => write!(f, "window"),
            TokenKind::Watermark => write!(f, "watermark"),
            TokenKind::Count => write!(f, "count"),
            TokenKind::Sum => write!(f, "sum"),
            TokenKind::Avg => write!(f, "avg"),
            TokenKind::Min => write!(f, "min"),
            TokenKind::Max => write!(f, "max"),
            TokenKind::Distinct => write!(f, "distinct"),
            TokenKind::P50 => write!(f, "p50"),
            TokenKind::P90 => write!(f, "p90"),
            TokenKind::P95 => write!(f, "p95"),
            TokenKind::P99 => write!(f, "p99"),
            TokenKind::Between => write!(f, "between"),
            TokenKind::Case => write!(f, "case"),
            TokenKind::When => write!(f, "when"),
            TokenKind::Then => write!(f, "then"),
            TokenKind::Else => write!(f, "else"),
            TokenKind::End => write!(f, "end"),
            TokenKind::Having => write!(f, "having"),
            TokenKind::Within => write!(f, "within"),
            TokenKind::Let => write!(f, "let"),
            TokenKind::Exists => write!(f, "exists"),
            TokenKind::Tumble => write!(f, "tumble"),
            TokenKind::Hop => write!(f, "hop"),
            TokenKind::On => write!(f, "on"),
            TokenKind::Group => write!(f, "group"),
            TokenKind::Order => write!(f, "order"),
            TokenKind::Eq => write!(f, "="),
            TokenKind::Neq => write!(f, "!="),
            TokenKind::Lt => write!(f, "<"),
            TokenKind::Lte => write!(f, "<="),
            TokenKind::Gt => write!(f, ">"),
            TokenKind::Gte => write!(f, ">="),
            TokenKind::Plus => write!(f, "+"),
            TokenKind::Minus => write!(f, "-"),
            TokenKind::Star => write!(f, "*"),
            TokenKind::Slash => write!(f, "/"),
            TokenKind::Percent => write!(f, "%"),
            TokenKind::Pipe => write!(f, "|"),
            TokenKind::Dot => write!(f, "."),
            TokenKind::Comma => write!(f, ","),
            TokenKind::Colon => write!(f, ":"),
            TokenKind::LParen => write!(f, "("),
            TokenKind::RParen => write!(f, ")"),
            TokenKind::LBracket => write!(f, "["),
            TokenKind::RBracket => write!(f, "]"),
            TokenKind::LBrace => write!(f, "{{"),
            TokenKind::RBrace => write!(f, "}}"),
            TokenKind::Arrow => write!(f, "->"),
            TokenKind::Semicolon => write!(f, ";"),
            TokenKind::Ident(s) => write!(f, "{}", s),
            TokenKind::String(s) => write!(f, "\"{}\"", s),
            TokenKind::Int(n) => write!(f, "{}", n),
            TokenKind::Float(n) => write!(f, "{}", n),
            TokenKind::Duration(n, unit) => write!(f, "{}{}", n, unit),
            TokenKind::Eof => write!(f, "EOF"),
            TokenKind::Error(msg) => write!(f, "ERROR: {}", msg),
        }
    }
}

/// Duration unit for duration literals
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DurationUnit {
    Nanoseconds,
    Microseconds,
    Milliseconds,
    Seconds,
    Minutes,
    Hours,
    Days,
}

impl DurationUnit {
    /// Convert a value in this unit to nanoseconds
    pub fn to_nanos(&self, value: i64) -> i64 {
        match self {
            DurationUnit::Nanoseconds => value,
            DurationUnit::Microseconds => value * 1_000,
            DurationUnit::Milliseconds => value * 1_000_000,
            DurationUnit::Seconds => value * 1_000_000_000,
            DurationUnit::Minutes => value * 60_000_000_000,
            DurationUnit::Hours => value * 3_600_000_000_000,
            DurationUnit::Days => value * 86_400_000_000_000,
        }
    }

    /// Parse a duration unit from a string suffix
    pub fn from_suffix(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "ns" => Some(DurationUnit::Nanoseconds),
            "us" | "µs" => Some(DurationUnit::Microseconds),
            "ms" => Some(DurationUnit::Milliseconds),
            "s" => Some(DurationUnit::Seconds),
            "m" | "min" => Some(DurationUnit::Minutes),
            "h" | "hr" => Some(DurationUnit::Hours),
            "d" => Some(DurationUnit::Days),
            _ => None,
        }
    }
}

impl fmt::Display for DurationUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DurationUnit::Nanoseconds => write!(f, "ns"),
            DurationUnit::Microseconds => write!(f, "us"),
            DurationUnit::Milliseconds => write!(f, "ms"),
            DurationUnit::Seconds => write!(f, "s"),
            DurationUnit::Minutes => write!(f, "m"),
            DurationUnit::Hours => write!(f, "h"),
            DurationUnit::Days => write!(f, "d"),
        }
    }
}

/// Map a string to a keyword TokenKind, if it matches
pub fn keyword_or_ident(s: &str) -> TokenKind {
    match s.to_lowercase().as_str() {
        "from" => TokenKind::From,
        "spans" => TokenKind::Spans,
        "traces" => TokenKind::Traces,
        "where" => TokenKind::Where,
        "select" => TokenKind::Select,
        "limit" => TokenKind::Limit,
        "sort" => TokenKind::Sort,
        "by" => TokenKind::By,
        "asc" => TokenKind::Asc,
        "desc" => TokenKind::Desc,
        "and" => TokenKind::And,
        "or" => TokenKind::Or,
        "not" => TokenKind::Not,
        "in" => TokenKind::In,
        "is" => TokenKind::Is,
        "null" => TokenKind::Null,
        "true" => TokenKind::True,
        "false" => TokenKind::False,
        "as" => TokenKind::As,
        "batch" => TokenKind::Batch,
        "streaming" => TokenKind::Streaming,
        "to_traces" | "totraces" => TokenKind::ToTraces,
        "match" => TokenKind::Match,
        "matches" => TokenKind::Matches,
        "summarize" => TokenKind::Summarize,
        "window" => TokenKind::Window,
        "watermark" => TokenKind::Watermark,
        "count" => TokenKind::Count,
        "sum" => TokenKind::Sum,
        "avg" => TokenKind::Avg,
        "min" => TokenKind::Min,
        "max" => TokenKind::Max,
        "distinct" => TokenKind::Distinct,
        "p50" => TokenKind::P50,
        "p90" => TokenKind::P90,
        "p95" => TokenKind::P95,
        "p99" => TokenKind::P99,
        "between" => TokenKind::Between,
        "case" => TokenKind::Case,
        "when" => TokenKind::When,
        "then" => TokenKind::Then,
        "else" => TokenKind::Else,
        "end" => TokenKind::End,
        "having" => TokenKind::Having,
        "within" => TokenKind::Within,
        "let" => TokenKind::Let,
        "exists" => TokenKind::Exists,
        "tumble" => TokenKind::Tumble,
        "hop" => TokenKind::Hop,
        "on" => TokenKind::On,
        "group" => TokenKind::Group,
        "order" => TokenKind::Order,
        _ => TokenKind::Ident(s.to_string()),
    }
}
