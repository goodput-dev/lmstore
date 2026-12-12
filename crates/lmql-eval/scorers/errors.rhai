// Errors: 0 for failed spans, labelled with the kind of error.
//
// Ported from an earlier Goodput project's error_detector plugin: the
// heuristics are unchanged (string trims, replaces and index_of fixed to
// Rhai's semantics); the hook is replaced by `score(span)`.
// `score` returns () when the span has nothing to score.

// Detect error patterns in text
fn detect_error_type(text) {
    let text_lower = text.to_lower();

    if text_lower.contains("timeout") || text_lower.contains("timed out") {
        return "timeout";
    } else if text_lower.contains("rate limit") || text_lower.contains("429") {
        return "rate_limit";
    } else if text_lower.contains("authentication") || text_lower.contains("401") || text_lower.contains("403") {
        return "auth_error";
    } else if text_lower.contains("not found") || text_lower.contains("404") {
        return "not_found";
    } else if text_lower.contains("internal server") || text_lower.contains("500") || text_lower.contains("502") || text_lower.contains("503") {
        return "server_error";
    } else if text_lower.contains("invalid") || text_lower.contains("validation") {
        return "validation_error";
    } else if text_lower.contains("quota") || text_lower.contains("limit exceeded") {
        return "quota_exceeded";
    } else if text_lower.contains("connection") || text_lower.contains("network") {
        return "network_error";
    }

    return "unknown_error";
}

fn info() {
    #{ name: "errors", description: "0 for failed spans, 1 otherwise; failures are labelled by kind", threshold: 1.0 }
}

fn score(span) {
    if !span.is_error { return #{ score: 1.0, label: "ok" }; }
    #{ score: 0.0, label: detect_error_type(span.error), reason: span.error }
}
