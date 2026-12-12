<script setup lang="ts">
import { computed } from 'vue'
import { formatDuration } from '../lib/format'
import { genAi, traceDuration, type WaterfallRow } from '../lib/tree'

const props = defineProps<{ rows: WaterfallRow[]; selected?: string | null }>()
const emit = defineEmits<{ select: [spanId: string] }>()

const total = computed(() => Math.max(1, traceDuration(props.rows)))

const ticks = computed(() =>
  [0, 0.25, 0.5, 0.75, 1].map((f) => ({ left: f * 100, label: f === 0 ? '0' : formatDuration(total.value * f) })),
)

/** Colour by what the span is: LLM call, tool, agent, or other. */
// Duration label after the bar, or before it when the bar ends near the edge
function durStyle(row: WaterfallRow): Record<string, string> {
  const end = ((row.offset + row.duration) / total.value) * 100
  const start = (row.offset / total.value) * 100
  if (end <= 85) return { left: `calc(${end}% + 6px)` }
  if (start >= 15) return { right: `calc(${100 - start}% + 6px)` }
  // Wide bar: inside its right end, in the page background colour
  return { right: `calc(${100 - end}% + 6px)`, color: 'var(--bg)', fontWeight: '600' }
}

function kindOf(row: WaterfallRow): { label: string; color: string } {
  const op = String(row.attributes['gen_ai.operation.name'] ?? '')
  if (row.status.startsWith('error')) return { label: 'error', color: 'var(--err)' }
  if (op === 'execute_tool' || row.attributes['gen_ai.tool.name']) return { label: 'tool', color: 'var(--c4)' }
  if (op === 'invoke_agent' || op === 'create_agent') return { label: 'agent', color: 'var(--c2)' }
  if (genAi(row.attributes).model) return { label: 'llm', color: 'var(--c3)' }
  return { label: 'span', color: 'var(--c1)' }
}
</script>

<template>
  <div class="waterfall">
    <div class="axis">
      <div class="axis-label">Span</div>
      <div class="axis-track">
        <span v-for="t in ticks" :key="t.left" class="tick" :style="{ left: `${t.left}%` }">{{ t.label }}</span>
      </div>
    </div>
    <div
      v-for="row in rows"
      :key="row.span_id"
      class="wf-row"
      :class="{ selected: row.span_id === selected }"
      @click="emit('select', row.span_id)"
    >
      <div class="name" :style="{ paddingLeft: `${row.depth * 14 + 4}px` }" :title="row.name">
        <span class="dot" :style="{ background: kindOf(row).color }" />
        <span class="text">{{ row.name }}</span>
        <span v-if="genAi(row.attributes).model" class="faint model">{{ genAi(row.attributes).model }}</span>
      </div>
      <div class="track">
        <div
          class="bar"
          :style="{
            left: `${(row.offset / total) * 100}%`,
            width: `${Math.max(0.4, (row.duration / total) * 100)}%`,
            background: kindOf(row).color,
          }"
        />
        <span class="dur" :style="durStyle(row)">
          {{ formatDuration(row.duration) }}
        </span>
      </div>
    </div>
    <div class="legend faint">
      <span><i style="background: var(--c1)" />span</span>
      <span><i style="background: var(--c3)" />LLM call</span>
      <span><i style="background: var(--c4)" />tool</span>
      <span><i style="background: var(--c2)" />agent</span>
      <span><i style="background: var(--err)" />error</span>
    </div>
  </div>
</template>

<style scoped>
.waterfall {
  font-size: 13px;
}
.axis,
.wf-row {
  display: grid;
  grid-template-columns: minmax(220px, 34%) 1fr;
  align-items: center;
}
.axis {
  color: var(--text-3);
  font-size: 11px;
  border-bottom: 1px solid var(--border);
  padding-bottom: 6px;
  margin-bottom: 4px;
}
.axis-track {
  position: relative;
  height: 14px;
}
.tick {
  position: absolute;
  transform: translateX(-50%);
  white-space: nowrap;
}
.tick:first-child {
  transform: none;
}
.tick:last-child {
  transform: translateX(-100%);
}
.wf-row {
  min-height: 28px;
  border-radius: 4px;
  cursor: pointer;
}
.wf-row:hover {
  background: var(--surface-2);
}
.wf-row.selected {
  background: #1b2a3a;
}
.name {
  display: flex;
  align-items: center;
  gap: 6px;
  overflow: hidden;
  white-space: nowrap;
}
.text {
  overflow: hidden;
  text-overflow: ellipsis;
}
.model {
  font-size: 11px;
}
.dot {
  width: 8px;
  height: 8px;
  border-radius: 2px;
  flex-shrink: 0;
}
.track {
  position: relative;
  height: 28px;
  border-left: 1px solid var(--border);
}
.bar {
  position: absolute;
  top: 8px;
  height: 12px;
  border-radius: 3px;
  min-width: 2px;
  opacity: 0.9;
}
.dur {
  position: absolute;
  top: 6px;
  font-size: 11px;
  color: var(--text-2);
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}
.legend {
  display: flex;
  gap: 14px;
  margin-top: 10px;
  font-size: 11px;
}
.legend i {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 2px;
  margin-right: 5px;
}
</style>
