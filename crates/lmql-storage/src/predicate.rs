//! String, span-kind and attribute predicates pushed into segment scans.
//!
//! Each predicate has three readings that must agree:
//! - [`StringMatch::is_match`] / [`AttrMatch::matches`]: the reference
//!   semantics on a decoded span (the query engine's own rules);
//! - a Vortex filter expression, which keeps every matching row (and, for a
//!   regex that has no exact `LIKE` form, possibly more: the query engine
//!   re-applies its `WHERE` clause to scanned rows);
//! - segment pruning from manifest statistics, which only rules out
//!   segments where no row can match.

use crate::columnar::{self, attr_kind, col, DEDICATED_ATTRIBUTES};
use lmql_core::{AttributeValue, Span};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use vortex::expr::{
    and, col as vcol, eq, get_item, gt_eq, like, list_contains, list_transform, lit, lt_eq, or,
    var, Expression, Lambda,
};

/// Tolerance of the query engine's float equality (`|a - b| < EPSILON`).
const FLOAT_EQ_TOLERANCE: f64 = f64::EPSILON;
/// Integers above this magnitude are not exactly representable as `f64`.
const MAX_EXACT_INT: f64 = 9_007_199_254_740_992.0;

/// A string-valued span field with a dedicated column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StringField {
    Name,
    Project,
    /// `service.name` (resource attribute).
    Service,
    /// `gen_ai.request.model` (string values).
    RequestModel,
    /// `gen_ai.response.model` (string values).
    ResponseModel,
}

impl StringField {
    fn column(self) -> &'static str {
        match self {
            StringField::Name => col::NAME,
            StringField::Project => col::PROJECT,
            StringField::Service => col::SERVICE_NAME,
            StringField::RequestModel => col::GEN_AI_REQUEST_MODEL,
            StringField::ResponseModel => col::GEN_AI_RESPONSE_MODEL,
        }
    }

    /// The field's value on a span (`None` when absent or not a string).
    pub fn value(self, span: &Span) -> Option<&str> {
        let attr = |key: &str| match span.attributes.get(key) {
            Some(AttributeValue::String(s)) => Some(s.as_str()),
            _ => None,
        };
        match self {
            StringField::Name => Some(span.name.as_str()),
            StringField::Project => Some(span.project.as_str()),
            StringField::Service => {
                match span.resource.attributes.get(columnar::SERVICE_NAME_KEY) {
                    Some(AttributeValue::String(s)) => Some(s.as_str()),
                    _ => None,
                }
            }
            StringField::RequestModel => attr("gen_ai.request.model"),
            StringField::ResponseModel => attr("gen_ai.response.model"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            StringField::Name => "name",
            StringField::Project => "project",
            StringField::Service => "service",
            StringField::RequestModel => "request_model",
            StringField::ResponseModel => "response_model",
        }
    }
}

/// A string predicate: substring, prefix, suffix or regular expression.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "pattern", rename_all = "snake_case")]
pub enum StringPattern {
    Contains(String),
    StartsWith(String),
    EndsWith(String),
    /// Unanchored regular expression (Rust `regex` syntax); an invalid
    /// pattern matches nothing, as in the query engine.
    Regex(String),
}

fn regex_cache() -> &'static Mutex<HashMap<String, Option<Arc<regex::Regex>>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<regex::Regex>>>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn compiled(pattern: &str) -> Option<Arc<regex::Regex>> {
    let mut cache = regex_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 256 {
        cache.clear();
    }
    cache
        .entry(pattern.to_string())
        .or_insert_with(|| regex::Regex::new(pattern).ok().map(Arc::new))
        .clone()
}

/// Escape `%`, `_` and `\` for a `LIKE` pattern.
fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A `LIKE` pattern for a regex: `(pattern, exact)`. `exact` is false when
/// the pattern only keeps a superset of the regex's matches.
///
/// Handles literals, escaped punctuation, `.`, `.*`, `.+`, and `^` / `$`
/// anchors. The first construct it cannot translate ends the pattern with
/// `%` (a superset); alternation, flags and anything before the first
/// literal give no pattern.
pub fn regex_to_like(re: &str) -> Option<(String, bool)> {
    if re.contains('|') || re.starts_with("(?") {
        return None;
    }
    let mut chars = re.chars().peekable();
    let anchored_start = chars.peek() == Some(&'^');
    if anchored_start {
        chars.next();
    }
    let mut out = String::new();
    if !anchored_start {
        out.push('%');
    }
    // Tokens: literal (escaped string) or a wildcard.
    let mut exact = true;
    let mut anchored_end = false;
    let mut last_literal_len: Option<usize> = None;
    while let Some(c) = chars.next() {
        match c {
            '$' if chars.peek().is_none() => anchored_end = true,
            '.' => match chars.peek() {
                Some('*') => {
                    chars.next();
                    out.push('%');
                    last_literal_len = None;
                }
                Some('+') => {
                    chars.next();
                    out.push_str("_%");
                    last_literal_len = None;
                }
                Some('?') | Some('{') => {
                    exact = false;
                    break;
                }
                _ => {
                    // `.` excludes newlines; `_` does not (superset).
                    out.push('_');
                    exact = false;
                    last_literal_len = None;
                }
            },
            '\\' => match chars.next() {
                Some(e) if e.is_ascii_punctuation() => {
                    let lit = like_escape(&e.to_string());
                    last_literal_len = Some(lit.len());
                    out.push_str(&lit);
                }
                _ => {
                    exact = false;
                    break;
                }
            },
            '*' | '+' | '?' | '{' => {
                // Quantifier on the previous literal: drop it and stop.
                if let Some(len) = last_literal_len {
                    out.truncate(out.len() - len);
                }
                exact = false;
                break;
            }
            '(' | ')' | '[' | ']' | '^' | '$' | '}' => {
                exact = false;
                break;
            }
            c => {
                let lit = like_escape(&c.to_string());
                last_literal_len = Some(lit.len());
                out.push_str(&lit);
            }
        }
    }
    // Unanchored ends are exactly a `%`; an untranslated rest is a superset.
    if !exact || !anchored_end {
        out.push('%');
    }
    // A pattern that is all wildcards constrains nothing.
    if out.chars().all(|c| c == '%') {
        return None;
    }
    Some((out, exact))
}

impl StringPattern {
    /// Reference semantics (the query engine's `contains`, `starts_with`,
    /// `ends_with`, `matches`/`regex_match`).
    pub fn is_match(&self, s: &str) -> bool {
        match self {
            StringPattern::Contains(p) => s.contains(p.as_str()),
            StringPattern::StartsWith(p) => s.starts_with(p.as_str()),
            StringPattern::EndsWith(p) => s.ends_with(p.as_str()),
            StringPattern::Regex(p) => compiled(p).is_some_and(|re| re.is_match(s)),
        }
    }

    /// The `LIKE` pattern for this predicate and whether it is exact.
    pub fn like_pattern(&self) -> Option<(String, bool)> {
        match self {
            StringPattern::Contains(p) => Some((format!("%{}%", like_escape(p)), true)),
            StringPattern::StartsWith(p) => Some((format!("{}%", like_escape(p)), true)),
            StringPattern::EndsWith(p) => Some((format!("%{}", like_escape(p)), true)),
            // An invalid regex has no pattern (`to_vortex_expr` and
            // `never_matches` turn it into `false`).
            StringPattern::Regex(p) => compiled(p).and_then(|_| regex_to_like(p)),
        }
    }

    /// Whether the pattern can never match (an invalid regex).
    pub fn never_matches(&self) -> bool {
        matches!(self, StringPattern::Regex(p) if compiled(p).is_none())
    }

    /// Vortex predicate on a string expression (`None`: not expressible,
    /// keep every row).
    pub fn to_vortex_expr(&self, value: Expression) -> Option<Expression> {
        if self.never_matches() {
            return Some(lit(false));
        }
        self.like_pattern()
            .map(|(pattern, _)| like(value, lit(pattern.as_str())))
    }

    pub fn describe(&self) -> String {
        match self {
            StringPattern::Contains(p) => format!("contains '{}'", p),
            StringPattern::StartsWith(p) => format!("starts_with '{}'", p),
            StringPattern::EndsWith(p) => format!("ends_with '{}'", p),
            StringPattern::Regex(p) => format!("matches '{}'", p),
        }
    }
}

/// A string predicate on a span column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StringMatch {
    pub field: StringField,
    #[serde(flatten)]
    pub pattern: StringPattern,
}

impl StringMatch {
    pub fn new(field: StringField, pattern: StringPattern) -> Self {
        Self { field, pattern }
    }

    pub fn matches(&self, span: &Span) -> bool {
        self.field
            .value(span)
            .is_some_and(|v| self.pattern.is_match(v))
    }

    /// Whether any of a segment's distinct values (all of them) can match.
    pub fn may_match_values(&self, values: &[String]) -> bool {
        values.iter().any(|v| self.pattern.is_match(v))
    }

    pub fn to_vortex_expr(&self) -> Option<Expression> {
        self.pattern.to_vortex_expr(vcol(self.field.column()))
    }

    pub fn describe(&self) -> String {
        format!("{} {}", self.field.as_str(), self.pattern.describe())
    }
}

/// The value side of an attribute predicate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "value", rename_all = "snake_case")]
pub enum AttrPredicate {
    /// `= 'string'`
    EqStr(String),
    /// `= integer` (also matches float attributes within the query engine's
    /// float tolerance)
    EqInt(i64),
    /// `= float` (int or float attributes, within the tolerance)
    EqFloat(f64),
    /// `= true|false`
    EqBool(bool),
    /// String attribute matching a pattern.
    Pattern(StringPattern),
}

/// A predicate on one span attribute (`span.attributes.<key>`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttrMatch {
    pub key: String,
    pub predicate: AttrPredicate,
}

fn float_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < FLOAT_EQ_TOLERANCE
}

impl AttrMatch {
    pub fn new(key: impl Into<String>, predicate: AttrPredicate) -> Self {
        Self {
            key: key.into(),
            predicate,
        }
    }

    /// Reference semantics (the query engine's `=` and string functions on
    /// `span.attributes.<key>`).
    pub fn matches(&self, span: &Span) -> bool {
        let Some(value) = span.attributes.get(&self.key) else {
            return false;
        };
        match (&self.predicate, value) {
            (AttrPredicate::EqStr(s), AttributeValue::String(v)) => s == v,
            (AttrPredicate::EqInt(i), AttributeValue::Int(v)) => i == v,
            (AttrPredicate::EqInt(i), AttributeValue::Float(v)) => float_eq(*i as f64, *v),
            (AttrPredicate::EqFloat(f), AttributeValue::Int(v)) => float_eq(*v as f64, *f),
            (AttrPredicate::EqFloat(f), AttributeValue::Float(v)) => float_eq(*v, *f),
            (AttrPredicate::EqBool(b), AttributeValue::Bool(v)) => b == v,
            (AttrPredicate::Pattern(p), AttributeValue::String(v)) => p.is_match(v),
            _ => false,
        }
    }

    /// Floats `x` with `float_eq(x, v)` all lie in this range.
    fn float_window(v: f64) -> (f64, f64) {
        let pad = 2.0 * FLOAT_EQ_TOLERANCE;
        (v - pad, v + pad)
    }

    /// Integers `i` with `float_eq(i as f64, v)`: at most one.
    fn int_near(v: f64) -> Option<i64> {
        (v.is_finite() && v.abs() < MAX_EXACT_INT).then(|| v.round() as i64)
    }

    /// Predicate on one attribute struct (`key`, `kind`, `s`, `i`, `f`, `b`).
    fn element_expr(&self, item: Expression) -> Option<Expression> {
        let field = |name: &str| get_item(name, item.clone());
        let float_in = |v: f64| {
            let (lo, hi) = Self::float_window(v);
            and(gt_eq(field("f"), lit(lo)), lt_eq(field("f"), lit(hi)))
        };
        let value = match &self.predicate {
            AttrPredicate::EqStr(s) => eq(field("s"), lit(s.as_str())),
            AttrPredicate::EqInt(i) => or(eq(field("i"), lit(*i)), float_in(*i as f64)),
            AttrPredicate::EqFloat(f) => match Self::int_near(*f) {
                Some(i) => or(eq(field("i"), lit(i)), float_in(*f)),
                None => float_in(*f),
            },
            AttrPredicate::EqBool(b) => eq(field("b"), lit(*b)),
            AttrPredicate::Pattern(p) => p
                .to_vortex_expr(field("s"))
                // Not expressible: the attribute must at least be a string.
                .unwrap_or_else(|| eq(field("kind"), lit(attr_kind::STRING))),
        };
        Some(and(eq(field("key"), lit(self.key.as_str())), value))
    }

    /// Predicate on a dedicated column holding this key's values of one type.
    fn dedicated_expr(&self, column: &str, is_int: bool) -> Expression {
        let c = vcol(column);
        match (&self.predicate, is_int) {
            (AttrPredicate::EqStr(s), false) => eq(c, lit(s.as_str())),
            (AttrPredicate::Pattern(p), false) => p
                .to_vortex_expr(c.clone())
                .unwrap_or_else(|| vortex::expr::is_not_null(c)),
            (AttrPredicate::EqInt(i), true) => eq(c, lit(*i)),
            (AttrPredicate::EqFloat(f), true) => match Self::int_near(*f) {
                Some(i) => eq(c, lit(i)),
                None => lit(false),
            },
            _ => lit(false),
        }
    }

    /// Vortex filter: some element of the attribute list matches (or, for a
    /// key with a dedicated column, the column does).
    pub fn to_vortex_expr(&self) -> Option<Expression> {
        let element = self.element_expr(var("a"))?;
        let lambda = Lambda::new(["a"], element).ok()?;
        let in_list = list_contains(list_transform(vcol(col::ATTRIBUTES), lambda), lit(true));
        Some(
            match DEDICATED_ATTRIBUTES.iter().find(|(k, _, _)| *k == self.key) {
                Some((_, column, is_int)) => or(in_list, self.dedicated_expr(column, *is_int)),
                None => in_list,
            },
        )
    }

    pub fn describe(&self) -> String {
        let value = match &self.predicate {
            AttrPredicate::EqStr(s) => format!("='{}'", s),
            AttrPredicate::EqInt(i) => format!("={}", i),
            AttrPredicate::EqFloat(f) => format!("={}", f),
            AttrPredicate::EqBool(b) => format!("={}", b),
            AttrPredicate::Pattern(p) => format!(" {}", p.describe()),
        };
        format!("attributes.{}{}", self.key, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_translation() {
        let t = |re: &str| regex_to_like(re);
        assert_eq!(t("^chat"), Some(("chat%".into(), true)));
        assert_eq!(t("^chat$"), Some(("chat".into(), true)));
        assert_eq!(t("chat"), Some(("%chat%".into(), true)));
        assert_eq!(t("^op\\.1$"), Some(("op.1".into(), true)));
        assert_eq!(t("^a.*b$"), Some(("a%b".into(), true)));
        assert_eq!(t("^a_b"), Some(("a\\_b%".into(), true)));
        assert_eq!(t("^abc?d"), Some(("ab%".into(), false)));
        assert_eq!(t("^(a|b)"), None);
        assert_eq!(t(".*"), None);
        assert_eq!(t("[0-9]+"), None);
        assert_eq!(t("(?i)chat"), None);
        // Every translation keeps every match.
        for (re, s) in [
            ("^chat", "chatgpt"),
            ("op\\.[0-9]", "op.3"),
            ("^a.+z$", "abz"),
            ("^ab?c", "ac"),
        ] {
            let compiled = regex::Regex::new(re).unwrap();
            assert!(compiled.is_match(s));
            if let Some((like, _)) = regex_to_like(re) {
                assert!(like_matches(&like, s), "{} -> {} misses {}", re, like, s);
            }
        }
    }

    /// Minimal LIKE matcher for the test (`%`, `_`, `\` escapes).
    fn like_matches(pattern: &str, s: &str) -> bool {
        fn go(p: &[char], s: &[char]) -> bool {
            match p.first() {
                None => s.is_empty(),
                Some('%') => (0..=s.len()).any(|i| go(&p[1..], &s[i..])),
                Some('_') => !s.is_empty() && go(&p[1..], &s[1..]),
                Some('\\') if p.len() > 1 => s.first() == Some(&p[1]) && go(&p[2..], &s[1..]),
                Some(c) => s.first() == Some(c) && go(&p[1..], &s[1..]),
            }
        }
        let p: Vec<char> = pattern.chars().collect();
        let s: Vec<char> = s.chars().collect();
        go(&p, &s)
    }

    #[test]
    fn attribute_semantics_follow_the_query_engine() {
        let span = Span::new("x", "p")
            .with_attribute("s", "hello")
            .with_attribute("i", 300)
            .with_attribute("f", 0.30000000000000004)
            .with_attribute("b", true);
        let m = |k: &str, p: AttrPredicate| AttrMatch::new(k, p).matches(&span);
        assert!(m("s", AttrPredicate::EqStr("hello".into())));
        assert!(!m("s", AttrPredicate::EqInt(1)));
        assert!(m("i", AttrPredicate::EqInt(300)));
        assert!(m("i", AttrPredicate::EqFloat(300.0)));
        assert!(m("f", AttrPredicate::EqFloat(0.1 + 0.2)));
        assert!(m("f", AttrPredicate::EqFloat(0.3)));
        assert!(m("b", AttrPredicate::EqBool(true)));
        assert!(m(
            "s",
            AttrPredicate::Pattern(StringPattern::Regex("^he.*o$".into()))
        ));
        assert!(!m("missing", AttrPredicate::EqStr("hello".into())));
    }
}
