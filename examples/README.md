# Examples: LLM SDKs and frameworks into LMStore

Each example runs a real library, makes model calls, and sends the traces to
LMStore over OTLP/HTTP. CI runs every example against
[simllm](https://github.com/goodput-dev/simllm) (a simulated OpenAI- and
Anthropic-compatible LLM) and an LMStore server. It then checks what was
stored:

- model calls are marked `agent.event.kind = llm_call`;
- each model call has `gen_ai.request.model` and input and output tokens;
- the expected profile matched (`lmstore.profile`);
- the session id reached `gen_ai.conversation.id`.

See [`.github/workflows/examples.yml`](../.github/workflows/examples.yml).

| Example | Library | Instrumentation | Profile |
|---|---|---|---|
| [`python/openai_sdk.py`](python/openai_sdk.py) | OpenAI Python SDK | `opentelemetry-instrumentation-openai-v2` (OTel GenAI) | `gen-ai-semconv` |
| [`python/anthropic_sdk.py`](python/anthropic_sdk.py) | Anthropic Python SDK | `opentelemetry-instrumentation-anthropic` (OpenLLMetry) | `openllmetry` |
| [`python/langchain_app.py`](python/langchain_app.py) | LangChain + LangGraph | OpenInference | `openinference` |
| [`python/llamaindex_app.py`](python/llamaindex_app.py) | LlamaIndex | OpenInference | `openinference` |
| [`python/openai_agents.py`](python/openai_agents.py) | OpenAI Agents SDK | OpenInference | `openinference` |
| [`python/pydantic_ai_app.py`](python/pydantic_ai_app.py) | Pydantic AI | built in (`Agent.instrument_all()`) | `gen-ai-semconv` |
| [`python/dspy_app.py`](python/dspy_app.py) | DSPy | OpenInference | `openinference` |
| [`python/crewai_app.py`](python/crewai_app.py) | CrewAI | OpenInference | `openinference` |
| [`python/haystack_app.py`](python/haystack_app.py) | Haystack | OpenInference | `openinference` |
| [`python/litellm_callback.py`](python/litellm_callback.py) | LiteLLM SDK | built-in `otel` callback | `gen-ai-semconv` |
| [`python/openllmetry_app.py`](python/openllmetry_app.py) | Traceloop SDK (OpenLLMetry) | `Traceloop.init(api_endpoint=...)` | `openllmetry` |
| [`typescript/openai.ts`](typescript/openai.ts) | OpenAI Node SDK | OpenInference | `openinference` |
| [`typescript/anthropic.ts`](typescript/anthropic.ts) | Anthropic TypeScript SDK | OpenInference | `openinference` |
| [`typescript/vercel-ai.ts`](typescript/vercel-ai.ts) | Vercel AI SDK 7 | `@ai-sdk/otel` (GenAI semconv) | `gen-ai-semconv` |
| [`typescript/mastra.ts`](typescript/mastra.ts) | Mastra | `@mastra/otel-exporter` | `gen-ai-semconv` |

Vercel AI SDK 6 and earlier (`experimental_telemetry`, `ai.*` attributes)
are mapped by the `vercel-ai` profile; see
[harness profiles](../documentation/docs/guides/harness-profiles.md).

## Run one

Start simllm and LMStore, then run the check:

```bash
simllm serve -c examples/simllm.yaml -l 127.0.0.1:8081 &
lmstore server --no-auth &   # HTTP on 8080, OTLP/HTTP on 4318

python3 examples/check.py openai-python langchain   # a few
python3 examples/check.py --all                     # all of them
```

Python examples are [PEP 723](https://peps.python.org/pep-0723/) scripts
run with `uv run --script`, so each one brings its own dependencies.
TypeScript examples need Node 22.18 or later, which runs `.ts` files
directly; install their dependencies with `npm ci --prefix examples/typescript`.

To use an example in your own app, point it at your server and project:

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export LMSTORE_INGEST_KEY=lms_ingest_...
export OPENAI_API_KEY=...            # or OPENAI_BASE_URL for a compatible server
uv run --script examples/python/openai_sdk.py
```
