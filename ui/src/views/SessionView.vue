<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRoute } from 'vue-router'
import { api } from '../api/client'
import { session } from '../api/session'
import { formatCost, formatDuration, formatNumber, formatTime, num } from '../lib/format'
import { sessionEvents, sessionSpans } from '../lib/lmql'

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

onMounted(async () => {
  try {
    if (route.query.source === 'spans') {
      const r = await api.query(sessionSpans(props.id), session.project)
      steps.value = r.rows.map((x) => ({
        time: String(x['span.start_time']),
        kind: 'span',
        name: String(x['span.name']),
        model: String(x['span.attributes.gen_ai.request.model'] ?? ''),
        tokensIn: num(x['span.attributes.gen_ai.usage.input_tokens']),
        tokensOut: num(x['span.attributes.gen_ai.usage.output_tokens']),
        cost: null,
        durationMs: num(x['span.duration_ms']),
        detail: '',
        traceId: String(x['span.trace_id']),
        status: String(x['span.status'] ?? ''),
      }))
    } else {
      const r = await api.query(sessionEvents(props.id), session.project)
      steps.value = r.rows.map((x) => {
        // Canonical columns when a harness profile matched, else raw attributes
        const f = (canonical: string, raw: string) => {
          const v = x[canonical] ?? x[`event.attributes.${raw}`]
          return v === undefined ? null : v
        }
        const name = String(x['event.attributes.event.name'] ?? x['event.name'] ?? '')
        const tool = f('event.tool_name', 'tool_name')
        const decision = f('event.tool_decision', 'decision')
        const model = f('event.model', 'model')
        const cost = f('event.cost_usd', 'cost_usd')
        const duration = f('event.duration_ms', 'duration_ms')
        return {
          time: String(x['event.time']),
          kind: decision ? 'tool' : model ? 'llm' : 'event',
          name: name.replace(/^[a-z_]+\./, ''),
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
    duration: first && last ? Date.parse(last) - Date.parse(first) : 0,
    llm: s.filter((x) => x.kind === 'llm' || x.model).length,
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
      </div>
    </div>
    <div v-if="error" class="error-box">{{ error }}</div>
    <div v-else-if="loading" class="card empty">Loading…</div>
    <template v-else>
      <div class="grid cols-4" style="margin-bottom: 16px">
        <div class="card"><div class="faint">Duration</div><div class="big">{{ formatDuration(summary.duration) }}</div></div>
        <div class="card"><div class="faint">Model calls</div><div class="big">{{ summary.llm }}</div></div>
        <div class="card">
          <div class="faint">Tool decisions</div>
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
                <span class="pill" :class="{ ok: s.kind === 'llm', warn: s.kind === 'tool', err: s.status?.startsWith('error') }">{{ s.kind }}</span>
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
