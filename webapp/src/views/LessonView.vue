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
  <main class="lesson">
    <template v-if="lesson && card">
      <h1>{{ lesson.title }}</h1>
      <p>{{ moment(lesson.start) }}–{{ time(lesson.end) }}</p>
      <p>{{ lesson.series_id !== null ? 'Повторяется каждую неделю' : 'Разовый урок' }}</p>
      <p v-if="lesson.group_id !== null">
        {{ card.members.length ? `Участники: ${card.members.join(', ')}` : 'Участников пока нет' }}
      </p>
      <p v-if="lesson.stream_url" class="link">
        🔗 <a :href="lesson.stream_url" @click.prevent="openLink(lesson.stream_url)">{{ lesson.stream_url }}</a>
      </p>
      <p v-if="lesson.materials > 0">📎 Материалов: {{ lesson.materials }}</p>
      <p v-if="lesson.locked" class="locked">{{ lesson.locked }}</p>
      <section class="actions">
        <!-- Остальные действия (отмена, материалы, ссылка) добавит задача 19. -->
        <RouterLink v-if="lesson.locked === null" :to="{ name: 'move', params: { id: lesson.id } }">Перенести</RouterLink>
      </section>
      <nav>
        <RouterLink v-if="lesson.group_id !== null" :to="{ name: 'group', params: { id: lesson.group_id } }">
          👥 Состав
        </RouterLink>
        <RouterLink :to="{ name: 'week', params: { monday: mondayOf(dayOf(lesson.start)) } }">« К неделе</RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="hint">Загрузка…</p>
    <template v-if="error">
      <p class="error">{{ error }}</p>
      <button type="button" @click="load()">Повторить</button>
    </template>
  </main>
</template>

<style scoped>
.lesson {
  padding: 16px;
}
p {
  margin: 6px 0;
}
.link {
  overflow-wrap: anywhere;
}
.locked {
  color: var(--tg-theme-hint-color, #999);
}
.error {
  color: var(--tg-theme-destructive-text-color, #d14e4e);
}
nav,
.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 12px;
}
</style>
