import * as assert from 'node:assert/strict'
import { clineEnv, copilotSettings, keyedEndpoint, otlpBase, redact, shellLines } from '../../agents'
import { ApiError, LmstoreClient } from '../../client'
import { eventSessions, str, traceSpans } from '../../lmql'
import { joinTraces, sessionDescription, sessions, spanTree, traceDescription } from '../../model'

describe('agents', () => {
  it('derives the OTLP endpoint from the server URL', () => {
    assert.equal(otlpBase('http://localhost:8080'), 'http://localhost:4318')
    assert.equal(otlpBase('https://lmstore.example.com/'), 'https://lmstore.example.com:4318')
    assert.equal(otlpBase('http://x:8080', 'https://otlp.example.com/'), 'https://otlp.example.com')
    assert.equal(otlpBase('not a url'), 'http://localhost:4318')
  })

  it('puts the key in the path for clients without headers', () => {
    assert.equal(keyedEndpoint('http://h:4318', 'lms_ingest_abc'), 'http://h:4318/k/lms_ingest_abc')
    assert.equal(keyedEndpoint('http://h:4318'), 'http://h:4318')
    assert.deepEqual(copilotSettings('http://h:4318', 'k1'), {
      'github.copilot.chat.otel.enabled': true,
      'github.copilot.chat.otel.exporterType': 'otlp-http',
      'github.copilot.chat.otel.otlpEndpoint': 'http://h:4318/k/k1',
      'github.copilot.chat.otel.captureContent': false,
    })
  })

  it('writes Cline environment for POSIX shells and PowerShell', () => {
    const env = clineEnv('http://h:4318', 'k1')
    assert.equal(env.CLINE_OTEL_TELEMETRY_ENABLED, 'true')
    assert.equal(env.CLINE_OTEL_EXPORTER_OTLP_ENDPOINT, 'http://h:4318/k/k1')
    const posix = shellLines({ A: "it's" }, 'linux')
    assert.equal(posix, `export A='it'\\''s'`)
    assert.equal(shellLines({ A: 'x' }, 'win32'), '$env:A = "x"')
  })

  it('redacts keys in messages', () => {
    const key = 'lms_ingest_0123456789abcdef'
    assert.equal(redact(`endpoint /k/${key}`, key), 'endpoint /k/lms_ingest_012…')
    assert.equal(redact('no key', undefined), 'no key')
  })
})

describe('client', () => {
  it('sends LMQL with the project and the key', async () => {
    const calls: { url: string; init: RequestInit }[] = []
    const fake = (async (url: string, init: RequestInit) => {
      calls.push({ url, init })
      return new Response(JSON.stringify({ rows: [{ n: 1 }] }), { status: 200 })
    }) as unknown as typeof fetch
    const c = new LmstoreClient('http://h:8080/', 'key-1', fake)
    const r = await c.query('from spans()', 'alpha')
    assert.deepEqual(r.rows, [{ n: 1 }])
    assert.equal(calls[0].url, 'http://h:8080/query')
    assert.equal((calls[0].init.headers as Record<string, string>).Authorization, 'Bearer key-1')
    assert.deepEqual(JSON.parse(String(calls[0].init.body)), { query: 'from spans()', project: 'alpha' })
  })

  it('reports server errors and unreachable servers', async () => {
    const failing = (async () =>
      new Response(JSON.stringify({ error: 'Parse error', details: 'unexpected token' }), {
        status: 400,
      })) as unknown as typeof fetch
    await assert.rejects(new LmstoreClient('http://h', undefined, failing).query('x'), (e: ApiError) => {
      assert.equal(e.status, 400)
      assert.match(e.message, /unexpected token/)
      return true
    })
    const down = (async () => {
      throw new Error('ECONNREFUSED')
    }) as unknown as typeof fetch
    await assert.rejects(new LmstoreClient('http://h', undefined, down).health(), /cannot reach http:\/\/h/)
  })
})

describe('lmql', () => {
  it('quotes ids and builds session queries', () => {
    assert.equal(str('a"b'), '"a\\"b"')
    assert.match(traceSpans('t"1'), /span\.trace_id = "t\\"1"/)
    assert.match(eventSessions('7d'), /ago\(7d\)/)
    assert.match(eventSessions('7d'), /task_id/)
  })
})

describe('model', () => {
  const now = Date.parse('2026-01-01T01:00:00Z')

  it('joins summaries with root spans, newest first', () => {
    const traces = joinTraces(
      [
        { 'span.trace_id': 'a', span_count: 3, errors: 1, started: '2026-01-01T00:00:00Z', ended: '2026-01-01T00:00:02Z' },
        { 'span.trace_id': 'b', span_count: 1, errors: 0, started: '2026-01-01T00:30:00Z', ended: '2026-01-01T00:30:00.250Z' },
      ],
      [{ 'span.trace_id': 'a', 'span.name': 'invoke_agent', 'span.resource.service_name': 'bot' }],
    )
    assert.deepEqual(
      traces.map((t) => t.traceId),
      ['b', 'a'],
    )
    assert.equal(traces[1].name, 'invoke_agent')
    assert.equal(traces[0].name, '(no root span)')
    assert.equal(traceDescription(traces[1], now), '2.00s · 3 spans · 1 error · 1h ago')
  })

  it('builds span trees with orphans as roots', () => {
    const row = (id: string, parent: string | null, start: number, extra = {}) => ({
      'span.span_id': id,
      'span.parent_id': parent,
      'span.name': id,
      'span.start_time': new Date(start).toISOString(),
      'span.duration_ms': 5,
      'span.status': 'ok',
      ...extra,
    })
    const tree = spanTree([
      row('c2', 'r', 30),
      row('c1', 'r', 10, { 'span.attributes.gen_ai.request.model': 'gpt-4o' }),
      row('r', null, 0),
      row('orphan', 'missing', 5),
    ])
    assert.deepEqual(
      tree.map((n) => n.spanId),
      ['r', 'orphan'],
    )
    assert.deepEqual(
      tree[0].children.map((n) => n.spanId),
      ['c1', 'c2'],
    )
    assert.equal(tree[0].children[0].model, 'gpt-4o')
  })

  it('summarizes sessions', () => {
    const list = sessions([
      { group_0: 's1', group_1: 'claude-code', events: 20, cost: 0.45, tokens_in: 80000, tokens_out: 6600, last: '2026-01-01T00:50:00Z' },
      { group_0: null, events: 1 },
    ])
    assert.equal(list.length, 1)
    assert.equal(sessionDescription(list[0], now), 'claude-code · 20 events · 86.6k tokens · $0.45 · 10m ago')
  })
})
