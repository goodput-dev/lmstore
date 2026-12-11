# Behavior Anomalies

LLM behavior can change unexpectedly: different response patterns, unusual tool usage, abnormal token counts. Early detection prevents user-facing issues.

## Use Cases Covered

- Unusual token usage detection
- Tool call pattern shifts
- Empty or low-quality responses
- Response loop detection
- Model drift indicators

## Query 1: Unusual Token Usage

Find completions with abnormally high token counts:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "llm.completion"
| where span.attributes.completion_tokens > 2000
| select
    span.trace_id,
    span.attributes.model,
    span.attributes.completion_tokens,
    span.attributes.prompt_tokens,
    span.duration_ms
| sort span.attributes.completion_tokens desc
| limit 50
```

**What this finds:** Completions with unusually high token counts, which may indicate runaway generation or prompt injection.

## Query 2: Tool Call Loops

Detect traces with excessive consecutive tool calls (potential infinite loops):

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| match {
    span(span.name = "tool.call")
    -> span(span.name = "tool.call")
    -> span(span.name = "tool.call")
    -> span(span.name = "tool.call")
    -> span(span.name = "tool.call")
    within 60s
  }
| select trace.trace_id, trace.duration_ms, trace.span_count
```

**What this finds:** Traces with 5+ consecutive tool calls within a minute, indicating potential loops.

## Query 3: Empty Responses

Find completions with zero output:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "llm.completion"
| where span.attributes.completion_tokens = 0
      or span.attributes.response_length = 0
| select
    span.trace_id,
    span.attributes.model,
    span.attributes.prompt_tokens,
    span.attributes.stop_reason,
    span.status
```

**What this finds:** LLM calls that returned empty responses. May indicate prompt issues, content filtering, or model errors.

## Query 4: Low Confidence After Errors

Find traces with degraded confidence following errors:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| match {
    err: span(span.status matches "^error")
    -> llm: span(span.name = "llm.completion"
                 and span.attributes.confidence_score < 0.5)
    within 30s
  }
| summarize low_confidence_after_error = count(*)
  by err.name
| sort low_confidence_after_error desc
```

**What this finds:** Which error types most commonly lead to low-confidence LLM responses.

## Query 5: Same Tool Called Repeatedly

Detect when the same tool is called many times in one trace:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "tool.call"
| summarize call_count = count(*)
  by span.trace_id, span.attributes.tool
| where call_count > 5
| sort call_count desc
```

**What this finds:** Traces with excessive calls to the same tool, indicating potential retry storms or loops.

## Query 6: Unusual Response Length Distribution

Compare response lengths to historical norms:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "llm.completion"
| summarize
    total = count(*),
    very_short = count(case when span.attributes.completion_tokens < 50 then 1 end),
    very_long = count(case when span.attributes.completion_tokens > 1500 then 1 end)
  by span.attributes.model
| select
    span.attributes.model,
    total,
    very_short,
    very_long,
    100.0 * very_short / total as short_rate,
    100.0 * very_long / total as long_rate
```

**What this finds:** Unusual distribution of response lengths that may indicate model behavior changes.

## Query 7: Repeated Identical Requests

Detect potential request duplication:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "llm.completion"
| summarize
    occurrences = count(*),
    unique_traces = count(distinct span.trace_id)
  by span.attributes.prompt_hash
| where occurrences > 10 and occurrences > unique_traces * 2
| sort occurrences desc
| limit 20
```

**What this finds:** The same prompt being sent multiple times, indicating potential retry storms or caching issues.

## Query 8: Unexpected Stop Reasons

Find completions that stopped for unusual reasons:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "llm.completion"
| where span.attributes.stop_reason not in ("stop", "end_turn", "max_tokens")
| summarize occurrences = count(*)
  by span.attributes.model, span.attributes.stop_reason
| sort occurrences desc
```

**What this finds:** Completions with unusual stop reasons like content filtering, safety triggers, or errors.

## Monitoring Aggregations

### Anomaly Summary Dashboard

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "llm.completion"
| summarize
    total = count(*),
    high_token = count(case when span.attributes.completion_tokens > 2000 then 1 end),
    empty = count(case when span.attributes.completion_tokens = 0 then 1 end),
    filtered = count(case when span.attributes.stop_reason = "content_filter" then 1 end)
  by span.attributes.model
| select
    span.attributes.model,
    total,
    high_token,
    empty,
    filtered,
    100.0 * (high_token + empty + filtered) / total as anomaly_rate
```

### Token Distribution Over Time

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "llm.completion"
| summarize
    p50_tokens = p50(span.attributes.completion_tokens),
    p95_tokens = p95(span.attributes.completion_tokens),
    max_tokens = max(span.attributes.completion_tokens)
  by hour(span.start_time), span.attributes.model
```

## Streaming Alerts

### High Token Anomaly Alert

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.start_time
| summarize
    total = count(*),
    high_token = count(case when span.attributes.completion_tokens > 3000 then 1 end)
  by span.attributes.model
| where high_token > 5
```

**Triggers when:** More than 5 high-token completions in 5 minutes.

### Empty Response Alert

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.start_time
| summarize
    total = count(*),
    empty = count(case when span.attributes.completion_tokens = 0 then 1 end)
  by span.attributes.model
| where empty > 3 and (100.0 * empty / total) > 5
```

**Triggers when:** Empty response rate exceeds 5% with more than 3 occurrences.

## Instrumentation Checklist

To detect anomalies effectively, ensure your LLM completions include:

```yaml
span_name: "llm.completion"
attributes:
  model: "gpt-4"
  prompt_tokens: 1500
  completion_tokens: 500
  response_length: 2500           # Character count
  stop_reason: "stop"             # Why generation stopped
  confidence_score: 0.85          # If available
  prompt_hash: "abc123..."        # Hash for deduplication
  content_filtered: false         # Safety filter triggered
```

## Related Use Cases

- [Tool Call Failures](tool-call-failures.md) - Tool loops and retries
- [Score Regression](score-regression.md) - Quality degradation detection
- [Streaming Alerts](streaming-alerts.md) - Real-time anomaly monitoring
