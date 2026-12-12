# VS Code extension

The LMStore extension (`extensions/vscode`) shows an LMStore server's recent
traces and coding-agent sessions in VS Code, and sends the editor's own agents
(GitHub Copilot, Cline) to LMStore with one command.

It is not on the Marketplace yet. Each
[release](https://github.com/goodput-dev/lmstore/releases) carries it as
`lmstore-vscode-<version>.vsix`:

```bash
curl -fsSLO https://github.com/goodput-dev/lmstore/releases/download/v0.1.0/lmstore-vscode-0.1.0.vsix
code --install-extension lmstore-vscode-0.1.0.vsix
```

(or **Extensions: Install from VSIX...** in the command palette). To build it
from the repository instead:

```bash
cd extensions/vscode
npm ci
npm run package                       # builds lmstore-0.1.0.vsix
code --install-extension lmstore-0.1.0.vsix
```

![The LMStore extension in VS Code](https://raw.githubusercontent.com/goodput-dev/lmstore/main/docs/assets/vscode.png)

## Views

The extension adds an **LMStore** activity-bar container with two views:

- **Traces:** recent traces of the workspace's project, with span count,
  errors and duration. Expand a trace to walk its spans; select a span to open
  its attributes (model, tokens, tool, status) as JSON.
- **Agent sessions:** recent coding-agent sessions (Claude Code, Codex, Gemini
  CLI, Copilot, Cline) with event count, tokens and cost.

Each trace and session has an inline button that opens it in the
[web UI](web-ui.md), and a **Copy ID** action. The status bar shows the
current project; click it to switch.

## Connect to a server

1. Run **LMStore: Connect to Server** and enter the server URL (for example
   `http://localhost:8080`) and an **API key**. Create one in the web UI under
   **Projects & keys** (type "API key"). Leave the key empty if the server
   runs with `--no-auth`.
2. If the key can read several projects, pick one with **LMStore: Select
   Project**. The choice is a workspace setting, so each workspace can show
   its own project.

The key is kept in VS Code's secret storage, not in settings.

## Connect this editor's agents

**LMStore: Connect This Editor's Agents** asks for an **ingest key**, then:

- **GitHub Copilot Chat:** writes the user settings
  `github.copilot.chat.otel.enabled`, `exporterType` (`otlp-http`),
  `otlpEndpoint` and `captureContent` (`false`). Reload the window afterwards.
  If Copilot Chat is not installed, the settings are opened for you to paste.
- **Cline:** Cline reads its OpenTelemetry settings only from the environment
  VS Code starts with, so the command copies `CLINE_OTEL_*` variables to the
  clipboard and opens them in an editor. Add them to your shell profile and
  start VS Code from that shell (`code .`).

Neither agent can send custom headers from these settings, so the endpoint
carries the ingest key in its path (`http://host:4318/k/<key>`). The key then
sits in your settings file and in request URLs, so this endpoint accepts only
project ingest keys (admin and API keys get `403`): use an ingest key dedicated
to this editor and revoke it when you stop using it. See
[key-in-path endpoint](../api/otlp-ingest.md#key-in-path-endpoint).

For Claude Code, Codex and Gemini CLI, set their exporters as described in
[Coding-agent telemetry](coding-agents.md); their sessions then show up in the
**Agent sessions** view too.

## Settings

| Setting | Default | |
|---|---|---|
| `lmstore.serverUrl` | `http://localhost:8080` | HTTP API and web UI |
| `lmstore.otlpEndpoint` | the server's host, port 4318 | where agents export to |
| `lmstore.project` | the key's project | project shown for this workspace |
| `lmstore.window` | `24h` | how far back the views look (`1h`, `24h`, `7d`, `30d`) |
| `lmstore.refreshSeconds` | `30` | refresh interval; `0` refreshes on demand only |

## Development

```bash
npm ci
npm test                 # unit tests (Node)
npm run test:vscode      # integration tests in a downloaded VS Code
                         # (needs a display, or LMSTORE_TEST_HEADLESS=1)
```
