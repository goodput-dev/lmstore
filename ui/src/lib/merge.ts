// Combine the Sessions and Spend queries (events, spans, metrics) into one
// list without counting anything twice.
//
// - Event-based agents (Claude Code, Codex, Gemini CLI, Cline, Cursor, ...)
//   report usage on events; span-based ones (Copilot, OpenCode, Goose, LLM
//   libraries) on model-call spans. An agent that sends both (Claude Code's
//   beta traces, Gemini CLI) is counted from its events only.
// - Cost reported only as a metric (Cursor) is used when the agent's events
//   carry no cost.
import { num } from './format'

type Row = Record<string, unknown>

export interface SessionItem {
  id: string
  harness: string
  source: 'events' | 'spans'
  records: number
  calls: number
  started: string
  last: string
  cost: number | null
  tokensIn: number
  tokensOut: number
  cacheRead: number
  decisions: number
  rejects: number
}

export interface SpendRow {
  model: string
  harness: string
  source: 'events' | 'traces' | 'metrics'
  calls: number
  tokensIn: number
  tokensOut: number
  cacheRead: number
  cost: number | null
  p95: number | null
}

const orNull = (v: unknown) => (v === null || v === undefined ? null : num(v))
const text = (v: unknown) => (v === null || v === undefined ? '' : String(v))
const SESSION = 'span.attributes.gen_ai.conversation.id'

/** Sessions from eventSessions rows, sessionTraces rows and traceUsage rows. */
export function mergeSessions(eventRows: Row[], traceRows: Row[], usageRows: Row[]): SessionItem[] {
  const out = new Map<string, SessionItem>()
  for (const r of eventRows) {
    const id = text(r.group_0)
    // A profiled agent's session with no steps (prompts, model calls, tool
    // decisions) holds only housekeeping events, e.g. the startup events
    // `claude --continue` sends under a fresh id before resuming a session.
    if (num(r.profiled) > 0 && r.steps !== undefined && num(r.steps) === 0) continue
    out.set(id, {
      id,
      harness: text(r.group_1),
      source: 'events',
      records: num(r.events),
      calls: num(r.calls),
      started: text(r.started),
      last: text(r.last),
      cost: orNull(r.cost),
      tokensIn: num(r.tokens_in),
      tokensOut: num(r.tokens_out),
      cacheRead: num(r.cache_read),
      decisions: num(r.decisions),
      rejects: num(r.rejects),
    })
  }
  const usage = new Map(usageRows.map((u) => [text(u['span.trace_id']), u]))
  const fromSpans = new Map<string, SessionItem>()
  const seenTrace = new Set<string>()
  for (const r of traceRows) {
    const id = text(r[SESSION])
    if (!id || out.has(id)) continue
    const trace = text(r['span.trace_id'])
    let s = fromSpans.get(id)
    if (!s) {
      s = {
        id,
        // sessionTraces groups by trace, session, harness: the unaliased
        // harness expression comes back as group_2.
        harness: text(r.group_2),
        source: 'spans',
        records: 0,
        calls: 0,
        started: text(r.started),
        last: text(r.last),
        cost: null,
        tokensIn: 0,
        tokensOut: 0,
        cacheRead: 0,
        decisions: 0,
        rejects: 0,
      }
      fromSpans.set(id, s)
    }
    s.records += num(r.span_count)
    if (Date.parse(text(r.started)) < Date.parse(s.started)) s.started = text(r.started)
    if (Date.parse(text(r.last)) > Date.parse(s.last)) s.last = text(r.last)
    // A trace's usage counts once per session even if several of its spans
    // (with different harness labels) carry the session id.
    const key = `${id}\u0000${trace}`
    const u = usage.get(trace)
    if (u && !seenTrace.has(key)) {
      seenTrace.add(key)
      s.calls += num(u.calls)
      s.tokensIn += num(u.tokens_in)
      s.tokensOut += num(u.tokens_out)
      s.cacheRead += num(u.cache_read)
      const c = orNull(u.cost)
      if (c !== null) s.cost = (s.cost ?? 0) + c
    }
  }
  const all = [...out.values(), ...fromSpans.values()]
  all.sort((a, b) => Date.parse(b.last) - Date.parse(a.last))
  return all
}

/** Spend rows from spanUsageByModel, eventSpendByModel and metricCostByModel rows. */
export function mergeSpend(spanRows: Row[], eventRows: Row[], metricRows: Row[]): SpendRow[] {
  const events: SpendRow[] = eventRows.map((r) => ({
    model: text(r.group_0),
    harness: text(r.group_1),
    source: 'events',
    calls: num(r.calls),
    tokensIn: num(r.tokens_in),
    tokensOut: num(r.tokens_out),
    cacheRead: num(r.cache_read),
    cost: orNull(r.cost),
    p95: null,
  }))
  // Span rows are dropped only for agents whose events report model calls
  // (Copilot in VS Code sends events too, but its model calls are spans).
  const eventHarnesses = new Set(events.filter((r) => r.calls > 0).map((r) => r.harness))
  const costedHarnesses = new Set(events.filter((r) => r.cost !== null).map((r) => r.harness))
  const spans: SpendRow[] = spanRows
    .map((r): SpendRow => ({
      model: text(r.group_0),
      harness: text(r.group_1),
      source: 'traces',
      calls: num(r.calls),
      tokensIn: num(r.tokens_in),
      tokensOut: num(r.tokens_out),
      cacheRead: num(r.cache_read),
      cost: orNull(r.cost),
      p95: orNull(r.p95_ms),
    }))
    .filter((r) => !eventHarnesses.has(r.harness))
  const out = [...events.filter((r) => r.calls > 0 || r.cost !== null), ...spans]
  for (const r of metricRows) {
    const harness = text(r.group_1)
    if (costedHarnesses.has(harness)) continue
    const model = text(r.group_0)
    const match = out.find((x) => x.harness === harness && x.model === model)
    if (match) match.cost = (match.cost ?? 0) + num(r.cost)
    else
      out.push({ model, harness, source: 'metrics', calls: 0, tokensIn: 0, tokensOut: 0, cacheRead: 0, cost: num(r.cost), p95: null })
  }
  return out
}
