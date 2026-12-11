"""Send a trace with the Langfuse SDK v2 (the batch ingestion API).

  HOST=http://localhost:4318 KEY=<ingest key> uv run --with 'langfuse<3' scripts/sdk-compat/lf_v2.py
"""
import os, time
from langfuse import Langfuse
lf = Langfuse(public_key="pk-lf-local", secret_key=os.environ["KEY"], host=os.environ["HOST"])
trace = lf.trace(name="v2-trace", user_id="user-8", session_id="lf-session-2")
span = trace.span(name="retrieve")
time.sleep(0.02)
span.end()
gen = trace.generation(name="v2-chat", model="claude-haiku-4", input="hi")
time.sleep(0.03)
gen.end(output="hello", usage={"input": 44, "output": 11})
lf.flush()
print("langfuse v2 sent")
