//! String, span-kind and attribute predicates pushed into segment scans.
//!
//! Each predicate has three readings that must agree:
//! - [`StringMatch::is_match`] / [`AttrMatch::matches`]: the reference
//!   semantics on a decoded span (the query engine's own rules);
//! - a Vortex filter expression, which keeps every matching row and, when
//!   [`exact`](StringPattern::is_exact) is false, possibly more (a regex
//!   prefilter, a float tolerance window): the scan then re-checks those
//!   predicates exactly on the rows Vortex returns (see
//!   `ScanFilter::residual`), so scans return exactly the matching rows;
//! - segment pruning from manifest statistics, which only rules out
//!   segments where no row can match.

use crate::columnar::{self, attr_kind, col, DEDICATED_ATTRIBUTES};
use lmql_core::{AttributeValue, Span};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use vortex::expr::{
    and, and_collect, col as vcol, eq, fill_null, get_item, gt, gt_eq, like, list_contains,
    list_transform, lit, lower, lt, lt_eq, not, or, or_collect, var, Expression, Lambda,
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
    /// Equal to the string.
    Equals(String),
    Contains(String),
    StartsWith(String),
    EndsWith(String),
    /// Unanchored regular expression (Rust `regex` syntax); an invalid
    /// pattern matches nothing, as in the query engine.
    Regex(String),
    /// The inner pattern applied to the value's Unicode lowercase
    /// (`lower(x)` in the query; Vortex `lower` uses the same mapping).
    Lower(Box<StringPattern>),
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
    // Whether translation stopped before the end of the regex.
    let mut truncated = false;
    let mut anchored_end = false;
    let mut last_literal_len: Option<usize> = None;
    while let Some(c) = chars.next() {
        match c {
            '$' if chars.peek().is_none() => anchored_end = true,
            '.' => match chars.peek() {
                // `.` excludes `\n`; `%` and `_` do not (supersets).
                Some('*') => {
                    chars.next();
                    out.push('%');
                    exact = false;
                    last_literal_len = None;
                }
                Some('+') => {
                    chars.next();
                    out.push_str("_%");
                    exact = false;
                    last_literal_len = None;
                }
                Some('?') | Some('{') => {
                    exact = false;
                    truncated = true;
                    break;
                }
                _ => {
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
                    truncated = true;
                    break;
                }
            },
            '*' | '+' | '?' | '{' => {
                // Quantifier on the previous literal: drop it and stop.
                if let Some(len) = last_literal_len {
                    out.truncate(out.len() - len);
                }
                exact = false;
                truncated = true;
                break;
            }
            '(' | ')' | '[' | ']' | '^' | '$' | '}' => {
                exact = false;
                truncated = true;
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
    if truncated || !anchored_end {
        out.push('%');
    }
    // A pattern that is all wildcards constrains nothing.
    if out.chars().all(|c| c == '%') {
        return None;
    }
    Some((out, exact))
}

/// `LIKE` patterns that every match of a regex satisfies: a conjunction of
/// disjunctions (an empty disjunction means the regex matches nothing).
///
/// From `regex-syntax` literal extraction: every match starts with one of
/// the prefix literals and ends with one of the suffix literals, so the
/// haystack contains them (or starts/ends with them when the regex is
/// anchored at that end). Case-insensitive parts expand into their case
/// variants. Sets that are infinite, too large, contain the empty string or
/// are not valid UTF-8 are left out (no constraint).
pub fn regex_prefilter(re: &str) -> Vec<Vec<String>> {
    use regex_syntax::hir::literal::{ExtractKind, Extractor};
    use regex_syntax::hir::Look;
    let Ok(hir) = regex_syntax::Parser::new().parse(re) else {
        return Vec::new();
    };
    let props = hir.properties();
    let anchored_start = props.look_set_prefix().contains(Look::Start);
    let anchored_end = props.look_set_suffix().contains(Look::End);
    let mut groups = Vec::new();
    for (is_prefix, anchored) in [(true, anchored_start), (false, anchored_end)] {
        let mut extractor = Extractor::new();
        extractor
            .kind(if is_prefix {
                ExtractKind::Prefix
            } else {
                ExtractKind::Suffix
            })
            .limit_total(64);
        let seq = extractor.extract(&hir);
        let Some(literals) = seq.literals() else {
            continue;
        };
        if literals.is_empty() {
            // No match is possible.
            return vec![Vec::new()];
        }
        let mut patterns = Vec::with_capacity(literals.len());
        let mut usable = true;
        for l in literals {
            match std::str::from_utf8(l.as_bytes()) {
                Ok(text) if !text.is_empty() => {
                    let t = like_escape(text);
                    patterns.push(match (is_prefix, anchored) {
                        (true, true) => format!("{}%", t),
                        (false, true) => format!("%{}", t),
                        _ => format!("%{}%", t),
                    });
                }
                _ => {
                    usable = false;
                    break;
                }
            }
        }
        if usable {
            patterns.sort();
            patterns.dedup();
            groups.push(patterns);
        }
    }
    groups
}

impl StringPattern {
    /// Reference semantics (the query engine's `=`, `contains`,
    /// `starts_with`, `ends_with`, `matches`/`regex_match`, and `lower`).
    pub fn is_match(&self, s: &str) -> bool {
        match self {
            StringPattern::Equals(p) => s == p,
            StringPattern::Contains(p) => s.contains(p.as_str()),
            StringPattern::StartsWith(p) => s.starts_with(p.as_str()),
            StringPattern::EndsWith(p) => s.ends_with(p.as_str()),
            StringPattern::Regex(p) => compiled(p).is_some_and(|re| re.is_match(s)),
            StringPattern::Lower(inner) => inner.is_match(&s.to_lowercase()),
        }
    }

    /// Whether the Vortex expression keeps exactly the matching rows.
    pub fn is_exact(&self) -> bool {
        match self {
            StringPattern::Regex(p) => {
                compiled(p).is_none() || regex_to_like(p).is_some_and(|(_, exact)| exact)
            }
            StringPattern::Lower(inner) => inner.is_exact(),
            _ => true,
        }
    }

    /// Whether the pattern can never match (an invalid regex).
    /// Whether some rendered array (`[` .. `]`) may match.
    pub fn may_match_rendered_array(&self) -> bool {
        match self {
            StringPattern::Equals(s) => s.starts_with('[') && s.ends_with(']'),
            StringPattern::StartsWith(p) => p.is_empty() || p.starts_with('['),
            StringPattern::EndsWith(p) => p.is_empty() || p.ends_with(']'),
            StringPattern::Contains(_) | StringPattern::Regex(_) => true,
            StringPattern::Lower(inner) => match inner.as_ref() {
                StringPattern::Equals(s) => s.starts_with('[') && s.ends_with(']'),
                StringPattern::StartsWith(p) => p.is_empty() || p.starts_with('['),
                StringPattern::EndsWith(p) => p.is_empty() || p.ends_with(']'),
                _ => true,
            },
        }
    }

    pub fn never_matches(&self) -> bool {
        match self {
            StringPattern::Regex(p) => compiled(p).is_none(),
            StringPattern::Lower(inner) => inner.never_matches(),
            _ => false,
        }
    }

    /// Vortex predicate on a string expression (`None`: not expressible,
    /// keep every row). Null values never match.
    pub fn to_vortex_expr(&self, value: Expression) -> Option<Expression> {
        if self.never_matches() {
            return Some(lit(false));
        }
        let like_of = |pattern: String| like(value.clone(), lit(pattern.as_str()));
        match self {
            StringPattern::Equals(p) => Some(eq(value, lit(p.as_str()))),
            StringPattern::Contains(p) => Some(like_of(format!("%{}%", like_escape(p)))),
            StringPattern::StartsWith(p) => Some(like_of(format!("{}%", like_escape(p)))),
            StringPattern::EndsWith(p) => Some(like_of(format!("%{}", like_escape(p)))),
            StringPattern::Regex(p) => {
                let mut parts = Vec::new();
                let translated = regex_to_like(p);
                if let Some((pattern, exact)) = &translated {
                    parts.push(like_of(pattern.clone()));
                    if *exact {
                        return parts.pop();
                    }
                }
                for group in regex_prefilter(p) {
                    parts.push(
                        or_collect(group.into_iter().map(like_of)).unwrap_or_else(|| lit(false)),
                    );
                }
                and_collect(parts)
            }
            StringPattern::Lower(inner) => inner.to_vortex_expr(lower(value)),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            StringPattern::Equals(p) => format!("= '{}'", p),
            StringPattern::Contains(p) => format!("contains '{}'", p),
            StringPattern::StartsWith(p) => format!("starts_with '{}'", p),
            StringPattern::EndsWith(p) => format!("ends_with '{}'", p),
            StringPattern::Regex(p) => format!("matches '{}'", p),
            StringPattern::Lower(inner) => format!("lower {}", inner.describe()),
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

    pub fn is_exact(&self) -> bool {
        self.pattern.is_exact()
    }

    /// Column the predicate reads.
    pub fn column(&self) -> &'static str {
        self.field.column()
    }

    pub fn describe(&self) -> String {
        format!("{} {}", self.field.as_str(), self.pattern.describe())
    }
}

/// An ordering operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    Lt,
    Lte,
    Gt,
    Gte,
}

impl CmpOp {
    /// Whether some `x` in `[lo, hi]` may satisfy `x op v` (bounds already
    /// widened by the caller; `slack` widens further).
    pub fn may_hold(self, lo: f64, hi: f64, v: f64, slack: f64) -> bool {
        let tol = slack + 2.0 * FLOAT_EQ_TOLERANCE + v.abs() * 4.0 * FLOAT_EQ_TOLERANCE;
        match self {
            CmpOp::Lt | CmpOp::Lte => lo <= v + tol,
            CmpOp::Gt | CmpOp::Gte => hi >= v - tol,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CmpOp::Lt => "<",
            CmpOp::Lte => "<=",
            CmpOp::Gt => ">",
            CmpOp::Gte => ">=",
        }
    }
}

/// A literal an attribute is ordered against.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum AttrLiteral {
    Int(i64),
    Float(f64),
    Str(String),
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
    /// `<`, `<=`, `>`, `>=` with the engine's rules: numbers order with
    /// numbers, strings with strings; `>`/`>=` are the negation of
    /// `<=`/`<`, so they also hold when the key is missing or the value is
    /// of another type.
    Cmp(CmpOp, AttrLiteral),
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

/// The engine's `l < r` / `l == r` on an attribute value and a literal
/// (`None`: not comparable, both false).
/// The engine's reading of an array attribute: a string such as `[a, b]`
/// (`None` for other values).
pub fn render_array(value: &AttributeValue) -> Option<AttributeValue> {
    fn join<T: ToString>(items: &[T]) -> AttributeValue {
        let items: Vec<String> = items.iter().map(ToString::to_string).collect();
        AttributeValue::String(format!("[{}]", items.join(", ")))
    }
    match value {
        AttributeValue::StringArray(a) => {
            Some(AttributeValue::String(format!("[{}]", a.join(", "))))
        }
        AttributeValue::IntArray(a) => Some(join(a)),
        AttributeValue::FloatArray(a) => Some(join(a)),
        AttributeValue::BoolArray(a) => Some(join(a)),
        _ => None,
    }
}

fn engine_lt_eq(value: &AttributeValue, lit: &AttrLiteral) -> (bool, bool) {
    match (value, lit) {
        (AttributeValue::Int(l), AttrLiteral::Int(r)) => (l < r, l == r),
        (AttributeValue::Int(l), AttrLiteral::Float(r)) => {
            ((*l as f64) < *r, float_eq(*l as f64, *r))
        }
        (AttributeValue::Float(l), AttrLiteral::Int(r)) => {
            (*l < *r as f64, float_eq(*l, *r as f64))
        }
        (AttributeValue::Float(l), AttrLiteral::Float(r)) => (l < r, float_eq(*l, *r)),
        (AttributeValue::String(l), AttrLiteral::Str(r)) => (l < r, l == r),
        _ => (false, false),
    }
}

/// A field accessor of an attribute list element (`key`, `kind`, `s`, ...).
type ElementField<'a> = dyn Fn(&str) -> Expression + 'a;
/// A test on one attribute list element, given its field accessor.
type ElementTest<'a> = dyn Fn(&ElementField) -> Option<Expression> + 'a;

/// Which side of an ordering a Vortex test should cover.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bound {
    /// Every element satisfying `x op v` passes (more may).
    Superset,
    /// Only elements satisfying `x op v` pass (fewer may).
    Subset,
}

impl AttrMatch {
    pub fn new(key: impl Into<String>, predicate: AttrPredicate) -> Self {
        Self {
            key: key.into(),
            predicate,
        }
    }

    /// Reference semantics (the query engine's comparisons and string
    /// functions on `span.attributes.<key>`).
    pub fn matches(&self, span: &Span) -> bool {
        // The engine reads array values as their rendering, a string.
        let rendered = span.attributes.get(&self.key).and_then(render_array);
        let value = match &rendered {
            Some(r) => Some(r),
            None => span.attributes.get(&self.key),
        };
        if let AttrPredicate::Cmp(op, lit) = &self.predicate {
            let (lt, eq) = value.map_or((false, false), |v| engine_lt_eq(v, lit));
            return match op {
                CmpOp::Lt => lt,
                CmpOp::Lte => lt || eq,
                CmpOp::Gt => !(lt || eq),
                CmpOp::Gte => !lt,
            };
        }
        let Some(value) = value else {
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

    /// Whether an array value (read by the engine as its rendering, e.g.
    /// `[a, b]`) may satisfy the predicate. Storage keeps arrays apart from
    /// strings, so such predicates keep array elements and are re-checked.
    pub fn array_may_match(&self) -> bool {
        match &self.predicate {
            AttrPredicate::EqStr(s) => s.starts_with('[') && s.ends_with(']'),
            AttrPredicate::Pattern(p) => p.may_match_rendered_array(),
            AttrPredicate::Cmp(_, AttrLiteral::Str(_)) => true,
            _ => false,
        }
    }

    /// Whether a span must carry the key for the predicate to hold.
    pub fn requires_key(&self) -> bool {
        !matches!(
            self.predicate,
            AttrPredicate::Cmp(CmpOp::Gt | CmpOp::Gte, _)
        )
    }

    /// Whether [`Self::to_vortex_expr`] keeps exactly the matching rows.
    pub fn is_exact(&self) -> bool {
        if self.array_may_match() {
            return false;
        }
        match &self.predicate {
            AttrPredicate::EqStr(_) | AttrPredicate::EqBool(_) => true,
            AttrPredicate::Pattern(p) => p.is_exact(),
            // Float tolerance and int/float conversions are approximated.
            _ => false,
        }
    }

    /// Integers `i` with `float_eq(i as f64, v)`: at most one.
    fn int_near(v: f64) -> Option<i64> {
        (v.is_finite() && v.abs() < MAX_EXACT_INT)
            .then(|| v.round() as i64)
            .filter(|i| float_eq(*i as f64, v))
    }

    /// `x op v` on an Int64 (`int`) or Float64 (`float`) expression,
    /// widened (superset) or narrowed (subset) around conversions and the
    /// float-equality tolerance. `None`: no element can be decided.
    fn numeric_cmp(
        op: CmpOp,
        v: f64,
        x: Expression,
        is_int: bool,
        bound: Bound,
    ) -> Option<Expression> {
        if !v.is_finite() {
            return None;
        }
        let pad = 2.0 * FLOAT_EQ_TOLERANCE + v.abs() * 4.0 * FLOAT_EQ_TOLERANCE;
        if is_int {
            if v.abs() >= 4.0e15 {
                return None;
            }
            // (i as f64) op v, with i exact in f64 here.
            let (lo, hi) = (v.floor() as i64, v.ceil() as i64);
            return Some(match (op, bound) {
                // i < v  <=>  i <= ceil(v) - 1
                (CmpOp::Lt, Bound::Subset) => lt_eq(x, lit(hi - 1)),
                (CmpOp::Lt, Bound::Superset) => lt_eq(x, lit(hi)),
                // i <= v (or equal within tolerance)
                (CmpOp::Lte, Bound::Subset) => lt_eq(x, lit(lo)),
                (CmpOp::Lte, Bound::Superset) => lt_eq(x, lit(hi)),
                (CmpOp::Gt, Bound::Subset) => gt_eq(x, lit(lo + 1)),
                (CmpOp::Gt, Bound::Superset) => gt_eq(x, lit(lo)),
                (CmpOp::Gte, Bound::Subset) => gt_eq(x, lit(hi)),
                (CmpOp::Gte, Bound::Superset) => gt_eq(x, lit(lo)),
            });
        }
        Some(match (op, bound) {
            (CmpOp::Lt, Bound::Subset) => lt(x, lit(v)),
            (CmpOp::Lt, Bound::Superset) => lt_eq(x, lit(v)),
            (CmpOp::Lte, Bound::Subset) => lt_eq(x, lit(v)),
            (CmpOp::Lte, Bound::Superset) => lt_eq(x, lit(v + pad)),
            (CmpOp::Gt, Bound::Subset) => gt(x, lit(v)),
            (CmpOp::Gt, Bound::Superset) => gt_eq(x, lit(v)),
            (CmpOp::Gte, Bound::Subset) => gt_eq(x, lit(v)),
            (CmpOp::Gte, Bound::Superset) => gt_eq(x, lit(v - pad)),
        })
    }

    /// `value op lit` on an element's typed fields (`s`, `i`, `f`), for the
    /// comparable kinds only.
    fn element_cmp(
        op: CmpOp,
        l: &AttrLiteral,
        field: &dyn Fn(&str) -> Expression,
        bound: Bound,
    ) -> Option<Expression> {
        match l {
            AttrLiteral::Str(s) => Some(match op {
                CmpOp::Lt => lt(field("s"), lit(s.as_str())),
                CmpOp::Lte => lt_eq(field("s"), lit(s.as_str())),
                CmpOp::Gt => gt(field("s"), lit(s.as_str())),
                CmpOp::Gte => gt_eq(field("s"), lit(s.as_str())),
            }),
            AttrLiteral::Int(v) => Self::numeric_pair(op, *v as f64, field, bound),
            AttrLiteral::Float(v) => Self::numeric_pair(op, *v, field, bound),
        }
    }

    fn numeric_pair(
        op: CmpOp,
        v: f64,
        field: &dyn Fn(&str) -> Expression,
        bound: Bound,
    ) -> Option<Expression> {
        let i = Self::numeric_cmp(op, v, field("i"), true, bound);
        let f = Self::numeric_cmp(op, v, field("f"), false, bound);
        match (i, f) {
            (Some(i), Some(f)) => Some(or(i, f)),
            (Some(e), None) | (None, Some(e)) => Some(e),
            // A superset must not lose elements: keep every numeric one.
            (None, None) if bound == Bound::Superset => Some(or(
                vortex::expr::is_not_null(field("i")),
                vortex::expr::is_not_null(field("f")),
            )),
            (None, None) => None,
        }
    }

    /// Equality on an element: `Superset` keeps every equal element,
    /// `Subset` keeps only equal ones.
    fn element_eq(&self, field: &dyn Fn(&str) -> Expression, bound: Bound) -> Option<Expression> {
        let float_near = |v: f64| match bound {
            Bound::Superset => {
                let pad = 2.0 * FLOAT_EQ_TOLERANCE;
                and(
                    gt_eq(field("f"), lit(v - pad)),
                    lt_eq(field("f"), lit(v + pad)),
                )
            }
            Bound::Subset => eq(field("f"), lit(v)),
        };
        Some(match &self.predicate {
            AttrPredicate::EqStr(s) => eq(field("s"), lit(s.as_str())),
            AttrPredicate::EqInt(i) => or(eq(field("i"), lit(*i)), float_near(*i as f64)),
            AttrPredicate::EqFloat(f) => match Self::int_near(*f) {
                Some(i) => or(eq(field("i"), lit(i)), float_near(*f)),
                None => float_near(*f),
            },
            AttrPredicate::EqBool(b) => eq(field("b"), lit(*b)),
            AttrPredicate::Pattern(p) => match (p.to_vortex_expr(field("s")), bound) {
                (Some(e), _) if bound == Bound::Superset || p.is_exact() => e,
                (_, Bound::Superset) => eq(field("kind"), lit(attr_kind::STRING)),
                (_, Bound::Subset) => return None,
            },
            AttrPredicate::Cmp(..) => return None,
        })
    }

    /// "Some list element has this key and satisfies `test`", false (not
    /// null) for spans without attributes.
    fn any_element(
        &self,
        test: &ElementTest,
    ) -> Option<Expression> {
        let item = var("a");
        let field = |name: &str| get_item(name, item.clone());
        let element = and(eq(field("key"), lit(self.key.as_str())), test(&field)?);
        let lambda = Lambda::new(["a"], element).ok()?;
        Some(fill_null(
            list_contains(list_transform(vcol(col::ATTRIBUTES), lambda), lit(true)),
            lit(false),
        ))
    }

    /// The key's dedicated column, if it has one: `(column, is_int)`.
    fn dedicated(&self) -> Option<(&'static str, bool)> {
        DEDICATED_ATTRIBUTES
            .iter()
            .find(|(k, _, _)| *k == self.key)
            .map(|(_, c, i)| (*c, *i))
    }

    /// The test on the dedicated column (holding only values of its type);
    /// false (not null) where the column is null.
    fn dedicated_test(&self, column: &str, is_int: bool, bound: Bound) -> Option<Expression> {
        let c = vcol(column);
        let e = match (&self.predicate, is_int) {
            (AttrPredicate::EqStr(s), false) => eq(c, lit(s.as_str())),
            (AttrPredicate::Pattern(p), false) => match p.to_vortex_expr(c.clone()) {
                Some(e) if bound == Bound::Superset || p.is_exact() => e,
                _ if bound == Bound::Superset => vortex::expr::is_not_null(c),
                _ => return None,
            },
            (AttrPredicate::EqInt(i), true) => eq(c, lit(*i)),
            (AttrPredicate::EqFloat(f), true) => match Self::int_near(*f) {
                Some(i) => eq(c, lit(i)),
                None => lit(false),
            },
            (AttrPredicate::Cmp(op, AttrLiteral::Str(s)), false) => match op {
                CmpOp::Lt => lt(c, lit(s.as_str())),
                CmpOp::Lte => lt_eq(c, lit(s.as_str())),
                CmpOp::Gt => gt(c, lit(s.as_str())),
                CmpOp::Gte => gt_eq(c, lit(s.as_str())),
            },
            (AttrPredicate::Cmp(op, AttrLiteral::Int(v)), true) => {
                Self::numeric_cmp(*op, *v as f64, c, true, bound)?
            }
            (AttrPredicate::Cmp(op, AttrLiteral::Float(v)), true) => {
                Self::numeric_cmp(*op, *v, c, true, bound)?
            }
            _ => lit(false),
        };
        Some(fill_null(e, lit(false)))
    }

    /// "The span's value satisfies the positive test", as a superset or a
    /// subset.
    fn positive_expr(&self, bound: Bound) -> Option<Expression> {
        let keep_arrays = bound == Bound::Superset && self.array_may_match();
        let with_arrays = |test: Option<Expression>, field: &dyn Fn(&str) -> Expression| {
            let test = test?;
            Some(if keep_arrays {
                or(test, gt_eq(field("kind"), lit(attr_kind::STRING_ARRAY)))
            } else {
                test
            })
        };
        let list = match &self.predicate {
            AttrPredicate::Cmp(op, l) => {
                let (op, l) = (*op, l.clone());
                self.any_element(&|field| {
                    with_arrays(Self::element_cmp(op, &l, field, bound), field)
                })?
            }
            _ => self.any_element(&|field| with_arrays(self.element_eq(field, bound), field))?,
        };
        Some(match self.dedicated() {
            Some((column, is_int)) => or(list, self.dedicated_test(column, is_int, bound)?),
            None => list,
        })
    }

    /// Vortex filter keeping every matching row (possibly more; see
    /// [`Self::is_exact`]).
    pub fn to_vortex_expr(&self) -> Option<Expression> {
        match &self.predicate {
            // `>`/`>=` hold unless the value is comparable and `<=`/`<`:
            // drop only rows where that provably holds.
            AttrPredicate::Cmp(op @ (CmpOp::Gt | CmpOp::Gte), l) => {
                let negated = match op {
                    CmpOp::Gt => CmpOp::Lte,
                    _ => CmpOp::Lt,
                };
                let fails =
                    AttrMatch::new(self.key.clone(), AttrPredicate::Cmp(negated, l.clone()))
                        .positive_expr(Bound::Subset)?;
                Some(not(fails))
            }
            _ => self.positive_expr(Bound::Superset),
        }
    }

    /// Vortex filter keeping only matching rows (possibly fewer), never
    /// null; used to push the negation of this predicate.
    pub fn to_vortex_expr_subset(&self) -> Option<Expression> {
        match &self.predicate {
            AttrPredicate::Cmp(CmpOp::Gt | CmpOp::Gte, _) => None,
            _ => self.positive_expr(Bound::Subset),
        }
    }

    /// Columns the predicate reads.
    pub fn columns(&self) -> Vec<&'static str> {
        let mut out = vec![col::ATTRIBUTES];
        if let Some((c, _)) = self.dedicated() {
            out.push(c);
        }
        out
    }

    pub fn describe(&self) -> String {
        let value = match &self.predicate {
            AttrPredicate::EqStr(s) => format!("='{}'", s),
            AttrPredicate::EqInt(i) => format!("={}", i),
            AttrPredicate::EqFloat(f) => format!("={}", f),
            AttrPredicate::EqBool(b) => format!("={}", b),
            AttrPredicate::Pattern(p) => format!(" {}", p.describe()),
            AttrPredicate::Cmp(op, l) => match l {
                AttrLiteral::Int(v) => format!("{}{}", op.as_str(), v),
                AttrLiteral::Float(v) => format!("{}{}", op.as_str(), v),
                AttrLiteral::Str(v) => format!("{}'{}'", op.as_str(), v),
            },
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
        // `.` excludes newlines, which `%` does not: inexact.
        assert_eq!(t("^a.*b$"), Some(("a%b".into(), false)));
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
