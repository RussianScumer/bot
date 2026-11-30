<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import FilesBlock from '../components/FilesBlock.vue'
import { count, date, moment } from '../format'
import { confirm, haptic, inTelegram, openLink } from '../telegram'
import type { Lesson, Message, Payment } from '../types'

// Вне Telegram файлы загружаются прямо здесь, в Telegram — шлются боту в чат.
const telegram = inTelegram()

const lessons = ref<Lesson[] | null>(null)
// Последний неоплаченный счёт для баннера; null — долгов нет
const payment = ref<Payment | null>(null)
const error = ref<string | null>(null)
// id урока, чей запрос выполняется
const pending = ref<number | null>(null)
// Последний ответ по каждому уроку
const notes = ref<Record<number, { text: string; ok: boolean }>>({})
// Идёт ли сдача ДЗ по каждому уроку (файлы шлются боту в чат)
const submitting = ref<Record<number, boolean>>({})

async function load(): Promise<void> {
  error.value = null
  try {
    const [my, payments] = await Promise.all([api.my(), api.myPayments()])
    lessons.value = my.lessons
    payment.value = payments.payment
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

function sendHomework(l: Lesson): Promise<void> {
  return run(l.id, () => api.sendHomework(l.id))
}

function sendWorks(l: Lesson): Promise<void> {
  return run(l.id, () => api.sendWorks(l.id))
}

// Сдача ДЗ: сервер открывает черновик, файлы ученик шлёт боту в чат.
async function submitHomework(l: Lesson): Promise<void> {
  if (pending.value !== null) return
  pending.value = l.id
  try {
    await api.submitHomework(l.id)
    notes.value[l.id] = { text: 'Пришлите файлы боту в чат, затем нажмите «Готово»', ok: true }
    submitting.value[l.id] = true
    haptic('success')
  } catch (err) {
    notes.value[l.id] = { text: errorText(err), ok: false }
    haptic('error')
  } finally {
    pending.value = null
  }
}

async function finishHomework(l: Lesson): Promise<void> {
  await run(l.id, () => api.finishHomework(l.id))
  submitting.value[l.id] = false
}

function join(l: Lesson): void {
  if (l.stream_url) openLink(l.stream_url)
}
</script>

<template>
  <main class="my container py-3">
    <h1 class="h4 mb-3">Мои уроки</h1>
    <nav class="mb-3">
      <RouterLink :to="{ name: 'my-tests' }" class="btn btn-outline-secondary btn-sm">🧪 Мои тесты</RouterLink>
    </nav>
    <p v-if="payment !== null" class="alert alert-warning">Пора оплатить: {{ count(payment.lessons, ['занятие', 'занятия', 'занятий']) }}, {{ payment.amount }} ₽, до {{ date(payment.due) }}</p>
    <p v-if="lessons === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="lessons !== null && lessons.length === 0" class="text-body-secondary">Ближайших уроков нет</p>
    <ul v-if="lessons !== null && lessons.length > 0" class="list-group">
      <li v-for="l in lessons" :key="l.id" class="list-group-item">
        <p class="mb-0">{{ line(l) }}</p>
        <div class="d-flex flex-wrap gap-2 mt-2">
          <button v-if="l.locked === null" class="btn btn-outline-danger btn-sm" :disabled="pending !== null" @click="cantCome(l)">
            Не смогу прийти
          </button>
          <template v-if="telegram">
            <button v-if="l.materials > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendMaterials(l)">
              📎 Материалы
            </button>
            <button v-if="l.homework > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendHomework(l)">
              📝 ДЗ
            </button>
            <button v-if="l.homework > 0 && l.status !== 'cancelled' && !submitting[l.id]" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="submitHomework(l)">
              Сдать ДЗ
            </button>
            <button v-if="submitting[l.id]" class="btn btn-primary btn-sm" :disabled="pending !== null" @click="finishHomework(l)">
              Готово
            </button>
            <button v-if="l.works > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendWorks(l)">
              Домашнее задание
            </button>
          </template>
          <button v-if="l.stream_url" class="btn btn-outline-secondary btn-sm" @click="join(l)">🎥 Подключиться</button>
        </div>
        <p v-if="l.locked" class="text-body-secondary mt-2 mb-0">{{ l.locked }}</p>
        <p v-if="notes[l.id]" class="mt-2 mb-0" :class="notes[l.id].ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ notes[l.id].text }}</p>
        <template v-if="!telegram">
          <FilesBlock v-if="l.materials > 0" :lesson-id="l.id" source="materials" mode="view" title="Материалы" @changed="load" />
          <FilesBlock v-if="l.homework > 0" :lesson-id="l.id" source="homework" mode="view" title="ДЗ" @changed="load" />
          <!-- Сдача доступна и прошедшему уроку; работы можно сдать и без задания -->
          <FilesBlock v-if="l.status !== 'cancelled'" :lesson-id="l.id" source="works" mode="edit" title="Домашнее задание" @changed="load" />
        </template>
      </li>
    </ul>
  </main>
</template>
