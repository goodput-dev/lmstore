<script setup lang="ts">
import { computed } from 'vue'

const props = defineProps<{ rows: Record<string, unknown>[]; max?: number }>()

const columns = computed(() => {
  const cols: string[] = []
  const seen = new Set<string>()
  for (const r of props.rows.slice(0, 200)) {
    for (const k of Object.keys(r)) {
      if (!seen.has(k)) {
        seen.add(k)
        cols.push(k)
      }
    }
  }
  return cols
})

const shown = computed(() => props.rows.slice(0, props.max ?? 1000))

function cell(v: unknown): string {
  if (v === null || v === undefined) return ''
  if (typeof v === 'object') return JSON.stringify(v)
  return String(v)
}
function isNum(v: unknown) {
  return typeof v === 'number'
}
</script>

<template>
  <div class="results">
    <table class="data">
      <thead>
        <tr>
          <th v-for="c in columns" :key="c">{{ c }}</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="(r, i) in shown" :key="i">
          <td v-for="c in columns" :key="c" :class="{ num: isNum(r[c]), null: r[c] === null || r[c] === undefined }">
            {{ cell(r[c]) || 'null' }}
          </td>
        </tr>
      </tbody>
    </table>
    <div v-if="rows.length > shown.length" class="faint more">Showing {{ shown.length }} of {{ rows.length }} rows.</div>
  </div>
</template>

<style scoped>
.results {
  overflow: auto;
  max-height: 60vh;
}
td {
  white-space: nowrap;
  max-width: 420px;
  overflow: hidden;
  text-overflow: ellipsis;
  font-family: var(--mono);
  font-size: 12.5px;
}
td.null {
  color: var(--text-3);
  font-style: italic;
}
th {
  position: sticky;
  top: 0;
  background: var(--surface);
  font-family: var(--mono);
}
.more {
  padding: 8px 10px;
}
</style>
