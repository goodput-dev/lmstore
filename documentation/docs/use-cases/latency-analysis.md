# Latency Analysis

LLM latency has multiple components: prompt encoding, model inference, tool calls, retries. Understanding where time is spent enables targeted optimization.

## Use Cases Covered

- End-to-end latency breakdown
- LLM vs. tool vs. other component analysis
- Root cause identification for slow requests
- Time-to-first-token analysis
- Latency regression detection

## Query 1: End-to-End Latency by Service

Get overall latency distribution:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| summarize
    p50_total = p50(trace.duration_ms),
    p95_total = p95(trace.duration_ms),
    p99_total = p99(trace.duration_ms),
    trace_count = count(*)
  by trace.root_service
| sort p95_total desc
```

**What this finds:** Latency percentiles for each service, helping identify which services have latency issues.

## Query 2: Component Breakdown

Break down latency by component type (LLM, tools, other):

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| summarize
    total_ms = sum(span.duration_ms),
    avg_ms = avg(span.duration_ms),
    calls = count(*)
  by case
      when span.name matches "^llm\\." then "llm"
      when span.name matches "^tool\\." then "tool"
      else "other"
    end
```

**What this finds:** Total and average time spent in LLM calls vs. tool calls vs. other operations.

For a per-trace breakdown, compute one column per component grouped by trace:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| summarize
    llm_time_ms = sum(case when span.name matches "^llm\\." then span.duration_ms else 0 end),
    tool_time_ms = sum(case when span.name matches "^tool\\." then span.duration_ms else 0 end),
    total_time_ms = sum(span.duration_ms)
  by span.trace_id
```

A second `summarize` over these per-trace rows (for example to average them) is not supported yet.

## Query 3: Slow LLM Call Root Cause

Find what operations precede slow LLM completions:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| match {
    prev: span()
    -> slow_llm: span(span.name = "llm.completion" and span.duration_ms > 5000)
    within 1s
  }
| summarize occurrences = count(*)
  by prev.name
| sort occurrences desc
| limit 20
```

**What this finds:** Operations that frequently precede slow LLM calls. Helps identify if specific patterns cause slowdowns.

## Query 4: Time-to-First-Token Analysis

Analyze streaming latency characteristics:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "llm.completion"
| where span.attributes.time_to_first_token_ms is not null
| summarize
    p50_ttft = p50(span.attributes.time_to_first_token_ms),
    p95_ttft = p95(span.attributes.time_to_first_token_ms),
    p95_total = p95(span.duration_ms),
    avg_prompt_tokens = avg(span.attributes.prompt_tokens)
  by span.attributes.model
```

**What this finds:** Time-to-first-token metrics by model, helping identify streaming responsiveness.

## Query 5: Latency by Prompt Size

Understand how prompt size affects latency:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "llm.completion"
| summarize
    calls = count(*),
    avg_latency = avg(span.duration_ms),
    p95_latency = p95(span.duration_ms)
  by case
      when span.attributes.prompt_tokens < 500 then "small (<500)"
      when span.attributes.prompt_tokens < 2000 then "medium (500-2000)"
      when span.attributes.prompt_tokens < 8000 then "large (2000-8000)"
      else "xlarge (8000+)"
    end
```

Group-by keys cannot be aliased, so the bucket column is unnamed in the output.

## Query 6: Slow Traces Deep Dive

Examine the slowest traces in detail:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| where trace.duration_ms > 10000
| sort trace.duration_ms desc
| limit 20
| select
    trace.trace_id,
    trace.duration_ms as total_ms,
    trace.span_count,
    trace.root_service
```

Then drill down into a specific trace:

```lmql
from spans()
| where span.trace_id = "abc123..."
| select
    span.name,
    span.duration_ms,
    span.parent_id,
    span.attributes.model,
    span.status
| sort span.start_time
```

## Query 7: Latency Regression Detection

Compare today vs. yesterday:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 48h
| where span.name = "llm.completion"
| summarize
    p95_latency = p95(span.duration_ms),
    calls = count(*)
  by case
      when span.start_time >= now() - 24h then "today"
      else "yesterday"
    end,
    span.attributes.model
```

**What this finds:** Side-by-side latency comparison between today and yesterday by model.

## Query 8: Latency Heatmap by Hour

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| where span.name = "llm.completion"
| summarize
    p95_latency = p95(span.duration_ms),
    volume = count(*)
  by day(span.start_time), hour(span.start_time)
```

## Monitoring Aggregations

### Service Latency Dashboard

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| summarize
    p50_ms = p50(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    p99_ms = p99(span.duration_ms),
    requests = count(*)
  by span.resource.service_name, span.name
| where requests > 10
| sort p95_ms desc
| limit 50
```

### Model Latency Trends

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "llm.completion"
| summarize
    p50_ms = p50(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    avg_prompt = avg(span.attributes.prompt_tokens),
    avg_completion = avg(span.attributes.completion_tokens)
  by hour(span.start_time), span.attributes.model
```

## Streaming Alert: Latency Spike

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window hop(5m, 1m) on span.start_time
| summarize
    p95_latency = p95(span.duration_ms),
    sample_count = count(*)
  by span.attributes.model
| where p95_latency > 10000 and sample_count > 100
```

**Triggers when:** p95 latency exceeds 10 seconds with sufficient sample size.

## Instrumentation Checklist

To use these queries effectively, ensure your spans include:

```yaml
# LLM completions
llm.completion:
  duration_ms: 2500           # Total completion time
  attributes:
    model: "gpt-4"
    prompt_tokens: 1500
    completion_tokens: 500
    time_to_first_token_ms: 250  # For streaming

# Tool calls
tool.call:
  duration_ms: 500
  attributes:
    tool: "browser"

# All spans
resource:
  service.name: "agent-service"
```

## Related Use Cases

- [Tool Call Failures](tool-call-failures.md) - Tool latency contribution
- [Fallback Detection](fallback-detection.md) - Fallback latency impact
- [Streaming Alerts](streaming-alerts.md) - Real-time latency monitoring
