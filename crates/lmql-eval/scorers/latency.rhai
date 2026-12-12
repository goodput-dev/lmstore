// Latency: performance band of the span duration.
//
// Ported from an earlier Goodput project's latency_analyzer plugin: the
// heuristics are unchanged (string trims, replaces and index_of fixed to
// Rhai's semantics); the hook is replaced by `score(span)`.
// `score` returns () when the span has nothing to score.

fn info() {
    #{ name: "latency", description: "Duration band: excellent (<100ms) to timeout risk (>=10s)", threshold: 0.6 }
}

fn score(span) {
    let ms = span.duration_ms;
    if ms < 0.0 { return (); }
    let category = "timeout_risk";
    let points = 0;
    if ms < 100.0 { category = "excellent"; points = 5; }
    else if ms < 500.0 { category = "good"; points = 4; }
    else if ms < 1000.0 { category = "fair"; points = 3; }
    else if ms < 3000.0 { category = "slow"; points = 2; }
    else if ms < 10000.0 { category = "very_slow"; points = 1; }
    #{ score: points.to_float() / 5.0, label: category, ms: ms }
}
