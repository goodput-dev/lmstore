# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "haystack-ai>=2.10",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "openinference-instrumentation-haystack>=0.1.20",
# ]
# ///
"""Haystack, traced with OpenInference, into LMStore.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run haystack_app.py
"""
import os

from _lmstore import SESSION_ID, model, setup

provider = setup("example-haystack")

from haystack import Pipeline  # noqa: E402
from haystack.components.builders import ChatPromptBuilder  # noqa: E402
from haystack.components.generators.chat import OpenAIChatGenerator  # noqa: E402
from haystack.dataclasses import ChatMessage  # noqa: E402
from haystack.utils import Secret  # noqa: E402
from openinference.instrumentation import using_session  # noqa: E402
from openinference.instrumentation.haystack import HaystackInstrumentor  # noqa: E402

HaystackInstrumentor().instrument(tracer_provider=provider)

pipe = Pipeline()
pipe.add_component("prompt", ChatPromptBuilder(template=[ChatMessage.from_user("Explain {{topic}} briefly.")], required_variables=["topic"]))
pipe.add_component("llm", OpenAIChatGenerator(
    model=model(),
    api_key=Secret.from_token(os.environ.get("OPENAI_API_KEY", "sk-test")),
    api_base_url=os.environ.get("OPENAI_BASE_URL"),
    generation_kwargs={"max_tokens": 32},
))
pipe.connect("prompt.prompt", "llm.messages")
with using_session(SESSION_ID):
    print(pipe.run({"prompt": {"topic": "pipelines"}})["llm"]["replies"][0].text)
provider.shutdown()
