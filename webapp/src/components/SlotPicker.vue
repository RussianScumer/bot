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
  <!-- Выбор слота — остров целиком (§4.11): ряды чипов разделены mt-2,
       сами чипы и семантика выбора не меняются. -->
  <div v-if="slots.days.length" class="slots island">
    <div class="d-flex flex-wrap gap-2">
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
    <div v-if="starts.length" class="d-flex flex-wrap gap-2 mt-2">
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
