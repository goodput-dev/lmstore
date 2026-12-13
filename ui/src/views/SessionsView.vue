<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client'
import { canQuery, scopeLabel, session } from '../api/session'
import WindowPicker from '../components/WindowPicker.vue'
import { formatCost, formatDuration, formatNumber, formatTime, relativeTime, shortId } from '../lib/format'
import { eventSessions, sessionTraces, traceUsage, type Window } from '../lib/lmql'
import { mergeSessions, type SessionItem } from '../lib/merge'

const router = useRouter()
const window = ref<Window>('7d')
const loading = ref(false)
const errors = ref<string[]>([])
const sessions = ref<SessionItem[]>([])

async function load() {
  if (!canQuery()) return
  loading.value = true
  errors.value = []
  const [events, traces, usage] = await Promise.allSettled([
    api.query(eventSessions(window.value), session.project),
    api.query(sessionTraces(window.value), session.project),
    api.query(traceUsage(window.value), session.project),
  ])
  const rows = (r: PromiseSettledResult<{ rows: Record<string, unknown>[] }>) => {
    if (r.status === 'fulfilled') return r.value.rows
    errors.value.push(String(r.reason?.message ?? r.reason))
    return []
  }
  sessions.value = mergeSessions(rows(events), rows(traces), rows(usage))
  loading.value = false
}

const totals = computed(() => ({
  cost: sessions.value.reduce((s, x) => s + (x.cost ?? 0), 0),
  tokens: sessions.value.reduce((s, x) => s + x.tokensIn + x.tokensOut, 0),
}))

onMounted(load)
watch(window, load)
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <h1>Sessions</h1>
        <div class="sub">
          Coding-agent and chat sessions in {{ scopeLabel() }} · {{ sessions.length }} sessions ·
          {{ formatNumber(totals.tokens) }} tokens<template v-if="totals.cost"> · {{ formatCost(totals.cost) }}</template>
        </div>
      </div>
      <div class="row">
        <WindowPicker v-model="window" />
        <button :disabled="loading" @click="load">Refresh</button>
      </div>
    </div>

    <div v-for="e in errors" :key="e" class="error-box" style="margin-bottom: 12px">{{ e }}</div>
    <div class="card" style="padding: 0">
      <table class="data">
        <thead>
          <tr>
            <th>Session</th>
            <th>Agent / service</th>
            <th>Last activity</th>
            <th class="num">Duration</th>
            <th class="num">Model calls</th>
            <th class="num">Tokens in</th>
            <th class="num">Tokens out</th>
            <th class="num">Cache read</th>
            <th class="num">Tool decisions</th>
            <th class="num">Cost</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="s in sessions"
            :key="s.id"
            class="clickable"
            @click="router.push({ path: `/sessions/${encodeURIComponent(s.id)}`, query: { source: s.source } })"
          >
            <td class="mono">{{ shortId(s.id, 18) }}</td>
            <td><span class="pill">{{ s.harness || 'unknown' }}</span></td>
            <td :title="formatTime(s.last)" class="muted">{{ relativeTime(s.last) }}</td>
            <td class="num">{{ formatDuration(Date.parse(s.last) - Date.parse(s.started)) }}</td>
            <td class="num" :title="`${s.records} records`">{{ s.calls }}</td>
            <td class="num">{{ formatNumber(s.tokensIn) }}</td>
            <td class="num">{{ formatNumber(s.tokensOut) }}</td>
            <td class="num">{{ s.cacheRead ? formatNumber(s.cacheRead) : '–' }}</td>
            <td class="num">
              {{ s.decisions || '–' }}<span v-if="s.rejects" class="pill err" style="margin-left: 6px">{{ s.rejects }} rejected</span>
            </td>
            <td class="num">{{ s.cost === null ? '–' : formatCost(s.cost) }}</td>
          </tr>
        </tbody>
      </table>
      <div v-if="!loading && sessions.length === 0" class="empty">
        No sessions in the last {{ window }}. Sessions come from coding agents (connect one with
        <code>lmstore connect &lt;agent&gt;</code>) and from traces with a session id
        (<code>gen_ai.conversation.id</code>, OpenInference <code>session.id</code>, ...).
      </div>
      <div v-if="loading" class="empty">Loading…</div>
    </div>
  </div>
</template>
