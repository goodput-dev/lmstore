# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "anthropic>=0.40",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "opentelemetry-instrumentation-anthropic>=0.40",
# ]
# ///
"""Anthropic Python SDK, traced with OpenLLMetry's
opentelemetry-instrumentation-anthropic, into LMStore.

    ANTHROPIC_BASE_URL=http://localhost:8080 ANTHROPIC_API_KEY=sk-test uv run anthropic_sdk.py
"""
import os

from _lmstore import SESSION_ID, setup

provider = setup("example-anthropic-python")

from anthropic import Anthropic  # noqa: E402
from opentelemetry import trace  # noqa: E402
from opentelemetry.instrumentation.anthropic import AnthropicInstrumentor  # noqa: E402

AnthropicInstrumentor().instrument()

client = Anthropic()
with trace.get_tracer("example").start_as_current_span("support.workflow", attributes={
    "traceloop.span.kind": "workflow",
    "traceloop.association.properties.session_id": SESSION_ID,
}):
    r = client.messages.create(
        model=os.environ.get("EXAMPLE_MODEL", "claude-3-sonnet"),
        max_tokens=32,
        messages=[{"role": "user", "content": "Say hello"}],
    )
    print(r.content[0].text)
provider.shutdown()
