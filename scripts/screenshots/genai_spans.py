#!/usr/bin/env python3
"""Send agent traces with OpenTelemetry GenAI spans (gen_ai.*) to LMStore over OTLP gRPC.

Each trace is one agent run: an `invoke_agent` root span, `chat <model>` LLM
calls carrying gen_ai.request.model and token usage, and `execute_tool` spans,
some of which fail. The data is seeded, so every run sends the same shapes.

  uv run --with opentelemetry-sdk --with opentelemetry-exporter-otlp-proto-grpc \
      scripts/screenshots/genai_spans.py --endpoint localhost:4317 --key lms_ingest_... --traces 40
"""
from __future__ import annotations

import argparse
import random
import time

from opentelemetry import trace
from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor
from opentelemetry.trace import SpanKind, Status, StatusCode

MODELS = [("openai", "gpt-4o"), ("openai", "gpt-4o-mini"), ("anthropic", "claude-sonnet-4")]
TOOLS = ["search_docs", "lookup_order", "refund_order"]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--endpoint", default="localhost:4317")
    ap.add_argument("--key", default="", help="ingest or API key (sent as Authorization: Bearer)")
    ap.add_argument("--traces", type=int, default=40)
    ap.add_argument("--seed", type=int, default=7)
    args = ap.parse_args()
    rng = random.Random(args.seed)

    provider = TracerProvider(
        resource=Resource.create({"service.name": "support-agent", "service.namespace": "support"})
    )
    headers = {"authorization": f"Bearer {args.key}"} if args.key else None
    exporter = OTLPSpanExporter(endpoint=args.endpoint, insecure=True, headers=headers)
    provider.add_span_processor(BatchSpanProcessor(exporter))
    tracer = provider.get_tracer("genai-demo")

    tool_errors = 0
    for _ in range(args.traces):
        system, model = rng.choice(MODELS)
        with tracer.start_as_current_span(
            "invoke_agent support-bot",
            attributes={"gen_ai.operation.name": "invoke_agent", "gen_ai.agent.name": "support-bot"},
        ):
            for step in range(rng.randint(1, 3)):
                with tracer.start_as_current_span(f"chat {model}", kind=SpanKind.CLIENT) as llm:
                    llm.set_attribute("gen_ai.operation.name", "chat")
                    llm.set_attribute("gen_ai.system", system)
                    llm.set_attribute("gen_ai.request.model", model)
                    llm.set_attribute("gen_ai.usage.input_tokens", rng.randint(400, 2400))
                    llm.set_attribute("gen_ai.usage.output_tokens", rng.randint(40, 600))
                    time.sleep(rng.uniform(0.002, 0.01))
                tool = rng.choice(TOOLS)
                with tracer.start_as_current_span(f"execute_tool {tool}") as span:
                    span.set_attribute("gen_ai.operation.name", "execute_tool")
                    span.set_attribute("gen_ai.tool.name", tool)
                    if tool == "refund_order" and rng.random() < 0.5:
                        span.set_status(Status(StatusCode.ERROR, "upstream timeout"))
                        tool_errors += 1
                    time.sleep(rng.uniform(0.001, 0.004))

    provider.shutdown()
    print(f"sent {args.traces} agent traces to {args.endpoint} ({tool_errors} failed tool calls)")


if __name__ == "__main__":
    main()
