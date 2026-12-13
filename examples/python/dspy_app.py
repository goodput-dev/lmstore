# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "dspy>=2.6",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "openinference-instrumentation-dspy>=0.1.20",
# ]
# ///
"""DSPy, traced with OpenInference, into LMStore.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run dspy_app.py
"""
import os

from _lmstore import SESSION_ID, model, setup

provider = setup("example-dspy")

import dspy  # noqa: E402
from openinference.instrumentation import using_session  # noqa: E402
from openinference.instrumentation.dspy import DSPyInstrumentor  # noqa: E402

DSPyInstrumentor().instrument(tracer_provider=provider)
lm = dspy.LM(
    f"openai/{model()}",
    api_base=os.environ.get("OPENAI_BASE_URL"),
    api_key=os.environ.get("OPENAI_API_KEY", "sk-test"),
    model_type="chat",  # Chat Completions: what simllm and most compatible servers serve
    max_tokens=64,
    cache=False,
)
dspy.configure(lm=lm, adapter=dspy.JSONAdapter())
qa = dspy.Predict("question -> answer")
with using_session(SESSION_ID):
    try:
        print(qa(question="What is DSPy?").answer)
    except Exception as e:  # simllm returns lorem-ipsum text, not the JSON DSPy parses
        print(f"(answer not parsed: {type(e).__name__}); the LM call was still traced")
provider.shutdown()
