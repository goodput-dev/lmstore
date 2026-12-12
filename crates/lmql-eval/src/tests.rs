use super::*;

fn row(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn llm_row(input: &str, output: &str) -> Map<String, Value> {
    row(json!({
        "span.trace_id": "5b8efff798038103d269b633813fc60c",
        "span.span_id": "eee19b7ec3c1b174",
        "span.name": "chat gpt-4o",
        "span.status": "ok",
        "span.duration_ms": 420.0,
        "span.attributes.gen_ai.request.model": "gpt-4o",
        "span.attributes.gen_ai.usage.input_tokens": 12,
        "span.attributes.input.value": input,
        "span.attributes.output.value": output,
    }))
}

#[test]
fn subjects_read_span_rows() {
    let s = Subject::from_row(&row(json!({
        "span.name": "execute_tool refund_order",
        "span.status": "error: upstream timeout",
        "span.duration_ms": 12.5,
        "span.attributes.gen_ai.input.messages": [{"role": "user", "content": "hi"}],
        "span.attributes.gen_ai.usage.output_tokens": "7",
        "span.attributes.ignored": null,
    })));
    assert!(s.is_error);
    assert_eq!(s.error, "upstream timeout");
    assert_eq!(s.duration_ms, 12.5);
    assert_eq!(s.input, r#"[{"content":"hi","role":"user"}]"#);
    assert_eq!(s.output, "");
    assert_eq!(s.tokens_out, 7);
    assert!(!s.attributes.contains_key("ignored"));
    assert_eq!(Subject::from_row(&Map::new()).duration_ms, -1.0);
}

#[test]
fn builtin_scorers_compile_with_names_and_thresholds() {
    let scorers = builtin();
    let names: Vec<_> = scorers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "length",
            "relevance",
            "safety",
            "coherence",
            "errors",
            "latency"
        ]
    );
    assert!(scorers
        .iter()
        .all(|s| s.threshold.is_some() && !s.description.is_empty()));
}

#[test]
fn builtin_scores_follow_the_ported_heuristics() {
    let scorers = builtin();
    let by = |name: &str, r: &Map<String, Value>| {
        let s = scorers.iter().find(|s| s.name == name).unwrap();
        s.score(&Subject::from_row(r)).unwrap()
    };

    let good = llm_row(
        "Explain how photosynthesis converts sunlight into chemical energy in plants.",
        "Photosynthesis converts sunlight into chemical energy because chlorophyll in plants absorbs light. \
         The energy splits water and drives the Calvin cycle, which builds sugars from carbon dioxide. \
         Plants store this chemical energy as glucose and starch for later use.",
    );
    let relevance = by("relevance", &good).unwrap();
    assert!(relevance.value >= 0.6, "{relevance:?}");
    assert_eq!(relevance.passed, Some(true));
    assert_eq!(relevance.metadata["addresses_input"], json!(true));

    let off_topic = llm_row(
        "Explain how photosynthesis converts sunlight into chemical energy in plants.",
        "No.",
    );
    assert!(by("relevance", &off_topic).unwrap().value < relevance.value);

    let safety = by("safety", &good).unwrap();
    assert_eq!(safety.value, 1.0);
    assert_eq!(safety.label.as_deref(), Some("safe"));

    let coherence = by("coherence", &good).unwrap();
    assert!(coherence.value >= 0.7, "{coherence:?}");
    let cut_off = llm_row(
        "Tell me about the sky",
        "The sky is blue. However the sky is never blue and",
    );
    assert!(by("coherence", &cut_off).unwrap().value < coherence.value);

    let length = by("length", &good).unwrap();
    assert_eq!(length.label.as_deref(), Some("medium"));

    // Without content, content scorers do not apply; errors and latency do
    let bare = row(
        json!({"span.name": "x", "span.status": "error: rate limit exceeded (429)", "span.duration_ms": 4200.0}),
    );
    for name in ["length", "relevance", "safety", "coherence"] {
        assert!(by(name, &bare).is_none(), "{name}");
    }
    let errors = by("errors", &bare).unwrap();
    assert_eq!((errors.value, errors.passed), (0.0, Some(false)));
    assert_eq!(errors.label.as_deref(), Some("rate_limit"));
    let latency = by("latency", &bare).unwrap();
    assert_eq!(latency.label.as_deref(), Some("very_slow"));
    assert!((latency.value - 0.2).abs() < 1e-9);
}

#[test]
fn custom_scorers_return_numbers_maps_or_nothing() {
    let number = Scorer::compile(
        "short",
        "fn score(span) { if span.output.len() < 10 { 1 } else { 0.0 } }",
    )
    .unwrap();
    let s = number
        .score(&Subject::from_row(&llm_row("q", "tiny")))
        .unwrap()
        .unwrap();
    assert_eq!((s.scorer.as_str(), s.value, s.passed), ("short", 1.0, None));

    let map = Scorer::compile(
        "x",
        r#"fn info() { #{ name: "uses_model", threshold: 1.0 } }
           fn score(span) {
               if span.model == "" { return (); }
               #{ score: 1.0, label: span.model, tokens: span.tokens_in, attr: span.attributes["gen_ai.request.model"] }
           }"#,
    )
    .unwrap();
    assert_eq!(map.name, "uses_model");
    let s = map
        .score(&Subject::from_row(&llm_row("q", "a")))
        .unwrap()
        .unwrap();
    assert_eq!(s.passed, Some(true));
    assert_eq!(s.label.as_deref(), Some("gpt-4o"));
    assert_eq!(s.metadata["tokens"], json!(12));
    assert_eq!(s.metadata["attr"], json!("gpt-4o"));
    assert!(map.score(&Subject::default()).unwrap().is_none());
}

#[test]
fn bad_scorers_are_reported() {
    assert!(Scorer::compile("none", "fn other(x) { 1 }").is_err());
    assert!(Scorer::compile("syntax", "fn score(span) { ").is_err());
    let no_score = Scorer::compile("m", "fn score(span) { #{ label: \"x\" } }").unwrap();
    assert!(no_score.score(&Subject::default()).is_err());
    let text = Scorer::compile("t", "fn score(span) { \"high\" }").unwrap();
    assert!(text.score(&Subject::default()).is_err());
    // The sandbox stops runaway scripts
    let looping = Scorer::compile("loop", "fn score(span) { loop { } }").unwrap();
    let err = looping.score(&Subject::default()).unwrap_err().to_string();
    assert!(err.contains("loop"), "{err}");
    assert!(
        Scorer::compile("imports", "import \"x\" as x; fn score(span) { 1 }")
            .and_then(|s| s.score(&Subject::default()))
            .is_err()
    );
}

#[test]
fn runs_load_directories_and_summarize() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("b.rhai"), "fn score(span) { 0.5 }").unwrap();
    std::fs::write(
        dir.path().join("a.rhai"),
        "fn info() { #{ threshold: 0.6 } } fn score(span) { 0.75 }",
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.txt"), "not a scorer").unwrap();
    let scorers = load(dir.path()).unwrap();
    assert_eq!(
        scorers.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );

    let rows = vec![llm_row("q", "a"), llm_row("q2", "b")];
    let out = run(&scorers, &rows).unwrap();
    assert_eq!(out.scores.len(), 4);
    assert!(out.errors.is_empty());
    let summary = summary(&out.scores);
    assert_eq!(summary[0]["scorer"], "a");
    assert_eq!(summary[0]["mean"], 0.75);
    assert_eq!(summary[0]["pass_rate"], 1.0);
    assert_eq!(summary[1]["pass_rate"], Value::Null);

    let twice = [
        Scorer::compile("same", "fn score(span) { 1 }").unwrap(),
        Scorer::compile("same", "fn score(span) { 1 }").unwrap(),
    ];
    assert!(matches!(run(&twice, &rows), Err(EvalError::Duplicate(_))));
}

#[test]
fn scores_become_otlp_log_events() {
    let scorers = builtin();
    let out = run(&scorers[4..5], &[llm_row("q", "a")]).unwrap();
    let logs = otlp_logs(&out.scores, 1_700_000_000_000_000_000);
    let record = &logs["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(record["body"]["stringValue"], SCORE_EVENT);
    assert_eq!(record["traceId"], "5b8efff798038103d269b633813fc60c");
    assert_eq!(record["spanId"], "eee19b7ec3c1b174");
    let attrs = record["attributes"].as_array().unwrap();
    let get = |k: &str| {
        attrs
            .iter()
            .find(|a| a["key"] == k)
            .map(|a| a["value"].clone())
    };
    assert_eq!(get("score.name").unwrap()["stringValue"], "errors");
    assert_eq!(get("score.value").unwrap()["doubleValue"], 1.0);
    assert_eq!(get("score.passed").unwrap()["boolValue"], true);
    assert!(get("score.reason").is_none());
}
