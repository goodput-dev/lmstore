# Web UI

`lmstore server` serves a web UI at `/ui/` when it is built with the `ui`
feature. Sign in, pick a project, and browse what your applications and coding
agents did. The UI uses the same `/query` API as the CLI, so it only shows the
projects your account can read.

![Traces in the LMStore web UI](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-traces.png)

## Build and run

The UI is a Vue app in `ui/`, embedded into the binary at build time:

```bash
npm --prefix ui ci && npm --prefix ui run build      # writes ui/dist
cargo build --release -p lmql-cli --features ui
LMQL_AUTH_ADMIN_PASSWORD='choose-a-long-one' \
  ./target/release/lmstore server --admin-email you@example.com
```

Open `http://localhost:8080/ui/` and sign in with that email and password. On
first start the administrator gets an organization and a project, both named
`default`. See [Accounts, projects and keys](../api/accounts.md) for other
ways to create users.

A binary built without the feature answers `/ui/` with a page that explains
how to build it. The release binaries and the Docker image
(`ghcr.io/goodput-dev/lmstore`) are built with it.

## Pages

| Page | What it shows | Reads |
|---|---|---|
| **Traces** | Recent traces of the project: root span, service, start, span count, duration, errors; filter by name, service or trace id; time window | `from spans()` |
| **Trace** | Stat tiles (duration, spans, tokens, errors) and a waterfall of every span; click a span for its model, tokens, status and attributes | `from spans()` |
| **Sessions** | Coding-agent sessions from events (harness, events, tokens, cache reads, cost, rejected tool decisions), and conversations from spans that carry `gen_ai.conversation.id` | `from events()`, `from spans()` |
| **Session** | One session step by step: prompts, API requests with model, tokens, duration and cost, tool decisions (or the spans of a conversation) | `from events()`, `from spans()` |
| **Query** | An LMQL console with example queries and history; results as a table, or the plan from `/query/explain` | `/query` |
| **Spend** | Model calls, input and output tokens and reported cost by model, from GenAI spans and from agent events | `from spans()`, `from events()` |
| **Projects & keys** | Your projects, their usage over 7 days, their ingest and API keys (create and revoke), and the organization's members | `/api/*` |

Sessions and Spend read coding-agent events. Their token and cost columns
come from Claude Code's attribute names (or `gen_ai.usage.*`) today; see
[Coding-agent telemetry](coding-agents.md) for which harnesses fill them.

## Screens

**Trace waterfall.** Failed spans are red; the side panel shows the selected
span.

![Trace waterfall](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-trace.png)

**Sessions.** One row per session from every source: coding agents that
report on events (Claude Code, Codex, Gemini CLI, Qwen Code, Cline, Cursor,
Kiro), agents and apps that report on spans (Copilot, OpenCode, Goose, and
LLM libraries that set `gen_ai.conversation.id`), with model calls, tokens,
cache reads, cost and rejected tool decisions. An agent that sends both
events and traces is counted once.

![Coding-agent sessions](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-sessions.png)

**Agent session.** Every prompt, model call, tool decision and cost record of
one session (here Codex CLI), or the spans of its traces for span-based
agents.

![Coding-agent session](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-session.png)

**LMQL console.**

![LMQL console](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-query.png)

**Spend.** Cost and tokens by agent and by model. Cost is what the agent or
library reported (usually an estimate); cost reported only as a metric
(Cursor) is used when the agent's events carry none.

![Tokens and cost by model](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-spend.png)

**Projects and keys.** A new key is shown once, when it is created.

![Projects and keys](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/ui-projects.png)

## Sign-in and security

- Sign-in sets an `HttpOnly`, `SameSite=Strict` session cookie
  (`lmstore_session`), `Secure` when TLS is on, valid for
  `auth.session_ttl_hours` (7 days by default).
- Writes authenticated by the cookie are refused when their `Origin` is
  another site.
- The UI's own files are public; everything it shows comes from authenticated
  API calls.
- Self-service sign-up is off unless the server runs with `--allow-signup`.
  On a server with no users, the first sign-up creates the administrator.

## Developing the UI

```bash
cd ui
npm ci
npm run dev           # Vite dev server; proxies the API to localhost:8080
npm run typecheck && npm test && npm run build
```

`scripts/screenshots/ui_shots.py` captures every page from a running server
with headless Chromium.
