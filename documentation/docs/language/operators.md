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
| `and` | Logical AND | `span.status = "error" and span.duration_ms > 100` |
| `or` | Logical OR | `span.name = "a" or span.name = "b"` |
| `not` | Logical NOT | `not span.status = "error"` |

### Precedence

`not` binds tighter than `and`, which binds tighter than `or`:

```lmql
-- Equivalent to: (a and b) or c
a and b or c

-- Use parentheses for clarity
(a and b) or c
a and (b or c)
```

## Set Operators

### IN

Check membership in a set:

```lmql
from spans()
| where span.name in ("http.request", "http.response", "db.query")

from spans()
| where span.resource.service_name in ("api", "web", "worker")
```

### NOT IN

```lmql
from spans()
| where span.name not in ("health.check", "metrics.scrape")
```

## Text Operators

### MATCHES

Regular expression matching:

```lmql
from spans()
| where span.name matches "http\\..*"

from spans()
| where span.attributes.url matches ".*\\/api\\/v[0-9]+\\/.*"
```

### CONTAINS

Substring matching:

```lmql
from spans()
| where span.name contains "http"

from spans()
| where span.attributes.error_message contains "timeout"
```

### STARTS WITH / ENDS WITH

```lmql
from spans()
| where span.name starts with "db."

from spans()
| where span.name ends with ".query"
```

## Null Handling

### IS NULL / IS NOT NULL

```lmql
from spans()
| where span.parent_id is null      -- Root spans only

from spans()
| where span.attributes.user_id is not null
```

### Null Behavior

Comparisons with null yield false:

```lmql
-- If span.attributes.count is null, this is false
span.attributes.count > 10
```

Use `is null` explicitly:

```lmql
from spans()
| where span.attributes.count is null or span.attributes.count > 10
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

from spans()
| where (span.end_time - span.start_time) > 1s
```

## BETWEEN

Range checking:

```lmql
from spans()
| where span.duration_ms between 100 and 500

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
