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
    <div class="d-flex flex-wrap gap-2 my-2">
      <button
        v-for="d in slots.days"
        :key="d.day"
        type="button"
        class="btn btn-outline-primary"
        :class="{ active: d.day === day }"
        :aria-pressed="d.day === day"
        @click="pickDay(d.day)"
      >
        {{ dayButton(d.day) }}
      </button>
    </div>
    <div v-if="starts.length" class="d-flex flex-wrap gap-2 my-2">
      <button
        v-for="s in starts"
        :key="s"
        type="button"
        class="btn btn-outline-primary"
        :class="{ active: s === modelValue }"
        :aria-pressed="s === modelValue"
        @click="pickTime(s)"
      >
        {{ time(s) }}
      </button>
    </div>
  </div>
</template>

<style scoped>
/* Пикер стоит внутри fieldset, который отключается на время запроса; выбранная кнопка
   должна остаться залитой (у Bootstrap fieldset:disabled .btn идёт после .btn.active). */
fieldset:disabled .btn.active {
  --bs-btn-disabled-color: var(--bs-btn-active-color);
  --bs-btn-disabled-bg: var(--bs-btn-active-bg);
}
</style>
