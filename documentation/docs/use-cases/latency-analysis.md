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
| where span.ts >= now() - 1h
| to traces by trace_id
| summarize
    p50(trace:duration) as p50_total,
    p95(trace:duration) as p95_total,
    p99(trace:duration) as p99_total,
    count(*) as traces
  by trace.root_service
| sort p95_total desc
```

**What this finds:** Latency percentiles for each service, helping identify which services have latency issues.

## Query 2: Component Breakdown

Break down latency by component type (LLM, tools, other):

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| summarize
    sum(case when span.name matches "llm\\..*" then span.duration_ms else 0 end) as llm_time_ms,
    sum(case when span.name matches "tool\\..*" then span.duration_ms else 0 end) as tool_time_ms,
    sum(case when not (span.name matches "llm\\..*" or span.name matches "tool\\..*")
        then span.duration_ms else 0 end) as other_time_ms
  by span.trace_id
| summarize
    avg(llm_time_ms) as avg_llm,
    avg(tool_time_ms) as avg_tool,
    avg(other_time_ms) as avg_other,
    avg(llm_time_ms + tool_time_ms + other_time_ms) as avg_total
```

**What this finds:** Average time spent in LLM calls vs. tool calls vs. other operations.

## Query 3: Slow LLM Call Root Cause

Find what operations precede slow LLM completions:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    preceding: span(name matches ".*")
    -> slow_llm: span(name = "llm.completion" and duration_ms > 5000)
    within 1s
  }
| summarize count(*) as occurrences
  by preceding.name
| sort occurrences desc
| limit 20
```

**What this finds:** Operations that frequently precede slow LLM calls. Helps identify if specific patterns cause slowdowns.

## Query 4: Time-to-First-Token Analysis

Analyze streaming latency characteristics:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| where span.name = "llm.completion"
| where span.attributes.time_to_first_token_ms is not null
| summarize
    p50(span.attributes.time_to_first_token_ms) as p50_ttft,
    p95(span.attributes.time_to_first_token_ms) as p95_ttft,
    p95(span.duration_ms) as p95_total,
    avg(span.attributes.prompt_tokens) as avg_prompt_tokens
  by span.attributes.model
```

**What this finds:** Time-to-first-token metrics by model, helping identify streaming responsiveness.

## Query 5: Latency by Prompt Size

Understand how prompt size affects latency:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| where span.name = "llm.completion"
| summarize
    count(*) as calls,
    avg(span.duration_ms) as avg_latency,
    p95(span.duration_ms) as p95_latency
  by case
      when span.attributes.prompt_tokens < 500 then "small (<500)"
      when span.attributes.prompt_tokens < 2000 then "medium (500-2000)"
      when span.attributes.prompt_tokens < 8000 then "large (2000-8000)"
      else "xlarge (8000+)"
    end as prompt_size_bucket
| sort prompt_size_bucket
```

## Query 6: Slow Traces Deep Dive

Examine the slowest traces in detail:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| to traces by trace_id
| where trace:duration > 10000
| select
    trace_id,
    trace:duration as total_ms,
    trace:span_count,
    trace.root_service
| sort total_ms desc
| limit 20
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
| where span.ts >= now() - 48h
| where span.name = "llm.completion"
| summarize
    p95(span.duration_ms) as p95_latency,
    count(*) as calls
  by case
      when span.ts >= now() - 24h then "today"
      else "yesterday"
    end as period,
    span.attributes.model
| sort span.attributes.model, period
```

**What this finds:** Side-by-side latency comparison between today and yesterday by model.

## Query 8: Latency Heatmap by Hour

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| where span.name = "llm.completion"
| summarize
    p95(span.duration_ms) as p95_latency,
    count(*) as volume
  by day(span.ts), hour_of_day(span.ts)
| sort day desc, hour_of_day
```

## Monitoring Aggregations

### Service Latency Dashboard

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| summarize
    p50(span.duration_ms) as p50,
    p95(span.duration_ms) as p95,
    p99(span.duration_ms) as p99,
    count(*) as requests
  by span.resource.service_name, span.name
| where requests > 10
| sort p95 desc
| limit 50
```

### Model Latency Trends

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| where span.name = "llm.completion"
| summarize
    p50(span.duration_ms) as p50,
    p95(span.duration_ms) as p95,
    avg(span.attributes.prompt_tokens) as avg_prompt,
    avg(span.attributes.completion_tokens) as avg_completion
  by hour(span.ts), span.attributes.model
| sort hour desc
```

## Streaming Alert: Latency Spike

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window hop(5m, 1m) on span.ts
| summarize
    p95(span.duration_ms) as p95_latency,
    count(*) as sample_count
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
