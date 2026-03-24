# Filtering Spans

This guide covers practical patterns for filtering spans in LMQL queries.

## Time-Based Filtering

### Relative Time

Filter spans from a specific time window:

```lmql
from spans()
| where span.start_time > ago(1h)      -- Last hour
| where span.start_time > ago(24h)     -- Last 24 hours
| where span.start_time > ago(7d)      -- Last 7 days
```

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

Filter by span status:

```lmql
-- Error spans only
from spans()
| where span.status = "error"

-- Successful spans
from spans()
| where span.status = "ok"
```

### Duration

Find slow spans:

```lmql
from spans()
| where span.duration_ms > 500

-- Very slow spans
from spans()
| where span.duration_ms > 1000
```

### Custom Attributes

```lmql
from spans()
| where span.attributes.user_id = "user-123"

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

Substring matching:

```lmql
from spans()
| where span.name contains "http"

from spans()
| where span.attributes.error_message contains "timeout"
```

### Starts With / Ends With

```lmql
from spans()
| where span.name starts with "db."

from spans()
| where span.name ends with ".query"
```

### Regular Expressions

Use `matches` for regex patterns:

```lmql
from spans()
| where span.name matches "http\\..*"

from spans()
| where span.attributes.url matches ".*\\/api\\/v[0-9]+\\/.*"
```

## Set Operations

### IN

Match against a set of values:

```lmql
from spans()
| where span.name in ("http.request", "http.response", "db.query")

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
| where span.status = "error" and span.duration_ms > 100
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
| where (span.status = "error" and span.duration_ms > 500)
   or (span.name = "critical.operation")
```

### NOT

Negate conditions:

```lmql
from spans()
| where not span.status = "error"

from spans()
| where not (span.name contains "health")
```

## Null Handling

### IS NULL / IS NOT NULL

```lmql
-- Root spans only (no parent)
from spans()
| where span.parent_id is null

-- Spans with user context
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
-- This won't match spans where count is null
from spans()
| where span.attributes.count > 10

-- Include null values explicitly
from spans()
| where span.attributes.count is null or span.attributes.count > 10
```

## Real-World Examples

### Find Slow Database Queries

```lmql
from spans()
| where span.start_time > ago(1h)
  and span.name starts with "db."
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
  and span.status = "error"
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
  and not span.attributes.url contains "/health"
```

## Performance Tips

### Filter Early

Apply `where` clauses as early as possible:

```lmql
-- Good: filter before aggregation
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
| summarize count() by span.name

-- Less efficient: broader initial scan
from spans()
| where span.start_time > ago(24h)
| where span.resource.service_name = "api"
| summarize count() by span.name
```

### Use Indexed Fields

Time and trace_id are indexed. Filter on these first:

```lmql
from spans()
| where span.start_time > ago(1h)    -- Uses time index
| where span.trace_id = "abc123"      -- Uses trace_id index
```

### Narrow Time Windows

Smaller time windows scan less data:

```lmql
-- Scans 1 hour of data
from spans()
| where span.start_time > ago(1h)

-- Scans 7 days of data (7x more)
from spans()
| where span.start_time > ago(7d)
```

### Use EXPLAIN

Check how your filters are applied:

```lmql
explain
from spans()
| where span.start_time > ago(1h)
| where span.resource.service_name = "api"
```

## Next Steps

- [Trace Analysis](trace-analysis.md) - Analyze complete traces and patterns
- [Aggregations](aggregations.md) - Compute statistics and summaries
- [Operators Reference](../language/operators.md) - Complete operator documentation
