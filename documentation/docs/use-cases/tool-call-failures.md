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
| where span.ts >= now() - 1h
| where span.name = "tool.call" and span.status = "error"
| select
    span.trace_id,
    span.attributes.tool as tool_name,
    span.attributes.error_type,
    span.attributes.error_message,
    span.duration_ms
| sort span.ts desc
| limit 100
```

**What this finds:** Every failed tool call with error details, sorted by most recent.

## Query 2: Tool Retry Patterns

Find traces where a tool failed and was retried successfully:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    fail: span(name = "tool.call" and status = "error")
    -> retry: span(name = "tool.call"
                   and attributes.tool = fail.attributes.tool
                   and status = "ok")
    within 60s
  }
| select
    trace_id,
    fail.attributes.tool as tool,
    fail.attributes.error_type as failure_reason,
    retry.duration_ms as retry_latency
| sort retry.duration_ms desc
```

**What this finds:** Successful retries after failures, showing recovery patterns. High retry latency may indicate degraded tool performance.

## Query 3: Tool Abandonment Detection

Find traces where agents gave up after tool failures (no successful retry):

```lmql
let tool_failed(tool_name) = span(
    name = "tool.call"
    and attributes.tool = tool_name
    and status = "error"
);

let tool_succeeded(tool_name) = span(
    name = "tool.call"
    and attributes.tool = tool_name
    and status = "ok"
);

from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| where exists tool_failed("browser")
| where not exists tool_succeeded("browser")
| summarize
    count(*) as abandoned_traces,
    p95(trace:duration) as p95_trace_duration
  by day(span.ts)
```

**What this finds:** Traces where the browser tool failed and was never successfully used. High abandonment rates indicate tools that need attention.

## Query 4: Tool Failure Impact on LLM

Find traces where tool failures led to different LLM behavior (fallback):

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    tool_err: span(name = "tool.call" and status = "error")
    -> llm: span(name = "llm.completion"
                 and attributes.is_fallback = true)
    within 30s
  }
| select
    trace_id,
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
| where span.ts >= now() - 1h
| to traces by trace_id
| match {
    span(name = "tool.call" and status = "error")
    -> span(name = "tool.call" and status = "error")
    -> span(name = "tool.call" and status = "error")
    within 60s
  }
| select trace_id, trace:span_count, trace:duration
```

**What this finds:** Traces with 3+ consecutive tool failures, indicating potential retry loops or systemic issues.

## Monitoring Aggregations

### Tool Failure Rate by Tool Type

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| where span.name = "tool.call"
| summarize
    count(*) as total_calls,
    count(case when span.status = "error" then 1 end) as failures,
    100.0 * count(case when span.status = "error" then 1 end) / count(*) as failure_rate
  by span.attributes.tool
| sort failure_rate desc
```

### Failure Rate Over Time

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| where span.name = "tool.call"
| summarize
    count(*) as total,
    count(case when span.status = "error" then 1 end) as failures
  by hour(span.ts), span.attributes.tool
| select
    hour,
    tool,
    total,
    failures,
    100.0 * failures / total as failure_rate
| sort hour desc
```

### Retry Success Rate

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| where span.name = "tool.call"
| where span.attributes.is_retry = true
| summarize
    count(*) as total_retries,
    count(case when span.status = "ok" then 1 end) as successful_retries,
    100.0 * count(case when span.status = "ok" then 1 end) / count(*) as success_rate
  by span.attributes.tool
```

## Streaming Alert

Real-time alert when tool failure rate exceeds threshold:

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "tool.call"
| window tumble(5m) on span.ts
| summarize
    count(*) as total,
    count(case when span.status = "error" then 1 end) as failures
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
