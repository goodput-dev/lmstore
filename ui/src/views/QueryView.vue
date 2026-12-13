<script setup lang="ts">
import { computed, ref } from 'vue'
import { api } from '../api/client'
import { authDisabled, session } from '../api/session'
import ResultsTable from '../components/ResultsTable.vue'
import { EXAMPLES } from '../lib/lmql'
import { useQuery } from '../lib/useQuery'

const HISTORY_KEY = 'lmstore.queryHistory'

const text = ref(EXAMPLES[0].query)
const { loading, error, result, run } = useQuery()
const plan = ref('')
const tab = ref<'results' | 'plan'>('results')
const history = ref<string[]>(loadHistory())

function loadHistory(): string[] {
  try {
    return JSON.parse(globalThis.localStorage?.getItem(HISTORY_KEY) ?? '[]')
  } catch {
    return []
  }
}

function remember(q: string) {
  history.value = [q, ...history.value.filter((h) => h !== q)].slice(0, 15)
  try {
    globalThis.localStorage?.setItem(HISTORY_KEY, JSON.stringify(history.value))
  } catch {
    // ignore
  }
}

async function execute() {
  const q = text.value.trim()
  if (!q) return
  tab.value = 'results'
  const r = await run(q)
  if (r) remember(q)
}

async function explain() {
  tab.value = 'plan'
  plan.value = ''
  try {
    plan.value = (await api.explain(text.value)).plan
  } catch (e) {
    plan.value = e instanceof Error ? e.message : String(e)
  }
}

function onKey(e: KeyboardEvent) {
  if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
    e.preventDefault()
    execute()
  }
}

const lines = computed(() => text.value.split('\n').length)

function exportCsv() {
  const rows = result.value?.rows ?? []
  if (!rows.length) return
  const cols = Array.from(new Set(rows.flatMap((r) => Object.keys(r))))
  const esc = (v: unknown) => {
    const s = v === null || v === undefined ? '' : typeof v === 'object' ? JSON.stringify(v) : String(v)
    return /[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s
  }
  const csv = [cols.join(','), ...rows.map((r) => cols.map((c) => esc(r[c])).join(','))].join('\n')
  const a = document.createElement('a')
  a.href = URL.createObjectURL(new Blob([csv], { type: 'text/csv' }))
  a.download = 'lmql-results.csv'
  a.click()
}
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <h1>LMQL console</h1>
        <div v-if="session.project" class="sub">Queries run in <b>{{ session.project }}</b>. Sources without a project read it.</div>
        <div v-else-if="authDisabled()" class="sub">Authentication is off: queries read all stored data.</div>
        <div v-else class="sub">No project selected.</div>
      </div>
      <a href="https://lmstore.goodput.dev/language/overview/" target="_blank" rel="noopener">Language reference</a>
    </div>

    <div class="layout">
      <div>
        <div class="card editor-card">
          <div class="editor">
            <div class="gutter mono" aria-hidden="true">
              <div v-for="n in lines" :key="n">{{ n }}</div>
            </div>
            <textarea
              v-model="text"
              class="mono"
              spellcheck="false"
              aria-label="LMQL query"
              :rows="Math.max(6, lines + 1)"
              @keydown="onKey"
            />
          </div>
          <div class="row actions">
            <button class="primary" :disabled="loading" @click="execute">{{ loading ? 'Running…' : 'Run' }}</button>
            <button :disabled="loading" @click="explain">Explain</button>
            <span class="faint">Ctrl/⌘ + Enter</span>
            <span class="spacer" />
            <span v-if="result" class="faint">
              {{ result.stats.rows_returned }} rows · {{ result.stats.execution_time_ms }} ms · {{ result.stats.segments_scanned }} segments
            </span>
            <button v-if="result?.rows.length" @click="exportCsv">CSV</button>
          </div>
        </div>

        <div class="card out">
          <div class="tabs" style="margin-bottom: 10px">
            <button :class="{ active: tab === 'results' }" @click="tab = 'results'">Results</button>
            <button :class="{ active: tab === 'plan' }" @click="tab = 'plan'">Plan</button>
          </div>
          <template v-if="tab === 'results'">
            <div v-if="error" class="error-box">{{ error }}</div>
            <ResultsTable v-else-if="result && result.rows.length" :rows="result.rows" />
            <div v-else-if="result" class="empty">No rows.</div>
            <div v-else class="empty">Run a query to see results.</div>
          </template>
          <pre v-else class="plan mono">{{ plan || 'Explaining…' }}</pre>
        </div>
      </div>

      <aside>
        <div class="card">
          <h2>Examples</h2>
          <button v-for="ex in EXAMPLES" :key="ex.title" class="link example" @click="text = ex.query">{{ ex.title }}</button>
        </div>
        <div v-if="history.length" class="card" style="margin-top: 16px">
          <h2>History</h2>
          <button v-for="h in history" :key="h" class="link example mono" :title="h" @click="text = h">{{ h.split('\n').join(' ') }}</button>
        </div>
      </aside>
    </div>
  </div>
</template>

<style scoped>
.layout {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 280px;
  gap: 16px;
  align-items: start;
}
@media (max-width: 1000px) {
  .layout {
    grid-template-columns: 1fr;
  }
}
.editor-card {
  padding: 0;
  overflow: hidden;
}
.editor {
  display: flex;
  background: var(--bg);
}
.gutter {
  padding: 10px 8px;
  color: var(--text-3);
  text-align: right;
  user-select: none;
  border-right: 1px solid var(--border);
  line-height: 1.5;
  min-width: 36px;
}
.editor textarea {
  flex: 1;
  border: none;
  border-radius: 0;
  resize: vertical;
  padding: 10px 12px;
  line-height: 1.5;
  background: transparent;
  min-height: 140px;
}
.actions {
  padding: 10px 12px;
  border-top: 1px solid var(--border);
}
.out {
  margin-top: 16px;
}
.plan {
  margin: 0;
  white-space: pre-wrap;
  color: var(--text-2);
}
.example {
  display: block;
  text-align: left;
  margin: 6px 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 100%;
}
</style>
