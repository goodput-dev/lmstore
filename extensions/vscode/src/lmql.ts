// LMQL sent to the server's /query API. The same queries as the web UI
// (ui/src/lib/lmql.ts); every query runs in the selected project.

export type Window = '1h' | '24h' | '7d' | '30d'

/** A string literal. */
export function str(value: string): string {
  return `"${value.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`
}

const ERROR = 'span.status matches "^error"'

/** Session id of an event: the canonical column, else the harnesses' raw attributes. */
export const EVENT_SESSION =
  'coalesce(event.session_id, event.attributes.session.id, event.attributes.conversation.id, event.attributes.gen_ai.conversation.id, event.attributes.task_id)'
const EVENT_HARNESS = 'coalesce(event.harness, event.service_name)'
const EVENT_COST = 'coalesce(event.cost_usd, event.attributes.cost_usd)'
const EVENT_TOKENS_IN =
  'coalesce(event.tokens_in, event.attributes.input_tokens, event.attributes.gen_ai.usage.input_tokens)'
const EVENT_TOKENS_OUT =
  'coalesce(event.tokens_out, event.attributes.output_tokens, event.attributes.gen_ai.usage.output_tokens)'

/** Per-trace summaries: span count, first start, last end, errors. */
export function traceSummaries(window: Window, limit = 200): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window})`,
    `| summarize span_count = count(), started = min(span.start_time), ended = max(span.end_time), errors = sum(case when ${ERROR} then 1 else 0 end) by span.trace_id`,
    `| limit ${limit}`,
  ].join('\n')
}

/** Root spans of the window: name and service per trace. */
export function rootSpans(window: Window, limit = 1000): string {
  return [
    'from spans()',
    `| where span.start_time > ago(${window}) and span.parent_id is null`,
    '| select span.trace_id, span.name, span.resource.service_name, span.status',
    `| limit ${limit}`,
  ].join('\n')
}

/** Every span of one trace. */
export function traceSpans(traceId: string): string {
  return `from spans()\n| where span.trace_id = ${str(traceId)}\n| limit 5000`
}

/** Coding-agent sessions from events: group_0 = session, group_1 = harness. */
export function eventSessions(window: Window, limit = 200): string {
  return [
    'from events()',
    `| where event.time > ago(${window}) and ${EVENT_SESSION} is not null`,
    `| summarize events = count(), started = min(event.time), last = max(event.time), cost = sum(${EVENT_COST}), tokens_in = sum(${EVENT_TOKENS_IN}), tokens_out = sum(${EVENT_TOKENS_OUT}) by ${EVENT_SESSION}, ${EVENT_HARNESS}`,
    `| limit ${limit}`,
  ].join('\n')
}
