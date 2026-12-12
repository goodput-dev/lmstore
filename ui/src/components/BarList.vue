<script setup lang="ts">
// Horizontal bars for one measure across categories (magnitude, one hue),
// labelled directly, with a hover tooltip per bar.
import { computed } from 'vue'

const props = defineProps<{
  items: { label: string; value: number; detail?: string }[]
  format: (v: number) => string
  empty?: string
}>()

const max = computed(() => Math.max(0, ...props.items.map((i) => i.value)) || 1)
</script>

<template>
  <div class="bars" role="list">
    <div
      v-for="item in items"
      :key="item.label"
      class="bar-row"
      role="listitem"
      :title="`${item.label}: ${format(item.value)}${item.detail ? ` · ${item.detail}` : ''}`"
    >
      <div class="label">{{ item.label }}</div>
      <div class="track">
        <div class="fill" :style="{ width: `${Math.max(0.5, (item.value / max) * 100)}%` }" />
      </div>
      <div class="value">{{ format(item.value) }}</div>
    </div>
    <div v-if="items.length === 0" class="empty">{{ empty ?? 'No data' }}</div>
  </div>
</template>

<style scoped>
.bars {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.bar-row {
  display: grid;
  grid-template-columns: minmax(120px, 34%) 1fr 84px;
  gap: 10px;
  align-items: center;
  padding: 5px 4px;
  border-radius: 4px;
}
.bar-row:hover {
  background: var(--surface-2);
}
.label {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--text);
}
.track {
  height: 12px;
}
.fill {
  height: 100%;
  background: var(--accent);
  border-radius: 0 4px 4px 0;
}
.value {
  text-align: right;
  font-variant-numeric: tabular-nums;
  color: var(--text-2);
}
</style>
