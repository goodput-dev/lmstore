"""Shared setup for the examples: an OpenTelemetry tracer provider that
exports OTLP/HTTP to LMStore.

Environment (all optional):
  OTEL_EXPORTER_OTLP_ENDPOINT  LMStore's OTLP/HTTP base URL (http://localhost:4318)
  LMSTORE_INGEST_KEY           a project ingest key (lms_ingest_...)
  OTEL_SERVICE_NAME            service name the spans are stored under
  OPENAI_BASE_URL / ANTHROPIC_BASE_URL point the SDKs at simllm or a real provider
"""
import os

from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor

ENDPOINT = os.environ.get("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318").rstrip("/")
SESSION_ID = os.environ.get("LMSTORE_EXAMPLE_SESSION", "example-session-1")


def headers() -> dict:
    key = os.environ.get("LMSTORE_INGEST_KEY")
    return {"Authorization": f"Bearer {key}"} if key else {}


def setup(service: str) -> TracerProvider:
    """Install a global tracer provider exporting to LMStore and return it."""
    name = os.environ.get("OTEL_SERVICE_NAME", service)
    provider = TracerProvider(resource=Resource.create({"service.name": name}))
    provider.add_span_processor(
        SimpleSpanProcessor(OTLPSpanExporter(endpoint=f"{ENDPOINT}/v1/traces", headers=headers()))
    )
    trace.set_tracer_provider(provider)
    return provider


def model() -> str:
    """The model to ask for (simllm serves gpt-4o-mini and claude-3-sonnet)."""
    return os.environ.get("EXAMPLE_MODEL", "gpt-4o-mini")
