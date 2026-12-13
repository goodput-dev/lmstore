# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "llama-index-core>=0.12",
#   "llama-index-llms-openai-like>=0.3",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "openinference-instrumentation-llama-index>=4.0",
# ]
# ///
"""LlamaIndex, traced with OpenInference, into LMStore.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run llamaindex_app.py
"""
import os

from _lmstore import SESSION_ID, model, setup

provider = setup("example-llamaindex")

from llama_index.core.llms import ChatMessage  # noqa: E402
from llama_index.llms.openai_like import OpenAILike  # noqa: E402
from openinference.instrumentation import using_session  # noqa: E402
from openinference.instrumentation.llama_index import LlamaIndexInstrumentor  # noqa: E402

LlamaIndexInstrumentor().instrument(tracer_provider=provider)

llm = OpenAILike(
    model=model(),
    api_base=os.environ.get("OPENAI_BASE_URL", "https://api.openai.com/v1"),
    api_key=os.environ.get("OPENAI_API_KEY", "sk-test"),
    is_chat_model=True,
    max_tokens=32,
)
with using_session(SESSION_ID):
    print(llm.chat([ChatMessage(role="user", content="Name one index type.")]).message.content)
    print(llm.complete("Say hello").text)
provider.shutdown()
