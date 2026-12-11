# Score Regression

Evaluation scores drop, but why? You need to correlate score changes with specific model versions, tool usage patterns, or trace characteristics.

## Use Cases Covered

- Identify low-scoring traces by model
- Correlate scores with tool usage
- Detect score trends over time
- Link fallback usage to quality drops
- Find patterns associated with low scores

## Query 1: Low-Scoring Traces by Model

Find which models produce low-quality outputs:

```lmql
let low_score = span(span.name = "evaluation.score" and span.attributes.score < 0.7);
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| where exists low_score
| match {
    llm: span(span.name = "llm.completion")
  }
| summarize low_score_matches = count(*)
  by llm.attributes.model
| sort low_score_matches desc
```

The low-score filter is applied at the trace level with `exists`, so the trace keeps its
LLM spans for the `match`. (Filtering spans down to `evaluation.score` before `toTraces`
would drop the LLM spans.)

**What this finds:** Models most frequently associated with low evaluation scores.

## Query 2: Score vs Trace Complexity

Does complexity (more spans) correlate with lower scores?

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| match {
    score: span(span.name = "evaluation.score")
  }
| summarize
    avg_score = avg(score.attributes.score),
    trace_count = count(*)
  by trace.span_count
```

**What this finds:** Relationship between trace complexity and quality scores.

## Query 3: Tool Usage and Low Scores

Find if specific tools correlate with score drops:

```lmql
let low_score = span(span.name = "evaluation.score" and span.attributes.score < 0.5);
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| where exists low_score
| match {
    tool: span(span.name = "tool.call")
  }
| summarize low_score_with_tool = count(*)
  by tool.attributes.tool
| sort low_score_with_tool desc
```

**What this finds:** Which tools appear most often in low-scoring traces.

## Query 4: Score Trend Over Time

Track score trends by day and model version:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 30d
| where span.name = "evaluation.score"
| summarize
    avg_score = avg(span.attributes.score),
    median_score = p50(span.attributes.score),
    evaluations = count(*)
  by day(span.start_time), span.attributes.model_version
```

**What this finds:** Daily score trends per model version, useful for detecting regressions.

## Query 5: Fallback Correlation with Low Scores

Find if fallbacks correlate with quality drops:

```lmql
let low_score = span(span.name = "evaluation.score" and span.attributes.score < 0.6);
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| where exists low_score
| match {
    primary: span(span.name = "llm.completion" and span.status matches "^error")
    -> fallback: span(span.name = "llm.completion" and not (span.status matches "^error"))
    within 30s
  }
| summarize low_score_fallback_traces = count(*)
  by primary.attributes.model, fallback.attributes.model
| sort low_score_fallback_traces desc
```

**What this finds:** Model fallback combinations associated with low scores.

## Query 6: High vs Low Score Comparison

Compare characteristics of high vs low scoring traces:

```lmql
# Low scoring traces
let low_score = span(span.name = "evaluation.score" and span.attributes.score < 0.5);
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| where exists low_score
| summarize
    trace_count = count(*),
    avg_spans = avg(trace.span_count),
    avg_duration = avg(trace.duration_ms)
```

```lmql
# Compare to high scoring traces
let high_score = span(span.name = "evaluation.score" and span.attributes.score >= 0.8);
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| where exists high_score
| summarize
    trace_count = count(*),
    avg_spans = avg(trace.span_count),
    avg_duration = avg(trace.duration_ms)
```

## Query 7: Score by Error Presence

Do traces with errors score lower?

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| match {
    score: span(span.name = "evaluation.score")
  }
| summarize
    avg_score = avg(score.attributes.score),
    trace_count = count(*)
  by trace.error_count > 0
```

**What this finds:** Average score comparison between traces with and without errors.

## Query 8: Score by Evaluator Type

Compare scores across different evaluation criteria:

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| where span.name = "evaluation.score"
| summarize
    avg_score = avg(span.attributes.score),
    median_score = p50(span.attributes.score),
    evaluations = count(*)
  by span.attributes.evaluator
| sort avg_score
```

**What this finds:** Which evaluation criteria (relevance, accuracy, etc.) have the lowest scores.

## Monitoring Aggregations

### Daily Score Summary

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 14d
| where span.name = "evaluation.score"
| summarize
    avg_score = avg(span.attributes.score),
    median_score = p50(span.attributes.score),
    evaluations = count(*),
    low_score_count = count(case when span.attributes.score < 0.5 then 1 end)
  by day(span.start_time)
```

The low-score rate is `low_score_count / evaluations`. Low percentiles such as p10 are not
available; the supported percentiles are p50, p90, p95 and p99.

### Score by Model and Evaluator

```lmql
from spans(project = "agent-prod")
| where span.start_time >= now() - 7d
| toTraces
| match {
    llm: span(span.name = "llm.completion")
    -> score: span(span.name = "evaluation.score")
  }
| summarize
    avg_score = avg(score.attributes.score),
    samples = count(*)
  by llm.attributes.model, score.attributes.evaluator
| where samples > 10
| sort avg_score
```

A `match` block holds a single pattern (a `->` sequence or a hierarchy operator such as
`parent_of`); listing unordered patterns separated by commas is not supported, so this
pairs each LLM completion with an evaluation that follows it in the same trace.

## Streaming Alert: Score Drop

```lmql
streaming
from spans(project = "agent-prod")
| where span.name = "evaluation.score"
| window tumble(15m) on span.start_time
| summarize
    avg_score = avg(span.attributes.score),
    evaluations = count(*),
    low_scores = count(case when span.attributes.score < 0.5 then 1 end)
  by span.attributes.evaluator
| where avg_score < 0.6 and evaluations > 20
```

**Triggers when:** Average score drops below 0.6 with sufficient sample size.

## Instrumentation Checklist

To correlate scores with trace patterns, ensure you have:

```yaml
# Evaluation span
span_name: "evaluation.score"
attributes:
  score: 0.85                   # 0-1 scale
  evaluator: "relevance"        # Evaluation type
  model_version: "v1.2.3"       # Model version being evaluated
  ground_truth_id: "gt_123"     # Reference to ground truth if applicable

# LLM completion (for correlation)
span_name: "llm.completion"
attributes:
  model: "gpt-4"
  model_version: "v1.2.3"
  is_fallback: false
```

## Related Use Cases

- [Fallback Detection](fallback-detection.md) - Fallback impact on quality
- [Behavior Anomalies](behavior-anomalies.md) - Unusual patterns affecting scores
- [Latency Analysis](latency-analysis.md) - Speed vs quality tradeoffs
