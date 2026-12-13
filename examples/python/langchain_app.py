# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "langchain-core>=0.3",
#   "langchain-openai>=0.3",
#   "langgraph>=0.3",
#   "opentelemetry-sdk>=1.30",
#   "opentelemetry-exporter-otlp-proto-http>=1.30",
#   "openinference-instrumentation-langchain>=0.1.30",
# ]
# ///
"""LangChain and LangGraph, traced with OpenInference, into LMStore.

A prompt | model chain, then a two-node LangGraph graph. Spans carry
session.id through OpenInference's using_session().

    OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test uv run langchain_app.py
"""
from typing import TypedDict

from _lmstore import SESSION_ID, model, setup

provider = setup("example-langchain")

from langchain_core.prompts import ChatPromptTemplate  # noqa: E402
from langchain_openai import ChatOpenAI  # noqa: E402
from langgraph.graph import END, START, StateGraph  # noqa: E402
from openinference.instrumentation import using_session  # noqa: E402
from openinference.instrumentation.langchain import LangChainInstrumentor  # noqa: E402

LangChainInstrumentor().instrument(tracer_provider=provider)

llm = ChatOpenAI(model=model(), max_tokens=32)
chain = ChatPromptTemplate.from_template("Explain {topic} in one line.") | llm


class State(TypedDict):
    topic: str
    draft: str
    final: str


def draft(state: State) -> dict:
    return {"draft": chain.invoke({"topic": state["topic"]}).content}


def polish(state: State) -> dict:
    return {"final": llm.invoke(f"Polish: {state['draft']}").content}


graph = StateGraph(State)
graph.add_node("draft", draft)
graph.add_node("polish", polish)
graph.add_edge(START, "draft")
graph.add_edge("draft", "polish")
graph.add_edge("polish", END)

with using_session(SESSION_ID):
    print(chain.invoke({"topic": "OpenTelemetry"}).content)
    print(graph.compile().invoke({"topic": "LMStore"})["final"])
provider.shutdown()
