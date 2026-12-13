<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client'
import { canQuery, scopeLabel, session } from '../api/session'
import WindowPicker from '../components/WindowPicker.vue'
import { formatDuration, formatTime, num, relativeTime, shortId } from '../lib/format'
import { rootSpans, sortBy, traceSummaries, type Window } from '../lib/lmql'

interface TraceItem {
  id: string
  name: string
  service: string
  spans: number
  errors: number
  started: string
  duration: number
}

const router = useRouter()
const window = ref<Window>('24h')
const filter = ref('')
const loading = ref(false)
const error = ref('')
const traces = ref<TraceItem[]>([])

async function load() {
  if (!canQuery()) return
  loading.value = true
  error.value = ''
  try {
    const [summary, roots] = await Promise.all([
      api.query(traceSummaries(window.value), session.project),
      api.query(rootSpans(window.value), session.project),
    ])
    const byTrace = new Map<string, Record<string, unknown>>()
    for (const r of roots.rows) byTrace.set(String(r['span.trace_id']), r)
    traces.value = sortBy(summary.rows, (r) => Date.parse(String(r.started ?? ''))).map((r) => {
      const id = String(r['span.trace_id'])
      const root = byTrace.get(id)
      const started = String(r.started ?? '')
      const ended = String(r.ended ?? '')
      return {
        id,
        name: root ? String(root['span.name']) : '(no root span)',
        service: root ? String(root['span.resource.service_name'] ?? '') : '',
        spans: num(r.span_count),
        errors: num(r.errors),
        started,
        duration: Math.max(0, Date.parse(ended) - Date.parse(started)),
      }
    })
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
    traces.value = []
  } finally {
    loading.value = false
  }
}

const shown = computed(() => {
  const f = filter.value.trim().toLowerCase()
  if (!f) return traces.value
  return traces.value.filter((t) => t.name.toLowerCase().includes(f) || t.service.toLowerCase().includes(f) || t.id.startsWith(f))
})
const maxDuration = computed(() => Math.max(1, ...shown.value.map((t) => t.duration)))

onMounted(load)
watch(window, load)
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <h1>Traces</h1>
        <div class="sub">{{ traces.length }} traces in {{ scopeLabel() }} · last {{ window }}</div>
      </div>
      <div class="row">
        <input v-model="filter" placeholder="Filter by name, service or id" style="width: 260px" />
        <WindowPicker v-model="window" />
        <button :disabled="loading" @click="load">Refresh</button>
      </div>
    </div>

    <div v-if="!canQuery()" class="card empty">Pick or create a project to see its traces.</div>
    <div v-else-if="error" class="error-box">{{ error }}</div>
    <div v-else class="card" style="padding: 0">
      <table class="data">
        <thead>
          <tr>
            <th>Trace</th>
            <th>Service</th>
            <th>Started</th>
            <th class="num">Spans</th>
            <th style="width: 28%">Duration</th>
            <th>Status</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="t in shown" :key="t.id" class="clickable" @click="router.push(`/traces/${t.id}`)">
            <td>
              <div>{{ t.name }}</div>
              <div class="mono faint">{{ shortId(t.id, 16) }}</div>
            </td>
            <td class="muted">{{ t.service || '–' }}</td>
            <td :title="formatTime(t.started)" class="muted">{{ relativeTime(t.started) }}</td>
            <td class="num">{{ t.spans }}</td>
            <td>
              <div class="dur">
                <div class="dur-bar" :style="{ width: `${Math.max(1, (t.duration / maxDuration) * 100)}%` }" />
                <span>{{ formatDuration(t.duration) }}</span>
              </div>
            </td>
            <td>
              <span v-if="t.errors" class="pill err">{{ t.errors }} error{{ t.errors > 1 ? 's' : '' }}</span>
              <span v-else class="pill ok">ok</span>
            </td>
          </tr>
        </tbody>
      </table>
      <div v-if="!loading && shown.length === 0" class="empty">
        No traces in the last {{ window }}. Send OTLP to this server with an ingest key from
        <RouterLink to="/projects">Projects &amp; keys</RouterLink>.
      </div>
      <div v-if="loading" class="empty">Loading…</div>
    </div>
  </div>
</template>

<style scoped>
.dur {
  display: flex;
  align-items: center;
  gap: 8px;
}
.dur-bar {
  height: 6px;
  border-radius: 3px;
  background: var(--accent);
  opacity: 0.8;
  max-width: 70%;
}
.dur span {
  font-variant-numeric: tabular-nums;
  color: var(--text-2);
  white-space: nowrap;
}
</style>
