# Streaming Alerts

LMQL streaming mode enables real-time pattern detection and alerting on trace data. Set up alerts for error spikes, latency degradation, and anomalous behavior.

## Overview

Streaming mode uses windowed aggregations to continuously evaluate conditions:

```lmql
mode streaming
from spans(project = "my-project")
| window tumble(5m) on span.ts
| summarize count(*) as errors
  by span.resource.service_name
| where errors > threshold
```

## Window Types

### Tumbling Windows

Non-overlapping, fixed-size windows:

```lmql
| window tumble(5m) on span.ts
```

Evaluates every 5 minutes with no overlap.

### Hopping Windows

Overlapping windows for smoother detection:

```lmql
| window hop(5m, 1m) on span.ts
```

5-minute windows evaluated every 1 minute.

## Alert 1: High Error Rate

Alert when error rate exceeds threshold:

```lmql
mode streaming
from spans(project = "agent-prod")
| window tumble(1m) on span.ts
| summarize
    count(*) as total,
    count(case when span.status = "error" then 1 end) as errors
  by span.resource.service_name
| where errors > 10 and (100.0 * errors / total) > 5
```

**Triggers when:** Any service has >5% error rate with at least 10 errors per minute.

## Alert 2: Latency Spike

Alert when p95 latency exceeds acceptable threshold:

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

## Alert 3: Excessive Fallbacks

Alert when fallback rate is too high:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.ts
| summarize
    count(*) as total,
    count(case when span.attributes.is_fallback = true then 1 end) as fallbacks
| where fallbacks > 20 and (100.0 * fallbacks / total) > 25
```

**Triggers when:** Fallback rate exceeds 25% with more than 20 fallback events.

## Alert 4: Tool Failure Burst

Alert when a specific tool starts failing frequently:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "tool.call" and span.status = "error"
| window tumble(1m) on span.ts
| summarize count(*) as failures
  by span.attributes.tool
| where failures > 10
```

**Triggers when:** Any tool has more than 10 failures per minute.

## Alert 5: Token Usage Anomaly

Alert on unusual token consumption:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.ts
| summarize
    count(*) as total,
    count(case when span.attributes.completion_tokens > 3000 then 1 end) as high_token
  by span.attributes.model
| where high_token > 5
```

**Triggers when:** More than 5 high-token completions (>3000 tokens) in 5 minutes.

## Alert 6: Empty Response Spike

Alert when models return empty responses:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.ts
| summarize
    count(*) as total,
    count(case when span.attributes.completion_tokens = 0 then 1 end) as empty
  by span.attributes.model
| where empty > 3 and (100.0 * empty / total) > 5
```

**Triggers when:** Empty response rate exceeds 5% with more than 3 occurrences.

## Alert 7: Score Degradation

Alert when evaluation scores drop:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "evaluation.score"
| window tumble(15m) on span.ts
| summarize
    avg(span.attributes.score) as avg_score,
    count(*) as evaluations
  by span.attributes.evaluator
| where avg_score < 0.6 and evaluations > 20
```

**Triggers when:** Average score drops below 0.6 with sufficient sample size.

## Alert 8: Trace Duration Spike

Alert when overall request latency increases:

```lmql
mode streaming
from spans(project = "agent-prod")
| to traces by trace_id
| window tumble(5m) on span.ts
| summarize
    p95(trace:duration) as p95_duration,
    count(*) as traces
  by trace.root_service
| where p95_duration > 30000 and traces > 50
```

**Triggers when:** p95 trace duration exceeds 30 seconds.

## Alert 9: Request Volume Drop

Alert when traffic drops unexpectedly (potential outage upstream):

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.parent_id is null
| window tumble(5m) on span.ts
| summarize count(*) as requests
  by span.resource.service_name
| where requests < 10  -- Expect at least 10 requests per 5 minutes
```

**Triggers when:** Traffic drops below expected baseline.

## Alert 10: Retry Storm Detection

Alert when excessive retries indicate degraded service:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.attributes.is_retry = true
| window tumble(5m) on span.ts
| summarize count(*) as retries
  by span.name
| where retries > 50
```

**Triggers when:** More than 50 retry attempts in 5 minutes.

## Multi-Condition Alerts

Combine multiple conditions for precise alerting:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.ts
| summarize
    count(*) as total,
    count(case when span.status = "error" then 1 end) as errors,
    count(case when span.attributes.is_fallback = true then 1 end) as fallbacks,
    p95(span.duration_ms) as p95_latency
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
-- Critical: Immediate attention needed
mode streaming
from spans(project = "agent-prod")
| window tumble(1m) on span.ts
| summarize
    count(case when span.status = "error" then 1 end) as errors
  by span.resource.service_name
| where errors > 50
-- Label: severity=critical

-- Warning: Investigate soon
mode streaming
from spans(project = "agent-prod")
| window tumble(5m) on span.ts
| summarize
    count(case when span.status = "error" then 1 end) as errors
  by span.resource.service_name
| where errors > 20
-- Label: severity=warning
```

### Service-Specific Thresholds

Different services may have different baselines:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.ts
| summarize
    p95(span.duration_ms) as p95_latency,
    count(*) as calls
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
| where errors > 5 and total > 100  -- At least 100 samples
```

### 3. Use Hopping Windows for Faster Detection

```lmql
| window hop(5m, 1m)  -- Check every minute
```

### 4. Group by Relevant Dimensions

Alert on specific services, models, or tools rather than globally:

```lmql
| summarize ... by span.attributes.model, span.resource.service_name
```

## Integration

LMQL streaming alerts integrate with:

- **Webhooks**: POST alert payloads to your endpoints
- **PagerDuty**: Direct integration for on-call routing
- **Slack**: Channel notifications
- **Prometheus**: Export metrics for Alertmanager

## Related Use Cases

- [Tool Call Failures](tool-call-failures.md) - Tool failure patterns
- [Fallback Detection](fallback-detection.md) - Fallback rate monitoring
- [Latency Analysis](latency-analysis.md) - Latency threshold tuning
- [Behavior Anomalies](behavior-anomalies.md) - Anomaly detection patterns
