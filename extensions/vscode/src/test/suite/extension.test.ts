// Integration tests, run inside VS Code by runTest.ts. A small HTTP server
// stands in for LMStore's /query and /api/auth/me.
import * as assert from 'node:assert/strict'
import * as http from 'node:http'
import type { AddressInfo } from 'node:net'
import * as vscode from 'vscode'
import type { LmstoreApi } from '../../extension'

function fakeServer(): Promise<{ url: string; queries: string[]; close: () => void }> {
  const queries: string[] = []
  const server = http.createServer((req, res) => {
    let body = ''
    req.on('data', (c) => (body += c))
    req.on('end', () => {
      const send = (status: number, value: unknown) => {
        res.writeHead(status, { 'Content-Type': 'application/json' })
        res.end(JSON.stringify(value))
      }
      if (req.headers.authorization !== 'Bearer lms_key_test') return send(401, { error: 'Unauthorized' })
      if (req.url === '/api/auth/me') {
        return send(200, { principal: 'key', admin: false, projects: [{ slug: 'alpha', name: 'alpha', role: 'viewer' }] })
      }
      if (req.url === '/query') {
        const q = JSON.parse(body) as { query: string; project?: string }
        queries.push(q.query)
        if (q.query.includes('summarize') && q.query.includes('span.trace_id')) {
          return send(200, {
            rows: [{ 'span.trace_id': 't1', span_count: 2, errors: 1, started: new Date().toISOString(), ended: new Date().toISOString() }],
          })
        }
        return send(200, { rows: [] })
      }
      send(404, { error: 'Not found' })
    })
  })
  return new Promise((resolve) =>
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address() as AddressInfo
      resolve({ url: `http://127.0.0.1:${port}`, queries, close: () => server.close() })
    }),
  )
}

describe('LMStore extension', () => {
  let api: LmstoreApi

  before(async () => {
    const ext = vscode.extensions.getExtension<LmstoreApi>('goodput.lmstore')
    assert.ok(ext, 'extension is installed')
    api = await ext.activate()
  })

  it('registers its commands', async () => {
    const commands = await vscode.commands.getCommands(true)
    for (const c of ['lmstore.connect', 'lmstore.refresh', 'lmstore.connectAgents', 'lmstore.selectProject']) {
      assert.ok(commands.includes(c), c)
    }
  })

  it('connects with a URL and API key and queries the project', async () => {
    const server = await fakeServer()
    try {
      const wrong = await vscode.commands.executeCommand('lmstore.connect', server.url, 'wrong-key')
      assert.equal(wrong, false)
      assert.equal(api.client(), undefined)

      const ok = await vscode.commands.executeCommand('lmstore.connect', server.url, 'lms_key_test')
      assert.equal(ok, true)
      assert.equal(api.client()?.baseUrl, server.url)
      assert.deepEqual(api.me()?.projects.map((p) => p.slug), ['alpha'])
      assert.equal(vscode.workspace.getConfiguration('lmstore').get('serverUrl'), server.url)
      const rows = await api.client()!.query('from spans() | summarize n = count() by span.trace_id')
      assert.equal(rows.rows[0]['span.trace_id'], 't1')
    } finally {
      await vscode.commands.executeCommand('lmstore.disconnect')
      server.close()
    }
  })

  it('connects the editor\'s agents', async () => {
    await vscode.workspace
      .getConfiguration('lmstore')
      .update('serverUrl', 'http://lmstore.test:8080', vscode.ConfigurationTarget.Global)
    const done = (await vscode.commands.executeCommand('lmstore.connectAgents', {
      ingestKey: 'lms_ingest_test',
      agents: ['copilot', 'cline'],
      showResult: false,
    })) as string[]
    // Copilot Chat is not installed in the test instance: its settings are
    // unknown, so they are opened for pasting instead of written
    assert.equal(done.length, 2)
    assert.match(done[0], /Copilot/)
    const editor = vscode.window.visibleTextEditors.find((e) => e.document.getText().includes('github.copilot.chat.otel'))
    assert.ok(editor, 'Copilot settings shown')
    assert.match(editor.document.getText(), /"http:\/\/lmstore\.test:4318\/k\/lms_ingest_test"/)
    const clipboard = await vscode.env.clipboard.readText()
    assert.match(clipboard, /export CLINE_OTEL_TELEMETRY_ENABLED='true'/)
    assert.match(clipboard, /CLINE_OTEL_EXPORTER_OTLP_ENDPOINT='http:\/\/lmstore\.test:4318\/k\/lms_ingest_test'/)
  })
})
