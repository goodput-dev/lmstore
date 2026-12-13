//! Prometheus counters for model calls, tokens, cost and tool decisions,
//! fed from records after profiles have filled the canonical fields
//! (`lmql_llm_*` and `lmql_tool_decisions_total` on `/metrics`).

use super::{COST_ATTR, HARNESS_ATTR, KIND_ATTR};
use lmql_core::metrics::{record_llm_usage, record_tool_decision, LlmUsage};
use lmql_core::{AttributeValue, Span};
use lmql_storage::EventRecord;

const UNKNOWN: &str = "unknown";

/// Agents that report every model call's usage on an event and can also send
/// spans for the same calls (Claude Code and Codex with `--traces`, Gemini
/// CLI, Qwen Code). Their usage is counted from the events only, as the
/// Sessions and Spend pages do, so a call is not counted twice.
const EVENT_USAGE_HARNESSES: &[&str] = &["claude-code", "codex", "gemini-cli", "qwen-code"];

fn text(v: Option<&AttributeValue>) -> Option<&str> {
    match v {
        Some(AttributeValue::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn int(v: Option<&AttributeValue>) -> Option<i64> {
    match v {
        Some(AttributeValue::Int(i)) => Some(*i),
        Some(AttributeValue::Float(f)) if f.is_finite() => Some(*f as i64),
        Some(AttributeValue::String(s)) => s.parse().ok(),
        _ => None,
    }
}

fn float(v: Option<&AttributeValue>) -> Option<f64> {
    match v {
        Some(AttributeValue::Float(f)) => Some(*f),
        Some(AttributeValue::Int(i)) => Some(*i as f64),
        Some(AttributeValue::String(s)) => s.parse().ok(),
        _ => None,
    }
}

/// Count a model-call span (`agent.event.kind = llm_call`). Agent and chain
/// spans, which repeat their children's usage, are not counted.
pub fn record_span(span: &Span) {
    let a = &span.attributes;
    if text(a.get(KIND_ATTR)) != Some("llm_call") {
        return;
    }
    let harness = text(a.get(HARNESS_ATTR))
        .or_else(|| text(span.resource.attributes.get("service.name")))
        .unwrap_or(UNKNOWN);
    if EVENT_USAGE_HARNESSES.contains(&harness) {
        return;
    }
    let model = text(a.get("gen_ai.request.model"))
        .or_else(|| text(a.get("gen_ai.response.model")))
        .unwrap_or(UNKNOWN);
    record_llm_usage(&LlmUsage {
        project: &span.project,
        harness,
        model,
        call: true,
        tokens_in: int(a.get("gen_ai.usage.input_tokens")),
        tokens_out: int(a.get("gen_ai.usage.output_tokens")),
        tokens_cache_read: int(a.get("gen_ai.usage.cache_read.input_tokens")),
        tokens_cache_write: int(a.get("gen_ai.usage.cache_write.input_tokens")),
        tokens_reasoning: int(a.get("gen_ai.usage.reasoning.output_tokens")),
        cost_usd: float(a.get(COST_ATTR)),
    });
}

/// Count a coding-agent event: model calls with their tokens, cost wherever
/// the agent reports it (Codex reports it on a separate turn-cost event),
/// and tool decisions.
pub fn record_event(e: &EventRecord) {
    let harness = e
        .harness
        .as_deref()
        .or(e.service_name.as_deref())
        .unwrap_or(UNKNOWN);
    let model = e.model.as_deref().unwrap_or(UNKNOWN);
    let call = e.attributes.get(KIND_ATTR).and_then(|v| v.as_str()) == Some("llm_call");
    if call || e.cost_usd.is_some() {
        let tokens = |v: Option<i64>| if call { v } else { None };
        record_llm_usage(&LlmUsage {
            project: &e.project,
            harness,
            model,
            call,
            tokens_in: tokens(e.tokens_in),
            tokens_out: tokens(e.tokens_out),
            tokens_cache_read: tokens(e.tokens_cache_read),
            tokens_cache_write: tokens(e.tokens_cache_write),
            tokens_reasoning: tokens(e.tokens_reasoning),
            cost_usd: e.cost_usd,
        });
    }
    if let Some(decision) = e.tool_decision.as_deref() {
        let tool = e.tool_name.as_deref().unwrap_or(UNKNOWN);
        record_tool_decision(&e.project, harness, tool, decision);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lmql_core::metrics::encode_metrics;

    fn llm_span(project: &str, harness: &str) -> Span {
        let mut s = Span::new("llm call", project);
        s.attributes
            .insert(KIND_ATTR.into(), AttributeValue::String("llm_call".into()));
        s.attributes
            .insert(HARNESS_ATTR.into(), AttributeValue::String(harness.into()));
        s.attributes.insert(
            "gen_ai.request.model".into(),
            AttributeValue::String("m".into()),
        );
        s.attributes
            .insert("gen_ai.usage.input_tokens".into(), AttributeValue::Int(10));
        s
    }

    #[test]
    fn spans_of_event_usage_agents_are_not_counted_twice() {
        record_span(&llm_span("p-usage-cc", "claude-code"));
        record_span(&llm_span("p-usage-copilot", "copilot"));
        let text = String::from_utf8(encode_metrics().unwrap()).unwrap();
        assert!(
            !text.contains("p-usage-cc"),
            "claude-code usage comes from its events"
        );
        assert!(text.contains(
            "lmql_llm_calls_total{harness=\"copilot\",model=\"m\",project=\"p-usage-copilot\"} 1"
        ));
    }
}
