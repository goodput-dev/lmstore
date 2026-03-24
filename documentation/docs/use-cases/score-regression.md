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
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| where span.name = "evaluation.score"
| where span.attributes.score < 0.7
| to traces by trace_id
| match {
    llm: span(name = "llm.completion")
  }
| summarize
    count(*) as low_score_traces,
    avg(span.attributes.score) as avg_score
  by llm.attributes.model
| sort low_score_traces desc
```

**What this finds:** Models most frequently associated with low evaluation scores.

## Query 2: Score vs Trace Complexity

Does complexity (more spans) correlate with lower scores?

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| match {
    score: span(name = "evaluation.score")
  }
| summarize
    avg(score.attributes.score) as avg_score,
    count(*) as traces
  by trace:span_count
| sort trace:span_count
```

**What this finds:** Relationship between trace complexity and quality scores.

## Query 3: Tool Usage and Low Scores

Find if specific tools correlate with score drops:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| where exists span(name = "evaluation.score" and attributes.score < 0.5)
| where exists span(name = "tool.call")
| match {
    tool: span(name = "tool.call")
  }
| summarize count(*) as low_score_with_tool
  by tool.attributes.tool
| sort low_score_with_tool desc
```

**What this finds:** Which tools appear most often in low-scoring traces.

## Query 4: Score Trend Over Time

Track score trends by day and model version:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 30d
| where span.name = "evaluation.score"
| summarize
    avg(span.attributes.score) as avg_score,
    p50(span.attributes.score) as median_score,
    count(*) as evaluations
  by day(span.ts), span.attributes.model_version
| sort day desc
```

**What this finds:** Daily score trends per model version, useful for detecting regressions.

## Query 5: Fallback Correlation with Low Scores

Find if fallbacks correlate with quality drops:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| match {
    primary: span(name = "llm.completion" and status = "error")
    -> fallback: span(name = "llm.completion" and status = "ok")
    within 30s
  }
| where exists span(name = "evaluation.score" and attributes.score < 0.6)
| summarize count(*) as low_score_fallback_traces
  by primary.attributes.model as primary_model,
     fallback.attributes.model as fallback_model
| sort low_score_fallback_traces desc
```

**What this finds:** Model fallback combinations associated with low scores.

## Query 6: High vs Low Score Comparison

Compare characteristics of high vs low scoring traces:

```lmql
-- Low scoring traces
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| where exists span(name = "evaluation.score" and attributes.score < 0.5)
| summarize
    count(*) as traces,
    avg(trace:span_count) as avg_spans,
    avg(trace:duration) as avg_duration
| select "low" as score_bucket, traces, avg_spans, avg_duration

-- Compare to high scoring traces
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| where exists span(name = "evaluation.score" and attributes.score >= 0.8)
| summarize
    count(*) as traces,
    avg(trace:span_count) as avg_spans,
    avg(trace:duration) as avg_duration
| select "high" as score_bucket, traces, avg_spans, avg_duration
```

## Query 7: Score by Error Presence

Do traces with errors score lower?

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| match {
    score: span(name = "evaluation.score")
  }
| summarize
    avg(score.attributes.score) as avg_score,
    count(*) as traces
  by trace.has_error
```

**What this finds:** Average score comparison between traces with and without errors.

## Query 8: Score by Evaluator Type

Compare scores across different evaluation criteria:

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| where span.name = "evaluation.score"
| summarize
    avg(span.attributes.score) as avg_score,
    p50(span.attributes.score) as median,
    count(*) as evaluations
  by span.attributes.evaluator
| sort avg_score
```

**What this finds:** Which evaluation criteria (relevance, accuracy, etc.) have the lowest scores.

## Monitoring Aggregations

### Daily Score Summary

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 14d
| where span.name = "evaluation.score"
| summarize
    avg(span.attributes.score) as avg_score,
    p10(span.attributes.score) as p10_score,
    p50(span.attributes.score) as median_score,
    count(*) as evaluations,
    count(case when span.attributes.score < 0.5 then 1 end) as low_score_count
  by day(span.ts)
| select
    day,
    avg_score,
    median_score,
    evaluations,
    low_score_count,
    100.0 * low_score_count / evaluations as low_score_rate
| sort day desc
```

### Score by Model and Evaluator

```lmql
from spans(project = "agent-prod")
| where span.ts >= now() - 7d
| to traces by trace_id
| match {
    score: span(name = "evaluation.score"),
    llm: span(name = "llm.completion")
  }
| summarize
    avg(score.attributes.score) as avg_score,
    count(*) as samples
  by llm.attributes.model, score.attributes.evaluator
| where samples > 10
| sort avg_score
```

## Streaming Alert: Score Drop

```lmql
mode streaming
from spans(project = "agent-prod")
| where span.name = "evaluation.score"
| window tumble(15m) on span.ts
| summarize
    avg(span.attributes.score) as avg_score,
    count(*) as evaluations,
    count(case when span.attributes.score < 0.5 then 1 end) as low_scores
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
