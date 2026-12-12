//! OTLP log records and metric data points to LMStore records
//! ([`EventRecord`], [`MetricRecord`]).
//!
//! Only generic fields are promoted here (times, project, service, event
//! name, severity, trace correlation, metric shape). Harness-specific
//! canonical columns (`session_id`, `model`, token counts, ...) stay unset;
//! harness profiles fill them in.

use chrono::{DateTime, Utc};
use lmql_storage::records::Attributes;
use lmql_storage::{EventRecord, MetricRecord};
use opentelemetry_proto::tonic::{
    common::v1 as otlp_common,
    logs::v1 as otlp_logs,
    metrics::v1::{self as otlp_metrics, metric::Data},
    resource::v1 as otlp_resource,
};
use serde_json::{json, Value};

use super::convert::{convert_resource, extract_project, nanos_to_datetime};

/// How the project of a batch is chosen.
#[derive(Clone, Copy, Debug)]
pub enum ProjectChoice<'a> {
    /// Use this project for every record (ingest key, or `x-lmql-project`).
    Fixed(&'a str),
    /// Derive it from resource attributes (`service.namespace`,
    /// `lmql.project`, `service.name`), else use the given default.
    FromResource(&'a str),
}

impl ProjectChoice<'_> {
    fn resolve(&self, resource: Option<&otlp_resource::Resource>) -> String {
        match self {
            ProjectChoice::Fixed(p) => p.to_string(),
            ProjectChoice::FromResource(default) => {
                extract_project(&convert_resource(resource), default)
            }
        }
    }
}

/// Convert an OTLP `AnyValue` to JSON. Key/value lists become objects,
/// bytes become hex strings, non-finite doubles become strings.
pub fn any_value_to_json(value: &otlp_common::AnyValue) -> Value {
    use otlp_common::any_value::Value as V;
    match &value.value {
        None => Value::Null,
        Some(V::StringValue(s)) => Value::String(s.clone()),
        Some(V::BoolValue(b)) => Value::Bool(*b),
        Some(V::IntValue(i)) => json!(i),
        Some(V::DoubleValue(d)) => f64_to_json(*d),
        Some(V::BytesValue(b)) => Value::String(to_hex(b)),
        Some(V::ArrayValue(a)) => Value::Array(a.values.iter().map(any_value_to_json).collect()),
        Some(V::KvlistValue(kv)) => Value::Object(
            kv.values
                .iter()
                .map(|kv| {
                    let v = kv.value.as_ref().map_or(Value::Null, any_value_to_json);
                    (kv.key.clone(), v)
                })
                .collect(),
        ),
        // Profiles-only string table reference: treat as absent (OTLP spec).
        Some(V::StringValueStrindex(_)) => Value::Null,
    }
}

fn f64_to_json(d: f64) -> Value {
    serde_json::Number::from_f64(d)
        .map(Value::Number)
        .unwrap_or_else(|| Value::String(d.to_string()))
}

/// Convert OTLP attributes to a JSON attribute map.
pub fn attributes_to_json(attrs: &[otlp_common::KeyValue]) -> Attributes {
    attrs
        .iter()
        .map(|kv| {
            let v = kv.value.as_ref().map_or(Value::Null, any_value_to_json);
            (kv.key.clone(), v)
        })
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Hex id, or None for empty / all-zero ids.
fn id_hex(bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty() && bytes.iter().any(|&b| b != 0)).then(|| to_hex(bytes))
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

fn time_or_none(nanos: u64) -> Option<DateTime<Utc>> {
    (nanos != 0).then(|| nanos_to_datetime(nanos))
}

fn service_name(resource: &Attributes) -> Option<String> {
    resource
        .get("service.name")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn scope_name(scope: Option<&otlp_common::InstrumentationScope>) -> Option<String> {
    scope.and_then(|s| non_empty(&s.name))
}

/// Severity name of an OTLP severity number (1–24).
fn severity_name(number: i32) -> Option<&'static str> {
    Some(match number {
        1..=4 => "TRACE",
        5..=8 => "DEBUG",
        9..=12 => "INFO",
        13..=16 => "WARN",
        17..=20 => "ERROR",
        21..=24 => "FATAL",
        _ => return None,
    })
}

/// Whether a string body looks like an event name rather than a message.
fn is_name_like(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_whitespace)
}

/// The event name of a log record: the `event_name` field, else the
/// `event.name` attribute, else a name-like string body. A body that is the
/// namespaced form of the attribute (`claude_code.api_request` for
/// `api_request`) wins over the attribute.
fn event_name(record: &otlp_logs::LogRecord, attributes: &Attributes) -> Option<String> {
    if !record.event_name.is_empty() {
        return Some(record.event_name.clone());
    }
    let body = match record.body.as_ref().and_then(|b| b.value.as_ref()) {
        Some(otlp_common::any_value::Value::StringValue(s)) if is_name_like(s) => Some(s.as_str()),
        _ => None,
    };
    let attr = attributes
        .get("event.name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match (attr, body) {
        (Some(attr), Some(body)) if body.ends_with(&format!(".{}", attr)) => Some(body.into()),
        (Some(attr), _) => Some(attr.to_string()),
        (None, Some(body)) => Some(body.to_string()),
        (None, None) => None,
    }
}

/// Convert one `ResourceLogs` to event records.
pub fn convert_resource_logs(
    resource_logs: &otlp_logs::ResourceLogs,
    project: ProjectChoice<'_>,
) -> Vec<EventRecord> {
    let resource = resource_logs.resource.as_ref();
    let project = project.resolve(resource);
    let resource_attributes = resource
        .map(|r| attributes_to_json(&r.attributes))
        .unwrap_or_default();
    let service = service_name(&resource_attributes);
    let now = Utc::now();

    let mut out = Vec::new();
    for scope_logs in &resource_logs.scope_logs {
        let scope = scope_name(scope_logs.scope.as_ref());
        for record in &scope_logs.log_records {
            let attributes = attributes_to_json(&record.attributes);
            let observed_time = time_or_none(record.observed_time_unix_nano);
            let time = time_or_none(record.time_unix_nano)
                .or(observed_time)
                .unwrap_or(now);
            let severity = non_empty(&record.severity_text)
                .or_else(|| severity_name(record.severity_number).map(str::to_string));
            out.push(EventRecord {
                time,
                observed_time,
                project: project.clone(),
                service_name: service.clone(),
                scope_name: scope.clone(),
                event_name: event_name(record, &attributes),
                severity,
                severity_number: (record.severity_number != 0).then_some(record.severity_number),
                trace_id: id_hex(&record.trace_id),
                span_id: id_hex(&record.span_id),
                attributes,
                resource_attributes: resource_attributes.clone(),
                body: record.body.as_ref().map(any_value_to_json),
                ..Default::default()
            });
        }
    }
    out
}

fn temporality_name(t: i32) -> Option<String> {
    match otlp_metrics::AggregationTemporality::try_from(t) {
        Ok(otlp_metrics::AggregationTemporality::Delta) => Some("delta".into()),
        Ok(otlp_metrics::AggregationTemporality::Cumulative) => Some("cumulative".into()),
        _ => None,
    }
}

/// Convert one `ResourceMetrics` to metric records, one per data point.
pub fn convert_resource_metrics(
    resource_metrics: &otlp_metrics::ResourceMetrics,
    project: ProjectChoice<'_>,
) -> Vec<MetricRecord> {
    let resource = resource_metrics.resource.as_ref();
    let project = project.resolve(resource);
    let resource_attributes = resource
        .map(|r| attributes_to_json(&r.attributes))
        .unwrap_or_default();
    let service = service_name(&resource_attributes);
    let now = Utc::now();

    let mut out = Vec::new();
    for scope_metrics in &resource_metrics.scope_metrics {
        let scope = scope_name(scope_metrics.scope.as_ref());
        for metric in &scope_metrics.metrics {
            let base = |kind: &str,
                        temporality: Option<String>,
                        attrs: &[otlp_common::KeyValue],
                        start: u64,
                        time: u64| MetricRecord {
                time: time_or_none(time).unwrap_or(now),
                start_time: time_or_none(start),
                project: project.clone(),
                service_name: service.clone(),
                scope_name: scope.clone(),
                metric: metric.name.clone(),
                description: non_empty(&metric.description),
                unit: non_empty(&metric.unit),
                kind: kind.to_string(),
                temporality,
                attributes: attributes_to_json(attrs),
                resource_attributes: resource_attributes.clone(),
                ..Default::default()
            };
            let number = |p: &otlp_metrics::NumberDataPoint| {
                use otlp_metrics::number_data_point::Value as N;
                match p.value {
                    Some(N::AsDouble(d)) => Some(d),
                    Some(N::AsInt(i)) => Some(i as f64),
                    None => None,
                }
            };
            match &metric.data {
                Some(Data::Gauge(g)) => {
                    for p in &g.data_points {
                        let mut r = base(
                            "gauge",
                            None,
                            &p.attributes,
                            p.start_time_unix_nano,
                            p.time_unix_nano,
                        );
                        r.value = number(p);
                        out.push(r);
                    }
                }
                Some(Data::Sum(s)) => {
                    for p in &s.data_points {
                        let mut r = base(
                            "sum",
                            temporality_name(s.aggregation_temporality),
                            &p.attributes,
                            p.start_time_unix_nano,
                            p.time_unix_nano,
                        );
                        r.is_monotonic = Some(s.is_monotonic);
                        r.value = number(p);
                        out.push(r);
                    }
                }
                Some(Data::Histogram(h)) => {
                    for p in &h.data_points {
                        let mut r = base(
                            "histogram",
                            temporality_name(h.aggregation_temporality),
                            &p.attributes,
                            p.start_time_unix_nano,
                            p.time_unix_nano,
                        );
                        r.count = Some(p.count as i64);
                        r.sum = p.sum;
                        r.min = p.min;
                        r.max = p.max;
                        r.bucket_counts = Some(p.bucket_counts.clone());
                        r.explicit_bounds = Some(p.explicit_bounds.clone());
                        out.push(r);
                    }
                }
                Some(Data::ExponentialHistogram(h)) => {
                    for p in &h.data_points {
                        let mut r = base(
                            "exponential_histogram",
                            temporality_name(h.aggregation_temporality),
                            &p.attributes,
                            p.start_time_unix_nano,
                            p.time_unix_nano,
                        );
                        r.count = Some(p.count as i64);
                        r.sum = p.sum;
                        r.min = p.min;
                        r.max = p.max;
                        let buckets = |b: &Option<
                            otlp_metrics::exponential_histogram_data_point::Buckets,
                        >| {
                            b.as_ref().map(
                                |b| json!({ "offset": b.offset, "bucket_counts": b.bucket_counts }),
                            )
                        };
                        r.raw = Some(json!({
                            "scale": p.scale,
                            "zero_count": p.zero_count,
                            "zero_threshold": f64_to_json(p.zero_threshold),
                            "positive": buckets(&p.positive),
                            "negative": buckets(&p.negative),
                        }));
                        out.push(r);
                    }
                }
                Some(Data::Summary(s)) => {
                    for p in &s.data_points {
                        let mut r = base(
                            "summary",
                            None,
                            &p.attributes,
                            p.start_time_unix_nano,
                            p.time_unix_nano,
                        );
                        r.count = Some(p.count as i64);
                        r.sum = Some(p.sum);
                        r.raw = Some(json!({
                            "quantile_values": p
                                .quantile_values
                                .iter()
                                .map(|q| json!({
                                    "quantile": f64_to_json(q.quantile),
                                    "value": f64_to_json(q.value),
                                }))
                                .collect::<Vec<_>>()
                        }));
                        out.push(r);
                    }
                }
                None => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use otlp_common::{any_value, AnyValue, KeyValue};

    fn kv(key: &str, value: any_value::Value) -> KeyValue {
        KeyValue {
            key: key.into(),
            key_strindex: 0,
            value: Some(AnyValue { value: Some(value) }),
        }
    }

    fn s(v: &str) -> any_value::Value {
        any_value::Value::StringValue(v.into())
    }

    fn resource(attrs: Vec<KeyValue>) -> Option<otlp_resource::Resource> {
        Some(otlp_resource::Resource {
            attributes: attrs,
            dropped_attributes_count: 0,
            entity_refs: vec![],
        })
    }

    fn log(body: Option<&str>, attrs: Vec<KeyValue>) -> otlp_logs::LogRecord {
        otlp_logs::LogRecord {
            time_unix_nano: 1_700_000_000_000_000_000,
            observed_time_unix_nano: 1_700_000_001_000_000_000,
            severity_number: 9,
            severity_text: String::new(),
            body: body.map(|b| AnyValue { value: Some(s(b)) }),
            attributes: attrs,
            dropped_attributes_count: 0,
            flags: 0,
            trace_id: vec![],
            span_id: vec![0; 8],
            event_name: String::new(),
        }
    }

    fn resource_logs(records: Vec<otlp_logs::LogRecord>) -> otlp_logs::ResourceLogs {
        otlp_logs::ResourceLogs {
            resource: resource(vec![kv("service.name", s("claude-code"))]),
            scope_logs: vec![otlp_logs::ScopeLogs {
                scope: Some(otlp_common::InstrumentationScope {
                    name: "com.anthropic.claude_code.events".into(),
                    ..Default::default()
                }),
                log_records: records,
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        }
    }

    #[test]
    fn log_record_to_event() {
        let rl = resource_logs(vec![log(
            Some("claude_code.api_request"),
            vec![
                kv("event.name", s("api_request")),
                kv("input_tokens", any_value::Value::IntValue(12)),
                kv(
                    "nested",
                    any_value::Value::KvlistValue(otlp_common::KeyValueList {
                        values: vec![kv("a", any_value::Value::BoolValue(true))],
                    }),
                ),
            ],
        )]);
        let events = convert_resource_logs(&rl, ProjectChoice::FromResource("default"));
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(e.project, "claude-code");
        assert_eq!(e.service_name.as_deref(), Some("claude-code"));
        assert_eq!(
            e.scope_name.as_deref(),
            Some("com.anthropic.claude_code.events")
        );
        assert_eq!(e.event_name.as_deref(), Some("claude_code.api_request"));
        assert_eq!(e.severity.as_deref(), Some("INFO"));
        assert_eq!(e.severity_number, Some(9));
        assert_eq!(e.span_id, None, "all-zero ids are absent");
        assert_eq!(e.attributes["input_tokens"], json!(12));
        assert_eq!(e.attributes["nested"], json!({"a": true}));
        assert_eq!(e.body, Some(json!("claude_code.api_request")));
        assert_eq!(e.time.timestamp(), 1_700_000_000);
        assert_eq!(e.observed_time.unwrap().timestamp(), 1_700_000_001);
        // Canonical columns are left to harness profiles
        assert!(e.session_id.is_none() && e.cost_usd.is_none());
    }

    #[test]
    fn event_name_sources() {
        let name = |body: Option<&str>, attr: Option<&str>| {
            let attrs: Vec<KeyValue> = attr.map(|a| kv("event.name", s(a))).into_iter().collect();
            let rl = resource_logs(vec![log(body, attrs)]);
            convert_resource_logs(&rl, ProjectChoice::Fixed("p"))[0]
                .event_name
                .clone()
        };
        assert_eq!(
            name(Some("user logged in"), Some("login")),
            Some("login".into())
        );
        assert_eq!(name(Some("user logged in"), None), None);
        assert_eq!(name(Some("app.started"), None), Some("app.started".into()));
        assert_eq!(name(Some("other.thing"), Some("x")), Some("x".into()));
        assert_eq!(name(None, None), None);

        let mut record = log(Some("body"), vec![kv("event.name", s("attr"))]);
        record.event_name = "field".into();
        let rl = resource_logs(vec![record]);
        assert_eq!(
            convert_resource_logs(&rl, ProjectChoice::Fixed("p"))[0].event_name,
            Some("field".into())
        );
    }

    #[test]
    fn fixed_project_wins_over_resource() {
        let rl = resource_logs(vec![log(None, vec![])]);
        let events = convert_resource_logs(&rl, ProjectChoice::Fixed("team-a"));
        assert_eq!(events[0].project, "team-a");
    }

    #[test]
    fn metric_points() {
        use otlp_metrics::{number_data_point::Value as N, *};
        let point = |v: N| NumberDataPoint {
            attributes: vec![kv("type", s("input"))],
            start_time_unix_nano: 1_700_000_000_000_000_000,
            time_unix_nano: 1_700_000_060_000_000_000,
            value: Some(v),
            ..Default::default()
        };
        let rm = ResourceMetrics {
            resource: resource(vec![kv("service.name", s("svc"))]),
            scope_metrics: vec![ScopeMetrics {
                scope: None,
                metrics: vec![
                    Metric {
                        name: "tokens".into(),
                        unit: "tokens".into(),
                        data: Some(metric::Data::Sum(Sum {
                            data_points: vec![point(N::AsInt(100)), point(N::AsDouble(2.5))],
                            aggregation_temporality: AggregationTemporality::Delta as i32,
                            is_monotonic: true,
                        })),
                        ..Default::default()
                    },
                    Metric {
                        name: "latency".into(),
                        data: Some(metric::Data::Histogram(Histogram {
                            data_points: vec![HistogramDataPoint {
                                count: 3,
                                sum: Some(6.0),
                                bucket_counts: vec![1, 2],
                                explicit_bounds: vec![1.0],
                                time_unix_nano: 1,
                                ..Default::default()
                            }],
                            aggregation_temporality: AggregationTemporality::Cumulative as i32,
                        })),
                        ..Default::default()
                    },
                    Metric {
                        name: "temp".into(),
                        data: Some(metric::Data::Gauge(Gauge {
                            data_points: vec![point(N::AsDouble(-1.0))],
                        })),
                        ..Default::default()
                    },
                    Metric {
                        name: "exp".into(),
                        data: Some(metric::Data::ExponentialHistogram(ExponentialHistogram {
                            data_points: vec![ExponentialHistogramDataPoint {
                                count: 2,
                                scale: 3,
                                positive: Some(exponential_histogram_data_point::Buckets {
                                    offset: 1,
                                    bucket_counts: vec![2],
                                }),
                                ..Default::default()
                            }],
                            aggregation_temporality: AggregationTemporality::Delta as i32,
                        })),
                        ..Default::default()
                    },
                ],
                schema_url: String::new(),
            }],
            schema_url: String::new(),
        };
        let m = convert_resource_metrics(&rm, ProjectChoice::FromResource("default"));
        assert_eq!(m.len(), 5);
        assert_eq!(m[0].project, "svc");
        assert_eq!(
            (m[0].kind.as_str(), m[0].temporality.as_deref()),
            ("sum", Some("delta"))
        );
        assert_eq!(m[0].value, Some(100.0));
        assert_eq!(m[0].is_monotonic, Some(true));
        assert_eq!(m[0].attributes["type"], json!("input"));
        assert_eq!(m[0].unit.as_deref(), Some("tokens"));
        assert_eq!(m[0].start_time.unwrap().timestamp(), 1_700_000_000);
        assert_eq!(m[1].value, Some(2.5));
        assert_eq!(m[2].kind, "histogram");
        assert_eq!(m[2].temporality.as_deref(), Some("cumulative"));
        assert_eq!(
            (m[2].count, m[2].sum, m[2].value),
            (Some(3), Some(6.0), None)
        );
        assert_eq!(m[2].bucket_counts, Some(vec![1, 2]));
        assert_eq!((m[3].kind.as_str(), m[3].value), ("gauge", Some(-1.0)));
        assert_eq!(m[4].kind, "exponential_histogram");
        assert_eq!(m[4].raw.as_ref().unwrap()["scale"], json!(3));
    }
}
