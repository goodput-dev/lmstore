// LMQL the UI sends to `/query`. Every query runs in the selected project
// (sent as `project`), so sources name no project.
//
// Notes on the engine this targets:
// - `sort` and `where` after `summarize` do not take effect yet, so
//   summaries are sorted client-side (see sortBy below).
// - Unaliased `by` expressions come back as `group_0`, `group_1`, ...
// - Event columns (`event.session_id`, `event.model`, ...) are filled by
//   harness profiles; until a profile matches, the raw attribute is used
//   through `coalesce` (Claude Code / Codex / Gemini attribute names).

export type Window = '1h' | '24h' | '7d' | '30d'

export const WINDOWS: Window[] = ['1h', '24h', '7d', '30d']

/** A string literal. */
export function str(value: string): string {
  return `"${value.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`
}

/** Event fields: the canonical column, else common raw attributes. */
export const EV = {
  session:
    'coalesce(event.session_id, event.attributes.session.id, event.attributes.conversation.id, event.attributes.gen_ai.conversation.id)',
  harness: 'coalesce(event.harness, event.service_name)',
  model: 'coalesce(event.model, event.attributes.model, event.attributes.gen_ai.request.model)',
  tokensIn: 'coalesce(event.tokens_in, event.attributes.input_tokens, event.attributes.gen_ai.usage.input_tokens)',
  tokensOut: 'coalesce(event.tokens_out, event.attributes.output_tokens, event.attributes.gen_ai.usage.output_tokens)',
  cacheRead: 'coalesce(event.tokens_cache_read, event.attributes.cache_read_tokens)',
  cost: 'coalesce(event.cost_usd, event.attributes.cost_usd)',
  decision: 'coalesce(event.tool_decision, event.attributes.decision)',
}

const ERROR = 'span.status matches "^error"'

/** Per-trace summary rows: span count, first start, last end, errors. */
export function traceSummaries(window: Window, limit = 500): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window})`,
    `| summarize span_count = count(), started = min(span.start_time), ended = max(span.end_time), errors = sum(case when ${ERROR} then 1 else 0 end) by span.trace_id`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Root spans (no parent) of the window: name, service and status per trace. */
export function rootSpans(window: Window, limit = 2000): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and span.parent_id is null`,
    '| select span.trace_id, span.name, span.resource.service_name, span.duration_ms, span.status',
    `| limit ${limit}`,
  ].join('\n')
}

/** Every span of one trace, with attributes. */
export function traceSpans(traceId: string): string {
  return `from spans()\n| where span.trace_id = ${str(traceId)}\n| limit 5000`
}

/** Coding-agent sessions from events (OTLP logs): group_0 = session, group_1 = harness. */
export function eventSessions(window: Window, limit = 500): string {
  return [
    'from events()',
    `| where event.time > ago(${window}) and ${EV.session} is not null`,
    `| summarize events = count(), started = min(event.time), last = max(event.time), cost = sum(${EV.cost}), tokens_in = sum(${EV.tokensIn}), tokens_out = sum(${EV.tokensOut}), cache_read = sum(${EV.cacheRead}), decisions = count(${EV.decision}), rejects = sum(case when ${EV.decision} = "reject" then 1 else 0 end) by ${EV.session}, ${EV.harness}`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Sessions from spans that carry a conversation id (GenAI semconv). */
export function spanSessions(window: Window, limit = 500): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and span.attributes.gen_ai.conversation.id is not null`,
    '| summarize span_count = count(), started = min(span.start_time), last = max(span.end_time), tokens_in = sum(span.attributes.gen_ai.usage.input_tokens), tokens_out = sum(span.attributes.gen_ai.usage.output_tokens) by span.attributes.gen_ai.conversation.id, span.resource.service_name',
    `| limit ${limit}`,
  ].join('\n')
}

/** Events of one session, in order (canonical and raw fields; the view coalesces). */
export function sessionEvents(sessionId: string, limit = 2000): string {
  return [
    'from events()',
    `| where ${EV.session} = ${str(sessionId)}`,
    '| sort event.time asc',
    '| select event.time, event.name, event.model, event.tokens_in, event.tokens_out, event.tokens_cache_read, event.cost_usd, event.tool_name, event.tool_decision, event.duration_ms, event.attributes.event.name, event.attributes.model, event.attributes.input_tokens, event.attributes.output_tokens, event.attributes.cache_read_tokens, event.attributes.cost_usd, event.attributes.tool_name, event.attributes.decision, event.attributes.duration_ms, event.attributes.prompt.id',
    `| limit ${limit}`,
  ].join('\n')
}

/** Spans of one session (by conversation id), in order. */
export function sessionSpans(sessionId: string, limit = 2000): string {
  return [
    'from spans()',
    `| where span.attributes.gen_ai.conversation.id = ${str(sessionId)}`,
    '| sort span.start_time asc',
    '| select span.trace_id, span.name, span.start_time, span.duration_ms, span.status, span.attributes.gen_ai.request.model, span.attributes.gen_ai.usage.input_tokens, span.attributes.gen_ai.usage.output_tokens',
    `| limit ${limit}`,
  ].join('\n')
}

/** Tokens and calls by model, from GenAI spans. */
export function spanUsageByModel(window: Window): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and span.attributes.gen_ai.request.model is not null`,
    '| summarize calls = count(), tokens_in = sum(span.attributes.gen_ai.usage.input_tokens), tokens_out = sum(span.attributes.gen_ai.usage.output_tokens), p95_ms = p95(span.duration_ms) by span.attributes.gen_ai.request.model',
  ].join('\n')
}

/** Cost, tokens and calls by model and harness, from events: group_0 = model, group_1 = harness. */
export function eventSpendByModel(window: Window): string {
  return [
    'from events()',
    `| where event.time > ago(${window}) and ${EV.model} is not null`,
    `| summarize calls = count(), cost = sum(${EV.cost}), tokens_in = sum(${EV.tokensIn}), tokens_out = sum(${EV.tokensOut}), cache_read = sum(${EV.cacheRead}) by ${EV.model}, ${EV.harness}`,
  ].join('\n')
}

/** Sort rows by a key, descending (summaries are sorted client-side). */
export function sortBy<T>(rows: T[], key: (r: T) => number): T[] {
  return [...rows].sort((a, b) => key(b) - key(a))
}

export const EXAMPLES: { title: string; query: string }[] = [
  { title: 'Recent spans', query: 'from spans()\n| where span.start_time > ago(1h)\n| limit 50' },
  {
    title: 'Slowest LLM calls',
    query:
      'from spans()\n| where span.attributes.gen_ai.request.model is not null\n| sort span.duration_ms desc\n| select span.name, span.attributes.gen_ai.request.model, span.duration_ms\n| limit 20',
  },
  {
    title: 'Tokens by model',
    query:
      'from spans()\n| where span.start_time > ago(24h)\n| summarize calls = count(), input = sum(span.attributes.gen_ai.usage.input_tokens), output = sum(span.attributes.gen_ai.usage.output_tokens) by span.attributes.gen_ai.request.model',
  },
  {
    title: 'Failed spans',
    query: 'from spans()\n| where span.status matches "^error"\n| select span.trace_id, span.name, span.status, span.duration_ms\n| limit 50',
  },
  {
    title: 'LLM call followed by a failure',
    query:
      'from spans()\n| toTraces\n| match {\n    llm: span(span.name matches "^chat")\n    -> failed: span(span.status matches "^error") within 10s\n  }\n| select trace.trace_id, llm.name, failed.name, failed.status\n| limit 20',
  },
  {
    title: 'Agent events by type',
    query: 'from events()\n| where event.time > ago(7d)\n| summarize n = count() by event.name, event.service_name',
  },
]
