// Turning query rows into what the views show. No VS Code imports.

import type { Row } from './client'
import { formatCost, formatDuration, formatNumber, num, relativeTime } from './format'

export interface TraceSummary {
  traceId: string
  name: string
  service: string
  spans: number
  errors: number
  started: string
  durationMs: number
}

/** Join per-trace summaries with root spans, newest first. */
export function joinTraces(summaries: Row[], roots: Row[]): TraceSummary[] {
  const rootById = new Map<string, Row>()
  for (const r of roots) rootById.set(String(r['span.trace_id']), r)
  return summaries
    .map((s) => {
      const id = String(s['span.trace_id'] ?? s['group_0'] ?? '')
      const root = rootById.get(id)
      const started = String(s.started ?? '')
      return {
        traceId: id,
        name: String(root?.['span.name'] ?? '(no root span)'),
        service: String(root?.['span.resource.service_name'] ?? ''),
        spans: num(s.span_count),
        errors: num(s.errors),
        started,
        durationMs: Math.max(0, Date.parse(String(s.ended)) - Date.parse(started)) || 0,
      }
    })
    .filter((t) => t.traceId)
    .sort((a, b) => Date.parse(b.started) - Date.parse(a.started))
}

export function traceDescription(t: TraceSummary, now = Date.now()): string {
  const parts = [formatDuration(t.durationMs), `${t.spans} span${t.spans === 1 ? '' : 's'}`]
  if (t.errors) parts.push(`${t.errors} error${t.errors === 1 ? '' : 's'}`)
  parts.push(relativeTime(t.started, now))
  return parts.join(' · ')
}

export interface SpanNode {
  spanId: string
  parentId: string | null
  name: string
  status: string
  durationMs: number
  model: string
  attributes: Record<string, unknown>
  children: SpanNode[]
}

/** Spans of one trace as a tree (orphans become roots), siblings by start time. */
export function spanTree(rows: Row[]): SpanNode[] {
  const nodes = new Map<string, SpanNode & { start: number }>()
  for (const r of rows) {
    const attributes: Record<string, unknown> = {}
    for (const [k, v] of Object.entries(r)) {
      if (k.startsWith('span.attributes.') && v !== null && v !== undefined) {
        attributes[k.slice('span.attributes.'.length)] = v
      }
    }
    const id = String(r['span.span_id'])
    nodes.set(id, {
      spanId: id,
      parentId: r['span.parent_id'] ? String(r['span.parent_id']) : null,
      name: String(r['span.name'] ?? ''),
      status: String(r['span.status'] ?? ''),
      durationMs: num(r['span.duration_ms']),
      model: String(attributes['gen_ai.request.model'] ?? ''),
      attributes,
      children: [],
      start: Date.parse(String(r['span.start_time'])) || 0,
    })
  }
  const roots: (SpanNode & { start: number })[] = []
  for (const n of nodes.values()) {
    const parent = n.parentId && n.parentId !== n.spanId ? nodes.get(n.parentId) : undefined
    if (parent) parent.children.push(n)
    else roots.push(n)
  }
  const byStart = (a: SpanNode, b: SpanNode) =>
    (a as SpanNode & { start: number }).start - (b as SpanNode & { start: number }).start
  const sortDeep = (list: SpanNode[]) => {
    list.sort(byStart)
    list.forEach((c) => sortDeep(c.children))
  }
  sortDeep(roots)
  return roots
}

export interface SessionSummary {
  sessionId: string
  harness: string
  events: number
  cost: number
  tokens: number
  last: string
}

export function sessions(rows: Row[]): SessionSummary[] {
  return rows
    .map((r) => ({
      sessionId: String(r.group_0 ?? ''),
      harness: String(r.group_1 ?? ''),
      events: num(r.events),
      cost: num(r.cost),
      tokens: num(r.tokens_in) + num(r.tokens_out),
      last: String(r.last ?? ''),
    }))
    .filter((s) => s.sessionId)
    .sort((a, b) => Date.parse(b.last) - Date.parse(a.last))
}

export function sessionDescription(s: SessionSummary, now = Date.now()): string {
  const parts = [s.harness, `${s.events} events`]
  if (s.tokens) parts.push(`${formatNumber(s.tokens)} tokens`)
  if (s.cost) parts.push(formatCost(s.cost))
  parts.push(relativeTime(s.last, now))
  return parts.filter(Boolean).join(' · ')
}
