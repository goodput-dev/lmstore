# Functions

## Aggregation Functions

Used with `summarize` to compute aggregate values. Name the result with `alias = agg(expr)` (not `agg(expr) as alias`); without an alias the column gets a default name such as `count` or `sum_duration_ms`. The available aggregates are `count`, `sum`, `avg`, `min`, `max`, `p50`, `p90`, `p95` and `p99`.

### count

Count rows, non-null values, or distinct values:

```lmql
from spans()
| summarize
    total = count(),                             # Count all rows (also count(*))
    child_spans = count(span.parent_id),         # Count non-null values
    unique_traces = count(distinct span.trace_id) # Count distinct values
```

### sum

Sum numeric values:

```lmql
from spans()
| summarize total_ms = sum(span.duration_ms)
```

### avg

Average of numeric values:

```lmql
from spans()
| summarize avg_latency = avg(span.duration_ms)
```

### min / max

Minimum and maximum values:

```lmql
from spans()
| summarize
    min_latency = min(span.duration_ms),
    max_latency = max(span.duration_ms)
```

### Percentiles

Calculate percentile values:

| Function | Description |
|----------|-------------|
| `p50()` | 50th percentile (median) |
| `p90()` | 90th percentile |
| `p95()` | 95th percentile |
| `p99()` | 99th percentile |

```lmql
from spans()
| summarize
    median_ms = p50(span.duration_ms),
    p95_ms = p95(span.duration_ms),
    p99_ms = p99(span.duration_ms)
  by span.resource.service_name
```

### count(distinct ...)

Count unique values. There is no `count_distinct()` function; use `count(distinct expr)`:

```lmql
from spans()
| summarize unique_traces = count(distinct span.trace_id)
```

## Time Functions

### now

Current timestamp:

```lmql
from spans()
| where span.start_time > now() - 1h
```

### ago

Relative time in the past:

```lmql
from spans()
| where span.start_time > ago(24h)   # Last 24 hours; also ago(1h), ago(7d), ...
```

Supported units:

| Unit | Description |
|------|-------------|
| `ms` | Milliseconds |
| `s` | Seconds |
| `m` | Minutes |
| `h` | Hours |
| `d` | Days |

### Duration Literals

Duration literals are written without quotes and can be used anywhere a duration is expected (`ago(...)`, `now() - 1h`, `within 5s`, `window tumble(5m)`):

```text
100ms   # 100 milliseconds
1s      # 1 second
30m     # 30 minutes
2h      # 2 hours
7d      # 7 days
```

### date / year / month / day / hour / minute / second

Extract date and time components:

```lmql
from spans()
| select
    span.name,
    date(span.start_time) as start_date,
    hour(span.start_time) as start_hour
```

The functions can also be used directly as group-by keys:

```lmql
from spans()
| summarize spans_n = count() by date(span.start_time), hour(span.start_time)
```

## String Functions

### concat

Concatenate strings:

```lmql
from spans()
| select concat(span.resource.service_name, "/", span.name) as full_name
```

### lower / upper

Case conversion:

```lmql
from spans()
| select
    lower(span.name) as name_lower,
    upper(span.resource.service_name) as service_upper
```

### trim / ltrim / rtrim

Remove whitespace:

```lmql
from spans()
| select
    trim(span.attributes.message) as message,
    ltrim(span.name) as name_ltrim,
    rtrim(span.name) as name_rtrim
```

### substring

Extract substring (0-based start, optional length). `substr` is an alias:

```lmql
from spans()
| select substring(span.name, 0, 10) as short_name
```

### length

String length. `len` is an alias:

```lmql
from spans()
| select length(span.name) as name_length
```

### replace

Replace substring:

```lmql
from spans()
| select replace(span.name, ".", "_") as normalized_name
```

### contains / starts_with / ends_with

Substring, prefix and suffix tests. These are functions; there is no infix `contains`, `starts with` or `ends with` operator:

```lmql
from spans()
| where contains(span.name, "http") or starts_with(span.name, "db.") or ends_with(span.name, ".query")
```

### regex_match / regex_extract

Regex test and capture (the `matches` operator is the infix form of `regex_match`):

```lmql
from spans()
| where regex_match(span.name, "^chat ")
| select regex_extract(span.name, "^chat (.+)$", 1) as model
```

## Math Functions

### abs

Absolute value:

```lmql
from spans()
| select abs(span.attributes.delta)
```

### floor / ceil

Round down/up:

```lmql
from spans()
| select
    floor(span.duration_ms / 100) * 100 as bucket,
    ceil(span.duration_ms / 1000.0) as seconds_rounded_up
```

`round(x)` and `sqrt(x)` are also available.

### pow

Exponentiation:

```lmql
from spans()
| select pow(span.duration_ms, 2) as squared
```

### log

Logarithm:

```lmql
from spans()
| select
    log(span.duration_ms) as log_latency,         # natural log
    log(span.duration_ms, 10) as log10_latency    # with base
```

## Conditional Functions

### coalesce

Return first non-null value:

```lmql
from spans()
| select coalesce(span.attributes.user_id, span.attributes.session_id, "unknown")
```

### nullif

Return null if values are equal:

```lmql
from spans()
| select nullif(span.attributes.retry_count, 0) as retries  # null if retry_count is 0
```

### if

Conditional expression:

```lmql
from spans()
| select if(span.duration_ms > 500, "slow", "fast") as speed
```

## Type Functions

### to_int / to_float / to_string / to_bool

Type casting. Short aliases: `int`, `float`, `str`, `bool` (there is no `string()`):

```lmql
from spans()
| select
    to_int(span.attributes.retry_count) as retries,
    to_float(span.duration_ms) / 1000.0 as seconds,
    to_string(span.attributes.user_id) as user_id,
    to_bool(span.attributes.is_retry) as is_retry
```
