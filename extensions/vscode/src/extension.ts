import * as vscode from 'vscode'
import { clineEnv, copilotSettings, otlpBase, redact, shellLines } from './agents'
import { LmstoreClient, type Me } from './client'
import type { Window } from './lmql'
import { SessionsProvider, TracesProvider, type Item } from './views'

const KEY_SECRET = 'lmstore.apiKey'
const CONNECTED = 'lmstore.connected'
const COPILOT_CHAT = 'GitHub.copilot-chat'

function config() {
  return vscode.workspace.getConfiguration('lmstore')
}

/** What tests (and other extensions) can see. */
export interface LmstoreApi {
  client(): LmstoreClient | undefined
  me(): Me | undefined
}

export async function activate(context: vscode.ExtensionContext): Promise<LmstoreApi> {
  let client: LmstoreClient | undefined
  let me: Me | undefined

  const source = {
    client: () => client,
    project: () => config().get<string>('project') || undefined,
    window: () => (config().get<string>('window') || '24h') as Window,
  }
  const traces = new TracesProvider(source)
  const sessions = new SessionsProvider(source)
  context.subscriptions.push(
    vscode.window.registerTreeDataProvider('lmstore.traces', traces),
    vscode.window.registerTreeDataProvider('lmstore.sessions', sessions),
  )

  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 0)
  status.command = 'lmstore.selectProject'
  context.subscriptions.push(status)

  const refresh = () => {
    traces.refresh()
    sessions.refresh()
  }

  const updateStatus = () => {
    if (!client) {
      status.text = '$(database) LMStore: not connected'
      status.command = 'lmstore.connect'
    } else {
      status.text = `$(database) LMStore: ${source.project() ?? me?.projects[0]?.slug ?? 'connected'}`
      status.command = 'lmstore.selectProject'
    }
    status.show()
  }

  const setClient = async (c: LmstoreClient | undefined) => {
    client = c
    me = undefined
    if (c) {
      try {
        me = await c.me()
      } catch {
        // Servers without accounts have no /api/auth/me
      }
    }
    await vscode.commands.executeCommand('setContext', CONNECTED, !!c)
    updateStatus()
    refresh()
  }

  // Reconnect with the saved server and key
  if (context.globalState.get<boolean>(CONNECTED)) {
    const key = await context.secrets.get(KEY_SECRET)
    await setClient(new LmstoreClient(config().get<string>('serverUrl') || 'http://localhost:8080', key))
  } else {
    await setClient(undefined)
  }

  let timer: NodeJS.Timeout | undefined
  const schedule = () => {
    if (timer) clearInterval(timer)
    const seconds = config().get<number>('refreshSeconds') ?? 30
    if (seconds > 0) timer = setInterval(() => client && refresh(), seconds * 1000)
  }
  schedule()
  context.subscriptions.push({ dispose: () => timer && clearInterval(timer) })
  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('lmstore.refreshSeconds')) schedule()
      if (e.affectsConfiguration('lmstore.project') || e.affectsConfiguration('lmstore.window')) {
        updateStatus()
        refresh()
      }
    }),
  )

  const selectProject = async () => {
    const projects = me?.projects ?? []
    if (projects.length === 0) {
      const slug = await vscode.window.showInputBox({
        prompt: 'Project for this workspace (empty: the key\'s own project)',
        value: source.project() ?? '',
      })
      if (slug !== undefined) await config().update('project', slug, vscode.ConfigurationTarget.Workspace)
      return
    }
    const pick = await vscode.window.showQuickPick(
      projects.map((p) => ({ label: p.slug, description: [p.org, p.role].filter(Boolean).join(' · ') })),
      { placeHolder: 'Project to show for this workspace' },
    )
    if (pick) {
      const target = vscode.workspace.workspaceFolders?.length
        ? vscode.ConfigurationTarget.Workspace
        : vscode.ConfigurationTarget.Global
      await config().update('project', pick.label, target)
    }
  }

  context.subscriptions.push(
    vscode.commands.registerCommand('lmstore.connect', async (url?: string, key?: string) => {
      const serverUrl =
        url ??
        (await vscode.window.showInputBox({
          prompt: 'LMStore server URL',
          value: config().get<string>('serverUrl') || 'http://localhost:8080',
          ignoreFocusOut: true,
        }))
      if (!serverUrl) return false
      const apiKey =
        key ??
        (await vscode.window.showInputBox({
          prompt: 'API key (create one under Projects & keys in the web UI; empty if the server runs without auth)',
          password: true,
          ignoreFocusOut: true,
        }))
      if (apiKey === undefined) return false
      const candidate = new LmstoreClient(serverUrl, apiKey || undefined)
      try {
        await candidate.query('from spans() | limit 1')
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e)
        // A key that reads several projects must name one: that still proves the key works
        if (!/name a project/.test(msg)) {
          vscode.window.showErrorMessage(`LMStore: cannot connect: ${msg}`)
          return false
        }
      }
      await config().update('serverUrl', serverUrl, vscode.ConfigurationTarget.Global)
      if (apiKey) await context.secrets.store(KEY_SECRET, apiKey)
      else await context.secrets.delete(KEY_SECRET)
      await context.globalState.update(CONNECTED, true)
      await setClient(candidate)
      if (!source.project() && (me?.projects.length ?? 0) > 1 && url === undefined) await selectProject()
      vscode.window.showInformationMessage(`LMStore: connected to ${serverUrl}`)
      return true
    }),

    vscode.commands.registerCommand('lmstore.disconnect', async () => {
      await context.secrets.delete(KEY_SECRET)
      await context.globalState.update(CONNECTED, false)
      await setClient(undefined)
    }),

    vscode.commands.registerCommand('lmstore.refresh', refresh),
    vscode.commands.registerCommand('lmstore.selectProject', selectProject),

    vscode.commands.registerCommand(
      'lmstore.connectAgents',
      async (options?: { ingestKey?: string; agents?: string[]; showResult?: boolean }) => {
        const base = otlpBase(config().get<string>('serverUrl') || 'http://localhost:8080', config().get<string>('otlpEndpoint'))
        const ingestKey =
          options?.ingestKey ??
          (await vscode.window.showInputBox({
            prompt: `Project ingest key the agents send with (to ${base}); API and admin keys are rejected in URLs. Empty if the server runs without auth.`,
            placeHolder: 'lms_ingest_…',
            password: true,
            ignoreFocusOut: true,
          }))
        if (ingestKey === undefined) return undefined
        const copilotInstalled = !!vscode.extensions.getExtension(COPILOT_CHAT)
        const agents =
          options?.agents ??
          (
            await vscode.window.showQuickPick(
              [
                {
                  label: 'GitHub Copilot',
                  id: 'copilot',
                  picked: true,
                  description: copilotInstalled ? 'writes github.copilot.chat.otel.* user settings' : 'Copilot Chat is not installed',
                },
                { label: 'Cline', id: 'cline', picked: true, description: 'environment variables for your shell profile' },
              ],
              { canPickMany: true, placeHolder: 'Agents to send to LMStore' },
            )
          )?.map((p) => p.id)
        if (!agents || agents.length === 0) return undefined

        const key = ingestKey || undefined
        const done: string[] = []
        if (agents.includes('copilot')) {
          const settings = copilotSettings(base, key)
          const chat = vscode.workspace.getConfiguration()
          const failed: string[] = []
          for (const [k, v] of Object.entries(settings)) {
            try {
              await chat.update(k, v, vscode.ConfigurationTarget.Global)
            } catch {
              failed.push(k)
            }
          }
          if (failed.length) {
            // Copilot Chat not installed (or too old to know the setting):
            // show the JSON to paste into settings.json
            const doc = await vscode.workspace.openTextDocument({
              language: 'jsonc',
              content: `// Add to your user settings.json (GitHub Copilot Chat must be installed)\n${JSON.stringify(settings, null, 2)}\n`,
            })
            await vscode.window.showTextDocument(doc, { preview: false })
            done.push('Copilot: settings opened to paste')
          } else {
            done.push('Copilot: user settings written (reload the window)')
          }
        }
        if (agents.includes('cline')) {
          const lines = shellLines(clineEnv(base, key))
          await vscode.env.clipboard.writeText(lines)
          if (options?.showResult !== false) {
            const doc = await vscode.workspace.openTextDocument({
              language: process.platform === 'win32' ? 'powershell' : 'shellscript',
              content:
                `# Cline reads its OpenTelemetry settings only from the environment VS Code starts with.\n` +
                `# Add these lines to your shell profile, then start VS Code from that shell (\`code .\`).\n` +
                `# (Copied to the clipboard.)\n${lines}\n`,
            })
            await vscode.window.showTextDocument(doc, { preview: false })
          }
          done.push('Cline: environment copied to the clipboard')
        }
        if (options?.showResult !== false) {
          vscode.window.showInformationMessage(redact(`LMStore: ${done.join('; ')}.`, key))
        }
        return done
      },
    ),

    vscode.commands.registerCommand('lmstore.openInBrowser', (item?: Item) => {
      const base = (config().get<string>('serverUrl') || 'http://localhost:8080').replace(/\/+$/, '')
      let path = '/ui/'
      if (item?.kind === 'trace') path = `/ui/traces/${encodeURIComponent(item.trace.traceId)}`
      if (item?.kind === 'span') path = `/ui/traces/${encodeURIComponent(item.traceId)}`
      if (item?.kind === 'session') path = `/ui/sessions/${encodeURIComponent(item.session.sessionId)}`
      return vscode.env.openExternal(vscode.Uri.parse(`${base}${path}`))
    }),

    vscode.commands.registerCommand('lmstore.showDetails', async (item?: Item) => {
      if (item?.kind !== 'span') return
      const { span } = item
      const content = JSON.stringify(
        {
          name: span.name,
          trace_id: item.traceId,
          span_id: span.spanId,
          parent_id: span.parentId,
          status: span.status,
          duration_ms: span.durationMs,
          attributes: span.attributes,
        },
        null,
        2,
      )
      const doc = await vscode.workspace.openTextDocument({ language: 'json', content })
      await vscode.window.showTextDocument(doc, { preview: true })
    }),

    vscode.commands.registerCommand('lmstore.copyId', async (item?: Item) => {
      const id =
        item?.kind === 'trace'
          ? item.trace.traceId
          : item?.kind === 'span'
            ? item.span.spanId
            : item?.kind === 'session'
              ? item.session.sessionId
              : undefined
      if (id) await vscode.env.clipboard.writeText(id)
    }),
  )

  return { client: () => client, me: () => me }
}

export function deactivate(): void {}
