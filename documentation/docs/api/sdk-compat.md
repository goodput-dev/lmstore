# Langfuse and LangSmith SDKs

Applications already instrumented with the Langfuse or LangSmith SDK can send their traces to LMStore without code changes: point the SDK's host at LMStore's OTLP/HTTP port (4318) and use an LMStore ingest key as the secret.

Everything arrives as OpenTelemetry spans with GenAI attributes, so the same LMQL works for SDK traces and OTLP traces:

```
from spans()
| where span.attributes.gen_ai.request.model is not null
| summarize calls = count(), input = sum(span.attributes.gen_ai.usage.input_tokens) by span.attributes.gen_ai.request.model
```

## Langfuse

```bash
export LANGFUSE_HOST=http://localhost:4318
export LANGFUSE_PUBLIC_KEY=pk-lf-anything      # any value
export LANGFUSE_SECRET_KEY=lms_ingest_...      # an LMStore ingest key
```

| SDK | Endpoint |
|---|---|
| Python and JS v3 and later (OpenTelemetry) | `POST /api/public/otel/v1/traces` |
| Python v2 and other clients of the batch API | `POST /api/public/ingestion` |
| Health check | `GET /api/public/health` |

The SDKs authenticate with `Basic base64(public_key:secret_key)`. LMStore takes the secret key as the ingest key, or the public key when the secret is empty.

| Langfuse | LMStore span |
|---|---|
| observation `id`, `traceId`, `parentObservationId` | span id, trace id, parent (UUIDs are kept as trace ids and hashed into span ids) |
| `generation` / `tool` / `agent` / `embedding` | `gen_ai.operation.name` = `chat` / `execute_tool` / `invoke_agent` / `embeddings` |
| `model` | `gen_ai.request.model` |
| `usage` / `usageDetails` (`input`, `output`, `promptTokens`, …) | `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens` |
| `costDetails.total` (or the sum), `usage.totalCost` | `gen_ai.usage.cost` |
| trace `sessionId`, `userId`, `name`, `tags` | `gen_ai.conversation.id`, `user.id`, `langfuse.trace.name`, `langfuse.trace.tags` on each observation |
| `metadata` | `metadata.<key>` |
| `input`, `output` | `input.value`, `output.value` |
| `level: ERROR` with `statusMessage` | span status `error: <statusMessage>` |
| `event-create` | a zero-length span |

With the batch API, a trace is not a span of its own: its fields are copied onto its observations, and an observation without a parent is a root span. Scores (`score-create`) and SDK logs are accepted and not stored yet.

## LangSmith

```bash
export LANGSMITH_ENDPOINT=http://localhost:4318
export LANGSMITH_API_KEY=lms_ingest_...        # an LMStore ingest key
export LANGSMITH_TRACING=true
```

| Endpoint | |
|---|---|
| `GET /info` | answers `use_multipart_endpoint: false`, so the SDK sends JSON batches |
| `POST /runs/batch` | `{"post": [...], "patch": [...]}` |
| `POST /runs`, `PATCH /runs/{id}` | one run at a time |
| `POST /otel/v1/traces` | LangSmith's OpenTelemetry mode |

| LangSmith run | LMStore span |
|---|---|
| `id`, `trace_id`, `parent_run_id` | span id, trace id, parent |
| `run_type` `llm` / `tool` / `embedding` | `gen_ai.operation.name` = `chat` / `execute_tool` / `embeddings`; `langsmith.run_type` |
| `extra.metadata.ls_model_name`, `extra.invocation_params.model` | `gen_ai.request.model` |
| `extra.metadata.ls_provider` | `gen_ai.system` |
| `outputs.usage_metadata`, `outputs.llm_output.token_usage` | `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens` |
| `extra.metadata.thread_id` (or `session_id`, `conversation_id`) | `gen_ai.conversation.id` |
| `session_name` (the LangSmith project) | `service.name` |
| `error` | span status `error: <error>` |

## Runs that arrive in two halves

Both SDKs send a record when it starts and an update when it ends. LMStore holds the first half in memory until the second arrives and writes one span. A half that waits more than 10 minutes is written as it is. Halves held in memory are lost if the server stops before they complete.

## Projects

An ingest key writes to its project, whatever the SDK sends. With an admin API key, the span's `service.name` (the Langfuse SDK's `langfuse`, or the LangSmith project) chooses the project unless the request carries `x-lmql-project`.

## Clients that cannot send headers

Some OpenTelemetry clients take only an endpoint URL: GitHub Copilot's VS Code settings (`github.copilot.chat.otel.otlpEndpoint`) have no headers field, and Cline reads only its `CLINE_OTEL_*` variables. For them, put the ingest key in the path:

```
http://localhost:4318/k/lms_ingest_.../v1/traces   (and /v1/logs, /v1/metrics)
```

so the endpoint to configure is `http://localhost:4318/k/lms_ingest_...`. The key then appears in URLs, in the client's settings and in proxy or access logs, so this route accepts **only project ingest keys** (configured `auth.ingest_keys` or stored `lms_ingest_` keys). Admin keys (`auth.api_keys`) and API keys (`lms_key_`, any role) are rejected with `403` here even though they can ingest from a header. Give each such client its own ingest key, and use headers wherever the client supports them.

## Try it

`scripts/sdk-compat/` has one script per SDK. With a server running and an ingest key:

```bash
export HOST=http://localhost:4318 KEY=lms_ingest_...
uv run --with langfuse scripts/sdk-compat/lf_v3plus.py
uv run --with 'langfuse<3' scripts/sdk-compat/lf_v2.py
LANGSMITH_TRACING=true uv run --with langsmith scripts/sdk-compat/ls.py
```
