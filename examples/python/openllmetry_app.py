# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "traceloop-sdk>=0.40",
#   "httpx",
#   "opentelemetry-sdk<1.40",  # traceloop-sdk imports LogExporter, renamed in later SDKs
#   "openai>=1.60",
# ]
# ///
"""The Traceloop SDK (OpenLLMetry) pointed at LMStore instead of Traceloop:
any of its 30+ instrumentations (OpenAI here) lands in LMStore.

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run openllmetry_app.py
"""
import os

from _lmstore import ENDPOINT, SESSION_ID, headers, model

from traceloop.sdk import Traceloop  # noqa: E402
from traceloop.sdk.decorators import workflow  # noqa: E402

Traceloop.init(
    app_name=os.environ.get("OTEL_SERVICE_NAME", "example-openllmetry"),
    api_endpoint=ENDPOINT,
    headers=headers(),
    disable_batch=True,
    telemetry_enabled=False,
)
Traceloop.set_association_properties({"session_id": SESSION_ID})

from openai import OpenAI  # noqa: E402

client = OpenAI()


@workflow(name="answer")
def answer(q: str) -> str:
    r = client.chat.completions.create(model=model(), messages=[{"role": "user", "content": q}], max_tokens=32)
    return r.choices[0].message.content


print(answer("What is OpenLLMetry?"))
