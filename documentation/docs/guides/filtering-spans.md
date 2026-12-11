# Filtering Spans

This guide covers practical patterns for filtering spans in LMQL queries.

## Time-Based Filtering

### Relative Time

Filter spans from a specific time window:

```lmql
from spans()
| where span.start_time > ago(1h)      # Last hour
```

Other common windows: `ago(24h)` for the last 24 hours, `ago(7d)` for the last 7 days.

### Time Ranges

Use `between` for bounded ranges:

```lmql
from spans()
| where span.start_time between ago(2h) and ago(1h)
```

Or combine comparisons:

```lmql
from spans()
| where span.start_time > ago(24h)
  and span.start_time < ago(12h)
```

## Attribute Filtering

### Service Name

```lmql
from spans()
| where span.resource.service_name = "api-gateway"
```

### Span Name

```lmql
from spans()
| where span.name = "http.request"
```

### Status

Filter by span status. Status values are rendered as `ok`, `unset`, or
`error: <message>`, so match errors with a regex on the `error` prefix:

```lmql
# Error spans only
from spans()
| where span.status matches "^error"
```

```lmql
# Successful spans
from spans()
| where span.status = "ok"
```

### Duration

Find slow spans:

```lmql
from spans()
| where span.duration_ms > 500
```

```lmql
# Very slow spans
from spans()
| where span.duration_ms > 1000
```

### Custom Attributes

```lmql
from spans()
| where span.attributes.user_id = "user-123"
```

```lmql
from spans()
| where span.attributes.http_method = "POST"
```

## Text Matching

### Exact Match

```lmql
from spans()
| where span.name = "http.request"
```

### Contains

Substring matching uses the `contains(haystack, needle)` function (there is no
infix `contains` operator):

```lmql
from spans()
| where contains(span.name, "http")
```

```lmql
from spans()
| where contains(span.attributes.error_message, "timeout")
```

### Starts With / Ends With

Use the `starts_with` and `ends_with` functions:

```lmql
from spans()
| where starts_with(span.name, "db.")
```

```lmql
from spans()
| where ends_with(span.name, ".query")
```

### Regular Expressions

Use `matches` for regex patterns:

```lmql
from spans()
| where span.name matches "http\\..*"
```

```lmql
from spans()
| where span.attributes.url matches ".*\\/api\\/v[0-9]+\\/.*"
```

## Set Operations

### IN

Match against a set of values:

```lmql
from spans()
| where span.name in ("http.request", "http.response", "db.query")
```

```lmql
from spans()
| where span.resource.service_name in ("api", "web", "worker")
```

### NOT IN

Exclude specific values:

```lmql
from spans()
| where span.name not in ("health.check", "metrics.scrape")
```

## Combining Conditions

### AND

Both conditions must be true:

```lmql
from spans()
| where span.status matches "^error" and span.duration_ms > 100
```

### OR

Either condition must be true:

```lmql
from spans()
| where span.name = "api.call" or span.name = "db.query"
```

### Complex Combinations

Use parentheses for clarity:

```lmql
from spans()
| where (span.status matches "^error" and span.duration_ms > 500)
   or (span.name = "critical.operation")
```

### NOT

Negate conditions:

```lmql
from spans()
| where not (span.status matches "^error")
```

```lmql
from spans()
| where not contains(span.name, "health")
```

## Null Handling

### IS NULL / IS NOT NULL

```lmql
# Root spans only (no parent)
from spans()
| where span.parent_id is null
```

```lmql
# Spans with user context
from spans()
| where span.attributes.user_id is not null
```

### Coalesce for Defaults

```lmql
from spans()
| select coalesce(span.attributes.user_id, "anonymous") as user
```

### Null-Safe Comparisons

Comparisons with null return false. Be explicit:

```lmql
# This won't match spans where retry_count is null
from spans()
| where span.attributes.retry_count > 10
```

```lmql
# Include null values explicitly
from spans()
| where span.attributes.retry_count is null or span.attributes.retry_count > 10
```

## Real-World Examples

### Find Slow Database Queries

```lmql
from spans()
| where span.start_time > ago(1h)
  and starts_with(span.name, "db.")
  and span.duration_ms > 100
| select
    span.trace_id,
    span.name,
    span.duration_ms,
    span.attributes.db_statement
| sort span.duration_ms desc
| limit 50
```

### Find LLM Calls by Model

```lmql
from spans()
| where span.start_time > ago(24h)
  and span.name = "llm.completion"
  and span.attributes.model in ("gpt-4", "gpt-4-turbo", "claude-3-opus")
| select
    span.trace_id,
    span.attributes.model,
    span.duration_ms,
    span.attributes.tokens_used
```

### Identify Error Spans by Service

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.status matches "^error"
| select
    span.resource.service_name,
    span.name,
    span.attributes.error_message,
    span.trace_id
| limit 100
```

### Find Failed HTTP Requests

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.name = "http.request"
  and span.attributes.http_status_code >= 400
| select
    span.trace_id,
    span.attributes.http_method,
    span.attributes.http_url,
    span.attributes.http_status_code
```

### Exclude Health Checks

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.name not in ("health.check", "readiness.probe", "liveness.probe")
  and not contains(span.attributes.url, "/health")
```

## Performance Tips

### Filter Early

Apply `where` clauses as early as possible:

```lmql
# Good: filter before aggregation
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| summarize spans_count = count() by span.name
```

```lmql
# Less efficient: broader initial scan
from spans()
| where span.start_time > ago(24h)
| where span.resource.service_name = "api"
| summarize spans_count = count() by span.name
```

### Use Indexed Fields

Time and trace_id are indexed. Filter on these first:

```lmql
from spans()
| where span.start_time > ago(1h)    # Uses time index
| where span.trace_id = "abc123"      # Uses trace_id index
```

### Narrow Time Windows

Smaller time windows scan less data:

```lmql
# Scans 1 hour of data
from spans()
| where span.start_time > ago(1h)
```

```lmql
# Scans 7 days of data (7x more)
from spans()
| where span.start_time > ago(7d)
```

### Use EXPLAIN

`EXPLAIN` is not an LMQL stage; request a plan with the CLI's `--explain` flag
(or `POST /query/explain`) to check how your filters are applied:

```bash
lmstore query --explain 'from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"'
```

## Next Steps

- [Trace Analysis](trace-analysis.md) - Analyze complete traces and patterns
- [Aggregations](aggregations.md) - Compute statistics and summaries
- [Operators Reference](../language/operators.md) - Complete operator documentation
