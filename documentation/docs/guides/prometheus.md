# Prometheus and Grafana

LMStore counts model calls, tokens, reported cost and coding-agent tool
decisions as they are ingested. The counts are exposed on its Prometheus
endpoint (`/metrics` on the metrics address, default `:9090`), so Grafana,
Alertmanager or any Prometheus-compatible system can chart spend and alert
on it without querying LMStore.

| Metric | Type | Labels |
|---|---|---|
| `lmql_llm_calls_total` | counter | `project`, `harness`, `model` |
| `lmql_llm_tokens_total` | counter | `project`, `harness`, `model`, `type` (`input`, `output`, `cache_read`, `cache_write`, `reasoning`) |
| `lmql_llm_cost_usd_total` | counter | `project`, `harness`, `model` |
| `lmql_tool_decisions_total` | counter | `project`, `harness`, `tool`, `decision` (`accept`, `reject`, `modify`, ...) |

`harness` is the coding agent (`claude-code`, `codex`, `copilot`, ...) set
by a [harness profile](harness-profiles.md), or the service name for other
applications. The counters use the same canonical fields as the Sessions and
Spend pages:

- a model call is a span or event with `agent.event.kind = llm_call`, so
  agent and chain spans that repeat their children's usage are not counted
  twice;
- agents that report usage on events and can also send spans for the same
  calls (Claude Code and Codex with `--traces`, Gemini CLI, Qwen Code) are
  counted from their events only;
- repeated records from cloud pushes (Cursor) are dropped before counting;
- cost is what the agent or library reported, usually an estimate. It is
  counted wherever the agent reports it (Codex reports it on a separate
  turn-cost event). Cost sent only as an OTLP metric (Cursor) is not added
  to `lmql_llm_cost_usd_total`.

Counters start at zero when the server starts and count what that server
ingested. Every node in a distributed deployment exposes its own, so sum
them across instances in PromQL. For history from before the server started,
query LMStore with LMQL.

Each metric keeps at most 2000 distinct label sets. Further model or tool
names are counted under `other`, so unexpected label values cannot grow
`/metrics` without bound.

## Scrape

```yaml
# prometheus.yml
scrape_configs:
  - job_name: lmstore
    static_configs:
      - targets: ["lmstore:9090"]
```

## PromQL

```promql
# Spend per agent, last 24 hours
sum by (harness) (increase(lmql_llm_cost_usd_total[24h]))

# Tokens per minute by model
sum by (model) (rate(lmql_llm_tokens_total{type=~"input|output"}[5m])) * 60

# Share of input served from cache, per agent
sum by (harness) (rate(lmql_llm_tokens_total{type="cache_read"}[1h]))
  / sum by (harness) (rate(lmql_llm_tokens_total{type=~"input|cache_read"}[1h]))

# Rejected tool decisions per hour, by agent and tool
sum by (harness, tool) (increase(lmql_tool_decisions_total{decision="reject"}[1h]))
```

An alert on spend:

```yaml
groups:
  - name: llm-spend
    rules:
      - alert: LLMSpendHigh
        expr: sum by (project) (increase(lmql_llm_cost_usd_total[1h])) > 50
        for: 5m
        annotations:
          summary: "LLM spend in {{ $labels.project }} above $50 in the last hour"
```

In Grafana, add Prometheus as a data source and use these queries in a
dashboard. For per-session or per-trace detail, link panels to the LMStore
web UI.
