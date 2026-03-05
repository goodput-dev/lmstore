When Braintrust says it has a “custom query language,” it’s mainly referring to **BTQL (Braintrust Query Language)** — a **pipe-delimited, clause-based query syntax** that sits alongside their SQL support. In practice, Braintrust gives you **two ways to query the same underlying observability/eval data**:

1. **SQL** (Braintrust’s SQL dialect for logs/experiments/datasets)
2. **BTQL** (their native, pipeline-style query language)

Braintrust auto-detects which one you’re using based on how the query starts. ([Braintrust][1])

---

## What “custom query language” means in Braintrust

### BTQL = pipeline clauses over AI/trace data

BTQL looks like a pipeline where each stage is an explicit clause (think “query plan as a readable pipeline”):

* `select:` (like SQL `SELECT`)
* `from:` (like SQL `FROM …`)
* `filter:` (like SQL `WHERE`)
* `dimensions:` (like SQL `GROUP BY`)
* `final_filter:` (like SQL `HAVING`)
* `sort:` (like SQL `ORDER BY`)
* `limit:` (like SQL `LIMIT`)
* `cursor:` (like SQL `OFFSET`/pagination)

Braintrust’s docs literally map SQL ↔ BTQL clause-by-clause. ([Braintrust][1])

**Example (from their docs/UI/API patterns):**

* SQL style filtering in the UI: `WHERE scores.Factuality > 0.8`
* BTQL style (via API): `select: * | from: project_logs('<PROJECT_ID>') | filter: scores.Factuality > 0.8 | limit: 100` ([Braintrust][2])

So “custom query language” = **BTQL’s clause pipeline syntax**, not “we invented SQL.”

---

## Why Braintrust bothered to invent BTQL (what it enables)

### 1) Querying *traces/spans*, not just rows

Braintrust’s core objects aren’t just flat events. They store **structured AI interactions**: prompts, inputs/outputs, tool calls, nested spans, metrics, scores, tags, metadata, errors, etc. The query layer has to handle:

* nested objects (`metadata.model`, `scores.Factuality`)
* arrays (`tags INCLUDES 'feedback'`)
* full-text search (`MATCH`)
* and “shape” selection like **spans vs traces vs summary** views of the same underlying data ([Braintrust][1])

Braintrust explicitly documents that queries can operate over multiple “data shapes” (`spans`, `traces`, `summary`) and that some aggregations become trace-level when using the right shape. ([Braintrust][1])

### 2) A query format that’s easy to generate/edit programmatically

BTQL’s “one clause per stage” structure is friendly for:

* building queries in code
* composing query fragments
* UI tooling (toggle filters, add a sort, add a limit without rewriting a full SQL string)
* and LLM-assisted query building (Braintrust’s UI has “Generate”/Loop features that produce queries from natural language) ([Braintrust][2])

### 3) It’s also the API surface for “advanced queries”

Braintrust exposes a `/btql` API endpoint for advanced querying (even if you’re writing SQL-like logic, the “advanced query” interface is framed around BTQL). ([Braintrust][2])

---

## How it fits into the overall Braintrust product

Braintrust positions itself as an **AI observability + evals** platform:

* **Traces**: reconstruct multi-step agent execution (model calls, tools, branching, etc.) ([Braintrust][3])
* **Evals**: offline/online scoring, regression detection, quality metrics ([Braintrust][4])
* **Annotation**: human feedback / corrective signals ([Braintrust][3])

The query language (SQL/BTQL) is what makes all that data **filterable, aggregatable, and operational** (dashboards, investigations, alerts, reports).

### Alerts/automation use queries too

Their alerts configuration references SQL/filters to define “which logs trigger,” and elsewhere they call out BTQL filters for selecting spans to score in online eval workflows. ([Braintrust][5])

---

## The “custom DB” angle: Brainstore

Braintrust also emphasizes that they built a purpose-built backend (“Brainstore”) for fast ingest + query over AI traces/spans. In their architecture docs, Brainstore is described as using **object storage + a streaming Rust engine** to load spans in real time and support deep search. ([Braintrust][6])

That’s relevant because BTQL/SQL are just the language layer — Brainstore is the execution layer they’re betting on for “interactive at scale.”

---

## Mental model: what you can do with BTQL/SQL in Braintrust

If you’re evaluating the product, the practical meaning of “custom query language” is:

* **Debug:** “show me traces where tool X was called, latency > p95, and factuality < 0.7”
* **Quality:** aggregate scores by prompt version / model / endpoint over time
* **Ops:** drive alerts off query results (error rates, latency spikes, quality drift)
* **Curation:** filter production logs into datasets for offline eval loops ([Braintrust][7])

---

If you tell me what you’re trying to do with Braintrust (e.g., “agent traces with tool calls + memory,” or “CI regression evals,” or “production scoring + alerting”), I’ll translate that into **concrete BTQL/SQL query patterns** and also point out where Braintrust’s model differs from ClickHouse/Splunk-style observability stacks.

[1]: https://www.braintrust.dev/docs/reference/sql "SQL queries - Braintrust"
[2]: https://www.braintrust.dev/docs/observe/filter "Filter and search logs - Braintrust"
[3]: https://www.braintrust.dev/blog/three-pillars-ai-observability?utm_source=chatgpt.com "The three pillars of AI observability - Blog - Braintrust"
[4]: https://www.braintrust.dev/docs/reference/glossary "Glossary - Braintrust"
[5]: https://www.braintrust.dev/docs/admin/automations/alerts?utm_source=chatgpt.com "Set up alerts - Braintrust"
[6]: https://www.braintrust.dev/docs/admin/architecture "Architecture - Braintrust"
[7]: https://www.braintrust.dev/docs/annotate/datasets?utm_source=chatgpt.com "Build datasets - Braintrust"

