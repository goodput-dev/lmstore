# AI/LLM Observability Use Cases

LMQL is purpose-built for debugging and monitoring AI/LLM applications. This section provides ready-to-use queries for common debugging scenarios.

## Quick Reference

| I want to... | Use Case | Key Query |
|--------------|----------|-----------|
| Find why an agent failed | [Root Cause Analysis](agent-root-cause.md) | Find first error in trace |
| Detect model fallbacks | [Fallback Detection](fallback-detection.md) | Primary -> fallback patterns |
| Debug slow responses | [Latency Analysis](latency-analysis.md) | Latency breakdown by component |
| Find tool retries | [Tool Call Failures](tool-call-failures.md) | Retry pattern detection |
| Correlate scores with behavior | [Score Regression](score-regression.md) | Score + pattern correlation |
| Detect unusual patterns | [Behavior Anomalies](behavior-anomalies.md) | Token spikes, empty responses |
| Alert on error spikes | [Streaming Alerts](streaming-alerts.md) | Real-time error rate alerts |

## Use Case Categories

### Reliability & Errors

Debug failures and understand error patterns in your AI systems.

<div class="grid cards" markdown>

-   **[Tool Call Failures](tool-call-failures.md)**

    Find and analyze tool call failures, retries, and abandonment patterns

-   **[Agent Root Cause Analysis](agent-root-cause.md)**

    Debug agent failures with structural analysis to find the root cause

</div>

### Model Behavior

Understand how your models behave in production.

<div class="grid cards" markdown>

-   **[Fallback Detection](fallback-detection.md)**

    Identify model fallback patterns (GPT-4 -> GPT-3.5) and their cost impact

-   **[Behavior Anomalies](behavior-anomalies.md)**

    Detect unusual model responses: token spikes, empty outputs, loops

</div>

### Performance

Optimize latency and correlate quality with trace patterns.

<div class="grid cards" markdown>

-   **[Latency Analysis](latency-analysis.md)**

    Break down prompt-to-response latency by component

-   **[Score Regression](score-regression.md)**

    Correlate evaluation scores with model/tool behavior patterns

</div>

### Operations

Real-time monitoring and alerting.

<div class="grid cards" markdown>

-   **[Streaming Alerts](streaming-alerts.md)**

    Set up real-time alerts on trace patterns using streaming mode

</div>

## Common Patterns

These patterns appear across multiple use cases and are worth understanding:

### Pattern 1: Sequence Detection with `match`

Find ordered sequences of events within traces:

```lmql
from spans(project = "my-project")
| toTraces
| match {
    a: span(span.name = "first.event")
    -> b: span(span.name = "second.event")
    within 30s
  }
```

### Pattern 2: Trace-Level Filtering

Filter entire traces based on span properties. `exists` takes the name of a
`let` span binding (see Pattern 4) and keeps traces containing at least one matching span:

```lmql
let has_error = span(span.status matches "^error");
from spans()
| toTraces
| where exists has_error
| where trace.span_count > 10
```

`span.status` is rendered as `ok`, `unset`, or `error: <message>`. Match failures with
`span.status matches "^error"` and successes with `not (span.status matches "^error")`
(most SDKs leave successful spans `unset` rather than `ok`). All fields are written with
their `span.` prefix, including inside `span(...)` patterns.

### Pattern 3: Aggregation by Time

Compute metrics over time windows:

```lmql
from spans()
| where span.start_time >= now() - 24h
| summarize
    requests = count(*),
    p95_latency = p95(span.duration_ms)
  by hour(span.start_time), span.resource.service_name
```

### Pattern 4: Reusable Patterns with `let`

Define named span predicates with `let` and test for them at the trace level
with `exists`:

```lmql
let slow_llm = span(span.name = "llm.completion" and span.duration_ms > 5000);
let has_error = span(span.status matches "^error");
from spans()
| toTraces
| where exists slow_llm and exists has_error
```

`let` bindings can only be referenced with `exists`; they cannot be used as
patterns inside a `match { ... }` block yet. For ordered sequences, write the
predicates inline:

```lmql
from spans()
| toTraces
| match {
    span(span.name = "llm.completion" and span.duration_ms > 5000)
    -> span(span.status matches "^error")
    within 10s
  }
```

## Instrumentation Best Practices

To get the most out of these queries, follow these instrumentation guidelines:

### Span Naming Conventions

| Operation | Span Name | Example |
|-----------|-----------|---------|
| LLM completion | `llm.completion` | GPT-4 API call |
| Tool invocation | `tool.call` | Browser, code execution |
| Agent step | `agent.step` | Plan, act, observe cycle |
| Evaluation | `evaluation.score` | Quality scoring |

### Required Attributes

```yaml
# LLM completions
llm.completion:
  attributes:
    model: "gpt-4"
    prompt_tokens: 1500
    completion_tokens: 500
    cost_usd: 0.045
    is_fallback: false
    time_to_first_token_ms: 250

# Tool calls
tool.call:
  attributes:
    tool: "browser"
    is_retry: false
    error_type: "timeout"  # on failure
    error_message: "Connection refused"

# Evaluations
evaluation.score:
  attributes:
    score: 0.85
    evaluator: "relevance"
    model_version: "v1.2.3"
```

### Trace Structure

Ensure proper parent-child relationships:

```
trace
├── agent.run (root)
│   ├── agent.step[0]
│   │   ├── llm.completion
│   │   └── tool.call
│   ├── agent.step[1]
│   │   └── llm.completion
│   └── evaluation.score
```

## Next Steps

- Start with [Tool Call Failures](tool-call-failures.md) for basic pattern matching
- Move to [Latency Analysis](latency-analysis.md) for performance debugging
- Set up [Streaming Alerts](streaming-alerts.md) for production monitoring
