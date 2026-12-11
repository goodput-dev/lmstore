# Operators

## Comparison Operators

| Operator | Description | Example |
|----------|-------------|---------|
| `=` | Equal | `span.name = "http.request"` |
| `!=` | Not equal | `span.status != "ok"` |
| `<` | Less than | `span.duration_ms < 100` |
| `<=` | Less than or equal | `span.duration_ms <= 100` |
| `>` | Greater than | `span.duration_ms > 500` |
| `>=` | Greater than or equal | `span.duration_ms >= 500` |

## Logical Operators

| Operator | Description | Example |
|----------|-------------|---------|
| `and` | Logical AND | `span.status matches "^error" and span.duration_ms > 100` |
| `or` | Logical OR | `span.name = "a" or span.name = "b"` |
| `not` | Logical NOT | `not span.status matches "^error"` |

`span.status` is rendered as `ok`, `unset`, or `error: <message>`, so test for errors with the regex `matches "^error"`; `span.status = "error"` matches nothing.

### Precedence

`not` binds tighter than `and`, which binds tighter than `or`:

```text
# Equivalent to: (a and b) or c
a and b or c

# Use parentheses for clarity
(a and b) or c
a and (b or c)
```

For example:

```lmql
from spans()
| where span.kind = "client" and (span.duration_ms > 1000 or span.status matches "^error")
```

## Set Operators

### IN

Check membership in a set:

```lmql
from spans()
| where span.name in ("http.request", "http.response", "db.query")
```

```lmql
from spans()
| where span.resource.service_name in ("api", "web", "worker")
```

### NOT IN

```lmql
from spans()
| where span.name not in ("health.check", "metrics.scrape")
```

## Text Operators

### MATCH (Full-Text Search)

Full-text search using Tantivy index. **This is a key differentiator** - LMQL can combine full-text search with sequence operators, which no other query language supports.

```lmql
from spans()
| where span.attributes.message match "error timeout"
```

```lmql
from spans()
| where span.attributes.error_message match "connection refused"
```

**Characteristics:**
- **Indexed**: Uses Tantivy for < 500ms p95 search on terabytes of data
- **Word-based**: All query words must appear in the field
- **Case-insensitive**: "Error" matches "error"
- **Default indexed fields**: `span.name`, `span.attributes.message`, `span.attributes.error_message`

#### The Killer Combo: Full-Text + Sequence

**This is unique to LMQL.** BTQL has full-text search. BTQL has trace filtering. But BTQL cannot combine them with ordering constraints:

```lmql
# Find "rate limit" errors followed by model fallback
from spans(project = "agent")
| where span.attributes.error_message match "rate limit"   # Full-text search
| toTraces
| match {
    rate_limited: span(span.status matches "^error")
    -> fallback: span(span.attributes.is_fallback = true)
    within 10s
  }
| select rate_limited.resource.service_name as service, fallback.name as fallback_operation
```

Inside `span(...)` patterns, fields keep the `span.` prefix (`span(span.status matches "^error")`, not `span(status = "error")`). Bound names such as `rate_limited` and `fallback` can be referenced in a following `select`, but not inside another pattern's predicate.

More examples:

```lmql
# Find "timeout" errors that led to retries
from spans()
| where span.attributes.error_message match "timeout connection"
| toTraces
| match {
    timeout: span(span.status matches "^error")
    -> retry: span(span.status = "ok")
    within 60s
  }
| select timeout.name as failed_operation, retry.name as retry_operation
```

```lmql
# Find "authentication" failures with cascading errors
from spans()
| where span.attributes.message match "authentication failed"
| toTraces
| match {
    auth_fail: span(span.status matches "^error")
    -> downstream: span(span.status matches "^error")
    within 5s
  }
| select auth_fail.name as failed_operation, downstream.name as downstream_operation
```

Comparing one bound span with another inside a predicate (e.g. `span(span.name != auth_fail.name)`) is not supported yet; filter on the bound columns after the match instead.

### MATCHES (Regex)

Regular expression matching:

```lmql
from spans()
| where span.name matches "http\\..*"
```

```lmql
from spans()
| where span.attributes.url matches ".*\\/api\\/v[0-9]+\\/.*"
```

### contains()

Substring matching. This is a function, `contains(haystack, needle)`; there is no infix `contains` operator:

```lmql
from spans()
| where contains(span.name, "http")
```

```lmql
from spans()
| where contains(span.attributes.error_message, "timeout")
```

### starts_with() / ends_with()

Prefix and suffix tests are also functions (there is no `starts with` / `ends with` / `like` syntax):

```lmql
from spans()
| where starts_with(span.name, "db.")
```

```lmql
from spans()
| where ends_with(span.name, ".query")
```

## Null Handling

### IS NULL / IS NOT NULL

```lmql
from spans()
| where span.parent_id is null      # Root spans only
```

```lmql
from spans()
| where span.attributes.user_id is not null
```

### Null Behavior

Comparisons with null yield false:

```lmql
# If span.attributes.retry_count is null, this predicate is false
from spans()
| where span.attributes.retry_count > 10
```

Use `is null` explicitly:

```lmql
from spans()
| where span.attributes.retry_count is null or span.attributes.retry_count > 10
```

## Arithmetic Operators

| Operator | Description | Example |
|----------|-------------|---------|
| `+` | Addition | `span.duration_ms + 100` |
| `-` | Subtraction | `span.duration_ms - 50` |
| `*` | Multiplication | `span.duration_ms * 2` |
| `/` | Division | `span.duration_ms / 1000` |
| `%` | Modulo | `span.duration_ms % 100` |

### Usage in Expressions

```lmql
from spans()
| select
    span.name,
    span.duration_ms / 1000.0 as duration_sec
```

```lmql
from spans()
| where (span.end_time - span.start_time) > 1s
```

## BETWEEN

Range checking:

```lmql
from spans()
| where span.duration_ms between 100 and 500
```

```lmql
from spans()
| where span.start_time between ago(2h) and ago(1h)
```

### NOT BETWEEN

```lmql
from spans()
| where span.duration_ms not between 100 and 500
```

## CASE Expressions

Conditional expressions:

```lmql
from spans()
| select
    span.name,
    case
      when span.duration_ms < 100 then "fast"
      when span.duration_ms < 500 then "normal"
      else "slow"
    end as speed_category
```
