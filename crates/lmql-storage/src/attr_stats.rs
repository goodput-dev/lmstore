//! Per-segment value statistics for frequently used span attributes.
//!
//! For up to [`MAX_TRACKED_KEYS`] attribute keys per segment (the most
//! frequent ones), the manifest entry records which value kinds occur, how
//! many spans carry the key, numeric and string bounds, the exact set of
//! distinct values when it is small, and a bloom filter of the values when it
//! is not. [`AttrValueStats::may_match`] uses them to skip segments where no
//! span can satisfy an attribute predicate, following the query engine's
//! comparison rules (int/float equality within `f64::EPSILON`, ordering only
//! between numbers or between strings, and `>`/`>=`/`!=` holding for spans
//! without the key).
//!
//! Size is bounded: at most 16 keys, 32 distinct values (each at most 256
//! bytes) or a bloom filter of at most 4096 bits per key, and string bounds
//! of at most 64 bytes.

use crate::predicate::{AttrLiteral, AttrMatch, AttrPredicate, CmpOp, StringPattern};
use lmql_core::{AttributeValue, Span};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Keys tracked per segment.
pub const MAX_TRACKED_KEYS: usize = 16;
/// Distinct values kept exactly per key.
pub const MAX_DISTINCT_VALUES: usize = 32;
/// Longest string kept in a distinct-value set.
const MAX_DISTINCT_STRING: usize = 256;
/// Longest string bound kept (a longer minimum is truncated, which keeps it
/// a valid lower bound; a longer maximum is dropped).
const MAX_BOUND_STRING: usize = 64;
/// Values hashed into a bloom filter at most (more: no filter).
const MAX_BLOOM_VALUES: usize = 4096;
const BLOOM_BITS_PER_VALUE: usize = 10;
const MAX_BLOOM_BITS: usize = 4096;
const BLOOM_HASHES: u32 = 4;

/// Kind bits.
pub mod kind_bit {
    pub const STRING: u8 = 1;
    pub const INT: u8 = 2;
    pub const FLOAT: u8 = 4;
    pub const BOOL_TRUE: u8 = 8;
    pub const BOOL_FALSE: u8 = 16;
    /// Array values (never equal to or ordered against a literal).
    pub const OTHER: u8 = 32;
}

/// A distinct attribute value.
#[derive(Clone, Debug, PartialEq)]
pub enum StatValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

/// Statistics of one attribute key in one segment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AttrValueStats {
    pub key: String,
    /// Spans carrying the key.
    pub count: u64,
    /// [`kind_bit`] flags of the values present.
    pub kinds: u8,
    pub int_min: i64,
    pub int_max: i64,
    pub float_min: f64,
    pub float_max: f64,
    /// Lower bound of the string values (possibly a truncated prefix).
    pub str_min: String,
    /// Upper bound of the string values, when short enough to keep.
    pub str_max: Option<String>,
    /// Every distinct value, when there are few.
    pub distinct: Option<Vec<StatValue>>,
    /// Bloom filter of the string, int and bool values (floats excluded:
    /// their equality has a tolerance).
    pub bloom: Option<Bloom>,
}

// Float fields are finite (NaN values are not recorded), so equality is
// reflexive.
impl Eq for StatValue {}
impl Eq for AttrValueStats {}

/// A small bloom filter with a stable hash (FNV-1a + splitmix64).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bloom {
    pub bits: Vec<u64>,
    pub hashes: u32,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Canonical bytes of a hashable value (`None` for floats).
fn canonical(v: &StatValue) -> Option<Vec<u8>> {
    Some(match v {
        StatValue::Str(s) => {
            let mut out = Vec::with_capacity(s.len() + 1);
            out.push(b's');
            out.extend_from_slice(s.as_bytes());
            out
        }
        StatValue::Int(i) => {
            let mut out = vec![b'i'];
            out.extend_from_slice(&i.to_le_bytes());
            out
        }
        StatValue::Bool(b) => vec![b'b', *b as u8],
        StatValue::Float(_) => return None,
    })
}

impl Bloom {
    fn with_capacity(values: usize) -> Self {
        let bits = (values * BLOOM_BITS_PER_VALUE).clamp(64, MAX_BLOOM_BITS);
        Self {
            bits: vec![0; bits.div_ceil(64)],
            hashes: BLOOM_HASHES,
        }
    }

    fn positions(&self, key: &[u8]) -> impl Iterator<Item = usize> + '_ {
        let m = (self.bits.len() * 64) as u64;
        let h1 = fnv1a(key);
        let h2 = splitmix64(h1) | 1;
        (0..self.hashes as u64).map(move |i| (h1.wrapping_add(i.wrapping_mul(h2)) % m) as usize)
    }

    fn insert(&mut self, key: &[u8]) {
        let positions: Vec<usize> = self.positions(key).collect();
        for p in positions {
            self.bits[p / 64] |= 1 << (p % 64);
        }
    }

    pub fn may_contain(&self, key: &[u8]) -> bool {
        if self.bits.is_empty() {
            return true;
        }
        self.positions(key)
            .all(|p| self.bits[p / 64] & (1 << (p % 64)) != 0)
    }
}

fn float_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < f64::EPSILON
}

/// `[lo, hi]` widened so every `x` with `float_eq(x, v)` for some `v` in the
/// original range lies inside.
fn widen(lo: f64, hi: f64) -> (f64, f64) {
    let pad = |x: f64| 2.0 * f64::EPSILON + x.abs() * 4.0 * f64::EPSILON;
    (lo - pad(lo), hi + pad(hi))
}

#[derive(Default)]
struct Builder {
    count: u64,
    kinds: u8,
    int: Option<(i64, i64)>,
    float: Option<(f64, f64)>,
    str_min: Option<String>,
    str_max: Option<String>,
    distinct: Vec<StatValue>,
    hashed: HashSet<Vec<u8>>,
    too_many_distinct: bool,
    too_many_hashed: bool,
}

impl Builder {
    fn add(&mut self, value: &AttributeValue) {
        self.count += 1;
        let v = match value {
            AttributeValue::String(s) => {
                self.kinds |= kind_bit::STRING;
                if self.str_min.as_ref().is_none_or(|m| s < m) {
                    self.str_min = Some(s.clone());
                }
                if self.str_max.as_ref().is_none_or(|m| s > m) {
                    self.str_max = Some(s.clone());
                }
                StatValue::Str(s.clone())
            }
            AttributeValue::Int(i) => {
                self.kinds |= kind_bit::INT;
                self.int = Some(self.int.map_or((*i, *i), |(a, b)| (a.min(*i), b.max(*i))));
                StatValue::Int(*i)
            }
            AttributeValue::Float(f) => {
                self.kinds |= kind_bit::FLOAT;
                if f.is_nan() {
                    // NaN compares false with everything, so `>`/`>=` (the
                    // negation of `<=`/`<`) hold for it: record it as an
                    // incomparable kind and keep the bounds of the rest.
                    self.kinds |= kind_bit::OTHER;
                    self.too_many_distinct = true;
                    return;
                }
                self.float = Some(self.float.map_or((*f, *f), |(a, b)| (a.min(*f), b.max(*f))));
                StatValue::Float(*f)
            }
            AttributeValue::Bool(b) => {
                self.kinds |= if *b {
                    kind_bit::BOOL_TRUE
                } else {
                    kind_bit::BOOL_FALSE
                };
                StatValue::Bool(*b)
            }
            _ => {
                self.kinds |= kind_bit::OTHER;
                return;
            }
        };
        if !self.too_many_distinct && !self.distinct.contains(&v) {
            let too_long = matches!(&v, StatValue::Str(s) if s.len() > MAX_DISTINCT_STRING);
            if too_long || self.distinct.len() >= MAX_DISTINCT_VALUES {
                self.too_many_distinct = true;
            } else {
                self.distinct.push(v.clone());
            }
        }
        if !self.too_many_hashed {
            if let Some(c) = canonical(&v) {
                self.hashed.insert(c);
                if self.hashed.len() > MAX_BLOOM_VALUES {
                    self.too_many_hashed = true;
                    self.hashed.clear();
                }
            }
        }
    }

    fn finish(self, key: String) -> AttrValueStats {
        let (int_min, int_max) = self.int.unwrap_or((0, 0));
        let (float_min, float_max) = self.float.unwrap_or((0.0, 0.0));
        let str_min = self
            .str_min
            .map(|s| truncate(&s, MAX_BOUND_STRING).to_string())
            .unwrap_or_default();
        let str_max = self.str_max.filter(|s| s.len() <= MAX_BOUND_STRING);
        let (distinct, bloom) = if !self.too_many_distinct {
            (Some(self.distinct), None)
        } else if !self.too_many_hashed && !self.hashed.is_empty() {
            let mut bloom = Bloom::with_capacity(self.hashed.len());
            for v in &self.hashed {
                bloom.insert(v);
            }
            (None, Some(bloom))
        } else {
            (None, None)
        };
        AttrValueStats {
            key,
            count: self.count,
            kinds: self.kinds,
            int_min,
            int_max,
            float_min,
            float_max,
            str_min,
            str_max,
            distinct,
            bloom,
        }
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl AttrValueStats {
    /// Manifest wire form.
    pub fn to_wire(&self) -> crate::wire::WireAttrStats {
        use crate::wire::WireStatValue as W;
        crate::wire::WireAttrStats {
            key: self.key.clone(),
            count: self.count,
            kinds: self.kinds,
            int_min: self.int_min,
            int_max: self.int_max,
            float_min: self.float_min,
            float_max: self.float_max,
            str_min: self.str_min.clone(),
            str_max: self.str_max.clone(),
            distinct: self.distinct.as_ref().map(|d| {
                d.iter()
                    .map(|v| match v {
                        StatValue::Str(s) => W::Str(s.clone()),
                        StatValue::Int(i) => W::Int(*i),
                        StatValue::Float(f) => W::Float(*f),
                        StatValue::Bool(b) => W::Bool(*b),
                    })
                    .collect()
            }),
            bloom_bits: self
                .bloom
                .as_ref()
                .map(|b| b.bits.clone())
                .unwrap_or_default(),
            bloom_hashes: self.bloom.as_ref().map_or(0, |b| b.hashes),
        }
    }

    /// From the manifest wire form.
    pub fn from_wire(w: crate::wire::WireAttrStats) -> Self {
        use crate::wire::WireStatValue as W;
        let bloom = (!w.bloom_bits.is_empty() && w.bloom_hashes > 0).then(|| Bloom {
            bits: w.bloom_bits,
            hashes: w.bloom_hashes.min(16),
        });
        AttrValueStats {
            key: w.key,
            count: w.count,
            kinds: w.kinds,
            int_min: w.int_min,
            int_max: w.int_max,
            float_min: w.float_min,
            float_max: w.float_max,
            str_min: w.str_min,
            str_max: w.str_max,
            distinct: w.distinct.map(|d| {
                d.into_iter()
                    .map(|v| match v {
                        W::Str(s) => StatValue::Str(s),
                        W::Int(i) => StatValue::Int(i),
                        W::Float(f) => StatValue::Float(f),
                        W::Bool(b) => StatValue::Bool(b),
                    })
                    .collect()
            }),
            bloom,
        }
    }
}

/// Statistics for the most frequent attribute keys of `spans`.
pub fn collect(spans: &[Span]) -> Vec<AttrValueStats> {
    let mut counts: HashMap<&str, u64> = HashMap::new();
    for span in spans {
        for key in span.attributes.keys() {
            *counts.entry(key.as_str()).or_default() += 1;
        }
    }
    let mut keys: Vec<(&str, u64)> = counts.into_iter().collect();
    keys.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    keys.truncate(MAX_TRACKED_KEYS);
    let mut builders: BTreeMap<&str, Builder> =
        keys.iter().map(|(k, _)| (*k, Builder::default())).collect();
    for span in spans {
        for (key, value) in &span.attributes {
            if let Some(b) = builders.get_mut(key.as_str()) {
                b.add(value);
            }
        }
    }
    builders
        .into_iter()
        .map(|(k, b)| b.finish(k.to_string()))
        .collect()
}

impl AttrValueStats {
    fn has(&self, bit: u8) -> bool {
        self.kinds & bit != 0
    }

    /// Whether the value set (exactly known, or by the bloom filter) may
    /// contain `v`.
    fn may_contain(&self, v: &StatValue) -> bool {
        if let Some(d) = &self.distinct {
            return d.contains(v);
        }
        match (&self.bloom, canonical(v)) {
            (Some(bloom), Some(c)) => bloom.may_contain(&c),
            _ => true,
        }
    }

    fn may_eq_str(&self, s: &str) -> bool {
        self.has(kind_bit::STRING)
            && self.str_min.as_str() <= s
            && self.str_max.as_deref().is_none_or(|m| s <= m)
            && self.may_contain(&StatValue::Str(s.to_string()))
    }

    fn may_eq_int_as_int(&self, i: i64) -> bool {
        self.has(kind_bit::INT)
            && self.int_min <= i
            && i <= self.int_max
            && self.may_contain(&StatValue::Int(i))
    }

    fn may_eq_float_value(&self, f: f64) -> bool {
        if !self.has(kind_bit::FLOAT) || !f.is_finite() {
            return false;
        }
        let (lo, hi) = widen(self.float_min, self.float_max);
        if f < lo || f > hi {
            return false;
        }
        match &self.distinct {
            Some(d) => d
                .iter()
                .any(|v| matches!(v, StatValue::Float(x) if float_eq(*x, f))),
            None => true,
        }
    }

    fn may_eq(&self, p: &AttrPredicate) -> bool {
        match p {
            AttrPredicate::EqStr(s) => self.may_eq_str(s),
            AttrPredicate::EqInt(i) => {
                self.may_eq_int_as_int(*i) || self.may_eq_float_value(*i as f64)
            }
            AttrPredicate::EqFloat(f) => {
                let as_int = (f.is_finite() && f.abs() < 9.0e15)
                    .then(|| f.round() as i64)
                    .is_some_and(|i| float_eq(i as f64, *f) && self.may_eq_int_as_int(i));
                as_int || self.may_eq_float_value(*f)
            }
            AttrPredicate::EqBool(b) => self.has(if *b {
                kind_bit::BOOL_TRUE
            } else {
                kind_bit::BOOL_FALSE
            }),
            _ => true,
        }
    }

    /// Whether some span of a segment of `span_count` spans may satisfy
    /// `m` (which must be on this key).
    pub fn may_match(&self, m: &AttrMatch, span_count: u64) -> bool {
        // Arrays (and NaN) are recorded only as "other": the engine reads
        // arrays as rendered strings, which the bounds do not cover.
        if self.has(kind_bit::OTHER) && m.array_may_match() {
            return true;
        }
        // Every span carries the key: predicates that hold for spans
        // without it can then be decided from the values alone.
        let all_have_key = self.count >= span_count && span_count > 0;
        match &m.predicate {
            AttrPredicate::EqStr(_)
            | AttrPredicate::EqInt(_)
            | AttrPredicate::EqFloat(_)
            | AttrPredicate::EqBool(_) => self.may_eq(&m.predicate),
            AttrPredicate::Pattern(p) => {
                if !self.has(kind_bit::STRING) {
                    return false;
                }
                if let Some(d) = &self.distinct {
                    return d
                        .iter()
                        .any(|v| matches!(v, StatValue::Str(s) if p.is_match(s)));
                }
                match p {
                    StringPattern::StartsWith(prefix) => {
                        self.str_max.as_deref().is_none_or(|m| m >= prefix.as_str())
                            && (self.str_min.as_str() <= prefix.as_str()
                                || self.str_min.starts_with(prefix.as_str()))
                    }
                    _ => true,
                }
            }
            AttrPredicate::Cmp(op, lit) => self.may_compare(*op, lit, all_have_key),
        }
    }

    /// Ordering comparisons, following the engine: `<`/`<=` hold only for
    /// comparable values (numbers with a number, strings with a string);
    /// `>`/`>=` are the negation of `<=`/`<` and so also hold for spans
    /// without the key or with an incomparable value.
    fn may_compare(&self, op: CmpOp, lit: &AttrLiteral, all_have_key: bool) -> bool {
        // Int values against an int literal compare exactly; everything
        // else compares as f64 (`as f64` is monotonic, so the converted
        // bounds stay bounds), with the equality tolerance of `<=`.
        let numeric = |lit: &AttrLiteral| -> bool {
            let mut any = false;
            if self.has(kind_bit::INT) {
                any |= match (lit, op) {
                    (AttrLiteral::Int(i), CmpOp::Lt) => self.int_min < *i,
                    (AttrLiteral::Int(i), CmpOp::Lte) => self.int_min <= *i,
                    (AttrLiteral::Int(i), CmpOp::Gt) => self.int_max > *i,
                    (AttrLiteral::Int(i), CmpOp::Gte) => self.int_max >= *i,
                    (AttrLiteral::Float(f), _) => {
                        op.may_hold(self.int_min as f64, self.int_max as f64, *f, 0.0)
                    }
                    (AttrLiteral::Str(_), _) => false,
                };
            }
            if self.has(kind_bit::FLOAT) {
                let v = match lit {
                    AttrLiteral::Int(i) => *i as f64,
                    AttrLiteral::Float(f) => *f,
                    AttrLiteral::Str(_) => return any,
                };
                let (lo, hi) = widen(self.float_min, self.float_max);
                any |= op.may_hold(lo, hi, v, 0.0);
            }
            any
        };
        match op {
            CmpOp::Lt | CmpOp::Lte => match lit {
                AttrLiteral::Int(_) | AttrLiteral::Float(_) => numeric(lit),
                AttrLiteral::Str(s) => {
                    self.has(kind_bit::STRING)
                        && match op {
                            CmpOp::Lt => self.str_min.as_str() < s.as_str(),
                            _ => self.str_min.as_str() <= s.as_str(),
                        }
                }
            },
            CmpOp::Gt | CmpOp::Gte => {
                let comparable_only = match lit {
                    AttrLiteral::Str(_) => self.kinds == kind_bit::STRING,
                    _ => self.kinds & !(kind_bit::INT | kind_bit::FLOAT) == 0,
                };
                if !all_have_key || !comparable_only {
                    return true;
                }
                match lit {
                    AttrLiteral::Int(_) | AttrLiteral::Float(_) => numeric(lit),
                    AttrLiteral::Str(s) => match &self.str_max {
                        None => true,
                        Some(m) => match op {
                            CmpOp::Gt => m.as_str() > s.as_str(),
                            _ => m.as_str() >= s.as_str(),
                        },
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::predicate::AttrLiteral;

    fn spans() -> Vec<Span> {
        (0..500i64)
            .map(|i| {
                let mut s = Span::new("op", "p")
                    .with_attribute("tier", format!("t{}", i % 4))
                    .with_attribute("user", format!("user-{:04}", i))
                    .with_attribute("n", i)
                    .with_attribute("ratio", i as f64 / 8.0);
                if i % 2 == 0 {
                    s = s.with_attribute("flag", true);
                }
                s
            })
            .collect()
    }

    fn stats(key: &str) -> AttrValueStats {
        collect(&spans())
            .into_iter()
            .find(|s| s.key == key)
            .unwrap()
    }

    fn may(key: &str, p: AttrPredicate) -> bool {
        stats(key).may_match(&AttrMatch::new(key, p), 500)
    }

    #[test]
    fn small_sets_are_exact_and_large_ones_use_a_bloom_filter() {
        let tier = stats("tier");
        assert_eq!(tier.distinct.as_ref().unwrap().len(), 4);
        assert!(tier.bloom.is_none());
        let user = stats("user");
        assert!(user.distinct.is_none());
        assert!(user.bloom.is_some());
        assert!(user.bloom.as_ref().unwrap().bits.len() * 64 <= MAX_BLOOM_BITS);
        // No false negatives.
        for i in 0..500 {
            assert!(may("user", AttrPredicate::EqStr(format!("user-{:04}", i))));
        }
        // Few false positives.
        let fp = (500..2500)
            .filter(|i| may("user", AttrPredicate::EqStr(format!("user-{:04}", i))))
            .count();
        assert!(fp < 200, "{} false positives of 2000", fp);
    }

    #[test]
    fn equality_follows_engine_rules() {
        assert!(may("tier", AttrPredicate::EqStr("t2".into())));
        assert!(!may("tier", AttrPredicate::EqStr("t9".into())));
        assert!(!may("tier", AttrPredicate::EqInt(2)));
        assert!(may("n", AttrPredicate::EqInt(499)));
        assert!(!may("n", AttrPredicate::EqInt(500)));
        assert!(may("n", AttrPredicate::EqFloat(42.0)));
        assert!(may("ratio", AttrPredicate::EqInt(3)));
        assert!(may("ratio", AttrPredicate::EqFloat(0.125)));
        assert!(!may("ratio", AttrPredicate::EqFloat(1000.0)));
        assert!(may("flag", AttrPredicate::EqBool(true)));
        assert!(!may("flag", AttrPredicate::EqBool(false)));
    }

    #[test]
    fn ranges_and_prefixes() {
        let cmp = |op, lit| AttrPredicate::Cmp(op, lit);
        assert!(may("n", cmp(CmpOp::Lt, AttrLiteral::Int(1))));
        assert!(!may("n", cmp(CmpOp::Lt, AttrLiteral::Int(0))));
        assert!(!may("n", cmp(CmpOp::Gt, AttrLiteral::Int(499))));
        assert!(may("n", cmp(CmpOp::Gte, AttrLiteral::Float(498.5))));
        assert!(!may("ratio", cmp(CmpOp::Gt, AttrLiteral::Float(62.5))));
        assert!(!may("tier", cmp(CmpOp::Lt, AttrLiteral::Str("t0".into()))));
        assert!(may("tier", cmp(CmpOp::Lte, AttrLiteral::Str("t0".into()))));
        // `flag` is missing on half the spans: `>` holds for those.
        assert!(may("flag", cmp(CmpOp::Gt, AttrLiteral::Int(1_000))));
        // Strings never order against numbers, so `<` cannot hold...
        assert!(!may("tier", cmp(CmpOp::Lt, AttrLiteral::Int(10))));
        // ...and `>` always does.
        assert!(may("tier", cmp(CmpOp::Gt, AttrLiteral::Int(10))));
        let pre = |p: &str| AttrPredicate::Pattern(StringPattern::StartsWith(p.into()));
        assert!(may("user", pre("user-04")));
        assert!(!may("user", pre("zzz")));
        assert!(!may("user", pre("a")));
        assert!(!may("tier", pre("x")));
        assert!(may("tier", pre("t3")));
    }
}
