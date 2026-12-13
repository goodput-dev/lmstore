# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "pydantic-ai-slim[openai]>=1.0",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
# ]
# ///
"""Pydantic AI with its built-in OpenTelemetry instrumentation (GenAI
semantic conventions), into LMStore. No Logfire account needed.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run pydantic_ai_app.py
"""
import os

from _lmstore import SESSION_ID, model, setup

provider = setup("example-pydantic-ai")

from opentelemetry import trace  # noqa: E402
from pydantic_ai import Agent  # noqa: E402
from pydantic_ai.models.openai import OpenAIChatModel  # noqa: E402
from pydantic_ai.providers.openai import OpenAIProvider  # noqa: E402

Agent.instrument_all()
llm = OpenAIChatModel(
    model(),
    provider=OpenAIProvider(base_url=os.environ.get("OPENAI_BASE_URL"), api_key=os.environ.get("OPENAI_API_KEY", "sk-test")),
)
agent = Agent(llm, instructions="Answer briefly.")
with trace.get_tracer("example").start_as_current_span(
    "invoke_agent example", attributes={"gen_ai.operation.name": "invoke_agent", "gen_ai.conversation.id": SESSION_ID}
):
    print(agent.run_sync("What is Pydantic?").output)
provider.shutdown()
