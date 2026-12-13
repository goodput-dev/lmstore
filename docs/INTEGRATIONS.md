# Integrations: LMStore compared with Langfuse, Braintrust, LangSmith, Arize Phoenix and Helicone

Last researched: **2026-12-12**, from each vendor's current documentation (sources at the end). LMStore cells describe this repository's `main`.

**What the cells mean**
- **yes**: a documented, first-party integration. For LMStore, every "yes" has a test in this repository (linked in the LMStore notes).
- **via OTel**: no dedicated page, but the product's OTLP endpoint maps the convention the integration emits (OpenInference, OTel GenAI `gen_ai.*` or OpenLLMetry).
- **proxy**: captured by pointing the client's base URL at the vendor's proxy or gateway.
- **no**: not found in the vendor's current docs. That means "not documented", not "impossible".
- **roadmap**: LMStore only; planned, with a GitHub issue.
- **?**: could not be determined.

Vendor context:
- Phoenix means open-source Arize Phoenix, not Arize AX.
- Helicone was acquired in 2026 and its docs describe several integrations as "maintained but no longer actively developed".

## 1. Ingest protocols

| Integration | LMStore | Langfuse | Braintrust | LangSmith | Phoenix | Helicone |
|---|---|---|---|---|---|---|
| OTLP traces over HTTP (protobuf and JSON) | yes | yes | yes | yes | yes | no |
| OTLP over gRPC | yes | no | no | no | yes | no |
| OTLP logs and metrics | yes | no | logs only | no | no | no |
| OTel GenAI semconv (`gen_ai.*`, both generations) | yes | yes | yes | yes | yes | no |
| OpenInference mapping | yes | yes | yes | yes | yes (native) | no |
| OpenLLMetry (Traceloop) mapping | yes | yes | yes | yes | via OTel | yes |
| Vercel AI SDK (`ai.*`) mapping | yes | yes | yes | yes | yes | no |
| Langfuse SDK ingest API | yes | yes (native) | no | no | no | no |
| LangSmith SDK ingest API | yes | no | no | yes (native) | no | no |
| Proxy / gateway capture | roadmap ([#25](https://github.com/goodput-dev/lmstore/issues/25)): ultrallm's `lmstore` callback works; the example and CI check are still to come | yes | yes | yes (beta) | no | yes (core product) |

## 2. Coding agents

Goodput's focus. "yes" for LMStore means: a harness profile maps the agent's own OTLP into sessions, tokens, cost and tool decisions; `lmstore connect <agent>` writes or prints its config; and a golden fixture test covers it.

| Agent | LMStore | Langfuse | Braintrust | LangSmith | Phoenix | Helicone |
|---|---|---|---|---|---|---|
| Claude Code | yes | yes | yes | yes | yes | proxy |
| Claude Agent SDK | yes | yes | yes | yes | yes | proxy |
| Codex CLI | yes | yes | yes | yes | yes | proxy |
| Gemini CLI | yes | no | no | proxy | yes | no |
| Qwen Code | yes | no | no | no | no | no |
| GitHub Copilot CLI | yes | yes | no | yes | yes | no |
| GitHub Copilot in VS Code | yes | yes | no | yes | yes | no |
| OpenCode | yes | yes | yes | yes | yes | no |
| Goose | yes | yes | no | no | no | no |
| Cline | yes | no | no | no | no | no |
| Cursor (enterprise OTel push) | yes | yes | yes | yes | yes | no |
| Kiro (enterprise OTel push) | yes | yes | no | no | yes | no |

How competitors capture coding agents differs: Langfuse, Braintrust, LangSmith and Phoenix mostly install **hooks or plugins** that read transcripts, or route traffic through a **gateway**. LMStore ingests each agent's **native OpenTelemetry** (events, metrics and traces), so it needs no plugin and gets the agent's own token, cost and tool-decision data.

## 3. SDKs and model providers

| Integration | LMStore | Langfuse | Braintrust | LangSmith | Phoenix | Helicone |
|---|---|---|---|---|---|---|
| OpenAI SDK, Python | yes | yes | yes | yes | yes | proxy |
| OpenAI SDK, TypeScript | yes | yes | yes | yes | yes | proxy |
| Anthropic SDK, Python | yes | via OTel | yes | yes | yes | proxy |
| Anthropic SDK, TypeScript | yes | via OTel | yes | yes | yes | proxy |
| Gemini / Google GenAI | via OTel | yes | yes | yes | yes | proxy |
| AWS Bedrock | via OTel | yes | yes | yes | yes | proxy |
| Mistral, Groq, Together, ... | via OTel | yes | yes | partly | yes | proxy |

## 4. Agent and LLM frameworks

| Framework | LMStore | Langfuse | Braintrust | LangSmith | Phoenix | Helicone |
|---|---|---|---|---|---|---|
| LangChain | yes | yes | yes | yes | yes | proxy |
| LangGraph | yes | yes | yes | yes | yes | proxy |
| LlamaIndex | yes | yes | yes | via OTel | yes | proxy |
| Vercel AI SDK | yes | yes | yes | yes | yes | proxy |
| OpenAI Agents SDK | yes | yes | yes | yes | yes | proxy |
| Pydantic AI | yes | yes | yes | yes | yes | no |
| DSPy | yes | yes | yes | via OTel | yes | proxy |
| CrewAI | yes | yes | yes | yes | yes | proxy |
| Mastra | yes | yes | yes | yes | yes | no |
| Haystack | yes | yes | via OTel | via OTel | yes | no |
| AutoGen / AG2, Google ADK, smolagents, Semantic Kernel, Strands, Instructor | via OTel | yes | mostly yes | mostly yes | yes | some proxy |

## 5. Gateways

| Gateway | LMStore | Langfuse | Braintrust | LangSmith | Phoenix | Helicone |
|---|---|---|---|---|---|---|
| LiteLLM (SDK callback and proxy) | yes | yes | SDK only | yes | yes | yes |
| ultrallm (Goodput) | roadmap ([#25](https://github.com/goodput-dev/lmstore/issues/25)) | no | no | no | no | no |
| Portkey | via OTel | yes | no | no | yes | no |
| OpenRouter | via OTel | yes | yes | no | yes | proxy |
| Vercel AI Gateway | via OTel | yes | yes | no | no | no |

## 6. Platform

| Feature | LMStore | Langfuse | Braintrust | LangSmith | Phoenix | Helicone |
|---|---|---|---|---|---|---|
| Alerts and webhooks (Slack, generic) | roadmap ([#22](https://github.com/goodput-dev/lmstore/issues/22)); Prometheus alerting on the `lmql_llm_*` counters meanwhile | yes | yes | yes | no | yes |
| GitHub Action for eval regression gates | yes (`goodput-dev/lmstore/actions/eval`) | CI guide | yes | tutorial | pytest guide | no |
| Export to S3/GCS (Parquet/JSONL) | roadmap ([#23](https://github.com/goodput-dev/lmstore/issues/23)) | yes | yes | yes (Enterprise) | no | no |
| Warehouse export (ClickHouse/BigQuery) | roadmap ([#23](https://github.com/goodput-dev/lmstore/issues/23)) | ClickHouse | no | BigQuery | no | no |
| Prometheus / Grafana | yes (LLM calls, tokens, cost and tool decisions on `/metrics`) | no | no | no | no | no |
| Datasets / experiments API | roadmap ([#24](https://github.com/goodput-dev/lmstore/issues/24)) | yes | yes | yes | yes | partly |
| Eval SDK (`Eval(data, task, scores)`) | roadmap ([#24](https://github.com/goodput-dev/lmstore/issues/24)) | yes | yes | yes | yes | no |
| Built-in scorers | yes (`lmstore eval`, Rhai) | yes | yes | yes | yes | no |
| Query language over traces | yes (LMQL and SQL) | no | SQL (BTQL) | no | no | HQL |
| IDE extension | yes (VS Code) | no | MCP | no | no | no |
| Self-host / licence | yes, Apache-2.0 | yes, MIT core + EE | Enterprise only | Enterprise only | yes, ELv2 | yes, Apache-2.0 |

## How LMStore's "yes" cells are tested

- **Coding agents:** `crates/lmql-ingest/tests/harness_profiles.rs` runs golden OTLP payloads per agent (`crates/lmql-ingest/tests/fixtures/harness/`, generated by `scripts/fixtures/harness_fixtures.py` from each agent's documented format) through the profiles. Claude Code is also covered by payloads recorded from a real session (`claude_code_fixtures.rs`). `lmstore connect` has tests in `crates/lmql-cli/src/connect_cmd.rs`.
- **SDKs, frameworks and LiteLLM:** every one has an example in `examples/`. The **Examples** workflow runs the real library against simllm and an LMStore server, then checks the stored mapping with `examples/check.py`: model calls, model, tokens, the profile that matched, and the session id.
- **Conventions (OTel GenAI, OpenInference, OpenLLMetry, Vercel `ai.*`):** unit tests in `crates/lmql-ingest/src/profiles/tests.rs` and the fixtures above.
- **Langfuse and LangSmith SDK ingest:** `crates/lmql-server/tests/sdk_compat.rs`.
- **Prometheus:** `crates/lmql-core/src/metrics.rs` and `harness_profiles.rs` (`usage_metrics_count_calls_tokens_cost_and_decisions`).
- **Eval gate action:** the **Eval action** workflow runs `actions/eval` against a server loaded with the fixtures, once to pass and once to fail.

## Sources (accessed 2026-12-12)

**Langfuse:** https://langfuse.com/llms-integrations.txt · https://langfuse.com/llms.txt · https://langfuse.com/integrations/native/opentelemetry · https://langfuse.com/docs/api-and-data-platform/features/export-to-blob-storage · https://langfuse.com/self-hosting/license-key · https://langfuse.com/integrations/developer-tools/claude-code · https://langfuse.com/resources/engineering/coding-agent-tracing · https://langfuse.com/integrations/model-providers/anthropic · https://langfuse.com/integrations/no-code/goose · https://langfuse.com/docs/gateway/overview

**Braintrust:** https://docs.braintrust.dev/llms.txt · https://docs.braintrust.dev/integrations/sdk-integrations/opentelemetry/send-traces-and-logs · https://docs.braintrust.dev/integrations/sdk-integrations/opentelemetry/attributes · https://docs.braintrust.dev/integrations/developer-tools/claude-code · https://docs.braintrust.dev/integrations/ai-providers/gemini · https://docs.braintrust.dev/integrations/sdk-integrations/litellm · https://www.braintrust.dev/docs/evaluate/run-in-ci · https://docs.braintrust.dev/observe/alerts · https://www.braintrust.dev/docs/admin/automations/data-management · https://www.braintrust.dev/docs/admin/self-hosting/deploy

**LangSmith:** https://docs.langchain.com/langsmith/integrations · https://docs.langchain.com/llms.txt · https://docs.langchain.com/langsmith/trace-with-opentelemetry · https://docs.langchain.com/langsmith/data-export · https://docs.langchain.com/langsmith/alerts · https://docs.langchain.com/langsmith/trace-claude-code · https://docs.langchain.com/langsmith/llm-gateway-coding-agents · https://docs.langchain.com/langsmith/pytest

**Arize Phoenix:** https://arize.com/docs/phoenix/integrations · https://arize.com/docs/phoenix/llms.txt · https://arize.com/docs/phoenix/tracing/concepts-tracing/translating-conventions · https://arize.com/docs/phoenix/self-hosting/license · https://github.com/Arize-ai/coding-harness-tracing

**Helicone:** https://docs.helicone.ai/llms.txt · https://docs.helicone.ai/integrations/anthropic/claude-code · https://docs.helicone.ai/getting-started/integration-method/openllmetry · https://docs.helicone.ai/features/alerts

**Lowest-confidence cells** (re-check before quoting): LangSmith and Helicone licences; whether Langfuse ships a packaged GitHub Action; Langfuse and LangSmith OTLP logs/metrics; Braintrust gRPC (marked "no" only because it is undocumented).
