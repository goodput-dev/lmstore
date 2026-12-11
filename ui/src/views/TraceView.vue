<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import JsonViewer from '../components/JsonViewer.vue'
import Waterfall from '../components/Waterfall.vue'
import { formatCost, formatDuration, formatNumber, formatTime } from '../lib/format'
import { traceSpans } from '../lib/lmql'
import { buildWaterfall, genAi, toSpanRow, traceDuration, type WaterfallRow } from '../lib/tree'
import { useQuery } from '../lib/useQuery'

const props = defineProps<{ id: string }>()
const { loading, error, run } = useQuery()
const rows = ref<WaterfallRow[]>([])
const selected = ref<string | null>(null)

onMounted(async () => {
  const result = await run(traceSpans(props.id))
  rows.value = buildWaterfall((result?.rows ?? []).map(toSpanRow))
  selected.value = rows.value[0]?.span_id ?? null
})

const span = computed(() => rows.value.find((r) => r.span_id === selected.value) ?? null)
const totals = computed(() => {
  let input = 0
  let output = 0
  let cost = 0
  let llm = 0
  for (const r of rows.value) {
    const g = genAi(r.attributes)
    if (g.model) llm++
    input += g.inputTokens ?? 0
    output += g.outputTokens ?? 0
    cost += g.cost ?? 0
  }
  return { input, output, cost, llm, errors: rows.value.filter((r) => r.status.startsWith('error')).length }
})
const root = computed(() => rows.value[0])
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <div class="faint"><RouterLink to="/traces">Traces</RouterLink> /</div>
        <h1>{{ root?.name ?? 'Trace' }}</h1>
        <div class="sub mono">{{ id }}</div>
      </div>
    </div>

    <div v-if="error" class="error-box">{{ error }}</div>
    <div v-else-if="loading" class="card empty">Loading…</div>
    <div v-else-if="rows.length === 0" class="card empty">No spans for this trace in the selected project.</div>
    <template v-else>
      <div class="grid cols-4 stats">
        <div class="card"><div class="faint">Duration</div><div class="big">{{ formatDuration(traceDuration(rows)) }}</div></div>
        <div class="card"><div class="faint">Spans</div><div class="big">{{ rows.length }} <span class="faint small">({{ totals.llm }} LLM)</span></div></div>
        <div class="card"><div class="faint">Tokens in / out</div><div class="big">{{ formatNumber(totals.input) }} / {{ formatNumber(totals.output) }}</div></div>
        <div class="card"><div class="faint">Cost · errors</div><div class="big">{{ totals.cost ? formatCost(totals.cost) : '–' }} · <span :class="{ err: totals.errors }">{{ totals.errors }}</span></div></div>
      </div>

      <div class="split">
        <div class="card">
          <h2>Waterfall</h2>
          <Waterfall :rows="rows" :selected="selected" @select="selected = $event" />
        </div>
        <div v-if="span" class="card detail">
          <h2>{{ span.name }}</h2>
          <table class="kv">
            <tr><th>Span id</th><td class="mono">{{ span.span_id }}</td></tr>
            <tr><th>Service</th><td>{{ span.service || '–' }}</td></tr>
            <tr><th>Kind</th><td>{{ span.kind }}</td></tr>
            <tr><th>Status</th><td><span class="pill" :class="span.status.startsWith('error') ? 'err' : 'ok'">{{ span.status }}</span></td></tr>
            <tr><th>Start</th><td>{{ formatTime(new Date(span.start).toISOString()) }} <span class="faint">(+{{ formatDuration(span.offset) }})</span></td></tr>
            <tr><th>Duration</th><td>{{ formatDuration(span.duration) }}</td></tr>
            <tr v-if="genAi(span.attributes).model"><th>Model</th><td>{{ genAi(span.attributes).model }}</td></tr>
            <tr v-if="genAi(span.attributes).inputTokens !== undefined">
              <th>Tokens</th><td>{{ genAi(span.attributes).inputTokens }} in · {{ genAi(span.attributes).outputTokens ?? 0 }} out</td>
            </tr>
          </table>
          <h2 style="margin-top: 16px">Attributes</h2>
          <JsonViewer :value="span.attributes" />
        </div>
      </div>
    </template>
  </div>
</template>

<style scoped>
.stats {
  margin-bottom: 16px;
}
.big {
  font-size: 20px;
  font-weight: 600;
  margin-top: 4px;
  font-variant-numeric: tabular-nums;
}
.small {
  font-size: 12px;
  font-weight: 400;
}
.err {
  color: var(--err);
}
.split {
  display: grid;
  grid-template-columns: minmax(0, 1.6fr) minmax(320px, 1fr);
  gap: 16px;
  align-items: start;
}
@media (max-width: 1100px) {
  .split {
    grid-template-columns: 1fr;
  }
}
.kv {
  width: 100%;
  border-collapse: collapse;
}
.kv th {
  text-align: left;
  color: var(--text-3);
  font-weight: 500;
  width: 90px;
  padding: 4px 0;
  vertical-align: top;
}
.kv td {
  padding: 4px 0;
  word-break: break-all;
}
</style>
