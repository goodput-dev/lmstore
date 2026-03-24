# Agent Root Cause Analysis

Agent traces can have dozens of spans across multiple services. When failures occur, finding the root cause requires structural analysis.

## Use Cases Covered

- Find the first error in failed traces
- Trace error propagation paths
- Identify common failure patterns
- Detect incomplete agent runs
- Analyze failure distribution

## Query 1: Find First Error in Failed Traces

Identify the root cause error in each failed trace:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| to traces by trace_id
| where trace.has_error = true
| match {
    first_err: span(status = "error")
  }
| where not exists span s where s.status = "error" and before(s, first_err)
| select
    trace_id,
    first_err.name as root_cause_operation,
    first_err.attributes.error_type,
    first_err.attributes.error_message,
    first_err.resource.service_name
| limit 100
```

**What this finds:** The first error in each failed trace, which is typically the root cause.

## Query 2: Most Common Root Causes

Aggregate root causes to find systemic issues:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| where trace.has_error = true
| match {
    first_err: span(status = "error")
  }
| where not exists span s where s.status = "error" and before(s, first_err)
| summarize count(*) as failures
  by first_err.name, first_err.attributes.error_type
| sort failures desc
| limit 20
```

**What this finds:** The most frequent root cause operations and error types.

## Query 3: Error Propagation Paths

Find how errors cascade through traces:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    parent_err: span(status = "error")
    where exists child c of parent_err where c.status = "error"
  }
| summarize count(*) as propagation_count
  by parent_err.name as parent_error
| sort propagation_count desc
```

**What this finds:** Which error operations most commonly cause downstream failures.

## Query 4: Common Failure Sequences

Find patterns of consecutive failures:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| where trace.has_error = true
| match {
    a: span(status = "error")
    -> b: span(status = "error")
    within 5s
  }
| summarize count(*) as pattern_frequency
  by a.name, b.name
| sort pattern_frequency desc
| limit 20
```

**What this finds:** Common sequences of failures, helping identify cascading failure patterns.

## Query 5: Agent Step Failures with Context

Get detailed context for failed agent steps:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| to traces by trace_id
| where exists span(name = "agent.step" and status = "error")
| match {
    step: span(name = "agent.step" and status = "error")
  }
| select
    trace_id,
    step.attributes.step_number,
    step.attributes.action_type,
    step.attributes.error_type,
    trace:duration,
    trace:span_count
```

**What this finds:** Failed agent steps with their step number and action type for debugging.

## Query 6: Incomplete Agent Runs

Find traces that started but never completed:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| to traces by trace_id
| match {
    start: span(name = "agent.start")
  }
| where not exists span(name = "agent.complete")
| select
    trace_id,
    start.ts as start_time,
    trace:duration,
    trace:span_count
```

**What this finds:** Agent runs that were abandoned without proper completion.

## Query 7: Error Rate by Agent Step

Find which agent steps fail most often:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| where span.name = "agent.step"
| summarize
    count(*) as total,
    count(case when span.status = "error" then 1 end) as failures
  by span.attributes.step_number, span.attributes.action_type
| select
    step_number,
    action_type,
    total,
    failures,
    100.0 * failures / total as failure_rate
| where total > 10
| sort failure_rate desc
```

**What this finds:** Which agent steps and action types have the highest failure rates.

## Query 8: Time to First Error

How quickly do traces fail?

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| where trace.has_error = true
| match {
    start: span(parent_id is null)
    -> first_err: span(status = "error")
  }
| select
    trace_id,
    (first_err.start_time - start.start_time) as time_to_error_ms
| summarize
    avg(time_to_error_ms) as avg_time_to_error,
    p50(time_to_error_ms) as median_time_to_error,
    p95(time_to_error_ms) as p95_time_to_error
```

**What this finds:** How quickly failures occur after trace start, useful for identifying fast vs slow failure modes.

## Query 9: Errors by Service

Identify which services contribute most to failures:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| where trace.has_error = true
| match {
    err: span(status = "error")
  }
| summarize count(*) as error_count
  by err.resource.service_name
| sort error_count desc
```

## Query 10: Deep Trace Analysis

For a specific failing trace, get full context:

```lmql
from spans()
| where span.trace_id = "your-trace-id-here"
| select
    span.name,
    span.parent_id,
    span.duration_ms,
    span.status,
    span.attributes.error_type,
    span.attributes.error_message
| sort span.start_time
```

## Monitoring Aggregations

### Failure Rate by Service

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 1h
| summarize
    count(*) as total,
    count(case when span.status = "error" then 1 end) as errors
  by span.resource.service_name
| select
    service_name,
    total,
    errors,
    100.0 * errors / total as error_rate
| sort error_rate desc
```

### Hourly Error Trends

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| summarize
    count(*) as total_traces,
    count(case when trace.has_error = true then 1 end) as failed_traces
  by hour(span.ts)
| select
    hour,
    total_traces,
    failed_traces,
    100.0 * failed_traces / total_traces as failure_rate
| sort hour desc
```

## Streaming Alert: Error Spike

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.status = "error"
| window tumble(1m) on span.ts
| summarize count(*) as errors
  by span.resource.service_name
| where errors > 20
```

**Triggers when:** More than 20 errors per minute from any service.

## Instrumentation Checklist

For effective root cause analysis, ensure your spans include:

```yaml
# Agent run spans
span_name: "agent.start" / "agent.complete"
parent_id: null  # Root span

# Agent step spans
span_name: "agent.step"
parent_id: agent.start span
attributes:
  step_number: 1
  action_type: "plan" | "act" | "observe"

# Error information
status: "error"
attributes:
  error_type: "timeout" | "rate_limit" | "invalid_response"
  error_message: "Connection refused"
  error_code: 500

# Service identification
resource:
  service.name: "agent-service"
```

## Related Use Cases

- [Tool Call Failures](tool-call-failures.md) - Tool-specific failure analysis
- [Fallback Detection](fallback-detection.md) - Recovery after failures
- [Streaming Alerts](streaming-alerts.md) - Real-time failure monitoring
