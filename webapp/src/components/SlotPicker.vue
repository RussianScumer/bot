<script setup lang="ts">
import { computed, ref } from 'vue'
import { dayButton, dayOf, time } from '../format'
import type { DateStr, DateTimeStr, Slots } from '../types'

const props = defineProps<{ slots: Slots; modelValue: DateTimeStr | null }>()
const emit = defineEmits<{ 'update:modelValue': [value: DateTimeStr | null] }>()

// Выбранный день берётся из выбранного времени, а пока времени нет — из локального выбора.
const picked = ref<DateStr | null>(null)
const day = computed(() => (props.modelValue ? dayOf(props.modelValue) : picked.value))
const starts = computed(() => props.slots.days.find((d) => d.day === day.value)?.starts ?? [])

function pickDay(d: DateStr): void {
  picked.value = d
  if (props.modelValue && dayOf(props.modelValue) !== d) emit('update:modelValue', null)
}

function pickTime(s: DateTimeStr): void {
  emit('update:modelValue', s)
}
</script>

<template>
  <div v-if="slots.days.length" class="slots">
    <div class="row">
      <button
        v-for="d in slots.days"
        :key="d.day"
        type="button"
        :class="{ selected: d.day === day }"
        :aria-pressed="d.day === day"
        @click="pickDay(d.day)"
      >
        {{ dayButton(d.day) }}
      </button>
    </div>
    <div v-if="starts.length" class="row">
      <button
        v-for="s in starts"
        :key="s"
        type="button"
        :class="{ selected: s === modelValue }"
        :aria-pressed="s === modelValue"
        @click="pickTime(s)"
      >
        {{ time(s) }}
      </button>
    </div>
  </div>
</template>

<style scoped>
.row {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin: 8px 0;
}
button {
  padding: 10px 14px;
  font: inherit;
  background: var(--tg-theme-secondary-bg-color, #f0f0f0);
  color: var(--tg-theme-text-color, inherit);
}
button.selected {
  background: var(--tg-theme-button-color, #2481cc);
  color: var(--tg-theme-button-text-color, #ffffff);
}
button:disabled {
  opacity: 0.5;
}
</style>
