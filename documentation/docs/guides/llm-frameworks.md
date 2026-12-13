# LLM SDKs and frameworks

LMStore takes standard OpenTelemetry traces. Any library traced with one of
the three common GenAI conventions works without an LMStore SDK:

- **OpenTelemetry GenAI semantic conventions** (`gen_ai.*`): the official
  instrumentations, Pydantic AI, LiteLLM, Vercel AI SDK 7, Mastra.
- **OpenInference** (`llm.*`, `openinference.span.kind`): Arize's
  instrumentations for LangChain, LlamaIndex, DSPy, CrewAI, Haystack, the
  OpenAI Agents SDK, and the OpenAI and Anthropic SDKs.
- **OpenLLMetry** (`gen_ai.*` and `traceloop.*`): Traceloop's SDK and
  instrumentations.

On ingest, [profiles](harness-profiles.md) map each convention onto the same
canonical attributes:

- `agent.event.kind = llm_call` on model calls only, so agent, chain and
  step spans that repeat their children's usage are not counted twice;
- `gen_ai.request.model`;
- `gen_ai.usage.input_tokens` and `gen_ai.usage.output_tokens`;
- cache tokens;
- `gen_ai.conversation.id`, from the session.

The **Sessions** and **Spend** pages and one set of LMQL queries then work
the same for every library.

Each library below has a runnable example in
[`examples/`](https://github.com/goodput-dev/lmstore/tree/main/examples). CI runs
each one against [simllm](https://github.com/goodput-dev/simllm) and an
LMStore server, and checks the stored mapping.

## Exporter setup

Every example sends OTLP/HTTP to LMStore with a project ingest key:

```python
from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor

provider = TracerProvider()
provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter(
    endpoint="http://localhost:4318/v1/traces",
    headers={"Authorization": "Bearer lms_ingest_..."},
)))
trace.set_tracer_provider(provider)
```

Or with the standard environment variables, which most SDKs read:

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer lms_ingest_..."
export OTEL_SERVICE_NAME=my-app
```

## Python

| Library | Instrument with | Example |
|---|---|---|
| OpenAI SDK | `opentelemetry-instrumentation-openai-v2`: `OpenAIInstrumentor().instrument()` | `python/openai_sdk.py` |
| Anthropic SDK | `opentelemetry-instrumentation-anthropic`: `AnthropicInstrumentor().instrument()` | `python/anthropic_sdk.py` |
| LangChain, LangGraph | `openinference-instrumentation-langchain`: `LangChainInstrumentor().instrument()` | `python/langchain_app.py` |
| LlamaIndex | `openinference-instrumentation-llama-index`: `LlamaIndexInstrumentor().instrument()` | `python/llamaindex_app.py` |
| OpenAI Agents SDK | `openinference-instrumentation-openai-agents`: `OpenAIAgentsInstrumentor().instrument()` | `python/openai_agents.py` |
| Pydantic AI | built in: `Agent.instrument_all()` | `python/pydantic_ai_app.py` |
| DSPy | `openinference-instrumentation-dspy`: `DSPyInstrumentor().instrument()` | `python/dspy_app.py` |
| CrewAI | `openinference-instrumentation-crewai` plus `-litellm` | `python/crewai_app.py` |
| Haystack | `openinference-instrumentation-haystack`: `HaystackInstrumentor().instrument()` | `python/haystack_app.py` |
| LiteLLM (SDK or proxy) | built in: `litellm.callbacks = ["otel"]`, `OTEL_EXPORTER=otlp_http`, `OTEL_ENDPOINT=http://localhost:4318/v1/traces`, `OTEL_HEADERS=Authorization=Bearer lms_ingest_...` | `python/litellm_callback.py` |
| Traceloop SDK (OpenLLMetry) | `Traceloop.init(api_endpoint="http://localhost:4318", headers={...})` | `python/openllmetry_app.py` |

Sessions: OpenInference's `using_session(id)` and OpenLLMetry's
`Traceloop.set_association_properties({"session_id": id})` both reach
`gen_ai.conversation.id`. With the plain OTel GenAI instrumentations, set
`gen_ai.conversation.id` on a parent span.

## TypeScript

| Library | Instrument with | Example |
|---|---|---|
| OpenAI Node SDK | `@arizeai/openinference-instrumentation-openai` (`manuallyInstrument(OpenAI)` in ESM) | `typescript/openai.ts` |
| Anthropic SDK | `@arizeai/openinference-instrumentation-anthropic` | `typescript/anthropic.ts` |
| Vercel AI SDK 7 | `@ai-sdk/otel`: `registerTelemetry(new OpenTelemetry())` | `typescript/vercel-ai.ts` |
| Vercel AI SDK 6 and earlier | `experimental_telemetry: { isEnabled: true }` (mapped by the `vercel-ai` profile) | |
| Mastra | `@mastra/otel-exporter` with `provider: { custom: { endpoints: { traces: ".../v1/traces" }, protocol: "http/protobuf" } }` | `typescript/mastra.ts` |

## Gateways

- **[ultrallm](https://ultrallm.goodput.dev)** (0.2.0 and later): the
  `lmstore` callback exports one OTLP/HTTP span per request, in the OTel GenAI
  conventions plus `agent.cost.usd`, so the `gen-ai-semconv` profile maps model,
  tokens and cost with no extra setup. In ultrallm's `config.yaml`:

  ```yaml
  litellm_settings:
    success_callback: ["lmstore"]
    failure_callback: ["lmstore"]
  ```

  and in its environment:

  ```bash
  export LMSTORE_ENDPOINT=http://localhost:4318   # ultrallm appends /v1/traces
  export LMSTORE_API_KEY=lms_ingest_...           # sent as Authorization: Bearer
  export OTEL_SERVICE_NAME=ultrallm               # span.resource.service_name
  ```

  `gen_ai.request.model` is the model name the client asked for (the
  ultrallm model group); `gen_ai.response.model` is what the provider answered
  with. Failed requests arrive as error spans with `error.type`. Clients that
  only change their base URL to ultrallm are captured this way, which also
  covers coding agents that emit no telemetry of their own. The span attributes
  are listed in ultrallm's
  [TELEMETRY.md](https://github.com/goodput-dev/ultrallm/blob/main/docs/TELEMETRY.md#lmstore-lmstore-preset).
- **LiteLLM proxy**: `litellm_settings: callbacks: ["otel"]` with the same
  `OTEL_*` variables as the SDK above.
- **Langfuse and LangSmith SDKs**: point them at LMStore's
  [compatible endpoints](../api/sdk-compat.md).

## Queries

```lmql
// Model calls, tokens and cost by service and model, any library
from spans()
| where span.attributes.agent.event.kind = "llm_call"
| summarize calls = count(),
    input = sum(span.attributes.gen_ai.usage.input_tokens),
    output = sum(span.attributes.gen_ai.usage.output_tokens),
    cost = sum(span.attributes.agent.cost.usd)
  by span.resource.service_name, span.attributes.gen_ai.request.model
```

Cost is stored only when the library reports it (OpenInference's
`llm.cost.total`, `gen_ai.usage.cost`, or ultrallm's `agent.cost.usd`).
LMStore does not yet estimate cost from a price table.
