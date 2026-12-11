# Tool Call Failures

AI agents often call external tools (browsers, code execution, APIs). When tools fail, agents may retry, fall back to different tools, or fail entirely. Understanding these patterns is critical for reliability.

## Use Cases Covered

- Find all traces where a tool call failed
- Identify retry patterns after failures
- Detect when agents abandon tools after multiple failures
- Correlate tool failures with downstream LLM behavior

## Query 1: Basic Tool Failure Detection

Find all tool calls that resulted in errors in the last hour:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| where span.name = "tool.call" and span.status matches "^error"
| select
    span.trace_id,
    span.attributes.tool as tool_name,
    span.attributes.error_type,
    span.attributes.error_message,
    span.duration_ms
| sort span.start_time desc
| limit 100
```

**What this finds:** Every failed tool call with error details, sorted by most recent.

## Query 2: Tool Retry Patterns

Find traces where a tool failed and a later tool call succeeded:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| match {
    fail: span(span.name = "tool.call" and span.status matches "^error")
    -> retry: span(span.name = "tool.call" and not (span.status matches "^error"))
    within 60s
  }
| select
    trace.trace_id,
    fail.attributes.tool as failed_tool,
    retry.attributes.tool as retry_tool,
    fail.attributes.error_type as failure_reason,
    retry.duration_ms as retry_latency
```

**What this finds:** Successful tool calls following failures, showing recovery patterns. Rows where `failed_tool` equals `retry_tool` are retries of the same tool. High retry latency may indicate degraded tool performance.

!!! note
    A pattern predicate cannot reference another binding (for example
    `span.attributes.tool = fail.attributes.tool` inside `retry: span(...)`), so the
    same-tool check has to be done on the output. To focus on one tool, put a literal in
    both predicates, e.g. `span.attributes.tool = "browser"`.

## Query 3: Tool Abandonment Detection

Find traces where agents gave up after tool failures (no successful retry):

```lmql
let browser_failed = span(
    span.name = "tool.call"
    and span.attributes.tool = "browser"
    and span.status matches "^error"
);
let browser_succeeded = span(
    span.name = "tool.call"
    and span.attributes.tool = "browser"
    and not (span.status matches "^error")
);
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| where exists browser_failed and not exists browser_succeeded
| summarize
    abandoned_traces = count(*),
    p95_trace_duration = p95(trace.duration_ms)
```

`let` bindings take no parameters: write one pair of bindings per tool you want to check.

**What this finds:** Traces where the browser tool failed and was never successfully used. High abandonment rates indicate tools that need attention.

## Query 4: Tool Failure Impact on LLM

Find traces where tool failures led to different LLM behavior (fallback):

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| toTraces
| match {
    tool_err: span(span.name = "tool.call" and span.status matches "^error")
    -> llm: span(span.name = "llm.completion"
                 and span.attributes.is_fallback = true)
    within 30s
  }
| select
    trace.trace_id,
    tool_err.attributes.tool as failed_tool,
    llm.attributes.model as fallback_model,
    llm.attributes.prompt_tokens,
    llm.duration_ms
```

**What this finds:** Cases where tool failures triggered fallback LLM behavior.

## Query 5: Multiple Consecutive Failures

Find traces with repeated tool failures (potential loops or degraded service):

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 1h
| toTraces
| match {
    span(span.name = "tool.call" and span.status matches "^error")
    -> span(span.name = "tool.call" and span.status matches "^error")
    -> span(span.name = "tool.call" and span.status matches "^error")
    within 60s
  }
| select trace.trace_id, trace.span_count, trace.duration_ms
```

**What this finds:** Traces with 3+ consecutive tool failures, indicating potential retry loops or systemic issues.

## Monitoring Aggregations

### Tool Failure Rate by Tool Type

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| where span.name = "tool.call"
| summarize
    total_calls = count(*),
    failures = count(case when span.status matches "^error" then 1 end)
  by span.attributes.tool
| select
    span.attributes.tool,
    total_calls,
    failures,
    100.0 * failures / total_calls as failure_rate
| sort failure_rate desc
```

### Failure Rate Over Time

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "tool.call"
| summarize
    total = count(*),
    failures = count(case when span.status matches "^error" then 1 end)
  by hour(span.start_time), span.attributes.tool
```

The hourly failure rate is `failures / total`.

### Retry Success Rate

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 24h
| where span.name = "tool.call"
| where span.attributes.is_retry = true
| summarize
    total_retries = count(*),
    successful_retries = count(case when not (span.status matches "^error") then 1 end)
  by span.attributes.tool
| select
    span.attributes.tool,
    total_retries,
    successful_retries,
    100.0 * successful_retries / total_retries as success_rate
```

## Streaming Alert

Real-time alert when tool failure rate exceeds threshold:

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "tool.call"
| window tumble(5m) on span.start_time
| summarize
    total = count(*),
    failures = count(case when span.status matches "^error" then 1 end)
  by span.attributes.tool
| where total > 10 and (100.0 * failures / total) > 20
```

**Triggers when:** Any tool has >20% failure rate over 5 minutes with at least 10 calls.

## Instrumentation Checklist

To use these queries effectively, ensure your tool calls include:

```yaml
span_name: "tool.call"
attributes:
  tool: "browser"           # Tool identifier
  is_retry: false           # True if this is a retry attempt
  retry_count: 0            # Number of previous attempts
  error_type: "timeout"     # On failure: error category
  error_message: "..."      # On failure: detailed message
  error_code: 500           # On failure: error code if applicable
```

## Related Use Cases

- [Fallback Detection](fallback-detection.md) - What happens after tool failures
- [Agent Root Cause Analysis](agent-root-cause.md) - Find the first error in complex traces
- [Streaming Alerts](streaming-alerts.md) - Set up real-time monitoring
