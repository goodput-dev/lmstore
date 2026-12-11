"""Send a trace with the LangSmith SDK.

  HOST=http://localhost:4318 KEY=<ingest key> LANGSMITH_TRACING=true uv run --with langsmith scripts/sdk-compat/ls.py
"""
import os, time
from langsmith import Client, traceable
client = Client(api_url=os.environ["HOST"], api_key=os.environ["KEY"])

@traceable(run_type="llm", name="ChatModel", client=client,
           metadata={"ls_model_name": "gpt-4o", "ls_provider": "openai", "thread_id": "ls-thread-1"})
def call_model(prompt):
    time.sleep(0.03)
    return {"choices": [{"message": {"role": "assistant", "content": "hi"}}],
            "usage_metadata": {"input_tokens": 25, "output_tokens": 6, "total_tokens": 31}}

@traceable(run_type="tool", name="search_docs", client=client)
def search(q):
    raise RuntimeError("index offline")

@traceable(name="support-agent", client=client, project_name="ls-demo")
def agent(q):
    call_model(q)
    try:
        search(q)
    except RuntimeError:
        pass
    return "done"

agent("where is my order?")
client.flush()
print("langsmith sent")
