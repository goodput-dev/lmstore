// Spans of one trace, arranged for the waterfall: parents before children,
// siblings by start time, with depth and offsets relative to the trace.

export interface SpanRow {
  span_id: string
  parent_id: string | null
  name: string
  service: string
  start: number // epoch ms
  end: number // epoch ms
  status: string
  kind: string
  attributes: Record<string, unknown>
}

export interface WaterfallRow extends SpanRow {
  depth: number
  offset: number // ms since trace start
  duration: number // ms
  children: number
}

const PREFIX = 'span.attributes.'

/** Convert a `/query` row of `from spans()` into a SpanRow. */
export function toSpanRow(row: Record<string, unknown>): SpanRow {
  const attributes: Record<string, unknown> = {}
  for (const [k, v] of Object.entries(row)) {
    if (k.startsWith(PREFIX)) attributes[k.slice(PREFIX.length)] = v
  }
  const start = Date.parse(String(row['span.start_time']))
  const end = Date.parse(String(row['span.end_time']))
  const duration = Number(row['span.duration_ms'] ?? NaN)
  return {
    span_id: String(row['span.span_id'] ?? ''),
    parent_id: row['span.parent_id'] ? String(row['span.parent_id']) : null,
    name: String(row['span.name'] ?? ''),
    service: String(row['span.resource.service_name'] ?? ''),
    start,
    end: Number.isNaN(end) ? start + (Number.isNaN(duration) ? 0 : duration) : end,
    status: String(row['span.status'] ?? ''),
    kind: String(row['span.kind'] ?? ''),
    attributes,
  }
}

/** Depth-first order with depth, offsets and child counts. Orphans (parent
 * not in the trace) are treated as roots. */
export function buildWaterfall(spans: SpanRow[]): WaterfallRow[] {
  if (spans.length === 0) return []
  const ids = new Set(spans.map((s) => s.span_id))
  const children = new Map<string | null, SpanRow[]>()
  for (const s of spans) {
    const parent = s.parent_id && ids.has(s.parent_id) && s.parent_id !== s.span_id ? s.parent_id : null
    const list = children.get(parent) ?? []
    list.push(s)
    children.set(parent, list)
  }
  for (const list of children.values()) list.sort((a, b) => a.start - b.start || a.name.localeCompare(b.name))
  const t0 = Math.min(...spans.map((s) => s.start))
  const out: WaterfallRow[] = []
  const seen = new Set<string>()
  const visit = (s: SpanRow, depth: number) => {
    if (seen.has(s.span_id)) return
    seen.add(s.span_id)
    const kids = children.get(s.span_id) ?? []
    out.push({ ...s, depth, offset: s.start - t0, duration: Math.max(0, s.end - s.start), children: kids.length })
    for (const k of kids) visit(k, depth + 1)
  }
  for (const root of children.get(null) ?? []) visit(root, 0)
  return out
}

/** Total span of the trace in ms. */
export function traceDuration(rows: WaterfallRow[]): number {
  return rows.reduce((m, r) => Math.max(m, r.offset + r.duration), 0)
}

/** Tokens, cost and model of a span from GenAI semantic-convention
 * attributes (and common older names). */
export function genAi(attrs: Record<string, unknown>) {
  const n = (...keys: string[]) => {
    for (const k of keys) {
      const v = attrs[k]
      if (v !== undefined && v !== null && v !== '') return Number(v)
    }
    return undefined
  }
  const s = (...keys: string[]) => {
    for (const k of keys) {
      const v = attrs[k]
      if (typeof v === 'string' && v) return v
    }
    return undefined
  }
  return {
    model: s('gen_ai.request.model', 'gen_ai.response.model', 'llm.model', 'model'),
    system: s('gen_ai.provider.name', 'gen_ai.system'),
    operation: s('gen_ai.operation.name'),
    inputTokens: n('gen_ai.usage.input_tokens', 'gen_ai.usage.prompt_tokens', 'llm.usage.prompt_tokens'),
    outputTokens: n('gen_ai.usage.output_tokens', 'gen_ai.usage.completion_tokens', 'llm.usage.completion_tokens'),
    cost: n('agent.cost.usd', 'gen_ai.usage.cost', 'llm.cost', 'cost_usd'),
  }
}
