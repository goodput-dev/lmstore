// LMQL the UI sends to `/query`. Every query runs in the selected project
// (sent as `project`), so sources name no project.
//
// Notes on the engine this targets:
// - `sort` and `where` after `summarize` do not take effect yet, so
//   summaries are sorted client-side (see sortBy below).
// - Unaliased `by` expressions come back as `group_0`, `group_1`, ...
// - Event columns (`event.session_id`, `event.model`, ...) and the span
//   attributes `agent.event.kind`, `agent.harness.name`, `gen_ai.*` are
//   filled by harness profiles on ingest. Data stored before profiles
//   existed falls back to raw attributes through `coalesce`.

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
  kind: 'event.attributes.agent.event.kind',
  profile: 'event.attributes.lmstore.profile',
}

/** Span fields (canonical attributes set by harness profiles). */
export const SP = {
  kind: 'span.attributes.agent.event.kind',
  profile: 'span.attributes.lmstore.profile',
  harness: 'coalesce(span.attributes.agent.harness.name, span.resource.service_name)',
  session: 'span.attributes.gen_ai.conversation.id',
  model: 'span.attributes.gen_ai.request.model',
  tokensIn: 'span.attributes.gen_ai.usage.input_tokens',
  tokensOut: 'span.attributes.gen_ai.usage.output_tokens',
  cacheRead: 'span.attributes.gen_ai.usage.cache_read.input_tokens',
  cost: 'span.attributes.agent.cost.usd',
}

/** Model-call spans: marked llm_call by a profile, or unprofiled GenAI spans. */
const SPAN_LLM = `(${SP.kind} = "llm_call" or (${SP.profile} is null and ${SP.kind} is null and ${SP.model} is not null))`

/**
 * Model-call events: marked llm_call, or (no profile matched, e.g. data stored
 * before profiles) carrying a model. A matched profile's other events carry
 * the session's model too but are not model calls.
 */
const EVENT_LLM = `(${EV.kind} = "llm_call" or (${EV.profile} is null and ${EV.kind} is null and ${EV.model} is not null))`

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
    `| summarize events = count(), calls = sum(case when ${EVENT_LLM} then 1 else 0 end), started = min(event.time), last = max(event.time), cost = sum(${EV.cost}), tokens_in = sum(${EV.tokensIn}), tokens_out = sum(${EV.tokensOut}), cache_read = sum(${EV.cacheRead}), decisions = count(${EV.decision}), rejects = sum(case when ${EV.decision} = "reject" then 1 else 0 end), steps = count(${EV.kind}), profiled = count(${EV.profile}) by ${EV.session}, ${EV.harness}`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Traces that belong to a session (any span with gen_ai.conversation.id): group_2 = harness. */
export function sessionTraces(window: Window, limit = 2000): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and ${SP.session} is not null`,
    `| summarize span_count = count(), started = min(span.start_time), last = max(span.end_time) by span.trace_id, ${SP.session}, ${SP.harness}`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Model-call usage per trace (joined to sessions through sessionTraces). */
export function traceUsage(window: Window, limit = 5000): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and ${SPAN_LLM}`,
    `| summarize calls = count(), tokens_in = sum(${SP.tokensIn}), tokens_out = sum(${SP.tokensOut}), cache_read = sum(${SP.cacheRead}), cost = sum(${SP.cost}) by span.trace_id`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Events of one session, in order (canonical and raw fields; the view coalesces). */
export function sessionEvents(sessionId: string, limit = 2000): string {
  return [
    'from events()',
    `| where ${EV.session} = ${str(sessionId)}`,
    '| sort event.time asc',
    '| select event.time, event.name, event.harness, event.attributes.agent.event.kind, event.attributes.lmstore.profile, event.model, event.tokens_in, event.tokens_out, event.tokens_cache_read, event.cost_usd, event.tool_name, event.tool_decision, event.duration_ms, event.attributes.event.name, event.attributes.model, event.attributes.input_tokens, event.attributes.output_tokens, event.attributes.cache_read_tokens, event.attributes.cost_usd, event.attributes.tool_name, event.attributes.decision, event.attributes.duration_ms, event.attributes.prompt.id',
    `| limit ${limit}`,
  ].join('\n')
}

/** Trace ids of one session. */
export function sessionTraceIds(sessionId: string, limit = 200): string {
  return [
    'from spans()',
    `| where ${SP.session} = ${str(sessionId)}`,
    '| summarize n = count() by span.trace_id',
    `| limit ${limit}`,
  ].join('\n')
}

/** Every span of the given traces, in order. */
export function spansOfTraces(traceIds: string[], limit = 5000): string {
  return [
    'from spans()',
    `| where span.trace_id in (${traceIds.map(str).join(', ')})`,
    '| sort span.start_time asc',
    `| select span.trace_id, span.name, span.start_time, span.duration_ms, span.status, ${SP.kind}, ${SP.model}, ${SP.tokensIn}, ${SP.tokensOut}, ${SP.cost}, span.attributes.gen_ai.tool.name, span.attributes.agent.harness.name, ${SP.profile}`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Model calls by model and harness, from spans: group_0 = model, group_1 = harness. */
export function spanUsageByModel(window: Window): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and ${SPAN_LLM}`,
    `| summarize calls = count(), tokens_in = sum(${SP.tokensIn}), tokens_out = sum(${SP.tokensOut}), cache_read = sum(${SP.cacheRead}), cost = sum(${SP.cost}), p95_ms = p95(span.duration_ms) by coalesce(${SP.model}, "unknown"), ${SP.harness}`,
  ].join('\n')
}

/** Model calls, tokens and cost by model and harness, from events: group_0 = model, group_1 = harness. */
export function eventSpendByModel(window: Window): string {
  return [
    'from events()',
    `| where event.time > ago(${window}) and ${EV.model} is not null`,
    `| summarize calls = sum(case when ${EVENT_LLM} then 1 else 0 end), cost = sum(${EV.cost}), tokens_in = sum(${EV.tokensIn}), tokens_out = sum(${EV.tokensOut}), cache_read = sum(${EV.cacheRead}) by ${EV.model}, ${EV.harness}`,
  ].join('\n')
}

/** Cost reported only as a metric (Cursor, Cline): group_0 = model, group_1 = harness. */
export function metricCostByModel(window: Window): string {
  return [
    'from metrics()',
    `| where metric.time > ago(${window}) and metric.attributes.agent.metric = "agent.cost.usd"`,
    '| summarize cost = sum(metric.value) by coalesce(metric.model, "unknown"), coalesce(metric.harness, metric.service_name)',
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
