<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import FilesBlock from '../components/FilesBlock.vue'
import BackLink from '../components/BackLink.vue'
import { dayOf, mondayOf, moment, time } from '../format'
import { confirm, inTelegram, openLink } from '../telegram'
import type { LessonCard, Message } from '../types'

const route = useRoute()
const id = computed(() => Number(route.params.id))
// Вне Telegram файлы загружаются прямо здесь, в Telegram — шлются боту в чат.
const telegram = inTelegram()

const card = ref<LessonCard | null>(null)
const error = ref<string | null>(null)
// Последний ответ блока ДЗ и признак выполняющегося запроса
const note = ref<{ text: string; ok: boolean } | null>(null)
const pending = ref(false)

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
    note.value = null
    load()
  },
  { immediate: true },
)

const lesson = computed(() => card.value?.lesson ?? null)

// Ссылка «К неделе»: неделя урока, а пока урок не загружен — текущая неделя.
const weekTo = computed(() =>
  lesson.value
    ? { name: 'week', params: { monday: mondayOf(dayOf(lesson.value.start)) } }
    : { name: 'week' },
)

// Один запрос за раз; ответ сервера (или ошибка) показывается под блоком ДЗ.
// Ответ про прежний урок не показываем: seq меняется при переходе (load).
async function run(call: () => Promise<Message | void>, after?: () => void): Promise<void> {
  if (pending.value) return
  pending.value = true
  const my = seq
  try {
    const reply = await call()
    if (my === seq) {
      if (reply) note.value = { text: reply.message, ok: true }
      after?.()
    }
  } catch (err) {
    if (my === seq) note.value = { text: errorText(err), ok: false }
  } finally {
    pending.value = false
  }
}

function startHomework(): Promise<void> {
  return run(() => api.startHomework(id.value), () => {
    note.value = { text: 'Пришлите задание боту в чат, затем нажмите «Готово» в чате', ok: true }
  })
}

function showHomework(): Promise<void> {
  return run(() => api.sendHomework(id.value))
}

async function clearHomework(): Promise<void> {
  if (await confirm('Удалить задание к этому уроку?')) await run(() => api.clearHomework(id.value), load)
}

function showWorks(): Promise<void> {
  return run(() => api.sendWorks(id.value))
}
</script>

<template>
  <main class="lesson container py-3">
    <nav class="mb-3"><BackLink :to="weekTo" label="К неделе" /></nav>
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
      <p v-if="lesson.homework > 0 && lesson.status !== 'cancelled'" class="mb-2">📝 Задание: {{ lesson.homework }}</p>
      <!-- Работы сохраняются и у отменённого урока -->
      <p v-if="lesson.works > 0" class="mb-2">📥 Работы: {{ lesson.works }}</p>
      <p v-if="lesson.tests > 0" class="mb-2">🧪 Тесты: {{ lesson.tests }}</p>
      <p v-if="lesson.locked" class="mb-2 text-body-secondary">{{ lesson.locked }}</p>
      <section class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink v-if="lesson.locked === null" :to="{ name: 'move', params: { id: lesson.id } }" class="btn btn-primary">Перенести</RouterLink>
      </section>
      <FilesBlock
        v-if="!telegram"
        :lesson-id="lesson.id"
        source="materials"
        :mode="lesson.locked === null ? 'edit' : 'view'"
        title="Материалы"
        @changed="load"
      />
      <!-- ДЗ доступно любому неотменённому уроку, включая прошедшие -->
      <template v-if="lesson.status !== 'cancelled'">
        <template v-if="telegram">
          <section class="d-flex flex-wrap gap-2 mt-3">
            <button class="btn btn-outline-secondary" :disabled="pending" @click="startHomework">Добавить ДЗ</button>
            <button v-if="lesson.homework > 0" class="btn btn-outline-secondary" :disabled="pending" @click="showHomework">Показать ДЗ</button>
            <button v-if="lesson.homework > 0" class="btn btn-outline-danger" :disabled="pending" @click="clearHomework">Очистить</button>
            <button v-if="lesson.works > 0" class="btn btn-outline-secondary" :disabled="pending" @click="showWorks">📥 Работы: {{ lesson.works }}</button>
          </section>
        </template>
        <FilesBlock
          v-if="!telegram"
          :lesson-id="lesson.id"
          source="homework"
          mode="edit"
          title="Задание"
          @changed="load"
        />
        <section class="d-flex flex-wrap gap-2 mt-3">
          <RouterLink :to="{ name: 'lesson-tests', params: { id: lesson.id } }" class="btn btn-outline-secondary">
            🧪 Тесты<template v-if="lesson.tests > 0">: {{ lesson.tests }}</template>
          </RouterLink>
          <RouterLink :to="{ name: 'tests', query: { lesson: lesson.id } }" class="btn btn-outline-secondary">Назначить тест</RouterLink>
        </section>
      </template>
      <!-- Работы сохраняются и у отменённого урока -->
      <FilesBlock
        v-if="!telegram"
        :lesson-id="lesson.id"
        source="works"
        mode="view"
        title="Работы"
        @changed="load"
      />
      <p v-if="note" class="mt-2 mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink v-if="lesson.group_id !== null" :to="{ name: 'group', params: { id: lesson.group_id } }" class="btn btn-outline-secondary">
          👥 Состав
        </RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load()">Повторить</button>
    </template>
  </main>
</template>
