import { describe, expect, it } from 'vitest'
import { formatCost, formatDuration, formatNumber, num, relativeTime } from '../lib/format'
import { str, traceSpans, traceSummaries } from '../lib/lmql'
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
