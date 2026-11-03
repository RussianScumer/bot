<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { dayOf, mondayOf, moment, time } from '../format'
import { openLink } from '../telegram'
import type { LessonCard } from '../types'

const route = useRoute()
const id = computed(() => Number(route.params.id))

const card = ref<LessonCard | null>(null)
const error = ref<string | null>(null)

// Номер запроса: ответ про прежний урок не перекрывает новый.
let seq = 0

async function load(): Promise<void> {
  const my = ++seq
  error.value = null
  try {
    const c = await api.lesson(id.value)
    if (my === seq) card.value = c
  } catch (err) {
    if (my === seq) error.value = errorText(err)
  }
}

watch(
  id,
  () => {
    card.value = null
    load()
  },
  { immediate: true },
)

const lesson = computed(() => card.value?.lesson ?? null)
</script>

<template>
  <main class="lesson container py-3">
    <template v-if="lesson && card">
      <h1 class="h4 mb-3">{{ lesson.title }}</h1>
      <p class="mb-2">{{ moment(lesson.start) }}–{{ time(lesson.end) }}</p>
      <p class="mb-2">{{ lesson.series_id !== null ? 'Повторяется каждую неделю' : 'Разовый урок' }}</p>
      <p v-if="lesson.group_id !== null" class="mb-2">
        {{ card.members.length ? `Участники: ${card.members.join(', ')}` : 'Участников пока нет' }}
      </p>
      <p v-if="lesson.stream_url" class="mb-2 text-break">
        🔗 <a :href="lesson.stream_url" @click.prevent="openLink(lesson.stream_url)">{{ lesson.stream_url }}</a>
      </p>
      <p v-if="lesson.materials > 0" class="mb-2">📎 Материалов: {{ lesson.materials }}</p>
      <p v-if="lesson.locked" class="mb-2 text-body-secondary">{{ lesson.locked }}</p>
      <section class="d-flex flex-wrap gap-2 mt-3">
        <!-- Остальные действия (отмена, материалы, ссылка) добавит задача 19. -->
        <RouterLink v-if="lesson.locked === null" :to="{ name: 'move', params: { id: lesson.id } }" class="btn btn-primary">Перенести</RouterLink>
      </section>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink v-if="lesson.group_id !== null" :to="{ name: 'group', params: { id: lesson.group_id } }" class="btn btn-outline-secondary">
          👥 Состав
        </RouterLink>
        <RouterLink :to="{ name: 'week', params: { monday: mondayOf(dayOf(lesson.start)) } }" class="btn btn-outline-secondary">« К неделе</RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load()">Повторить</button>
    </template>
  </main>
</template>
