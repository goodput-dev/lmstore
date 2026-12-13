<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { api } from '../api/client'
import { canQuery, scopeLabel, session } from '../api/session'
import BarList from '../components/BarList.vue'
import WindowPicker from '../components/WindowPicker.vue'
import { formatCost, formatDuration, formatNumber } from '../lib/format'
import { eventSpendByModel, metricCostByModel, sortBy, spanUsageByModel, type Window } from '../lib/lmql'
import { mergeSpend, type SpendRow } from '../lib/merge'

const window = ref<Window>('7d')
const loading = ref(false)
const errors = ref<string[]>([])
const rows = ref<SpendRow[]>([])

async function load() {
  if (!canQuery()) return
  loading.value = true
  errors.value = []
  const [spans, events, metrics] = await Promise.allSettled([
    api.query(spanUsageByModel(window.value), session.project),
    api.query(eventSpendByModel(window.value), session.project),
    api.query(metricCostByModel(window.value), session.project),
  ])
  const got = (r: PromiseSettledResult<{ rows: Record<string, unknown>[] }>) => {
    if (r.status === 'fulfilled') return r.value.rows
    errors.value.push(String(r.reason?.message ?? r.reason))
    return []
  }
  rows.value = sortBy(mergeSpend(got(spans), got(events), got(metrics)), (r) => (r.cost ?? 0) * 1e9 + r.tokensIn + r.tokensOut)
  loading.value = false
}

const totals = computed(() => ({
  cost: rows.value.reduce((s, r) => s + (r.cost ?? 0), 0),
  tokensIn: rows.value.reduce((s, r) => s + r.tokensIn, 0),
  tokensOut: rows.value.reduce((s, r) => s + r.tokensOut, 0),
  calls: rows.value.reduce((s, r) => s + r.calls, 0),
  cacheRead: rows.value.reduce((s, r) => s + r.cacheRead, 0),
}))

const byKey = (key: (r: SpendRow) => string, pick: (r: SpendRow) => number) => {
  const m = new Map<string, number>()
  for (const r of rows.value) m.set(key(r), (m.get(key(r)) ?? 0) + pick(r))
  return [...m.entries()]
    .map(([label, value]) => ({ label, value }))
    .filter((x) => x.value > 0)
    .sort((a, b) => b.value - a.value)
}
const tokensByModel = computed(() => byKey((r) => r.model, (r) => r.tokensIn + r.tokensOut))
const costByModel = computed(() => byKey((r) => r.model, (r) => r.cost ?? 0))
const costByAgent = computed(() => byKey((r) => r.harness || 'unknown', (r) => r.cost ?? 0))
const tokensByAgent = computed(() => byKey((r) => r.harness || 'unknown', (r) => r.tokensIn + r.tokensOut))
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
          By agent and model in {{ scopeLabel() }}, last {{ window }}. Tokens from coding-agent events and
          model-call spans; cost as reported by the agent or library (usually an estimate).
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

    <div class="grid cols-2" style="margin-bottom: 16px">
      <div class="card">
        <h2>Cost by agent</h2>
        <BarList :items="costByAgent" :format="formatCost" empty="No cost reported in this window." />
      </div>
      <div class="card">
        <h2>Tokens by agent (input + output)</h2>
        <BarList :items="tokensByAgent" :format="formatNumber" empty="No model calls in this window." />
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
            <th>Agent / service</th>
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
          <tr v-for="r in rows" :key="`${r.model}-${r.harness}-${r.source}`">
            <td>{{ r.model }}</td>
            <td><span class="pill">{{ r.harness || 'unknown' }}</span></td>
            <td class="muted">{{ r.source }}</td>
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
