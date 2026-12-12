//! OTLP to lmql_core::Span conversion

use chrono::{DateTime, TimeZone, Utc};
use lmql_core::{
    AttributeValue, Resource, Span, SpanContext, SpanEvent, SpanId, SpanKind, SpanLink, SpanStatus,
    TraceId,
};
use opentelemetry_proto::tonic::{
    common::v1 as otlp_common, resource::v1 as otlp_resource, trace::v1 as otlp_trace,
};
use std::collections::HashMap;

/// Convert OTLP ResourceSpans to lmql_core::Span
/// Uses extract_project to determine project from resource attributes
pub fn convert_resource_spans(
    resource_spans: &otlp_trace::ResourceSpans,
    default_project: &str,
) -> Vec<Span> {
    let resource = convert_resource(resource_spans.resource.as_ref());

    // Extract project from resource attributes or use default
    let project = extract_project(&resource, default_project);

    resource_spans
        .scope_spans
        .iter()
        .flat_map(|scope_spans| {
            scope_spans
                .spans
                .iter()
                .filter_map(|otlp_span| convert_span(otlp_span, &resource, &project).ok())
        })
        .collect()
}

/// Convert OTLP ResourceSpans with an explicit project override
/// Used when project is explicitly provided via header
pub fn convert_resource_spans_with_project(
    resource_spans: &otlp_trace::ResourceSpans,
    project: &str,
) -> Vec<Span> {
    let resource = convert_resource(resource_spans.resource.as_ref());

    resource_spans
        .scope_spans
        .iter()
        .flat_map(|scope_spans| {
            scope_spans
                .spans
                .iter()
                .filter_map(|otlp_span| convert_span(otlp_span, &resource, project).ok())
        })
        .collect()
}

/// Convert a single OTLP span to lmql_core::Span
pub fn convert_span(
    otlp_span: &otlp_trace::Span,
    resource: &Resource,
    project: &str,
) -> Result<Span, ConversionError> {
    // Convert trace ID (must be exactly 16 bytes)
    let trace_id = convert_trace_id(&otlp_span.trace_id)?;

    // Convert span ID (must be exactly 8 bytes)
    let span_id = convert_span_id(&otlp_span.span_id)?;

    // Convert parent span ID (optional, check for zero)
    let parent_span_id = if otlp_span.parent_span_id.is_empty()
        || otlp_span.parent_span_id.iter().all(|&b| b == 0)
    {
        None
    } else {
        Some(convert_span_id(&otlp_span.parent_span_id)?)
    };

    // Convert timestamps
    let start_time = nanos_to_datetime(otlp_span.start_time_unix_nano);
    let end_time = nanos_to_datetime(otlp_span.end_time_unix_nano);

    // Convert span kind
    let kind = convert_span_kind(otlp_span.kind);

    // Convert status
    let status = convert_status(otlp_span.status.as_ref());

    // Convert attributes
    let attributes = convert_attributes(&otlp_span.attributes);

    // Convert events
    let events = convert_events(&otlp_span.events);

    // Convert links
    let links = convert_links(&otlp_span.links);

    // Build span context
    let context = SpanContext {
        trace_id,
        span_id,
        trace_flags: otlp_span.flags as u8,
        trace_state: otlp_span.trace_state.clone(),
    };

    Ok(Span {
        context,
        parent_span_id,
        name: otlp_span.name.clone(),
        kind,
        start_time,
        end_time,
        attributes,
        events,
        links,
        status,
        resource: resource.clone(),
        project: project.to_string(),
    })
}

/// Convert trace ID bytes to TraceId
fn convert_trace_id(bytes: &[u8]) -> Result<TraceId, ConversionError> {
    if bytes.len() != 16 {
        return Err(ConversionError::InvalidTraceIdLength { len: bytes.len() });
    }
    let mut arr = [0u8; 16];
    arr.copy_from_slice(bytes);
    Ok(TraceId::from_bytes(arr))
}

/// Convert span ID bytes to SpanId
fn convert_span_id(bytes: &[u8]) -> Result<SpanId, ConversionError> {
    if bytes.len() != 8 {
        return Err(ConversionError::InvalidSpanIdLength { len: bytes.len() });
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(bytes);
    Ok(SpanId::from_bytes(arr))
}

/// Convert nanoseconds to DateTime<Utc>
pub(crate) fn nanos_to_datetime(nanos: u64) -> DateTime<Utc> {
    let secs = (nanos / 1_000_000_000) as i64;
    let nsecs = (nanos % 1_000_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs)
        .single()
        .unwrap_or_else(Utc::now)
}

/// Convert OTLP span kind to SpanKind
fn convert_span_kind(kind: i32) -> SpanKind {
    match otlp_trace::span::SpanKind::try_from(kind) {
        Ok(otlp_trace::span::SpanKind::Internal) => SpanKind::Internal,
        Ok(otlp_trace::span::SpanKind::Server) => SpanKind::Server,
        Ok(otlp_trace::span::SpanKind::Client) => SpanKind::Client,
        Ok(otlp_trace::span::SpanKind::Producer) => SpanKind::Producer,
        Ok(otlp_trace::span::SpanKind::Consumer) => SpanKind::Consumer,
        _ => SpanKind::Internal,
    }
}

/// Convert OTLP status to SpanStatus
fn convert_status(status: Option<&otlp_trace::Status>) -> SpanStatus {
    match status {
        Some(s) => match otlp_trace::status::StatusCode::try_from(s.code) {
            Ok(otlp_trace::status::StatusCode::Ok) => SpanStatus::Ok,
            Ok(otlp_trace::status::StatusCode::Error) => SpanStatus::Error {
                message: s.message.clone(),
            },
            _ => SpanStatus::Unset,
        },
        None => SpanStatus::Unset,
    }
}

/// Convert OTLP KeyValue array to HashMap
fn convert_attributes(attrs: &[otlp_common::KeyValue]) -> HashMap<String, AttributeValue> {
    attrs
        .iter()
        .filter_map(|kv| {
            let value = kv.value.as_ref()?;
            let attr_value = convert_any_value(value)?;
            Some((kv.key.clone(), attr_value))
        })
        .collect()
}

/// Convert OTLP AnyValue to AttributeValue
fn convert_any_value(value: &otlp_common::AnyValue) -> Option<AttributeValue> {
    use otlp_common::any_value::Value;

    match &value.value {
        Some(Value::StringValue(s)) => Some(AttributeValue::String(s.clone())),
        Some(Value::IntValue(i)) => Some(AttributeValue::Int(*i)),
        Some(Value::DoubleValue(d)) => Some(AttributeValue::Float(*d)),
        Some(Value::BoolValue(b)) => Some(AttributeValue::Bool(*b)),
        Some(Value::ArrayValue(arr)) => convert_array_value(arr),
        Some(Value::KvlistValue(_)) => None, // Nested maps not supported
        // StringValueStrindex references the ProfilesDictionary string_table,
        // which is exclusive to the Profiling signal. Per the OTLP spec,
        // non-Profiling receivers must process as if the value were absent.
        Some(Value::StringValueStrindex(_)) => None,
        Some(Value::BytesValue(b)) => {
            // Convert bytes to hex string
            Some(AttributeValue::String(hex::encode(b)))
        }
        None => None,
    }
}

/// Convert OTLP ArrayValue to AttributeValue
fn convert_array_value(arr: &otlp_common::ArrayValue) -> Option<AttributeValue> {
    use otlp_common::any_value::Value;

    if arr.values.is_empty() {
        return Some(AttributeValue::StringArray(vec![]));
    }

    // Determine type from first element
    let first = arr.values.first()?.value.as_ref()?;

    match first {
        Value::StringValue(_) => {
            let strings: Vec<String> = arr
                .values
                .iter()
                .filter_map(|v| match &v.value {
                    Some(Value::StringValue(s)) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            Some(AttributeValue::StringArray(strings))
        }
        Value::IntValue(_) => {
            let ints: Vec<i64> = arr
                .values
                .iter()
                .filter_map(|v| match &v.value {
                    Some(Value::IntValue(i)) => Some(*i),
                    _ => None,
                })
                .collect();
            Some(AttributeValue::IntArray(ints))
        }
        Value::DoubleValue(_) => {
            let floats: Vec<f64> = arr
                .values
                .iter()
                .filter_map(|v| match &v.value {
                    Some(Value::DoubleValue(f)) => Some(*f),
                    _ => None,
                })
                .collect();
            Some(AttributeValue::FloatArray(floats))
        }
        Value::BoolValue(_) => {
            let bools: Vec<bool> = arr
                .values
                .iter()
                .filter_map(|v| match &v.value {
                    Some(Value::BoolValue(b)) => Some(*b),
                    _ => None,
                })
                .collect();
            Some(AttributeValue::BoolArray(bools))
        }
        _ => None,
    }
}

/// Convert OTLP Resource to lmql_core Resource
pub(crate) fn convert_resource(resource: Option<&otlp_resource::Resource>) -> Resource {
    match resource {
        Some(r) => Resource {
            attributes: convert_attributes(&r.attributes),
        },
        None => Resource::default(),
    }
}

/// Convert OTLP events to SpanEvents
fn convert_events(events: &[otlp_trace::span::Event]) -> Vec<SpanEvent> {
    events
        .iter()
        .map(|e| SpanEvent {
            name: e.name.clone(),
            timestamp: nanos_to_datetime(e.time_unix_nano),
            attributes: convert_attributes(&e.attributes),
        })
        .collect()
}

/// Convert OTLP links to SpanLinks
fn convert_links(links: &[otlp_trace::span::Link]) -> Vec<SpanLink> {
    links
        .iter()
        .filter_map(|l| {
            let trace_id = convert_trace_id(&l.trace_id).ok()?;
            let span_id = convert_span_id(&l.span_id).ok()?;
            Some(SpanLink {
                context: SpanContext {
                    trace_id,
                    span_id,
                    trace_flags: l.flags as u8,
                    trace_state: l.trace_state.clone(),
                },
                attributes: convert_attributes(&l.attributes),
            })
        })
        .collect()
}

/// Extract project identifier from resource or use default
pub(crate) fn extract_project(resource: &Resource, default: &str) -> String {
    // Try service.namespace first
    if let Some(AttributeValue::String(ns)) = resource.attributes.get("service.namespace") {
        if !ns.is_empty() {
            return ns.clone();
        }
    }

    // Try lmql.project attribute
    if let Some(AttributeValue::String(proj)) = resource.attributes.get("lmql.project") {
        if !proj.is_empty() {
            return proj.clone();
        }
    }

    // Fall back to service.name
    if let Some(name) = resource.service_name() {
        return name.to_string();
    }

    // Final fallback
    default.to_string()
}

/// Conversion error type
#[derive(Debug, thiserror::Error)]
pub enum ConversionError {
    #[error("invalid trace ID length: expected 16, got {len}")]
    InvalidTraceIdLength { len: usize },

    #[error("invalid span ID length: expected 8, got {len}")]
    InvalidSpanIdLength { len: usize },
}

// Hex encoding helper
mod hex {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";

    pub fn encode(bytes: &[u8]) -> String {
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
    fn test_convert_trace_id() {
        let bytes: Vec<u8> = (0..16).collect();
        let trace_id = convert_trace_id(&bytes).unwrap();
        assert!(trace_id.is_valid());
    }

    #[test]
    fn test_convert_trace_id_invalid_length() {
        let bytes = vec![1, 2, 3];
        let result = convert_trace_id(&bytes);
        assert!(result.is_err());
    }

    #[test]
    fn test_convert_span_id() {
        let bytes: Vec<u8> = (0..8).collect();
        let span_id = convert_span_id(&bytes).unwrap();
        assert!(span_id.is_valid());
    }

    #[test]
    fn test_nanos_to_datetime() {
        let nanos = 1_000_000_000u64; // 1 second
        let dt = nanos_to_datetime(nanos);
        assert_eq!(dt.timestamp(), 1);
    }

    #[test]
    fn test_convert_span_kind() {
        assert!(matches!(
            convert_span_kind(otlp_trace::span::SpanKind::Server as i32),
            SpanKind::Server
        ));
        assert!(matches!(
            convert_span_kind(otlp_trace::span::SpanKind::Client as i32),
            SpanKind::Client
        ));
    }

    #[test]
    fn test_convert_status() {
        let ok_status = otlp_trace::Status {
            code: otlp_trace::status::StatusCode::Ok as i32,
            message: String::new(),
        };
        assert!(matches!(convert_status(Some(&ok_status)), SpanStatus::Ok));

        let error_status = otlp_trace::Status {
            code: otlp_trace::status::StatusCode::Error as i32,
            message: "test error".to_string(),
        };
        assert!(matches!(
            convert_status(Some(&error_status)),
            SpanStatus::Error { .. }
        ));
    }

    #[test]
    fn test_convert_attributes() {
        use otlp_common::any_value::Value;

        let attrs = vec![
            otlp_common::KeyValue {
                key: "string_key".to_string(),
                key_strindex: 0,
                value: Some(otlp_common::AnyValue {
                    value: Some(Value::StringValue("test".to_string())),
                }),
            },
            otlp_common::KeyValue {
                key: "int_key".to_string(),
                key_strindex: 0,
                value: Some(otlp_common::AnyValue {
                    value: Some(Value::IntValue(42)),
                }),
            },
            otlp_common::KeyValue {
                key: "bool_key".to_string(),
                key_strindex: 0,
                value: Some(otlp_common::AnyValue {
                    value: Some(Value::BoolValue(true)),
                }),
            },
        ];

        let result = convert_attributes(&attrs);
        assert_eq!(result.len(), 3);
        assert!(matches!(
            result.get("string_key"),
            Some(AttributeValue::String(s)) if s == "test"
        ));
        assert!(matches!(
            result.get("int_key"),
            Some(AttributeValue::Int(42))
        ));
        assert!(matches!(
            result.get("bool_key"),
            Some(AttributeValue::Bool(true))
        ));
    }

    #[test]
    fn test_convert_span() {
        let otlp_span = otlp_trace::Span {
            trace_id: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
            span_id: vec![1, 2, 3, 4, 5, 6, 7, 8],
            parent_span_id: vec![],
            name: "test.operation".to_string(),
            kind: otlp_trace::span::SpanKind::Server as i32,
            start_time_unix_nano: 1_000_000_000,
            end_time_unix_nano: 2_000_000_000,
            attributes: vec![],
            events: vec![],
            links: vec![],
            status: Some(otlp_trace::Status {
                code: otlp_trace::status::StatusCode::Ok as i32,
                message: String::new(),
            }),
            trace_state: String::new(),
            flags: 0,
            dropped_attributes_count: 0,
            dropped_events_count: 0,
            dropped_links_count: 0,
        };

        let resource = Resource::new().with_attribute("service.name", "test-service");
        let span = convert_span(&otlp_span, &resource, "test-project").unwrap();

        assert_eq!(span.name, "test.operation");
        assert_eq!(span.project, "test-project");
        assert!(matches!(span.kind, SpanKind::Server));
        assert!(matches!(span.status, SpanStatus::Ok));
        assert!(span.parent_span_id.is_none());
    }

    #[test]
    fn test_extract_project() {
        // Test service.namespace
        let resource = Resource::new()
            .with_attribute("service.namespace", "my-namespace")
            .with_attribute("service.name", "my-service");
        assert_eq!(extract_project(&resource, "default"), "my-namespace");

        // Test lmql.project
        let resource = Resource::new().with_attribute("lmql.project", "custom-project");
        assert_eq!(extract_project(&resource, "default"), "custom-project");

        // Test service.name fallback
        let resource = Resource::new().with_attribute("service.name", "my-service");
        assert_eq!(extract_project(&resource, "default"), "my-service");

        // Test default fallback
        let resource = Resource::new();
        assert_eq!(extract_project(&resource, "default"), "default");
    }
}
