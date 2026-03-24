# Fallback Detection

AI systems often use model fallbacks for reliability: GPT-4 fails, fall back to GPT-3.5. Claude fails, fall back to Gemini. Detecting and analyzing these patterns helps optimize cost and reliability.

## Use Cases Covered

- Detect primary-to-fallback model transitions
- Analyze fallback rates by error type
- Calculate cost impact of fallbacks
- Find cascading multi-tier fallbacks

## Query 1: Primary-to-Fallback Transitions

Detect when GPT-4 failures trigger GPT-3.5 fallbacks:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    primary: span(name = "llm.completion"
                  and attributes.model = "gpt-4"
                  and status = "error")
    -> fallback: span(name = "llm.completion"
                      and attributes.model = "gpt-3.5-turbo")
    within 10s
  }
| select
    trace_id,
    primary.attributes.error_type as failure_reason,
    fallback.duration_ms as fallback_latency,
    fallback.attributes.completion_tokens as fallback_tokens
```

**What this finds:** Every instance where GPT-4 failed and triggered a GPT-3.5-turbo fallback within 10 seconds.

## Query 2: Fallback Rate by Error Type

Understand why fallbacks happen:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| match {
    primary: span(name = "llm.completion" and status = "error")
    -> fallback: span(name = "llm.completion" and status = "ok")
    within 30s
  }
| summarize
    count(*) as fallback_count,
    avg(fallback.duration_ms) as avg_fallback_latency
  by primary.attributes.model, primary.attributes.error_type
| sort fallback_count desc
```

**What this finds:** Fallback counts grouped by primary model and error type. Helps prioritize which error types to address.

## Query 3: Cost Impact of Fallbacks

Calculate how much fallbacks cost you:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| where span.name = "llm.completion"
| summarize
    sum(span.attributes.cost_usd) as total_cost,
    sum(case when span.attributes.is_fallback = true
        then span.attributes.cost_usd else 0 end) as fallback_cost
  by day(span.ts)
| select
    day,
    total_cost,
    fallback_cost,
    100.0 * fallback_cost / total_cost as fallback_cost_percent
```

**What this finds:** Daily breakdown of total LLM cost vs. fallback cost. High fallback cost percentage indicates unreliable primary models.

## Query 4: Multi-Tier Fallback Chains

Detect cascading fallbacks (primary -> secondary -> tertiary):

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| to traces by trace_id
| match {
    tier1: span(name = "llm.completion"
                and attributes.model in ("gpt-4", "claude-3-opus")
                and status = "error")
    -> tier2: span(name = "llm.completion"
                   and attributes.model in ("gpt-3.5-turbo", "claude-3-sonnet")
                   and status = "error")
    within 20s
    -> tier3: span(name = "llm.completion" and status = "ok")
    within 20s
  }
| select
    trace_id,
    tier1.attributes.model as primary,
    tier2.attributes.model as secondary,
    tier3.attributes.model as final,
    tier1.attributes.error_type as primary_error,
    tier2.attributes.error_type as secondary_error
```

**What this finds:** Traces where two fallbacks occurred before success. Indicates severe reliability issues.

## Query 5: Fallback Latency Impact

Compare latency of primary vs. fallback completions:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 24h
| where span.name = "llm.completion"
| summarize
    p50(span.duration_ms) as p50_latency,
    p95(span.duration_ms) as p95_latency,
    count(*) as calls
  by span.attributes.model, span.attributes.is_fallback
| sort span.attributes.model, span.attributes.is_fallback
```

**What this finds:** Latency comparison between normal calls and fallback calls. Fallbacks often have different latency characteristics.

## Query 6: Fallback by Time of Day

Identify if fallbacks correlate with time (e.g., peak hours):

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| where span.name = "llm.completion"
| summarize
    count(*) as total,
    count(case when span.attributes.is_fallback = true then 1 end) as fallbacks,
    100.0 * count(case when span.attributes.is_fallback = true then 1 end) / count(*) as fallback_rate
  by hour_of_day(span.ts)
| sort hour_of_day
```

## Monitoring Aggregations

### Daily Fallback Summary

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 30d
| where span.name = "llm.completion"
| summarize
    count(*) as total_completions,
    count(case when span.attributes.is_fallback = true then 1 end) as fallbacks,
    sum(span.attributes.cost_usd) as total_cost,
    sum(case when span.attributes.is_fallback = true
        then span.attributes.cost_usd else 0 end) as fallback_cost
  by day(span.ts)
| select
    day,
    total_completions,
    fallbacks,
    100.0 * fallbacks / total_completions as fallback_rate,
    fallback_cost
| sort day desc
```

### Fallback by Model Pair

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| match {
    primary: span(name = "llm.completion" and status = "error")
    -> fallback: span(name = "llm.completion" and status = "ok")
    within 30s
  }
| summarize
    count(*) as transitions,
    avg(fallback.duration_ms) as avg_latency
  by primary.attributes.model as from_model, fallback.attributes.model as to_model
| sort transitions desc
```

## Streaming Alert: Excessive Fallbacks

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "llm.completion"
| window tumble(5m) on span.ts
| summarize
    count(*) as total,
    count(case when span.attributes.is_fallback = true then 1 end) as fallbacks
| where fallbacks > 20 and (100.0 * fallbacks / total) > 25
```

**Triggers when:** Fallback rate exceeds 25% over 5 minutes with more than 20 fallback events.

## Instrumentation Checklist

To use these queries effectively, ensure your LLM completions include:

```yaml
span_name: "llm.completion"
attributes:
  model: "gpt-4"            # Model identifier
  is_fallback: false        # True if this is a fallback attempt
  fallback_reason: "rate_limit"  # Why fallback was triggered
  primary_model: "gpt-4"    # Original intended model (on fallback)
  error_type: "rate_limit"  # On failure: error category
  cost_usd: 0.045           # Cost of this completion
  prompt_tokens: 1500
  completion_tokens: 500
```

## Related Use Cases

- [Tool Call Failures](tool-call-failures.md) - Tool failures that trigger fallbacks
- [Score Regression](score-regression.md) - Quality impact of fallbacks
- [Latency Analysis](latency-analysis.md) - Latency impact of fallbacks
