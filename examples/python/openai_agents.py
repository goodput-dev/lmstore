# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "openai-agents>=0.2",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "openinference-instrumentation-openai-agents>=1.0",
# ]
# ///
"""OpenAI Agents SDK, traced with OpenInference, into LMStore.

The SDK's own trace export (to OpenAI) is replaced by the OpenInference
processor, so nothing is sent anywhere but LMStore. Chat Completions is used
so any OpenAI-compatible upstream works.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run openai_agents.py
"""
from _lmstore import SESSION_ID, model, setup

provider = setup("example-openai-agents")

from agents import Agent, Runner, set_default_openai_api, set_trace_processors  # noqa: E402
from openinference.instrumentation import using_session  # noqa: E402
from openinference.instrumentation.openai_agents import OpenAIAgentsInstrumentor  # noqa: E402

set_default_openai_api("chat_completions")
set_trace_processors([])  # drop the default exporter to OpenAI's platform
OpenAIAgentsInstrumentor().instrument(tracer_provider=provider)

agent = Agent(name="triage", instructions="Answer in one short sentence.", model=model())
with using_session(SESSION_ID):
    print(Runner.run_sync(agent, "What does an observability store do?").final_output)
provider.shutdown()
