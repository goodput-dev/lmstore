//! Span data model aligned with OpenTelemetry
//!
//! See: https://opentelemetry.io/docs/specs/otel/trace/api/

use chrono::{DateTime, Utc};
use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// 128-bit trace identifier
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
#[archive(check_bytes)]
pub struct TraceId(pub [u8; 16]);

impl TraceId {
    /// Create a new random TraceId
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().into_bytes())
    }

    /// Create from bytes
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Get as bytes
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Check if this is a valid (non-zero) trace ID
    pub fn is_valid(&self) -> bool {
        self.0 != [0u8; 16]
    }
}

impl Default for TraceId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TraceId({})", hex::encode(self.0))
    }
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(self.0))
    }
}

/// 64-bit span identifier
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
#[archive(check_bytes)]
pub struct SpanId(pub [u8; 8]);

impl SpanId {
    /// Create a new random SpanId
    pub fn new() -> Self {
        use rand::Rng;
        let mut bytes = [0u8; 8];
        rand::thread_rng().fill(&mut bytes);
        Self(bytes)
    }

    /// Create from bytes
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        Self(bytes)
    }

    /// Get as bytes
    pub fn as_bytes(&self) -> &[u8; 8] {
        &self.0
    }

    /// Check if this is a valid (non-zero) span ID
    pub fn is_valid(&self) -> bool {
        self.0 != [0u8; 8]
    }
}

impl Default for SpanId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SpanId({})", hex::encode(self.0))
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(self.0))
    }
}

/// Span context containing trace and span IDs
#[derive(
    Clone, Debug, PartialEq, Serialize, Deserialize, Archive, RkyvSerialize, RkyvDeserialize,
)]
#[archive(check_bytes)]
pub struct SpanContext {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub trace_flags: u8,
    pub trace_state: String,
}

impl SpanContext {
    pub fn new(trace_id: TraceId, span_id: SpanId) -> Self {
        Self {
            trace_id,
            span_id,
            trace_flags: 0,
            trace_state: String::new(),
        }
    }
}

/// Span kind as defined by OpenTelemetry
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
#[archive(check_bytes)]
pub enum SpanKind {
    /// Internal operation
    #[default]
    Internal,
    /// Server-side handling of a request
    Server,
    /// Client-side of a request to a remote service
    Client,
    /// Producer of an async message
    Producer,
    /// Consumer of an async message
    Consumer,
}

impl fmt::Display for SpanKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpanKind::Internal => write!(f, "internal"),
            SpanKind::Server => write!(f, "server"),
            SpanKind::Client => write!(f, "client"),
            SpanKind::Producer => write!(f, "producer"),
            SpanKind::Consumer => write!(f, "consumer"),
        }
    }
}

/// Span status
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Archive,
    RkyvSerialize,
    RkyvDeserialize,
)]
#[archive(check_bytes)]
pub enum SpanStatus {
    /// The default status
    #[default]
    Unset,
    /// The operation completed successfully
    Ok,
    /// The operation contained an error
    Error { message: String },
}

impl fmt::Display for SpanStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpanStatus::Unset => write!(f, "unset"),
            SpanStatus::Ok => write!(f, "ok"),
            SpanStatus::Error { message } => write!(f, "error: {}", message),
        }
    }
}

/// Attribute value types
#[derive(
    Clone, Debug, PartialEq, Serialize, Deserialize, Archive, RkyvSerialize, RkyvDeserialize,
)]
#[archive(check_bytes)]
pub enum AttributeValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    StringArray(Vec<String>),
    IntArray(Vec<i64>),
    FloatArray(Vec<f64>),
    BoolArray(Vec<bool>),
}

impl From<String> for AttributeValue {
    fn from(s: String) -> Self {
        AttributeValue::String(s)
    }
}

impl From<&str> for AttributeValue {
    fn from(s: &str) -> Self {
        AttributeValue::String(s.to_string())
    }
}

impl From<i64> for AttributeValue {
    fn from(i: i64) -> Self {
        AttributeValue::Int(i)
    }
}

impl From<f64> for AttributeValue {
    fn from(f: f64) -> Self {
        AttributeValue::Float(f)
    }
}

impl From<bool> for AttributeValue {
    fn from(b: bool) -> Self {
        AttributeValue::Bool(b)
    }
}

/// An event within a span
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpanEvent {
    pub name: String,
    pub timestamp: DateTime<Utc>,
    pub attributes: HashMap<String, AttributeValue>,
}

impl SpanEvent {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            timestamp: Utc::now(),
            attributes: HashMap::new(),
        }
    }

    pub fn with_attribute(
        mut self,
        key: impl Into<String>,
        value: impl Into<AttributeValue>,
    ) -> Self {
        self.attributes.insert(key.into(), value.into());
        self
    }
}

/// A link to another span
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpanLink {
    pub context: SpanContext,
    pub attributes: HashMap<String, AttributeValue>,
}

impl SpanLink {
    pub fn new(context: SpanContext) -> Self {
        Self {
            context,
            attributes: HashMap::new(),
        }
    }
}

/// Resource attributes (service metadata)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    pub attributes: HashMap<String, AttributeValue>,
}

impl Resource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_attribute(
        mut self,
        key: impl Into<String>,
        value: impl Into<AttributeValue>,
    ) -> Self {
        self.attributes.insert(key.into(), value.into());
        self
    }

    /// Get the service name from resource attributes
    pub fn service_name(&self) -> Option<&str> {
        match self.attributes.get("service.name") {
            Some(AttributeValue::String(s)) => Some(s),
            _ => None,
        }
    }
}

/// A span representing a single operation within a trace
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Span {
    /// Span context (trace_id, span_id)
    pub context: SpanContext,

    /// Parent span ID (if any)
    pub parent_span_id: Option<SpanId>,

    /// Span name
    pub name: String,

    /// Span kind
    pub kind: SpanKind,

    /// Start timestamp
    pub start_time: DateTime<Utc>,

    /// End timestamp
    pub end_time: DateTime<Utc>,

    /// Span attributes
    pub attributes: HashMap<String, AttributeValue>,

    /// Events within this span
    pub events: Vec<SpanEvent>,

    /// Links to other spans
    pub links: Vec<SpanLink>,

    /// Span status
    pub status: SpanStatus,

    /// Resource (service metadata)
    pub resource: Resource,

    /// Project/tenant identifier
    pub project: String,
}

impl Span {
    /// Create a new span
    pub fn new(name: impl Into<String>, project: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            context: SpanContext::new(TraceId::new(), SpanId::new()),
            parent_span_id: None,
            name: name.into(),
            kind: SpanKind::default(),
            start_time: now,
            end_time: now,
            attributes: HashMap::new(),
            events: Vec::new(),
            links: Vec::new(),
            status: SpanStatus::default(),
            resource: Resource::default(),
            project: project.into(),
        }
    }

    /// Get trace ID
    pub fn trace_id(&self) -> TraceId {
        self.context.trace_id
    }

    /// Get span ID
    pub fn span_id(&self) -> SpanId {
        self.context.span_id
    }

    /// Get duration in milliseconds
    pub fn duration_ms(&self) -> i64 {
        (self.end_time - self.start_time).num_milliseconds()
    }

    /// Check if this is a root span
    pub fn is_root(&self) -> bool {
        self.parent_span_id.is_none()
    }

    /// Add an attribute
    pub fn with_attribute(
        mut self,
        key: impl Into<String>,
        value: impl Into<AttributeValue>,
    ) -> Self {
        self.attributes.insert(key.into(), value.into());
        self
    }

    /// Set span context (trace_id and span_id)
    pub fn with_context(mut self, trace_id: TraceId, span_id: SpanId) -> Self {
        self.context = SpanContext::new(trace_id, span_id);
        self
    }

    /// Set parent span ID
    pub fn with_parent(mut self, parent: SpanId) -> Self {
        self.parent_span_id = Some(parent);
        self
    }

    /// Set span kind
    pub fn with_kind(mut self, kind: SpanKind) -> Self {
        self.kind = kind;
        self
    }

    /// Set start time
    pub fn with_start_time(mut self, time: DateTime<Utc>) -> Self {
        self.start_time = time;
        self
    }

    /// Set end time
    pub fn with_end_time(mut self, time: DateTime<Utc>) -> Self {
        self.end_time = time;
        self
    }

    /// Set resource
    pub fn with_resource(mut self, resource: Resource) -> Self {
        self.resource = resource;
        self
    }

    /// Add an event
    pub fn with_event(mut self, event: SpanEvent) -> Self {
        self.events.push(event);
        self
    }

    /// Set status to error
    pub fn with_error(mut self, message: impl Into<String>) -> Self {
        self.status = SpanStatus::Error {
            message: message.into(),
        };
        self
    }

    /// Set status to ok
    pub fn with_ok(mut self) -> Self {
        self.status = SpanStatus::Ok;
        self
    }

    /// Validate the span
    pub fn validate(&self) -> crate::Result<()> {
        if !self.context.trace_id.is_valid() {
            return Err(crate::Error::InvalidSpan {
                reason: "invalid trace_id".into(),
            });
        }
        if !self.context.span_id.is_valid() {
            return Err(crate::Error::InvalidSpan {
                reason: "invalid span_id".into(),
            });
        }
        if self.name.is_empty() {
            return Err(crate::Error::InvalidSpan {
                reason: "empty span name".into(),
            });
        }
        if self.project.is_empty() {
            return Err(crate::Error::InvalidSpan {
                reason: "empty project".into(),
            });
        }
        if self.end_time < self.start_time {
            return Err(crate::Error::InvalidSpan {
                reason: "end_time before start_time".into(),
            });
        }
        Ok(())
    }
}

// Hex encoding helper (since we can't add hex as a dependency easily)
mod hex {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";

    pub fn encode(bytes: impl AsRef<[u8]>) -> String {
        let bytes = bytes.as_ref();
        let mut result = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            result.push(HEX_CHARS[(byte >> 4) as usize] as char);
            result.push(HEX_CHARS[(byte & 0x0f) as usize] as char);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_span_creation() {
        let span = Span::new("test.operation", "test-project")
            .with_attribute("http.method", "GET")
            .with_attribute("http.status_code", 200i64);

        assert_eq!(span.name, "test.operation");
        assert_eq!(span.project, "test-project");
        assert!(span.context.trace_id.is_valid());
        assert!(span.context.span_id.is_valid());
        assert!(span.is_root());
    }

    #[test]
    fn test_span_validation() {
        let span = Span::new("test", "project");
        assert!(span.validate().is_ok());

        let mut invalid = span.clone();
        invalid.name = String::new();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn test_trace_id_display() {
        let id = TraceId([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(id.to_string(), "000102030405060708090a0b0c0d0e0f");
    }
}
