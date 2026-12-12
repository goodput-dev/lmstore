# LMStore for VS Code

See what your LLM applications and coding agents did without leaving the editor. The extension connects to an [LMStore](https://github.com/goodput-dev/lmstore) server and shows:

- **Traces:** recent traces of the workspace's project. Expand one to walk its spans; select a span to see its attributes (model, tokens, tool, status).
- **Agent sessions:** recent coding-agent sessions (Claude Code, Codex, Gemini CLI, Copilot, Cline) with events, tokens and cost.

Open any trace or session in LMStore's web UI from its inline button.

## Install

Not on the Marketplace yet. Download `lmstore-vscode-<version>.vsix` from [LMStore's releases](https://github.com/goodput-dev/lmstore/releases) and run `code --install-extension lmstore-vscode-<version>.vsix` (or **Extensions: Install from VSIX...**).

## Connect

1. Run **LMStore: Connect to Server** and enter the server URL (for example `http://localhost:8080`) and an API key. Create a key under **Projects & keys** in the web UI. Leave the key empty if the server runs with `--no-auth`.
2. If the key reads several projects, pick the one for this workspace (**LMStore: Select Project**). The choice is a workspace setting, so each workspace shows its own project.

The API key is kept in VS Code's secret storage.

## Connect this editor's agents

**LMStore: Connect This Editor's Agents** sends the agents running in VS Code to LMStore. It asks for an **ingest key** (Projects & keys, type "Ingest key"), then:

- **GitHub Copilot:** writes the user settings `github.copilot.chat.otel.enabled`, `exporterType` (`otlp-http`) and `otlpEndpoint`. Reload the window afterwards.
- **Cline:** Cline reads its OpenTelemetry settings only from the environment VS Code starts with, so the command copies `CLINE_OTEL_*` variables to the clipboard and opens them in an editor. Add them to your shell profile and start VS Code from that shell (`code .`).

Neither agent can send custom headers from these settings, so the endpoint carries the ingest key in its path (`http://host:4318/k/<key>`), which LMStore accepts for project ingest keys only (admin and API keys get `403` there). Use an ingest key dedicated to this purpose. Prompt and response content is not exported unless you turn on `github.copilot.chat.otel.captureContent`.

## Settings

| Setting | Default | |
|---|---|---|
| `lmstore.serverUrl` | `http://localhost:8080` | HTTP API and web UI |
| `lmstore.otlpEndpoint` | (server host, port 4318) | where agents export to |
| `lmstore.project` | (the key's project) | project shown for this workspace |
| `lmstore.window` | `24h` | how far back the views look |
| `lmstore.refreshSeconds` | `30` | refresh interval, 0 to refresh on demand only |

## Development

```bash
npm ci
npm test                 # unit tests (Node)
npm run test:vscode      # integration tests in a downloaded VS Code (needs a display;
                         # LMSTORE_TEST_HEADLESS=1 runs it on Chromium's headless platform)
npm run package          # builds lmstore-<version>.vsix
```
