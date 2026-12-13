# /// script
# requires-python = ">=3.10,<3.14"
# dependencies = [
#   "crewai>=0.100",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "openinference-instrumentation-crewai>=0.1.10",
#   "openinference-instrumentation-openai>=0.1.30",
# ]
# ///
"""CrewAI, traced with OpenInference (CrewAI agents and tasks, OpenAI model
calls), into LMStore. CrewAI's own anonymous telemetry is turned off.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run crewai_app.py
"""
import os

os.environ.setdefault("CREWAI_DISABLE_TELEMETRY", "true")
os.environ.setdefault("CREWAI_TRACING_ENABLED", "false")

from _lmstore import SESSION_ID, model, setup  # noqa: E402

provider = setup("example-crewai")

from crewai import LLM, Agent, Crew, Task  # noqa: E402
from openinference.instrumentation import using_session  # noqa: E402
from openinference.instrumentation.crewai import CrewAIInstrumentor  # noqa: E402
from openinference.instrumentation.openai import OpenAIInstrumentor  # noqa: E402

CrewAIInstrumentor().instrument(tracer_provider=provider)
OpenAIInstrumentor().instrument(tracer_provider=provider)  # CrewAI 1.x calls OpenAI natively

llm = LLM(model=f"openai/{model()}", base_url=os.environ.get("OPENAI_BASE_URL"), api_key=os.environ.get("OPENAI_API_KEY", "sk-test"), max_tokens=64)
writer = Agent(role="Writer", goal="Write one sentence", backstory="Concise.", llm=llm, max_iter=1, verbose=False)
task = Task(description="Write one sentence about tracing.", expected_output="One sentence.", agent=writer)
with using_session(SESSION_ID):
    print(Crew(agents=[writer], tasks=[task], verbose=False).kickoff())
provider.shutdown()
