<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { api } from '../api/client'
import { session } from '../api/session'
import BarList from '../components/BarList.vue'
import WindowPicker from '../components/WindowPicker.vue'
import { formatCost, formatDuration, formatNumber, num } from '../lib/format'
import { eventSpendByModel, sortBy, spanUsageByModel, type Window } from '../lib/lmql'

interface ModelRow {
  model: string
  source: string
  calls: number
  tokensIn: number
  tokensOut: number
  cacheRead: number
  cost: number | null
  p95: number | null
}

const window = ref<Window>('7d')
const loading = ref(false)
const errors = ref<string[]>([])
const rows = ref<ModelRow[]>([])

async function load() {
  if (!session.project) return
  loading.value = true
  errors.value = []
  const [spans, events] = await Promise.allSettled([
    api.query(spanUsageByModel(window.value), session.project),
    api.query(eventSpendByModel(window.value), session.project),
  ])
  const out: ModelRow[] = []
  if (spans.status === 'fulfilled') {
    for (const r of spans.value.rows) {
      out.push({
        model: String(r['span.attributes.gen_ai.request.model']),
        source: 'traces',
        calls: num(r.calls),
        tokensIn: num(r.tokens_in),
        tokensOut: num(r.tokens_out),
        cacheRead: 0,
        cost: null,
        p95: r.p95_ms === null || r.p95_ms === undefined ? null : num(r.p95_ms),
      })
    }
  } else errors.value.push(String(spans.reason?.message ?? spans.reason))
  if (events.status === 'fulfilled') {
    for (const r of events.value.rows) {
      out.push({
        model: String(r.group_0),
        source: String(r.group_1 || 'agent events'),
        calls: num(r.calls),
        tokensIn: num(r.tokens_in),
        tokensOut: num(r.tokens_out),
        cacheRead: num(r.cache_read),
        cost: r.cost === null || r.cost === undefined ? null : num(r.cost),
        p95: null,
      })
    }
  } else errors.value.push(String(events.reason?.message ?? events.reason))
  rows.value = sortBy(out, (r) => (r.cost ?? 0) * 1e9 + r.tokensIn + r.tokensOut)
  loading.value = false
}

const totals = computed(() => ({
  cost: rows.value.reduce((s, r) => s + (r.cost ?? 0), 0),
  tokensIn: rows.value.reduce((s, r) => s + r.tokensIn, 0),
  tokensOut: rows.value.reduce((s, r) => s + r.tokensOut, 0),
  calls: rows.value.reduce((s, r) => s + r.calls, 0),
  cacheRead: rows.value.reduce((s, r) => s + r.cacheRead, 0),
}))

const byModel = (pick: (r: ModelRow) => number) => {
  const m = new Map<string, number>()
  for (const r of rows.value) m.set(r.model, (m.get(r.model) ?? 0) + pick(r))
  return [...m.entries()]
    .map(([label, value]) => ({ label, value }))
    .filter((x) => x.value > 0)
    .sort((a, b) => b.value - a.value)
}
const tokensByModel = computed(() => byModel((r) => r.tokensIn + r.tokensOut))
const costByModel = computed(() => byModel((r) => r.cost ?? 0))
const cacheShare = computed(() => {
  const denom = totals.value.tokensIn + totals.value.cacheRead
  return denom ? totals.value.cacheRead / denom : null
})

onMounted(load)
watch(window, load)
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <h1>Spend &amp; tokens</h1>
        <div class="sub">
          By model in {{ session.project }}, last {{ window }}. Tokens from GenAI spans and agent events; cost from
          agent events (reported by the agent, usually an estimate).
        </div>
      </div>
      <div class="row">
        <WindowPicker v-model="window" />
        <button :disabled="loading" @click="load">Refresh</button>
      </div>
    </div>

    <div v-for="e in errors" :key="e" class="error-box" style="margin-bottom: 12px">{{ e }}</div>

    <div class="grid cols-4" style="margin-bottom: 16px">
      <div class="card"><div class="faint">Model calls</div><div class="big">{{ formatNumber(totals.calls) }}</div></div>
      <div class="card"><div class="faint">Input tokens</div><div class="big">{{ formatNumber(totals.tokensIn) }}</div></div>
      <div class="card"><div class="faint">Output tokens</div><div class="big">{{ formatNumber(totals.tokensOut) }}</div></div>
      <div class="card">
        <div class="faint">Cost (reported)</div>
        <div class="big">{{ totals.cost ? formatCost(totals.cost) : '–' }}</div>
        <div v-if="cacheShare !== null" class="faint small">{{ Math.round(cacheShare * 100) }}% of input from cache</div>
      </div>
    </div>

    <div class="grid cols-2">
      <div class="card">
        <h2>Tokens by model (input + output)</h2>
        <BarList :items="tokensByModel" :format="formatNumber" empty="No model calls in this window." />
      </div>
      <div class="card">
        <h2>Cost by model</h2>
        <BarList :items="costByModel" :format="formatCost" empty="No cost reported in this window." />
      </div>
    </div>

    <div class="card" style="margin-top: 16px; padding: 0">
      <table class="data">
        <thead>
          <tr>
            <th>Model</th>
            <th>Source</th>
            <th class="num">Calls</th>
            <th class="num">Input</th>
            <th class="num">Output</th>
            <th class="num">Cache read</th>
            <th class="num">p95 latency</th>
            <th class="num">Cost</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="r in rows" :key="`${r.model}-${r.source}`">
            <td>{{ r.model }}</td>
            <td><span class="pill">{{ r.source }}</span></td>
            <td class="num">{{ formatNumber(r.calls) }}</td>
            <td class="num">{{ formatNumber(r.tokensIn) }}</td>
            <td class="num">{{ formatNumber(r.tokensOut) }}</td>
            <td class="num">{{ r.cacheRead ? formatNumber(r.cacheRead) : '–' }}</td>
            <td class="num">{{ r.p95 === null ? '–' : formatDuration(r.p95) }}</td>
            <td class="num">{{ r.cost === null ? '–' : formatCost(r.cost) }}</td>
          </tr>
        </tbody>
      </table>
      <div v-if="!loading && rows.length === 0" class="empty">No model usage in the last {{ window }}.</div>
    </div>
  </div>
</template>

<style scoped>
.big {
  font-size: 22px;
  font-weight: 600;
  margin-top: 4px;
  font-variant-numeric: tabular-nums;
}
.small {
  font-size: 12px;
  margin-top: 2px;
}
</style>
