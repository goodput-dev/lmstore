# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "litellm>=1.60",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
# ]
# ///
"""LiteLLM's built-in OpenTelemetry callback (`callbacks=["otel"]`), into
LMStore. The same settings work for the LiteLLM proxy
(`litellm_settings: callbacks: ["otel"]` plus these environment variables).

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run litellm_callback.py
"""
import os

from _lmstore import ENDPOINT, SESSION_ID, headers, model

os.environ.setdefault("OTEL_EXPORTER", "otlp_http")
os.environ.setdefault("OTEL_ENDPOINT", f"{ENDPOINT}/v1/traces")
os.environ.setdefault("OTEL_SERVICE_NAME", "example-litellm")
if headers():
    os.environ.setdefault("OTEL_HEADERS", "Authorization=" + headers()["Authorization"])

import litellm  # noqa: E402

litellm.callbacks = ["otel"]
r = litellm.completion(
    model=f"openai/{model()}",
    api_base=os.environ.get("OPENAI_BASE_URL"),
    api_key=os.environ.get("OPENAI_API_KEY", "sk-test"),
    messages=[{"role": "user", "content": "Say hi"}],
    max_tokens=16,
    metadata={"session_id": SESSION_ID},
)
print(r.choices[0].message.content)
# The callback exports in a background batch processor: flush before exit.
from opentelemetry import trace  # noqa: E402

trace.get_tracer_provider().force_flush()
