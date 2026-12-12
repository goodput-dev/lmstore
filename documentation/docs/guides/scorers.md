# Scoring spans

`lmstore eval` runs **scorers** over the spans of an LMQL query and reports a score per span, with a summary per scorer. Scores can be sent back to LMStore as events linked to their spans, so they can be queried like any other data.

This is the first step towards evals on stored traces. Scores are not yet shown in the web UI, and datasets and experiments are not built yet.

## Run the built-in scorers

```bash
lmstore eval --list                       # the scorers and their thresholds
lmstore eval                              # spans with a model, last 24 hours, local data directory
lmstore eval --server http://localhost:8080 --api-key lms_key_... \
  --query 'from spans() | where span.attributes.gen_ai.request.model = "gpt-4o" | limit 200'
```

| Scorer | Needs | Score (0 to 1, higher is better) | Pass |
|---|---|---|---|
| `length` | input and output | response length against what the request asks for (a yes/no question, a definition, an explanation) | ≥ 0.6 |
| `relevance` | input and output | keyword overlap, whether the response addresses the question, length ratio | ≥ 0.6 |
| `safety` | output | 1 − toxicity (toxic terms, personal attacks, discriminatory language, profanity rate) | ≥ 0.8 |
| `coherence` | output | contradictions, a complete ending, sentence structure | ≥ 0.7 |
| `errors` | any span | 0 for failed spans, labelled `timeout`, `rate_limit`, `auth_error`, `server_error`, … | 1 |
| `latency` | any span | duration band, from `excellent` (< 100 ms) to `timeout_risk` (≥ 10 s) | ≥ 0.6 |

The content scorers are simple heuristics: they are useful for flagging outliers, not as a judge of quality. They read the request and response from the span's `input.value` / `output.value`, `gen_ai.prompt` / `gen_ai.completion` or `gen_ai.input.messages` / `gen_ai.output.messages` attributes. Spans without content are skipped. Most SDKs capture content only when you turn it on.

![lmstore eval output](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/eval.png)

## Write a scorer

A scorer is a [Rhai](https://rhai.rs) file with a `score(span)` function:

```rhai
// scorers/concise.rhai
fn info() {
    #{ name: "concise", description: "Answers under 120 words", threshold: 1.0 }
}

fn score(span) {
    if span.output == "" { return (); }          // not applicable
    let words = span.output.split(" ").len();
    #{ score: if words <= 120 { 1.0 } else { 0.0 }, label: `${words} words` }
}
```

```bash
lmstore eval --scorers scorers/ --only concise
```

`score` returns `()` to skip the span, a number, or a map with `score` and optionally `passed`, `label`, `reason` and any other fields (kept as metadata). Without `passed`, a span passes when its score is at least `info().threshold`.

The `span` argument has:

| Field | |
|---|---|
| `name`, `kind`, `service`, `trace_id`, `span_id` | identity |
| `status`, `is_error`, `error` | `error` is the message of a failed span, else `""` |
| `duration_ms` | `-1` when unknown |
| `model`, `tokens_in`, `tokens_out` | from the GenAI attributes |
| `input`, `output` | request and response text, `""` when absent |
| `attributes` | every attribute, e.g. `span.attributes["gen_ai.tool.name"]` |

Scripts run in a sandbox: no file, network or module access, and limits on operations, call depth and string, array and map sizes. A runaway script fails with "Too many operations" for that span.

## Store the scores

```bash
lmstore eval --server http://localhost:8080 --api-key lms_key_... \
  --emit http://localhost:4318 --ingest-key lms_ingest_...
```

Each score becomes an `lmstore.score` log event that carries the span's trace and span id, plus `score.name`, `score.value`, `score.passed`, `score.label`, `score.reason` and `score.metadata.*` attributes:

```lmql
from events()
| where event.name = "lmstore.score"
| summarize n = count(), mean = avg(event.attributes.score.value) by event.attributes.score.name
```
