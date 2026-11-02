<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import { moment } from '../format'
import { confirm, haptic, openLink } from '../telegram'
import type { Lesson, Message } from '../types'

const lessons = ref<Lesson[] | null>(null)
const error = ref<string | null>(null)
// id урока, чей запрос выполняется
const pending = ref<number | null>(null)
// Последний ответ по каждому уроку
const notes = ref<Record<number, { text: string; ok: boolean }>>({})

async function load(): Promise<void> {
  error.value = null
  try {
    lessons.value = (await api.my()).lessons
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Так же, как в боте: у группового урока после времени идёт название
function line(l: Lesson): string {
  return l.group_id !== null ? `${moment(l.start)} ${l.title}` : moment(l.start)
}

// Один запрос за раз; ответ сервера (или ошибка) показывается под уроком.
async function run(id: number, call: () => Promise<Message>): Promise<void> {
  if (pending.value !== null) return
  pending.value = id
  try {
    const { message } = await call()
    notes.value[id] = { text: message, ok: true }
    haptic('success')
  } catch (err) {
    notes.value[id] = { text: errorText(err), ok: false }
    haptic('error')
  } finally {
    pending.value = null
  }
}

async function cantCome(l: Lesson): Promise<void> {
  if (pending.value !== null) return
  if (!(await confirm(`Сообщить репетитору, что вы не сможете прийти: ${moment(l.start)}?`))) return
  await run(l.id, () => api.cantCome(l.id))
}

function sendMaterials(l: Lesson): Promise<void> {
  return run(l.id, () => api.sendMaterials(l.id))
}

function join(l: Lesson): void {
  if (l.stream_url) openLink(l.stream_url)
}
</script>

<template>
  <main class="my">
    <h1>Мои уроки</h1>
    <p v-if="lessons === null && error === null" class="hint">Загрузка…</p>
    <template v-if="error !== null">
      <p class="error">{{ error }}</p>
      <button @click="load">Повторить</button>
    </template>
    <p v-if="lessons !== null && lessons.length === 0" class="hint">Ближайших уроков нет</p>
    <ul v-if="lessons !== null && lessons.length > 0" class="lessons">
      <li v-for="l in lessons" :key="l.id">
        <p class="when">{{ line(l) }}</p>
        <div class="actions">
          <button v-if="l.locked === null" :disabled="pending !== null" @click="cantCome(l)">
            Не смогу прийти
          </button>
          <button v-if="l.materials > 0" :disabled="pending !== null" @click="sendMaterials(l)">
            📎 Материалы
          </button>
          <button v-if="l.stream_url" @click="join(l)">🎥 Подключиться</button>
        </div>
        <p v-if="l.locked" class="hint">{{ l.locked }}</p>
        <p v-if="notes[l.id]" :class="notes[l.id].ok ? 'hint' : 'error'">{{ notes[l.id].text }}</p>
      </li>
    </ul>
  </main>
</template>

<style scoped>
main {
  padding: 16px;
}
ul {
  list-style: none;
  padding: 0;
  margin: 0;
}
li {
  padding: 10px 0;
  border-bottom: 1px solid var(--tg-theme-section-separator-color, #e0e0e0);
}
p {
  margin: 6px 0;
}
.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
button {
  padding: 10px 14px;
  font: inherit;
}
button:disabled {
  opacity: 0.5;
}
.error {
  color: var(--tg-theme-destructive-text-color, #d14e4e);
}
</style>
