//! Harness profiles: the normalisation layer between what a harness or
//! instrumentation library sends and LMStore's canonical schema.
//!
//! A profile is a declarative TOML file (see `profiles/*.toml` in this
//! crate, and `docs/design/coding-harness-telemetry.md` §4.4). It
//!
//! 1. **detects** its source from resource and record attributes
//!    (`service.name`, event-name prefix, instrumentation scope, attribute
//!    prefixes);
//! 2. **maps** vendor names onto the canonical columns of events
//!    (`session_id`, `model`, token counts, `cost_usd`, `tool_decision`, ...)
//!    and metrics, and onto canonical `gen_ai.*` / `agent.*` attributes of
//!    spans;
//! 3. **marks** the cost basis (`agent.cost.basis`: `estimate`, `billed`,
//!    `multiplier`);
//! 4. **keeps** every original attribute: canonical values are only ever
//!    added, never overwritten, so nothing is lost.
//!
//! Every profile whose detection matches a record is applied, in priority
//! order, and each only fills what is still empty. Harness profiles (Claude
//! Code, Codex, ...) therefore run before the convention profiles (GenAI
//! semconv, OpenInference, OpenLLMetry, Vercel AI SDK) that fill in the
//! rest.
//!
//! Profiles are built in; more can be loaded from a directory
//! ([`ProfileSet::load_dir`]), where a file with the name of a built-in
//! profile replaces it.

use lmql_core::{AttributeValue, Span};
use lmql_storage::records::Attributes;
use lmql_storage::{EventRecord, MetricRecord};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

mod dedupe;
pub use dedupe::Deduper;
pub mod usage;

/// Attribute recording which profiles normalised a record (comma-separated).
pub const PROFILE_ATTR: &str = "lmstore.profile";
/// Canonical attribute: harness name.
pub const HARNESS_ATTR: &str = "agent.harness.name";
/// Canonical attribute: harness surface (`cli`, `vscode`, `sdk-py`, ...).
pub const SURFACE_ATTR: &str = "agent.harness.surface";
/// Canonical attribute: what a record is (`llm_call`, `tool_decision`, ...).
pub const KIND_ATTR: &str = "agent.event.kind";
/// Canonical attribute: the canonical metric name of a metric data point.
pub const METRIC_ATTR: &str = "agent.metric";
/// Canonical attribute: cost basis.
pub const COST_BASIS_ATTR: &str = "agent.cost.basis";
/// Canonical attribute: cost in USD (spans).
pub const COST_ATTR: &str = "agent.cost.usd";
/// Canonical attribute: session (spans), from GenAI semconv.
pub const SESSION_ATTR: &str = "gen_ai.conversation.id";

/// The profiles compiled into LMStore, as `(file name, TOML)`.
pub const BUILTIN: &[(&str, &str)] = &[
    (
        "claude-code",
        include_str!("../../profiles/claude-code.toml"),
    ),
    ("codex", include_str!("../../profiles/codex.toml")),
    ("gemini-cli", include_str!("../../profiles/gemini-cli.toml")),
    ("qwen-code", include_str!("../../profiles/qwen-code.toml")),
    ("copilot", include_str!("../../profiles/copilot.toml")),
    ("opencode", include_str!("../../profiles/opencode.toml")),
    ("goose", include_str!("../../profiles/goose.toml")),
    ("cline", include_str!("../../profiles/cline.toml")),
    ("cursor", include_str!("../../profiles/cursor.toml")),
    ("kiro", include_str!("../../profiles/kiro.toml")),
    ("langfuse", include_str!("../../profiles/langfuse.toml")),
    (
        "openinference",
        include_str!("../../profiles/openinference.toml"),
    ),
    (
        "openllmetry",
        include_str!("../../profiles/openllmetry.toml"),
    ),
    ("vercel-ai", include_str!("../../profiles/vercel-ai.toml")),
    (
        "gen-ai-semconv",
        include_str!("../../profiles/gen-ai-semconv.toml"),
    ),
];

// ---------------------------------------------------------------------------
// Profile files
// ---------------------------------------------------------------------------

/// A value taken from the first present attribute of `from`, translated
/// through `map` (unmapped values pass through unless `strict`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapped {
    #[serde(default)]
    pub from: Vec<String>,
    #[serde(default)]
    pub map: BTreeMap<String, String>,
    /// Value when no attribute of `from` is present (or `from` is empty).
    pub default: Option<String>,
    /// Drop values that `map` does not list.
    #[serde(default)]
    pub strict: bool,
}

/// How a source is recognised. Any one matching rule is enough.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detect {
    /// Resource `service.name`, exactly
    #[serde(default)]
    pub service_name: Vec<String>,
    /// Resource `service.name` prefixes
    #[serde(default)]
    pub service_name_prefix: Vec<String>,
    /// Event (log record) name prefixes
    #[serde(default)]
    pub event_prefix: Vec<String>,
    /// Metric name prefixes
    #[serde(default)]
    pub metric_prefix: Vec<String>,
    /// Span name prefixes
    #[serde(default)]
    pub span_name_prefix: Vec<String>,
    /// Instrumentation scope name prefixes
    #[serde(default)]
    pub scope_prefix: Vec<String>,
    /// Prefixes of record (or span) attribute keys
    #[serde(default)]
    pub attribute_prefix: Vec<String>,
    /// Prefixes of resource attribute keys
    #[serde(default)]
    pub resource_attribute_prefix: Vec<String>,
}

/// Where the canonical fields of a record come from. Each list names
/// attribute keys to try in order (record attributes first, then resource
/// attributes; `body.<key>` reads an object body).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fields {
    #[serde(default)]
    pub session: Vec<String>,
    #[serde(default)]
    pub turn: Vec<String>,
    #[serde(default)]
    pub model: Vec<String>,
    #[serde(default)]
    pub tokens_in: Vec<String>,
    #[serde(default)]
    pub tokens_out: Vec<String>,
    #[serde(default)]
    pub tokens_cache_read: Vec<String>,
    #[serde(default)]
    pub tokens_cache_write: Vec<String>,
    #[serde(default)]
    pub tokens_reasoning: Vec<String>,
    #[serde(default)]
    pub cost_usd: Vec<String>,
    #[serde(default)]
    pub duration_ms: Vec<String>,
    #[serde(default)]
    pub tool_name: Vec<String>,
    /// Tool decision, translated to `accept`, `reject`, `modify` or `auto`
    pub decision: Option<Mapped>,
    /// Record kind (`llm_call`, `llm_error`, `tool_decision`, `tool_result`,
    /// `user_prompt`, ...): fixed, or mapped from an attribute
    pub kind: Option<Mapped>,
    /// Attributes joined with `/` to form the deduplication key (all must be
    /// present)
    #[serde(default)]
    pub uid: Vec<String>,
    /// `estimate`, `billed`, `multiplier` or `unknown`
    pub cost_basis: Option<String>,
}

impl Fields {
    /// These fields with the empty ones taken from `base`.
    fn or(&self, base: &Fields) -> Fields {
        fn pick(a: &[String], b: &[String]) -> Vec<String> {
            if a.is_empty() {
                b.to_vec()
            } else {
                a.to_vec()
            }
        }
        Fields {
            session: pick(&self.session, &base.session),
            turn: pick(&self.turn, &base.turn),
            model: pick(&self.model, &base.model),
            tokens_in: pick(&self.tokens_in, &base.tokens_in),
            tokens_out: pick(&self.tokens_out, &base.tokens_out),
            tokens_cache_read: pick(&self.tokens_cache_read, &base.tokens_cache_read),
            tokens_cache_write: pick(&self.tokens_cache_write, &base.tokens_cache_write),
            tokens_reasoning: pick(&self.tokens_reasoning, &base.tokens_reasoning),
            cost_usd: pick(&self.cost_usd, &base.cost_usd),
            duration_ms: pick(&self.duration_ms, &base.duration_ms),
            tool_name: pick(&self.tool_name, &base.tool_name),
            decision: self.decision.clone().or_else(|| base.decision.clone()),
            kind: self.kind.clone().or_else(|| base.kind.clone()),
            uid: pick(&self.uid, &base.uid),
            cost_basis: self.cost_basis.clone().or_else(|| base.cost_basis.clone()),
        }
    }
}

/// A rule for log records whose event name matches.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventRule {
    /// Event names; `*` at the end matches a prefix, `*` alone anything
    #[serde(rename = "match")]
    pub patterns: Vec<String>,
    #[serde(flatten)]
    pub fields: Fields,
}

/// A rule for metric data points whose metric name matches.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricRule {
    #[serde(rename = "match")]
    pub patterns: Vec<String>,
    /// Canonical metric name (`agent.tokens`, `agent.cost.usd`, ...), stored
    /// as the `agent.metric` attribute
    pub canonical: Option<String>,
    /// The `type` column (token type and similar dimensions)
    #[serde(rename = "type")]
    pub metric_type: Option<Mapped>,
    #[serde(default)]
    pub session: Vec<String>,
    #[serde(default)]
    pub model: Vec<String>,
    pub cost_basis: Option<String>,
}

/// A rule for spans whose name matches (and, with `when`, that carry one of
/// the listed attributes).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpanRule {
    #[serde(rename = "match", default = "match_all")]
    pub patterns: Vec<String>,
    #[serde(default)]
    pub when: Vec<String>,
    /// `agent.event.kind` of the span
    pub kind: Option<Mapped>,
    pub cost_basis: Option<String>,
    /// Canonical attribute ← source attributes (first present wins)
    #[serde(default)]
    pub set: BTreeMap<String, Vec<String>>,
}

fn match_all() -> Vec<String> {
    vec!["*".into()]
}

/// One profile file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `agent.harness.name` for records this profile detects (conventions
    /// such as OpenInference leave it unset)
    pub harness: Option<String>,
    /// Higher runs first. Harness profiles use 100, conventions 10.
    #[serde(default)]
    pub priority: i32,
    /// `agent.harness.surface`: fixed, or mapped from an attribute
    pub surface: Option<Mapped>,
    /// Attributes holding the event name, for sources whose log body is a
    /// constant (Kiro). When present, the value replaces the event name.
    #[serde(default)]
    pub event_name: Vec<String>,
    #[serde(default)]
    pub detect: Detect,
    /// Fields used by every event rule unless the rule sets its own
    #[serde(default)]
    pub common: Fields,
    #[serde(default, rename = "event")]
    pub events: Vec<EventRule>,
    #[serde(default, rename = "metric")]
    pub metrics: Vec<MetricRule>,
    #[serde(default, rename = "span")]
    pub spans: Vec<SpanRule>,
}

impl Profile {
    /// Parse a profile file.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let p: Profile = toml::from_str(text).map_err(|e| e.to_string())?;
        if p.name.is_empty() {
            return Err("profile needs a name".into());
        }
        Ok(p)
    }
}

// ---------------------------------------------------------------------------
// Attribute access
// ---------------------------------------------------------------------------

/// A source of attribute values, read as JSON.
trait AttrSource {
    fn get_value(&self, key: &str) -> Option<Value>;
    fn has_prefix(&self, prefix: &str) -> bool;
}

impl AttrSource for Attributes {
    fn get_value(&self, key: &str) -> Option<Value> {
        self.get(key).filter(|v| !v.is_null()).cloned()
    }
    fn has_prefix(&self, prefix: &str) -> bool {
        self.range(prefix.to_string()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(prefix))
    }
}

impl AttrSource for HashMap<String, AttributeValue> {
    fn get_value(&self, key: &str) -> Option<Value> {
        self.get(key).map(attr_to_json)
    }
    fn has_prefix(&self, prefix: &str) -> bool {
        self.keys().any(|k| k.starts_with(prefix))
    }
}

/// An event's object body, read with `body.<key>`.
struct Body<'a>(Option<&'a Value>);

impl AttrSource for Body<'_> {
    fn get_value(&self, key: &str) -> Option<Value> {
        let key = key.strip_prefix("body.")?;
        let obj = self.0?.as_object()?;
        obj.get(key).filter(|v| !v.is_null()).cloned()
    }
    fn has_prefix(&self, _prefix: &str) -> bool {
        false
    }
}

fn attr_to_json(v: &AttributeValue) -> Value {
    match v {
        AttributeValue::String(s) => Value::String(s.clone()),
        AttributeValue::Int(i) => Value::from(*i),
        AttributeValue::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        AttributeValue::Bool(b) => Value::Bool(*b),
        AttributeValue::StringArray(a) => Value::from(a.clone()),
        AttributeValue::IntArray(a) => Value::from(a.clone()),
        AttributeValue::FloatArray(a) => Value::from(a.clone()),
        AttributeValue::BoolArray(a) => Value::from(a.clone()),
    }
}

fn json_to_attr(v: &Value) -> Option<AttributeValue> {
    Some(match v {
        Value::String(s) => AttributeValue::String(s.clone()),
        Value::Bool(b) => AttributeValue::Bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => AttributeValue::Int(i),
            None => AttributeValue::Float(n.as_f64()?),
        },
        Value::Null => return None,
        other => AttributeValue::String(other.to_string()),
    })
}

struct Lookup<'a> {
    sources: Vec<&'a dyn AttrSource>,
}

impl Lookup<'_> {
    fn value(&self, keys: &[String]) -> Option<Value> {
        keys.iter()
            .find_map(|k| self.one(k))
            .filter(|v| !matches!(v, Value::String(s) if s.is_empty()))
    }

    /// One key. `key#field` reads `field` of an attribute holding a JSON
    /// object (or a string encoding one).
    fn one(&self, key: &str) -> Option<Value> {
        match key.split_once('#') {
            None => self.sources.iter().find_map(|s| s.get_value(key)),
            Some((base, field)) => {
                let v = self.sources.iter().find_map(|s| s.get_value(base))?;
                let obj = match v {
                    Value::String(s) => serde_json::from_str::<Value>(&s).ok()?,
                    other => other,
                };
                obj.get(field).filter(|v| !v.is_null()).cloned()
            }
        }
    }

    fn text(&self, keys: &[String]) -> Option<String> {
        self.value(keys).and_then(|v| match v {
            Value::String(s) => Some(s),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        })
    }

    fn float(&self, keys: &[String]) -> Option<f64> {
        self.value(keys).and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        })
    }

    fn int(&self, keys: &[String]) -> Option<i64> {
        self.float(keys).map(|f| f.round() as i64)
    }

    fn mapped(&self, m: &Mapped) -> Option<String> {
        let raw = if m.from.is_empty() {
            None
        } else {
            self.text(&m.from)
        };
        match raw {
            Some(raw) => match m.map.get(&raw) {
                Some(v) => Some(v.clone()),
                None if m.strict => m.default.clone(),
                None => Some(raw),
            },
            None => m.default.clone(),
        }
    }

    fn uid(&self, keys: &[String]) -> Option<String> {
        if keys.is_empty() {
            return None;
        }
        let parts: Option<Vec<String>> = keys
            .iter()
            .map(|k| self.text(std::slice::from_ref(k)))
            .collect();
        parts.map(|p| p.join("/"))
    }
}

fn put(
    add: &mut Vec<(String, Value)>,
    attrs: &HashMap<String, AttributeValue>,
    key: &str,
    value: Option<Value>,
) {
    if let Some(v) = value {
        if !attrs.contains_key(key) && !add.iter().any(|(a, _)| a == key) {
            add.push((key.to_string(), v));
        }
    }
}

fn pattern_matches(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => p == name,
    })
}

fn any_prefix(prefixes: &[String], name: Option<&str>) -> bool {
    name.is_some_and(|n| prefixes.iter().any(|p| n.starts_with(p.as_str())))
}

/// What detection looks at.
struct Subject<'a> {
    service_name: Option<&'a str>,
    scope_name: Option<&'a str>,
    event_name: Option<&'a str>,
    metric_name: Option<&'a str>,
    span_name: Option<&'a str>,
    record: &'a dyn AttrSource,
    resource: &'a dyn AttrSource,
}

impl Detect {
    fn matches(&self, s: &Subject<'_>) -> bool {
        s.service_name
            .is_some_and(|n| self.service_name.iter().any(|x| x == n))
            || any_prefix(&self.service_name_prefix, s.service_name)
            || any_prefix(&self.event_prefix, s.event_name)
            || any_prefix(&self.metric_prefix, s.metric_name)
            || any_prefix(&self.span_name_prefix, s.span_name)
            || any_prefix(&self.scope_prefix, s.scope_name)
            || self.attribute_prefix.iter().any(|p| s.record.has_prefix(p))
            || self
                .resource_attribute_prefix
                .iter()
                .any(|p| s.resource.has_prefix(p))
    }
}

fn add_profile_name(attrs: &mut Attributes, name: &str) {
    match attrs.get_mut(PROFILE_ATTR) {
        Some(Value::String(s)) => {
            if !s.split(',').any(|n| n == name) {
                s.push(',');
                s.push_str(name);
            }
        }
        _ => {
            attrs.insert(PROFILE_ATTR.into(), Value::String(name.into()));
        }
    }
}

fn set_if_absent<T>(slot: &mut Option<T>, value: impl FnOnce() -> Option<T>) {
    if slot.is_none() {
        *slot = value();
    }
}

fn insert_if_absent(attrs: &mut Attributes, key: &str, value: Option<String>) {
    if let Some(v) = value {
        attrs.entry(key.to_string()).or_insert(Value::String(v));
    }
}

// ---------------------------------------------------------------------------
// Profile set
// ---------------------------------------------------------------------------

/// The profiles in effect, sorted by priority (highest first).
#[derive(Clone, Debug)]
pub struct ProfileSet {
    profiles: Vec<Profile>,
}

impl Default for ProfileSet {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ProfileSet {
    /// The built-in profiles.
    pub fn builtin() -> Self {
        let profiles = BUILTIN
            .iter()
            .map(|(name, text)| {
                Profile::from_toml(text)
                    .unwrap_or_else(|e| panic!("built-in profile {name} is invalid: {e}"))
            })
            .collect();
        Self::from_profiles(profiles)
    }

    /// No profiles (records are stored as they arrive).
    pub fn empty() -> Self {
        Self { profiles: vec![] }
    }

    /// A set of the given profiles.
    pub fn from_profiles(mut profiles: Vec<Profile>) -> Self {
        profiles.sort_by_key(|p| std::cmp::Reverse(p.priority));
        Self { profiles }
    }

    /// Add or replace (by name) the profiles in `*.toml` files of `dir`.
    pub fn load_dir(mut self, dir: &Path) -> Result<Self, String> {
        let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
        let mut paths: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        paths.sort();
        for path in paths {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {}", path.display(), e))?;
            let p = Profile::from_toml(&text).map_err(|e| format!("{}: {}", path.display(), e))?;
            self.profiles.retain(|q| q.name != p.name);
            self.profiles.push(p);
        }
        Ok(Self::from_profiles(self.profiles))
    }

    /// The profiles, highest priority first.
    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    /// A profile by name.
    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// Normalise one event in place.
    pub fn apply_event(&self, e: &mut EventRecord) {
        let mut name = e.event_name.clone().unwrap_or_default();
        let mut renamed: Option<String> = None;
        let attrs = std::mem::take(&mut e.attributes);
        let mut added = Attributes::new();
        {
            let body = Body(e.body.as_ref());
            let subject = Subject {
                service_name: e.service_name.as_deref(),
                scope_name: e.scope_name.as_deref(),
                event_name: e.event_name.as_deref(),
                metric_name: None,
                span_name: None,
                record: &attrs,
                resource: &e.resource_attributes,
            };
            let look = Lookup {
                sources: vec![&attrs, &e.resource_attributes, &body],
            };
            for p in &self.profiles {
                if !p.detect.matches(&subject) {
                    continue;
                }
                if let Some(n) = look.text(&p.event_name) {
                    name = n;
                    renamed = Some(name.clone());
                }
                let rule = p
                    .events
                    .iter()
                    .find(|r| pattern_matches(&r.patterns, &name));
                let f = match rule {
                    Some(r) => r.fields.or(&p.common),
                    None => p.common.clone(),
                };
                add_profile_name(&mut added, &p.name);
                set_if_absent(&mut e.harness, || p.harness.clone());
                if let Some(s) = &p.surface {
                    insert_if_absent(&mut added, SURFACE_ATTR, look.mapped(s));
                }
                set_if_absent(&mut e.session_id, || look.text(&f.session));
                set_if_absent(&mut e.turn_id, || look.text(&f.turn));
                set_if_absent(&mut e.model, || look.text(&f.model));
                set_if_absent(&mut e.tokens_in, || look.int(&f.tokens_in));
                set_if_absent(&mut e.tokens_out, || look.int(&f.tokens_out));
                set_if_absent(&mut e.tokens_cache_read, || look.int(&f.tokens_cache_read));
                set_if_absent(&mut e.tokens_cache_write, || {
                    look.int(&f.tokens_cache_write)
                });
                set_if_absent(&mut e.tokens_reasoning, || look.int(&f.tokens_reasoning));
                set_if_absent(&mut e.cost_usd, || look.float(&f.cost_usd));
                set_if_absent(&mut e.duration_ms, || look.float(&f.duration_ms));
                set_if_absent(&mut e.tool_name, || look.text(&f.tool_name));
                set_if_absent(&mut e.tool_decision, || {
                    f.decision.as_ref().and_then(|d| look.mapped(d))
                });
                set_if_absent(&mut e.event_uid, || {
                    look.uid(&f.uid).map(|u| format!("{}:{}", p.name, u))
                });
                if rule.is_some() {
                    insert_if_absent(
                        &mut added,
                        KIND_ATTR,
                        f.kind.as_ref().and_then(|k| look.mapped(k)),
                    );
                    if e.cost_usd.is_some() {
                        insert_if_absent(&mut added, COST_BASIS_ATTR, f.cost_basis.clone());
                    }
                }
            }
        }
        e.attributes = attrs;
        if renamed.is_some() {
            e.event_name = renamed;
        }
        for (k, v) in added {
            if k == PROFILE_ATTR {
                if let Value::String(names) = &v {
                    for n in names.split(',') {
                        add_profile_name(&mut e.attributes, n);
                    }
                }
            } else {
                e.attributes.entry(k).or_insert(v);
            }
        }
        if let Some(h) = &e.harness {
            e.attributes
                .entry(HARNESS_ATTR.into())
                .or_insert(Value::String(h.clone()));
        }
    }

    /// Normalise one metric data point in place.
    pub fn apply_metric(&self, m: &mut MetricRecord) {
        let attrs = std::mem::take(&mut m.attributes);
        let mut added = Attributes::new();
        {
            let subject = Subject {
                service_name: m.service_name.as_deref(),
                scope_name: m.scope_name.as_deref(),
                event_name: None,
                metric_name: Some(&m.metric),
                span_name: None,
                record: &attrs,
                resource: &m.resource_attributes,
            };
            let look = Lookup {
                sources: vec![&attrs, &m.resource_attributes],
            };
            for p in &self.profiles {
                if !p.detect.matches(&subject) {
                    continue;
                }
                add_profile_name(&mut added, &p.name);
                set_if_absent(&mut m.harness, || p.harness.clone());
                if let Some(s) = &p.surface {
                    insert_if_absent(&mut added, SURFACE_ATTR, look.mapped(s));
                }
                let rule = p
                    .metrics
                    .iter()
                    .find(|r| pattern_matches(&r.patterns, &m.metric));
                let session = rule
                    .map(|r| r.session.as_slice())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&p.common.session);
                let model = rule
                    .map(|r| r.model.as_slice())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&p.common.model);
                set_if_absent(&mut m.session_id, || look.text(session));
                set_if_absent(&mut m.model, || look.text(model));
                if let Some(r) = rule {
                    set_if_absent(&mut m.metric_type, || {
                        r.metric_type.as_ref().and_then(|t| look.mapped(t))
                    });
                    insert_if_absent(&mut added, METRIC_ATTR, r.canonical.clone());
                    insert_if_absent(&mut added, COST_BASIS_ATTR, r.cost_basis.clone());
                }
            }
        }
        m.attributes = attrs;
        for (k, v) in added {
            if k == PROFILE_ATTR {
                if let Value::String(names) = &v {
                    for n in names.split(',') {
                        add_profile_name(&mut m.attributes, n);
                    }
                }
            } else {
                m.attributes.entry(k).or_insert(v);
            }
        }
        if let Some(h) = &m.harness {
            m.attributes
                .entry(HARNESS_ATTR.into())
                .or_insert(Value::String(h.clone()));
        }
    }

    /// Normalise one span in place: canonical `gen_ai.*` / `agent.*`
    /// attributes are added where absent.
    pub fn apply_span(&self, span: &mut Span) {
        let service = span
            .resource
            .attributes
            .get("service.name")
            .and_then(|v| match v {
                AttributeValue::String(s) => Some(s.clone()),
                _ => None,
            });
        let mut applied: Vec<&str> = Vec::new();
        let mut add: Vec<(String, Value)> = Vec::new();
        {
            let attrs = &span.attributes;
            let resource = &span.resource.attributes;
            let subject = Subject {
                service_name: service.as_deref(),
                scope_name: None,
                event_name: None,
                metric_name: None,
                span_name: Some(&span.name),
                record: attrs,
                resource,
            };
            for p in &self.profiles {
                if !p.detect.matches(&subject) {
                    continue;
                }
                applied.push(&p.name);
                // Later profiles see what earlier ones added.
                let added: HashMap<String, AttributeValue> = add
                    .iter()
                    .filter_map(|(k, v)| json_to_attr(v).map(|a| (k.clone(), a)))
                    .collect();
                let look = Lookup {
                    sources: vec![attrs, &added, resource],
                };
                if let Some(h) = &p.harness {
                    put(
                        &mut add,
                        attrs,
                        HARNESS_ATTR,
                        Some(Value::String(h.clone())),
                    );
                }
                if let Some(s) = &p.surface {
                    put(
                        &mut add,
                        attrs,
                        SURFACE_ATTR,
                        look.mapped(s).map(Value::String),
                    );
                }
                for rule in &p.spans {
                    if !pattern_matches(&rule.patterns, &span.name) {
                        continue;
                    }
                    if !rule.when.is_empty() && look.value(&rule.when).is_none() {
                        continue;
                    }
                    for (target, from) in &rule.set {
                        put(&mut add, attrs, target, look.value(from));
                    }
                    if let Some(k) = &rule.kind {
                        put(
                            &mut add,
                            attrs,
                            KIND_ATTR,
                            look.mapped(k).map(Value::String),
                        );
                    }
                    if let Some(b) = &rule.cost_basis {
                        let has_cost = attrs.contains_key(COST_ATTR)
                            || add.iter().any(|(a, _)| a == COST_ATTR);
                        if has_cost {
                            put(
                                &mut add,
                                attrs,
                                COST_BASIS_ATTR,
                                Some(Value::String(b.clone())),
                            );
                        }
                    }
                }
            }
        }
        if applied.is_empty() {
            return;
        }
        for (k, v) in add {
            if let Some(a) = json_to_attr(&v) {
                span.attributes.insert(k, a);
            }
        }
        let names = applied.join(",");
        span.attributes
            .entry(PROFILE_ATTR.into())
            .or_insert(AttributeValue::String(names));
    }
}

#[cfg(test)]
mod tests;
