import { describe, expect, it } from 'vitest'
import { formatCost, formatDuration, formatNumber, num, relativeTime } from '../lib/format'
import { eventSpendByModel, spansOfTraces, spanUsageByModel, str, traceSpans, traceSummaries } from '../lib/lmql'
import { mergeSessions, mergeSpend } from '../lib/merge'
import { buildWaterfall, genAi, toSpanRow, traceDuration } from '../lib/tree'

const row = (id: string, parent: string | null, name: string, startMs: number, durMs: number, extra = {}) => ({
  'span.span_id': id,
  'span.parent_id': parent,
  'span.name': name,
  'span.start_time': new Date(1_700_000_000_000 + startMs).toISOString(),
  'span.end_time': new Date(1_700_000_000_000 + startMs + durMs).toISOString(),
  'span.duration_ms': durMs,
  'span.status': 'ok',
  'span.kind': 'internal',
  'span.resource.service_name': 'svc',
  ...extra,
})

describe('waterfall', () => {
  it('orders parents before children and siblings by start', () => {
    const spans = [
      row('c2', 'root', 'second', 50, 10),
      row('c1', 'root', 'first', 10, 20),
      row('g1', 'c1', 'grandchild', 12, 5),
      row('root', null, 'root', 0, 100),
    ].map(toSpanRow)
    const w = buildWaterfall(spans)
    expect(w.map((r) => [r.name, r.depth])).toEqual([
      ['root', 0],
      ['first', 1],
      ['grandchild', 2],
      ['second', 1],
    ])
    expect(w[0].children).toBe(2)
    expect(w[3].offset).toBe(50)
    expect(traceDuration(w)).toBe(100)
  })

  it('treats orphans as roots and survives cycles', () => {
    const w = buildWaterfall([row('a', 'missing', 'orphan', 0, 1), row('b', 'b', 'self', 1, 1)].map(toSpanRow))
    expect(w.map((r) => r.depth)).toEqual([0, 0])
    expect(buildWaterfall([])).toEqual([])
  })

  it('reads GenAI attributes', () => {
    const s = toSpanRow(
      row('a', null, 'chat gpt-4o', 0, 1, {
        'span.attributes.gen_ai.request.model': 'gpt-4o',
        'span.attributes.gen_ai.usage.input_tokens': 120,
        'span.attributes.gen_ai.usage.output_tokens': 30,
      }),
    )
    expect(s.attributes['gen_ai.request.model']).toBe('gpt-4o')
    expect(genAi(s.attributes)).toMatchObject({ model: 'gpt-4o', inputTokens: 120, outputTokens: 30 })
  })
})

describe('formatting', () => {
  it('formats durations, cost and counts', () => {
    expect(formatDuration(0.2)).toBe('<1ms')
    expect(formatDuration(250)).toBe('250ms')
    expect(formatDuration(1500)).toBe('1.50s')
    expect(formatDuration(125_000)).toBe('2m 5s')
    expect(formatCost(0)).toBe('$0')
    expect(formatCost(0.0042)).toBe('$0.0042')
    expect(formatCost(12.345)).toBe('$12.35')
    expect(formatNumber(1234)).toBe('1,234')
    expect(formatNumber(45_600)).toBe('45.6k')
    expect(formatNumber(2_500_000)).toBe('2.5M')
    expect(num('12')).toBe(12)
    expect(num(null)).toBe(0)
    expect(num('x')).toBe(0)
    expect(relativeTime(new Date(Date.now() - 90_000).toISOString())).toBe('1m ago')
  })
})

describe('lmql', () => {
  it('quotes strings safely', () => {
    expect(str('a"b\\c')).toBe('"a\\"b\\\\c"')
    expect(traceSpans('ab"')).toContain('span.trace_id = "ab\\""')
  })
  it('builds window-bounded summaries', () => {
    expect(traceSummaries('1h')).toContain('ago(1h)')
    expect(traceSummaries('7d', 10)).toContain('| limit 10')
  })
})

describe('merge', () => {
  it('joins span sessions to per-trace model-call usage, once per trace', () => {
    const sessions = mergeSessions(
      [{ group_0: 'ev-1', group_1: 'claude-code', events: 5, calls: 2, started: '2026-01-01T00:00:00Z', last: '2026-01-01T00:01:00Z', cost: 0.5, tokens_in: 10, tokens_out: 4, cache_read: 0, decisions: 1, rejects: 1 }],
      [
        { 'span.trace_id': 't1', 'span.attributes.gen_ai.conversation.id': 'conv', group_2: 'copilot', span_count: 3, started: '2026-01-01T00:02:00Z', last: '2026-01-01T00:03:00Z' },
        { 'span.trace_id': 't2', 'span.attributes.gen_ai.conversation.id': 'conv', group_2: 'copilot', span_count: 2, started: '2026-01-01T00:04:00Z', last: '2026-01-01T00:05:00Z' },
        // the same trace under a second label must not double the usage
        { 'span.trace_id': 't2', 'span.attributes.gen_ai.conversation.id': 'conv', group_2: 'svc', span_count: 1, started: '2026-01-01T00:04:00Z', last: '2026-01-01T00:05:00Z' },
        // a session already known from events is not repeated
        { 'span.trace_id': 't9', 'span.attributes.gen_ai.conversation.id': 'ev-1', group_2: 'claude-code', span_count: 1, started: '2026-01-01T00:00:00Z', last: '2026-01-01T00:00:01Z' },
      ],
      [
        { 'span.trace_id': 't1', calls: 2, tokens_in: 100, tokens_out: 10, cache_read: 50, cost: null },
        { 'span.trace_id': 't2', calls: 1, tokens_in: 40, tokens_out: 5, cache_read: 0, cost: 0.25 },
      ],
    )
    expect(sessions.map((s) => s.id)).toEqual(['conv', 'ev-1'])
    expect(sessions[0]).toMatchObject({ source: 'spans', harness: 'copilot', calls: 3, tokensIn: 140, tokensOut: 15, cacheRead: 50, cost: 0.25, records: 6 })
    expect(sessions[0].started).toBe('2026-01-01T00:02:00Z')
    expect(sessions[1]).toMatchObject({ source: 'events', calls: 2, rejects: 1 })
  })

  it('drops profiled sessions that hold only housekeeping events', () => {
    const base = { group_1: 'claude-code', events: 5, calls: 0, started: '2026-01-01T00:00:00Z', last: '2026-01-01T00:00:01Z', cost: null, tokens_in: 0, tokens_out: 0, cache_read: 0, decisions: 0, rejects: 0 }
    const sessions = mergeSessions(
      [
        { ...base, group_0: 'startup-only', steps: 0, profiled: 5 },
        { ...base, group_0: 'real', steps: 3, profiled: 8, calls: 1 },
        // no profile matched: keep it, steps are unknown
        { ...base, group_0: 'unprofiled', steps: 0, profiled: 0 },
      ],
      [],
      [],
    )
    expect(sessions.map((s) => s.id).sort()).toEqual(['real', 'unprofiled'])
  })

  it('counts an agent once and uses metric cost only when events have none', () => {
    const rows = mergeSpend(
      [
        { group_0: 'claude-sonnet-4-5', group_1: 'claude-code', calls: 1, tokens_in: 12, tokens_out: 48, cache_read: 0, cost: null, p95_ms: 900 },
        { group_0: 'gpt-5-mini', group_1: 'copilot', calls: 2, tokens_in: 8000, tokens_out: 300, cache_read: 3000, cost: null, p95_ms: 1200 },
      ],
      [
        { group_0: 'claude-haiku-4-5', group_1: 'claude-code', calls: 1, tokens_in: 30, tokens_out: 12, cache_read: 0, cost: 0.0026 },
        { group_0: 'claude-4.5-sonnet', group_1: 'cursor', calls: 1, tokens_in: 3000, tokens_out: 500, cache_read: 20000, cost: null },
        { group_0: 'claude-sonnet-4-5', group_1: 'cline', calls: 1, tokens_in: 120, tokens_out: 350, cache_read: 9000, cost: 0.0242 },
        // Copilot in VS Code: events without model calls must not hide its spans.
        { group_0: '', group_1: 'copilot', calls: 0, tokens_in: 0, tokens_out: 0, cache_read: 0, cost: null },
      ],
      [
        { group_0: 'claude-4.5-sonnet', group_1: 'cursor', cost: 0.0213 },
        { group_0: 'claude-sonnet-4-5', group_1: 'cline', cost: 0.0242 },
        { group_0: 'k', group_1: 'other', cost: 1 },
      ],
    )
    const by = (h: string) => rows.filter((r) => r.harness === h)
    expect(by('claude-code').map((r) => r.source)).toEqual(['events'])
    expect(by('copilot')).toHaveLength(1)
    expect(by('copilot')[0]).toMatchObject({ source: 'traces', calls: 2, p95: 1200 })
    expect(by('cursor')[0].cost).toBeCloseTo(0.0213)
    expect(by('cline')[0].cost).toBeCloseTo(0.0242)
    expect(by('other')[0]).toMatchObject({ source: 'metrics', cost: 1, calls: 0 })
  })

  it('builds model-call filters', () => {
    expect(spanUsageByModel('7d')).toContain('span.attributes.agent.event.kind = "llm_call"')
    expect(eventSpendByModel('1h')).toContain('event.attributes.agent.event.kind = "llm_call"')
    expect(spansOfTraces(['a', 'b"'])).toContain('span.trace_id in ("a", "b\\"")')
  })
})
