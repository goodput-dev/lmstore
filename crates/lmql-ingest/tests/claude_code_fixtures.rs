//! Golden OTLP payloads captured from Claude Code.
//!
//! `tests/fixtures/harness/claude-code/*.pb` are the raw OTLP/HTTP protobuf
//! bodies that Claude Code 2.1 exported for one `claude -p "say hi" --model
//! haiku` run, with `CLAUDE_CODE_ENABLE_TELEMETRY=1`, `OTEL_LOGS_EXPORTER=otlp`,
//! `OTEL_METRICS_EXPORTER=otlp` and `OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`.
//! `NNN_v1_logs.pb` was posted to `/v1/logs`, `NNN_v1_metrics.pb` to
//! `/v1/metrics`.
//!
//! Personal data was replaced with same-length placeholders, so the protobuf
//! stays valid:
//! - emails: `uuuu@example.com`
//! - UUIDs (account, organization, session, prompt): `00000000-0000-4000-8000-00000000000N`
//! - the hashed user id: `000...01`
//! - `user_`/`req_` ids: zeros
//!
//! Prompts are redacted by Claude Code itself (`<REDACTED>`).

use lmql_ingest::otlp::records::{convert_resource_logs, convert_resource_metrics, ProjectChoice};
use opentelemetry_proto::tonic::collector::{
    logs::v1::ExportLogsServiceRequest, metrics::v1::ExportMetricsServiceRequest,
};
use prost::Message;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn fixtures(signal: &str) -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/harness/claude-code");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&format!("_v1_{}.pb", signal)))
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "no {} fixtures in {}",
        signal,
        dir.display()
    );
    files
        .into_iter()
        .map(|p| std::fs::read(p).unwrap())
        .collect()
}

#[test]
fn claude_code_logs_become_named_events() {
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    let mut events = Vec::new();
    for body in fixtures("logs") {
        let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
        for rl in &request.resource_logs {
            events.extend(convert_resource_logs(rl, ProjectChoice::Fixed("cc")));
        }
    }
    for e in &events {
        *names
            .entry(e.event_name.clone().expect("every event is named"))
            .or_default() += 1;
        assert_eq!(e.project, "cc");
        assert_eq!(e.service_name.as_deref(), Some("claude-code"));
        assert!(e.attributes.contains_key("session.id"));
    }
    for name in [
        "claude_code.user_prompt",
        "claude_code.api_request",
        "claude_code.assistant_response",
    ] {
        assert_eq!(names.get(name), Some(&1), "{:?}", names);
    }

    let api = events
        .iter()
        .find(|e| e.event_name.as_deref() == Some("claude_code.api_request"))
        .unwrap();
    for key in [
        "model",
        "cost_usd",
        "input_tokens",
        "output_tokens",
        "duration_ms",
    ] {
        assert!(
            api.attributes.contains_key(key),
            "api_request lacks {}",
            key
        );
    }
    // Harness-specific columns are left to harness profiles (slice 2).
    assert_eq!(api.session_id, None);
    assert_eq!(api.cost_usd, None);

    // No personal data survived sanitization.
    let dump =
        serde_json::to_string(&events.iter().map(|e| &e.attributes).collect::<Vec<_>>()).unwrap();
    assert!(!dump.contains('@') || dump.contains("uuuu@example.com"));
}

#[test]
fn claude_code_metrics_are_delta_sums() {
    let mut points = Vec::new();
    for body in fixtures("metrics") {
        let request = ExportMetricsServiceRequest::decode(body.as_slice()).unwrap();
        for rm in &request.resource_metrics {
            points.extend(convert_resource_metrics(rm, ProjectChoice::Fixed("cc")));
        }
    }
    let names: std::collections::BTreeSet<&str> =
        points.iter().map(|p| p.metric.as_str()).collect();
    for name in [
        "claude_code.session.count",
        "claude_code.token.usage",
        "claude_code.cost.usage",
    ] {
        assert!(names.contains(name), "{:?}", names);
    }
    for p in &points {
        assert_eq!(p.kind, "sum");
        assert_eq!(p.temporality.as_deref(), Some("delta"));
        assert!(p.value.is_some());
    }
    let tokens: f64 = points
        .iter()
        .filter(|p| p.metric == "claude_code.token.usage")
        .filter_map(|p| p.value)
        .sum();
    assert!(tokens > 0.0);
    let types: std::collections::BTreeSet<String> = points
        .iter()
        .filter(|p| p.metric == "claude_code.token.usage")
        .filter_map(|p| {
            p.attributes
                .get("type")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .collect();
    assert!(
        types.contains("input") && types.contains("output"),
        "{:?}",
        types
    );
}

#[test]
fn claude_code_profile_fills_canonical_columns() {
    let profiles = lmql_ingest::ProfileSet::builtin();
    let mut events = Vec::new();
    for body in fixtures("logs") {
        let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
        for rl in &request.resource_logs {
            events.extend(convert_resource_logs(rl, ProjectChoice::Fixed("cc")));
        }
    }
    for e in &mut events {
        profiles.apply_event(e);
        assert_eq!(e.harness.as_deref(), Some("claude-code"));
        assert!(e.session_id.is_some(), "{:?}", e.event_name);
        assert!(e.event_uid.is_some());
    }
    let api = events
        .iter()
        .find(|e| e.event_name.as_deref() == Some("claude_code.api_request"))
        .unwrap();
    assert!(api.model.as_deref().unwrap().contains("haiku"));
    assert!(api.tokens_in.unwrap() > 0 && api.tokens_out.unwrap() > 0);
    assert!(api.cost_usd.unwrap() > 0.0);
    assert!(api.duration_ms.is_some());
    assert_eq!(api.attributes["agent.event.kind"], "llm_call");
    assert_eq!(api.attributes["agent.cost.basis"], "estimate");
    let session = api.session_id.clone();
    assert!(events.iter().all(|e| e.session_id == session));

    let mut points = Vec::new();
    for body in fixtures("metrics") {
        let request = ExportMetricsServiceRequest::decode(body.as_slice()).unwrap();
        for rm in &request.resource_metrics {
            points.extend(convert_resource_metrics(rm, ProjectChoice::Fixed("cc")));
        }
    }
    for p in &mut points {
        profiles.apply_metric(p);
        assert_eq!(p.harness.as_deref(), Some("claude-code"));
    }
    let tokens: Vec<_> = points
        .iter()
        .filter(|p| p.metric == "claude_code.token.usage")
        .collect();
    assert!(tokens
        .iter()
        .all(|p| p.attributes["agent.metric"] == "agent.tokens"));
    let types: std::collections::BTreeSet<_> = tokens
        .iter()
        .filter_map(|p| p.metric_type.clone())
        .collect();
    assert!(
        types.contains("input") && types.contains("output"),
        "{types:?}"
    );
    assert!(types
        .iter()
        .all(|t| ["input", "output", "cache_read", "cache_write"].contains(&t.as_str())));
}
