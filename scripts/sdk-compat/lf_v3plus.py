"""Send a trace with the Langfuse SDK (v3 and later: OpenTelemetry export).

  HOST=http://localhost:4318 KEY=<ingest key> uv run --with langfuse scripts/sdk-compat/lf_v3plus.py
"""
import os, time
from langfuse import Langfuse
lf = Langfuse(public_key="pk-lf-local", secret_key=os.environ["KEY"], host=os.environ["HOST"])
with lf.start_as_current_observation(as_type="span", name="answer-question") as root:
    with lf.start_as_current_observation(as_type="generation", name="chat", model="gpt-4o-mini",
                                         input=[{"role": "user", "content": "hi"}]) as gen:
        time.sleep(0.05)
        gen.update(output="hello", usage_details={"input": 33, "output": 7}, cost_details={"total": 0.0012})
    with lf.start_as_current_observation(as_type="tool", name="lookup_order") as tool:
        tool.update(level="ERROR", status_message="order not found")
lf.flush()
print("langfuse v3+ sent")
