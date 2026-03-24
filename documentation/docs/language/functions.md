# Functions

## Aggregation Functions

Used with `summarize` to compute aggregate values.

### count

Count rows or non-null values:

```lmql
summarize count()                    -- Count all rows
summarize count(span.parent_id)      -- Count non-null values
```

### sum

Sum numeric values:

```lmql
summarize sum(span.duration_ms)
```

### avg

Average of numeric values:

```lmql
summarize avg(span.duration_ms) as avg_latency
```

### min / max

Minimum and maximum values:

```lmql
summarize
    min(span.duration_ms) as min_latency,
    max(span.duration_ms) as max_latency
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
    p50(span.duration_ms) as median,
    p95(span.duration_ms) as p95,
    p99(span.duration_ms) as p99
  by span.resource.service_name
```

### count_distinct

Count unique values:

```lmql
summarize count_distinct(span.trace_id) as unique_traces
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
| where span.start_time > ago(1h)    -- Last hour
| where span.start_time > ago(24h)   -- Last 24 hours
| where span.start_time > ago(7d)    -- Last 7 days
```

Supported units:

| Unit | Description |
|------|-------------|
| `s` | Seconds |
| `m` | Minutes |
| `h` | Hours |
| `d` | Days |

### Duration Literals

```lmql
1s      -- 1 second
30m     -- 30 minutes
2h      -- 2 hours
7d      -- 7 days
```

### date / hour / day

Extract date components:

```lmql
from spans()
| select
    date(span.start_time) as day,
    hour(span.start_time) as hour
| summarize count() by day, hour
```

## String Functions

### concat

Concatenate strings:

```lmql
select concat(span.resource.service_name, "/", span.name) as full_name
```

### lower / upper

Case conversion:

```lmql
select lower(span.name)
select upper(span.resource.service_name)
```

### trim / ltrim / rtrim

Remove whitespace:

```lmql
select trim(span.attributes.message)
select ltrim(span.name)
select rtrim(span.name)
```

### substring

Extract substring:

```lmql
select substring(span.name, 0, 10) as short_name
```

### length

String length:

```lmql
select length(span.name) as name_length
```

### replace

Replace substring:

```lmql
select replace(span.name, ".", "_") as normalized_name
```

## Math Functions

### abs

Absolute value:

```lmql
select abs(span.attributes.delta)
```

### floor / ceil

Round down/up:

```lmql
select floor(span.duration_ms / 100) * 100 as bucket
select ceil(span.duration_ms / 1000.0) as seconds_rounded_up
```

### pow

Exponentiation:

```lmql
select pow(span.duration_ms, 2) as squared
```

### log

Logarithm:

```lmql
select log(span.duration_ms) as log_latency
select log(span.duration_ms, 10) as log10_latency
```

## Conditional Functions

### coalesce

Return first non-null value:

```lmql
select coalesce(span.attributes.user_id, span.attributes.session_id, "unknown")
```

### nullif

Return null if values are equal:

```lmql
select nullif(span.attributes.count, 0)  -- Returns null if count is 0
```

### if

Conditional expression:

```lmql
select if(span.duration_ms > 500, "slow", "fast") as speed
```

## Type Functions

### int / float / string / bool

Type casting:

```lmql
select int(span.attributes.count)
select float(span.duration_ms) / 1000.0
select string(span.attributes.user_id)
select bool(span.attributes.is_retry)
```
