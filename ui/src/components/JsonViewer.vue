<script setup lang="ts">
import { computed } from 'vue'

const props = defineProps<{ value: unknown }>()

/** Pretty JSON; strings that are themselves JSON (prompts, tool args) are expanded. */
const text = computed(() => {
  const expand = (v: unknown): unknown => {
    if (typeof v === 'string') {
      const t = v.trim()
      if ((t.startsWith('{') && t.endsWith('}')) || (t.startsWith('[') && t.endsWith(']'))) {
        try {
          return expand(JSON.parse(t))
        } catch {
          return v
        }
      }
      return v
    }
    if (Array.isArray(v)) return v.map(expand)
    if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, expand(x)]))
    return v
  }
  return JSON.stringify(expand(props.value), null, 2)
})
</script>

<template>
  <pre class="json">{{ text }}</pre>
</template>

<style scoped>
.json {
  margin: 0;
  padding: 12px;
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 6px;
  max-height: 420px;
  overflow: auto;
  white-space: pre-wrap;
  word-break: break-word;
}
</style>
