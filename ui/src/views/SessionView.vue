<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import { api } from '../api/client'
import { session } from '../api/session'
import { formatCost, formatDuration, formatNumber, formatTime, num } from '../lib/format'
import { sessionEvents, sessionTraceIds, spansOfTraces } from '../lib/lmql'

const props = defineProps<{ id: string }>()
const route = useRoute()

interface Step {
  time: string
  kind: string
  name: string
  model: string
  tokensIn: number
  tokensOut: number
  cost: number | null
  durationMs: number | null
  detail: string
  traceId?: string
  status?: string
}

const loading = ref(true)
const error = ref('')
const steps = ref<Step[]>([])

const harness = ref('')

/** Step kind from the canonical agent.event.kind (harness profiles). */
function stepKind(kind: unknown, fallback: string): string {
  switch (kind) {
    case 'llm_call':
      return 'llm'
    case 'tool':
    case 'tool_decision':
    case 'tool_result':
    case 'tool_call':
      return 'tool'
    case 'llm_error':
      return 'error'
    case null:
    case undefined:
      return fallback
    default:
      return String(kind).replace(/_/g, ' ')
  }
}

onMounted(async () => {
  try {
    if (route.query.source === 'spans') {
      const ids = await api.query(sessionTraceIds(props.id), session.project)
      const traces = ids.rows.map((r) => String(r['span.trace_id']))
      const r = traces.length ? await api.query(spansOfTraces(traces), session.project) : { rows: [] }
      harness.value = String(r.rows.find((x) => x['span.attributes.agent.harness.name'])?.['span.attributes.agent.harness.name'] ?? '')
      steps.value = r.rows.map((x) => {
        const kind = stepKind(x['span.attributes.agent.event.kind'], 'span')
        const usage = kind === 'llm'
        const cost = x['span.attributes.agent.cost.usd']
        return {
          time: String(x['span.start_time']),
          kind,
          name: String(x['span.name']),
          model: String(x['span.attributes.gen_ai.request.model'] ?? ''),
          // Agent and chain spans repeat their children's usage: count model calls only
          tokensIn: usage ? num(x['span.attributes.gen_ai.usage.input_tokens']) : 0,
          tokensOut: usage ? num(x['span.attributes.gen_ai.usage.output_tokens']) : 0,
          cost: cost === null || cost === undefined ? null : num(cost),
          durationMs: num(x['span.duration_ms']),
          detail: String(x['span.attributes.gen_ai.tool.name'] ?? ''),
          traceId: String(x['span.trace_id']),
          status: String(x['span.status'] ?? ''),
        }
      })
    } else {
      const r = await api.query(sessionEvents(props.id), session.project)
      harness.value = String(r.rows.find((x) => x['event.harness'])?.['event.harness'] ?? '')
      steps.value = r.rows.map((x) => {
        // Canonical columns when a harness profile matched, else raw attributes
        const f = (canonical: string, raw: string) => {
          const v = x[canonical] ?? x[`event.attributes.${raw}`]
          return v === undefined ? null : v
        }
        const name = String(x['event.name'] ?? x['event.attributes.event.name'] ?? '')
        const tool = f('event.tool_name', 'tool_name')
        const decision = f('event.tool_decision', 'decision')
        const model = f('event.model', 'model')
        const cost = f('event.cost_usd', 'cost_usd')
        const duration = f('event.duration_ms', 'duration_ms')
        return {
          time: String(x['event.time']),
          // Without a profile, guess from the raw fields; a profile marks model calls itself.
          kind: stepKind(
            x['event.attributes.agent.event.kind'],
            decision ? 'tool' : model && !x['event.attributes.lmstore.profile'] ? 'llm' : 'event',
          ),
          name: name.replace(/^[a-z_-]+\./, ''),
          model: model ? String(model) : '',
          tokensIn: num(f('event.tokens_in', 'input_tokens')),
          tokensOut: num(f('event.tokens_out', 'output_tokens')),
          cost: cost === null ? null : num(cost),
          durationMs: duration === null ? null : num(duration),
          detail: [tool, decision].filter(Boolean).join(' · '),
        }
      })
    }
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
})

const summary = computed(() => {
  const s = steps.value
  const first = s[0]?.time
  const last = s[s.length - 1]?.time
  return {
    // From the first step's start to the latest step's end.
    duration: first && last
      ? Math.max(...s.map((x) => Date.parse(x.time) + (x.durationMs ?? 0))) - Date.parse(first)
      : 0,
    llm: s.filter((x) => x.kind === 'llm').length,
    tools: s.filter((x) => x.kind === 'tool').length,
    rejected: s.filter((x) => /reject/.test(x.detail)).length,
    tokens: s.reduce((a, x) => a + x.tokensIn + x.tokensOut, 0),
    cost: s.reduce((a, x) => a + (x.cost ?? 0), 0),
  }
})
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <div class="faint"><RouterLink to="/sessions">Sessions</RouterLink> /</div>
        <h1 class="mono" style="font-size: 16px">{{ id }}</h1>
        <div v-if="harness" class="sub"><span class="pill">{{ harness }}</span></div>
      </div>
    </div>
    <div v-if="error" class="error-box">{{ error }}</div>
    <div v-else-if="loading" class="card empty">Loading…</div>
    <template v-else>
      <div class="grid cols-4" style="margin-bottom: 16px">
        <div class="card"><div class="faint">Duration</div><div class="big">{{ formatDuration(summary.duration) }}</div></div>
        <div class="card"><div class="faint">Model calls</div><div class="big">{{ summary.llm }}</div></div>
        <div class="card">
          <div class="faint">Tool calls</div>
          <div class="big">{{ summary.tools }} <span v-if="summary.rejected" class="faint small">({{ summary.rejected }} rejected)</span></div>
        </div>
        <div class="card"><div class="faint">Tokens · cost</div><div class="big">{{ formatNumber(summary.tokens) }} · {{ summary.cost ? formatCost(summary.cost) : '–' }}</div></div>
      </div>
      <div class="card" style="padding: 0">
        <table class="data">
          <thead>
            <tr>
              <th>Time</th>
              <th>Step</th>
              <th>Model</th>
              <th>Detail</th>
              <th class="num">In</th>
              <th class="num">Out</th>
              <th class="num">Duration</th>
              <th class="num">Cost</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="(s, i) in steps" :key="i">
              <td class="muted mono">{{ formatTime(s.time) }}</td>
              <td>
                <span class="pill" :class="{ ok: s.kind === 'llm', warn: s.kind === 'tool', err: s.kind === 'error' || s.status?.startsWith('error') }">{{ s.kind }}</span>
                {{ s.name }}
                <RouterLink v-if="s.traceId" :to="`/traces/${s.traceId}`" class="small">trace</RouterLink>
              </td>
              <td class="muted">{{ s.model || '–' }}</td>
              <td class="muted">{{ s.detail || '–' }}</td>
              <td class="num">{{ s.tokensIn ? formatNumber(s.tokensIn) : '–' }}</td>
              <td class="num">{{ s.tokensOut ? formatNumber(s.tokensOut) : '–' }}</td>
              <td class="num">{{ s.durationMs === null ? '–' : formatDuration(s.durationMs) }}</td>
              <td class="num">{{ s.cost === null ? '–' : formatCost(s.cost) }}</td>
            </tr>
          </tbody>
        </table>
        <div v-if="steps.length === 0" class="empty">No records for this session.</div>
      </div>
    </template>
  </div>
</template>

<style scoped>
.big {
  font-size: 20px;
  font-weight: 600;
  margin-top: 4px;
}
.small {
  font-size: 12px;
  font-weight: 400;
  margin-left: 6px;
}
</style>
