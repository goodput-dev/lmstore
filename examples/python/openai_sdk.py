# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "openai>=1.60",
#   "httpx",
#   "opentelemetry-util-genai<1",  # openai-v2 2.4b0 imports a module util-genai 1.x removed
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "opentelemetry-instrumentation-openai-v2>=2.1b0",
# ]
# ///
"""OpenAI Python SDK, traced with the official OpenTelemetry GenAI
instrumentation (opentelemetry-instrumentation-openai-v2), into LMStore.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run openai_sdk.py
"""
from _lmstore import SESSION_ID, model, setup

provider = setup("example-openai-python")

from openai import OpenAI  # noqa: E402
from opentelemetry import trace  # noqa: E402
from opentelemetry.instrumentation.openai_v2 import OpenAIInstrumentor  # noqa: E402

OpenAIInstrumentor().instrument()

client = OpenAI()
tracer = trace.get_tracer("example")
with tracer.start_as_current_span("invoke_agent example", attributes={
    "gen_ai.operation.name": "invoke_agent",
    "gen_ai.conversation.id": SESSION_ID,
}):
    for question in ["What is OTLP?", "And GenAI semconv?"]:
        r = client.chat.completions.create(
            model=model(), messages=[{"role": "user", "content": question}], max_tokens=32
        )
        print(r.choices[0].message.content)
provider.shutdown()
