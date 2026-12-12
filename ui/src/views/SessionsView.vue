<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api } from '../api/client'
import { session } from '../api/session'
import WindowPicker from '../components/WindowPicker.vue'
import { formatCost, formatDuration, formatNumber, formatTime, num, relativeTime, shortId } from '../lib/format'
import { eventSessions, spanSessions, type Window } from '../lib/lmql'

interface SessionItem {
  id: string
  harness: string
  source: 'events' | 'spans'
  records: number
  started: string
  last: string
  cost: number | null
  tokensIn: number
  tokensOut: number
  cacheRead: number
  decisions: number
  rejects: number
}

const router = useRouter()
const window = ref<Window>('7d')
const loading = ref(false)
const errors = ref<string[]>([])
const sessions = ref<SessionItem[]>([])

async function load() {
  if (!session.project) return
  loading.value = true
  errors.value = []
  const [events, spans] = await Promise.allSettled([
    api.query(eventSessions(window.value), session.project),
    api.query(spanSessions(window.value), session.project),
  ])
  const out: SessionItem[] = []
  if (events.status === 'fulfilled') {
    for (const r of events.value.rows) {
      out.push({
        id: String(r.group_0),
        harness: String(r.group_1 ?? ''),
        source: 'events',
        records: num(r.events),
        started: String(r.started),
        last: String(r.last),
        cost: r.cost === null || r.cost === undefined ? null : num(r.cost),
        tokensIn: num(r.tokens_in),
        tokensOut: num(r.tokens_out),
        cacheRead: num(r.cache_read),
        decisions: num(r.decisions),
        rejects: num(r.rejects),
      })
    }
  } else errors.value.push(String(events.reason?.message ?? events.reason))
  if (spans.status === 'fulfilled') {
    const seen = new Set(out.map((s) => s.id))
    for (const r of spans.value.rows) {
      const id = String(r['span.attributes.gen_ai.conversation.id'])
      if (seen.has(id)) continue
      out.push({
        id,
        harness: String(r['span.resource.service_name'] ?? ''),
        source: 'spans',
        records: num(r.span_count),
        started: String(r.started),
        last: String(r.last),
        cost: null,
        tokensIn: num(r.tokens_in),
        tokensOut: num(r.tokens_out),
        cacheRead: 0,
        decisions: 0,
        rejects: 0,
      })
    }
  } else errors.value.push(String(spans.reason?.message ?? spans.reason))
  out.sort((a, b) => Date.parse(b.last) - Date.parse(a.last))
  sessions.value = out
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
          Coding-agent and chat sessions in {{ session.project }} · {{ sessions.length }} sessions ·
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
            <th class="num">Records</th>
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
            <td class="num">{{ s.records }}</td>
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
        No sessions in the last {{ window }}. Sessions come from coding agents' OTLP events (Claude Code, Codex,
        Gemini CLI, Copilot…) and from spans with <code>gen_ai.conversation.id</code>.
      </div>
      <div v-if="loading" class="empty">Loading…</div>
    </div>
  </div>
</template>
