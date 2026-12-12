<script setup lang="ts">
import { WINDOWS, type Window } from '../lib/lmql'

defineProps<{ modelValue: Window }>()
defineEmits<{ 'update:modelValue': [value: Window] }>()
</script>

<template>
  <div class="tabs" role="group" aria-label="Time window">
    <button
      v-for="w in WINDOWS"
      :key="w"
      type="button"
      :class="{ active: w === modelValue }"
      @click="$emit('update:modelValue', w)"
    >
      {{ w }}
    </button>
  </div>
</template>
