use super::*;
use serde_json::json;

fn attrs(pairs: &[(&str, Value)]) -> Attributes {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

#[test]
fn builtin_profiles_parse_and_are_ordered() {
    let set = ProfileSet::builtin();
    assert_eq!(set.profiles().len(), BUILTIN.len());
    let prios: Vec<i32> = set.profiles().iter().map(|p| p.priority).collect();
    let mut sorted = prios.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(prios, sorted);
    for (file, _) in BUILTIN {
        assert!(
            set.get(file).is_some(),
            "profile name must match file {file}"
        );
    }
}

#[test]
fn unknown_keys_are_rejected() {
    let err = Profile::from_toml("name = \"x\"\n[detect]\nservice = [\"a\"]\n").unwrap_err();
    assert!(err.contains("unknown field"), "{err}");
}

#[test]
fn claude_code_api_request_fills_canonical_columns() {
    let mut e = EventRecord {
        event_name: Some("claude_code.api_request".into()),
        service_name: Some("claude-code".into()),
        attributes: attrs(&[
            ("session.id", json!("s1")),
            ("prompt.id", json!("p1")),
            ("event.sequence", json!(7)),
            ("event.timestamp", json!("2026-12-13T04:40:28.713Z")),
            ("model", json!("claude-haiku-4-5")),
            ("input_tokens", json!("12")),
            ("output_tokens", json!(5)),
            ("cache_read_tokens", json!(100)),
            ("cache_creation_tokens", json!(3)),
            ("cost_usd", json!(0.0012)),
            ("duration_ms", json!(850)),
        ]),
        resource_attributes: attrs(&[("service.name", json!("claude-code"))]),
        ..Default::default()
    };
    ProfileSet::builtin().apply_event(&mut e);
    assert_eq!(e.harness.as_deref(), Some("claude-code"));
    assert_eq!(e.session_id.as_deref(), Some("s1"));
    assert_eq!(e.turn_id.as_deref(), Some("p1"));
    assert_eq!(e.model.as_deref(), Some("claude-haiku-4-5"));
    assert_eq!(e.tokens_in, Some(12), "numeric strings are coerced");
    assert_eq!(e.tokens_out, Some(5));
    assert_eq!(e.tokens_cache_read, Some(100));
    assert_eq!(e.tokens_cache_write, Some(3));
    assert_eq!(e.cost_usd, Some(0.0012));
    assert_eq!(e.duration_ms, Some(850.0));
    assert_eq!(
        e.event_uid.as_deref(),
        Some("claude-code:s1/7/2026-12-13T04:40:28.713Z")
    );
    assert_eq!(e.attributes[KIND_ATTR], json!("llm_call"));
    assert_eq!(e.attributes[COST_BASIS_ATTR], json!("estimate"));
    assert_eq!(e.attributes[HARNESS_ATTR], json!("claude-code"));
    assert_eq!(e.attributes[SURFACE_ATTR], json!("cli"));
    assert_eq!(e.attributes[PROFILE_ATTR], json!("claude-code"));
    // originals are kept
    assert_eq!(e.attributes["input_tokens"], json!("12"));
}

#[test]
fn canonical_values_already_present_win() {
    let mut e = EventRecord {
        event_name: Some("claude_code.api_request".into()),
        service_name: Some("claude-code".into()),
        session_id: Some("given".into()),
        attributes: attrs(&[("session.id", json!("s1"))]),
        ..Default::default()
    };
    ProfileSet::builtin().apply_event(&mut e);
    assert_eq!(e.session_id.as_deref(), Some("given"));
}

#[test]
fn unmatched_records_are_untouched() {
    let mut e = EventRecord {
        event_name: Some("app.started".into()),
        service_name: Some("my-service".into()),
        attributes: attrs(&[("session.id", json!("s1"))]),
        ..Default::default()
    };
    let before = e.clone();
    ProfileSet::builtin().apply_event(&mut e);
    assert_eq!(e, before);
}

#[test]
fn tool_decisions_are_mapped() {
    let profile = Profile::from_toml(
        r#"
name = "t"
harness = "t"
[detect]
event_prefix = ["t."]
[[event]]
match = ["t.tool*"]
kind = { default = "tool_decision" }
tool_name = ["tool"]
decision = { from = ["decision"], map = { approved = "accept", denied = "reject" } }
"#,
    )
    .unwrap();
    let set = ProfileSet::from_profiles(vec![profile]);
    let mut e = EventRecord {
        event_name: Some("t.tool_decision".into()),
        attributes: attrs(&[("tool", json!("bash")), ("decision", json!("denied"))]),
        ..Default::default()
    };
    set.apply_event(&mut e);
    assert_eq!(e.tool_name.as_deref(), Some("bash"));
    assert_eq!(e.tool_decision.as_deref(), Some("reject"));
    assert_eq!(e.harness.as_deref(), Some("t"));
}

#[test]
fn metrics_get_canonical_names_and_types() {
    let mut m = MetricRecord {
        metric: "claude_code.token.usage".into(),
        service_name: Some("claude-code".into()),
        attributes: attrs(&[
            ("type", json!("cacheRead")),
            ("model", json!("claude-sonnet-4-5")),
            ("session.id", json!("s1")),
        ]),
        ..Default::default()
    };
    ProfileSet::builtin().apply_metric(&mut m);
    assert_eq!(m.harness.as_deref(), Some("claude-code"));
    assert_eq!(m.session_id.as_deref(), Some("s1"));
    assert_eq!(m.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(m.metric_type.as_deref(), Some("cache_read"));
    assert_eq!(m.attributes[METRIC_ATTR], json!("agent.tokens"));
}

fn span(name: &str, attrs: &[(&str, AttributeValue)]) -> Span {
    let mut s = Span::new(name, "p");
    for (k, v) in attrs {
        s.attributes.insert(k.to_string(), v.clone());
    }
    s
}

fn s(v: &str) -> AttributeValue {
    AttributeValue::String(v.into())
}

#[test]
fn openinference_spans_get_gen_ai_attributes() {
    let mut sp = span(
        "ChatOpenAI",
        &[
            ("openinference.span.kind", s("LLM")),
            ("llm.model_name", s("gpt-4o-mini")),
            ("llm.provider", s("openai")),
            ("llm.token_count.prompt", AttributeValue::Int(10)),
            ("llm.token_count.completion", AttributeValue::Int(4)),
            ("session.id", s("conv-1")),
        ],
    );
    ProfileSet::builtin().apply_span(&mut sp);
    let a = &sp.attributes;
    assert_eq!(a["gen_ai.request.model"], s("gpt-4o-mini"));
    assert_eq!(a["gen_ai.provider.name"], s("openai"));
    assert_eq!(a["gen_ai.usage.input_tokens"], AttributeValue::Int(10));
    assert_eq!(a["gen_ai.usage.output_tokens"], AttributeValue::Int(4));
    assert_eq!(a["gen_ai.conversation.id"], s("conv-1"));
    assert_eq!(a[KIND_ATTR], s("llm_call"));
    assert!(!a.contains_key(HARNESS_ATTR));
    assert_eq!(a[PROFILE_ATTR], s("openinference"));
}

#[test]
fn openinference_llm_span_without_usage_is_not_a_model_call() {
    // LlamaIndex wraps each call in an outer LLM span without token counts.
    let mut outer = span(
        "OpenAILike.chat",
        &[
            ("openinference.span.kind", s("LLM")),
            ("llm.model_name", s("gpt-4o-mini")),
        ],
    );
    ProfileSet::builtin().apply_span(&mut outer);
    assert_eq!(outer.attributes[KIND_ATTR], s("llm"));
    let mut tool = span("search", &[("openinference.span.kind", s("TOOL"))]);
    ProfileSet::builtin().apply_span(&mut tool);
    assert_eq!(tool.attributes[KIND_ATTR], s("tool"));
}

#[test]
fn openllmetry_old_usage_names_are_mapped() {
    let mut sp = span(
        "openai.chat",
        &[
            ("llm.request.type", s("chat")),
            ("gen_ai.system", s("OpenAI")),
            ("gen_ai.request.model", s("gpt-4o-mini")),
            ("gen_ai.usage.prompt_tokens", AttributeValue::Int(9)),
            ("gen_ai.usage.completion_tokens", AttributeValue::Int(3)),
            ("traceloop.association.properties.session_id", s("abc")),
        ],
    );
    ProfileSet::builtin().apply_span(&mut sp);
    let a = &sp.attributes;
    assert_eq!(a["gen_ai.usage.input_tokens"], AttributeValue::Int(9));
    assert_eq!(a["gen_ai.usage.output_tokens"], AttributeValue::Int(3));
    assert_eq!(a["gen_ai.conversation.id"], s("abc"));
    assert_eq!(a["gen_ai.provider.name"], s("OpenAI"));
    assert_eq!(a[KIND_ATTR], s("llm_call"));
    assert_eq!(a[PROFILE_ATTR], s("openllmetry,gen-ai-semconv"));
}

#[test]
fn vercel_ai_counts_only_provider_calls() {
    let usage = [
        ("ai.model.id", s("gpt-4o-mini")),
        ("ai.model.provider", s("openai.chat")),
        ("ai.usage.promptTokens", AttributeValue::Int(7)),
        ("ai.usage.completionTokens", AttributeValue::Int(2)),
        ("ai.telemetry.metadata.sessionId", s("chat-9")),
    ];
    let set = ProfileSet::builtin();
    let mut outer = span("ai.generateText", &usage);
    let mut inner = span("ai.generateText.doGenerate", &usage);
    set.apply_span(&mut outer);
    set.apply_span(&mut inner);
    assert_eq!(outer.attributes[KIND_ATTR], s("chain"));
    assert!(!outer.attributes.contains_key("gen_ai.usage.input_tokens"));
    assert_eq!(outer.attributes["gen_ai.conversation.id"], s("chat-9"));
    assert_eq!(inner.attributes[KIND_ATTR], s("llm_call"));
    assert_eq!(
        inner.attributes["gen_ai.usage.input_tokens"],
        AttributeValue::Int(7)
    );
    assert_eq!(inner.attributes["gen_ai.request.model"], s("gpt-4o-mini"));
}

#[test]
fn json_field_lookup() {
    let mut sp = span(
        "generation",
        &[
            ("langfuse.observation.type", s("generation")),
            (
                "langfuse.observation.usage_details",
                s(r#"{"input": 11, "output": 6}"#),
            ),
            ("langfuse.observation.cost_details", s(r#"{"total": 0.5}"#)),
        ],
    );
    ProfileSet::builtin().apply_span(&mut sp);
    assert_eq!(
        sp.attributes["gen_ai.usage.input_tokens"],
        AttributeValue::Int(11)
    );
    assert_eq!(sp.attributes[COST_ATTR], AttributeValue::Float(0.5));
    assert_eq!(sp.attributes[COST_BASIS_ATTR], s("estimate"));
    assert_eq!(sp.attributes[KIND_ATTR], s("llm_call"));
}

#[test]
fn plain_spans_are_untouched() {
    let mut sp = span("GET /", &[("http.method", s("GET"))]);
    let before = sp.attributes.clone();
    ProfileSet::builtin().apply_span(&mut sp);
    assert_eq!(sp.attributes, before);
}

#[test]
fn load_dir_replaces_builtins_by_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mine.toml"),
        "name = \"claude-code\"\nharness = \"custom\"\npriority = 100\n[detect]\nservice_name = [\"claude-code\"]\n",
    )
    .unwrap();
    let set = ProfileSet::builtin().load_dir(dir.path()).unwrap();
    assert_eq!(set.profiles().len(), BUILTIN.len());
    assert_eq!(
        set.get("claude-code").unwrap().harness.as_deref(),
        Some("custom")
    );
    std::fs::write(dir.path().join("bad.toml"), "nope").unwrap();
    assert!(ProfileSet::builtin().load_dir(dir.path()).is_err());
}

/// `claude --continue` starts a new process that reuses the session id and
/// counts `event.sequence` from 0 again: its events must not be dropped as
/// repeats of the first run's, while a retried export still is.
#[test]
fn claude_code_resumed_session_is_not_deduplicated_away() {
    let event = |seq: i64, ts: &str| {
        let mut e = EventRecord {
            event_name: Some("claude_code.user_prompt".into()),
            service_name: Some("claude-code".into()),
            attributes: attrs(&[
                ("session.id", json!("s1")),
                ("event.sequence", json!(seq)),
                ("event.timestamp", json!(ts)),
            ]),
            ..Default::default()
        };
        ProfileSet::builtin().apply_event(&mut e);
        e.event_uid.expect("claude code events get a uid")
    };
    let dedupe = Deduper::new(100);
    let first_run = event(5, "2026-12-13T04:40:23.646Z");
    let retry = event(5, "2026-12-13T04:40:23.646Z");
    let resumed = event(5, "2026-12-13T04:41:59.102Z");
    assert!(dedupe.first_time("p", &first_run));
    assert!(
        !dedupe.first_time("p", &retry),
        "a retried export is a repeat"
    );
    assert!(
        dedupe.first_time("p", &resumed),
        "a resumed session's event is new"
    );
}
