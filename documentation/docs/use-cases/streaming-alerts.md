# Streaming Alerts

LMQL streaming mode enables real-time pattern detection and alerting on trace data. Set up alerts for error spikes, latency degradation, and anomalous behavior.

## Overview

Streaming mode uses windowed aggregations to continuously evaluate conditions:

```lmql
streaming
from spans(project = "my-project")
| where span.status matches "^error"
| window tumble(5m) on span.start_time
| summarize errors = count(*)
  by span.resource.service_name
| where errors > 20  # alert threshold
```

## Window Types

### Tumbling Windows

Non-overlapping, fixed-size windows:

```lmql
from spans()
| window tumble(5m) on span.start_time
```

Evaluates every 5 minutes with no overlap.

### Hopping Windows

Overlapping windows for smoother detection:

```lmql
from spans()
| window hop(5m, 1m) on span.start_time
```

5-minute windows evaluated every 1 minute.

## Alert 1: High Error Rate

Alert when error rate exceeds threshold:

```lmql
streaming
from spans(project = "agent-prod")
| window tumble(1m) on span.start_time
| summarize
    total = count(*),
    errors = count(case when span.status matches "^error" then 1 end)
  by span.resource.service_name
| where errors > 10 and (100.0 * errors / total) > 5
```

**Triggers when:** Any service has >5% error rate with at least 10 errors per minute.

## Alert 2: Latency Spike

Alert when p95 latency exceeds acceptable threshold:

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

## Alert 3: Excessive Fallbacks

Alert when fallback rate is too high:

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.start_time
| summarize
    total = count(*),
    fallbacks = count(case when span.attributes.is_fallback = true then 1 end)
| where fallbacks > 20 and (100.0 * fallbacks / total) > 25
```

**Triggers when:** Fallback rate exceeds 25% with more than 20 fallback events.

## Alert 4: Tool Failure Burst

Alert when a specific tool starts failing frequently:

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "tool.call" and span.status matches "^error"
| window tumble(1m) on span.start_time
| summarize failures = count(*)
  by span.attributes.tool
| where failures > 10
```

**Triggers when:** Any tool has more than 10 failures per minute.

## Alert 5: Token Usage Anomaly

Alert on unusual token consumption:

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

**Triggers when:** More than 5 high-token completions (>3000 tokens) in 5 minutes.

## Alert 6: Empty Response Spike

Alert when models return empty responses:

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

## Alert 7: Score Degradation

Alert when evaluation scores drop:

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "evaluation.score"
| window tumble(15m) on span.start_time
| summarize
    avg_score = avg(span.attributes.score),
    evaluations = count(*)
  by span.attributes.evaluator
| where avg_score < 0.6 and evaluations > 20
```

**Triggers when:** Average score drops below 0.6 with sufficient sample size.

## Alert 8: Trace Duration Spike

Alert when overall request latency increases:

```lmql
streaming
from spans(project = "agent-prod")
| window tumble(5m) on span.start_time
| toTraces
| summarize
    p95_duration = p95(trace.duration_ms),
    trace_count = count(*)
  by trace.root_service
| where p95_duration > 30000 and trace_count > 50
```

The window is applied to spans before `toTraces`; `window` is not allowed on trace rows.

**Triggers when:** p95 trace duration exceeds 30 seconds.

## Alert 9: Request Volume Drop

Alert when traffic drops unexpectedly (potential outage upstream):

```lmql
streaming
from spans(project = "agent-prod")
| where span.parent_id is null
| window tumble(5m) on span.start_time
| summarize requests = count(*)
  by span.resource.service_name
| where requests < 10  # Expect at least 10 requests per 5 minutes
```

**Triggers when:** Traffic drops below expected baseline.

## Alert 10: Retry Storm Detection

Alert when excessive retries indicate degraded service:

```lmql
streaming
from spans(project = "agent-prod")
| where span.attributes.is_retry = true
| window tumble(5m) on span.start_time
| summarize retries = count(*)
  by span.name
| where retries > 50
```

**Triggers when:** More than 50 retry attempts in 5 minutes.

## Multi-Condition Alerts

Combine multiple conditions for precise alerting:

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.start_time
| summarize
    total = count(*),
    errors = count(case when span.status matches "^error" then 1 end),
    fallbacks = count(case when span.attributes.is_fallback = true then 1 end),
    p95_latency = p95(span.duration_ms)
  by span.attributes.model
| where
    (errors > 5 and (100.0 * errors / total) > 10)
    or (fallbacks > 10 and (100.0 * fallbacks / total) > 20)
    or p95_latency > 15000
```

**Triggers when:** High error rate OR high fallback rate OR high latency.

## Alert Configuration Patterns

### Severity Levels

Define different thresholds for different severities:

```lmql
# Critical: Immediate attention needed
streaming
from spans(project = "agent-prod")
| window tumble(1m) on span.start_time
| summarize
    errors = count(case when span.status matches "^error" then 1 end)
  by span.resource.service_name
| where errors > 50
# Label: severity=critical
```

```lmql
# Warning: Investigate soon
streaming
from spans(project = "agent-prod")
| window tumble(5m) on span.start_time
| summarize
    errors = count(case when span.status matches "^error" then 1 end)
  by span.resource.service_name
| where errors > 20
# Label: severity=warning
```

### Service-Specific Thresholds

Different services may have different baselines:

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.start_time
| summarize
    p95_latency = p95(span.duration_ms),
    calls = count(*)
  by span.attributes.model
| where
    (span.attributes.model = "gpt-4" and p95_latency > 15000)
    or (span.attributes.model = "gpt-3.5-turbo" and p95_latency > 5000)
```

## Best Practices

### 1. Set Appropriate Window Sizes

| Alert Type | Recommended Window |
|------------|-------------------|
| Error spikes | 1-5 minutes |
| Latency degradation | 5-15 minutes |
| Score regression | 15-30 minutes |
| Trend detection | 1-4 hours |

### 2. Include Minimum Sample Sizes

Always include sample size requirements to avoid false positives:

```lmql
streaming
from spans()
| window tumble(5m) on span.start_time
| summarize
    total = count(*),
    errors = count(case when span.status matches "^error" then 1 end)
  by span.resource.service_name
| where errors > 5 and total > 100  # At least 100 samples
```

### 3. Use Hopping Windows for Faster Detection

```lmql
streaming
from spans()
| window hop(5m, 1m) on span.start_time  # 5m window, re-evaluated every minute
| summarize errors = count(case when span.status matches "^error" then 1 end)
  by span.resource.service_name
```

### 4. Group by Relevant Dimensions

Alert on specific services, models, or tools rather than globally:

```lmql
streaming
from spans()
| window tumble(5m) on span.start_time
| summarize p95_latency = p95(span.duration_ms)
  by span.attributes.model, span.resource.service_name
```

## Integration

LMQL does not ship built-in alert delivery yet: there are no native webhook, PagerDuty,
Slack, or Alertmanager integrations. To alert today, run these queries from your own
scheduler or alerting system (via `POST /query` on the server or `lmstore query`) and fire
a notification when a query returns rows. The server's `/metrics` endpoint exposes
operational metrics about lmstore itself, not query results.

## Related Use Cases

- [Tool Call Failures](tool-call-failures.md) - Tool failure patterns
- [Fallback Detection](fallback-detection.md) - Fallback rate monitoring
- [Latency Analysis](latency-analysis.md) - Latency threshold tuning
- [Behavior Anomalies](behavior-anomalies.md) - Anomaly detection patterns
