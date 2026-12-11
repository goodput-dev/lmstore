# Agent Root Cause Analysis

Agent traces can have dozens of spans across multiple services. When failures occur, finding the root cause requires structural analysis.

## Use Cases Covered

- Find the first error in failed traces
- Trace error propagation paths
- Identify common failure patterns
- Detect incomplete agent runs
- Analyze failure distribution

## Query 1: Find First Error in Failed Traces

List the error spans in each failed trace, with their start times:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| where trace.error_count > 0
| match {
    err: span(span.status matches "^error")
  }
| select
    trace.trace_id,
    err.start_time,
    err.name as error_operation,
    err.attributes.error_type,
    err.attributes.error_message,
    err.resource.service_name
| limit 100
```

**What this finds:** Every error span in each failed trace. The earliest error in a trace (lowest `err.start_time`) is typically the root cause.

!!! note
    Keeping only the *first* error per trace needs a correlated filter such as
    `where not exists span s where ... before(s, first_err)`, which LMQL does not support yet.

## Query 2: Most Common Root Causes

Aggregate errors to find systemic issues:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.status matches "^error"
| summarize failures = count(*)
  by span.name, span.attributes.error_type
| sort failures desc
| limit 20
```

**What this finds:** The most frequent failing operations and error types (all errors, not only the first one per trace; see the note under Query 1).

## Query 3: Error Propagation Paths

Find how errors cascade through traces:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| match {
    parent_of(
      parent_err: span(span.status matches "^error"),
      child_err: span(span.status matches "^error")
    )
  }
| summarize propagation_count = count(*)
  by parent_err.name
| sort propagation_count desc
```

**What this finds:** Which error operations most commonly have a failing child span. `parent_of(a, b)` matches when span `a` is the direct parent of span `b`.

## Query 4: Common Failure Sequences

Find patterns of consecutive failures:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| where trace.error_count > 0
| match {
    a: span(span.status matches "^error")
    -> b: span(span.status matches "^error")
    within 5s
  }
| summarize pattern_frequency = count(*)
  by a.name, b.name
| sort pattern_frequency desc
| limit 20
```

**What this finds:** Common sequences of failures, helping identify cascading failure patterns.

## Query 5: Agent Step Failures with Context

Get detailed context for failed agent steps:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| match {
    step: span(span.name = "agent.step" and span.status matches "^error")
  }
| select
    trace.trace_id,
    step.attributes.step_number,
    step.attributes.action_type,
    step.attributes.error_type,
    trace.duration_ms,
    trace.span_count
```

**What this finds:** Failed agent steps with their step number and action type for debugging.

## Query 6: Incomplete Agent Runs

Find traces that started but never completed:

```lmql
let started = span(span.name = "agent.start");
let completed = span(span.name = "agent.complete");
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| where exists started and not exists completed
| select
    trace.trace_id,
    trace.duration_ms,
    trace.span_count
```

**What this finds:** Agent runs that were abandoned without proper completion.

## Query 7: Error Rate by Agent Step

Find which agent steps fail most often:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "agent.step"
| summarize
    total = count(*),
    failures = count(case when span.status matches "^error" then 1 end)
  by span.attributes.step_number, span.attributes.action_type
| select
    span.attributes.step_number,
    span.attributes.action_type,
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
| where span.start_time >= now() - 24h
| toTraces
| where trace.error_count > 0
| match {
    root: span(span.parent_id is null)
    -> err: span(span.status matches "^error")
  }
| select
    trace.trace_id,
    err.name as error_operation,
    (err.start_time - root.start_time) as time_to_error
| limit 100
```

**What this finds:** For each failed trace, how long after the root span started each error occurred, useful for identifying fast vs slow failure modes.

!!! note
    Aggregating these per-match values (for example `p95(time_to_error)` in a following
    `summarize`) does not work yet: `summarize` after `match` currently returns no rows.

## Query 9: Errors by Service

Identify which services contribute most to failures:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| where trace.error_count > 0
| match {
    err: span(span.status matches "^error")
  }
| summarize error_count = count(*)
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
| where span.start_time >= now() - 1h
| summarize
    total = count(*),
    errors = count(case when span.status matches "^error" then 1 end)
  by span.resource.service_name
| select
    span.resource.service_name,
    total,
    errors,
    100.0 * errors / total as error_rate
| sort error_rate desc
```

### Hourly Error Trends

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| summarize
    total_traces = count(distinct span.trace_id),
    failed_traces = count(distinct case when span.status matches "^error" then span.trace_id end)
  by hour(span.start_time)
```

Counting distinct trace IDs at the span level gives per-hour trace totals without a `toTraces` step (trace rows do not carry span timestamps).

## Streaming Alert: Error Spike

```lmql
streaming
from spans(project = "agent-prod")
| where span.status matches "^error"
| window tumble(1m) on span.start_time
| summarize errors = count(*)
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
