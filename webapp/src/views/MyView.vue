<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import { useAction, type Note } from '../action'
import FilesBlock from '../components/FilesBlock.vue'
import { count, date, moment } from '../format'
import { useSessionStore } from '../stores/session'
import { confirm, haptic, inTelegram, openLink, openTelegramLink } from '../telegram'
import type { Lesson, Message, Payment } from '../types'

// Файлы загружаются прямо здесь; в Telegram их можно также получить в чате бота.
const telegram = inTelegram()

const lessons = ref<Lesson[] | null>(null)
// Последний неоплаченный счёт для баннера; null — долгов нет
const payment = ref<Payment | null>(null)
const error = ref<string | null>(null)
// id урока, чей запрос выполняется
const pending = ref<number | null>(null)
// Последний ответ по каждому уроку
const notes = ref<Record<number, { text: string; ok: boolean }>>({})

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

function join(l: Lesson): void {
  if (l.stream_url) openLink(l.stream_url)
}

// Смена пароля: своя пара busy/run, чтобы не пересекаться с действиями уроков.
const session = useSessionStore()
const { busy: accountBusy, run: runAccount } = useAction()
const current = ref('')
const newPassword = ref('')
const repeat = ref('')
const note = ref<Note | null>(null)

async function changePassword(): Promise<void> {
  const len = [...newPassword.value].length
  if (len < 8 || len > 128) {
    note.value = { text: 'Новый пароль — от 8 до 128 символов', ok: false }
    return
  }
  if (newPassword.value !== repeat.value) {
    note.value = { text: 'Пароли не совпадают', ok: false }
    return
  }
  await runAccount(note, async () => {
    await api.changePassword(current.value, newPassword.value)
    current.value = newPassword.value = repeat.value = ''
    return 'Пароль изменён'
  })
}

// Привязка Telegram: только у синтетического отрицательного id web-аккаунта.
const linkNote = ref<Note | null>(null)

async function linkTelegram(): Promise<void> {
  await runAccount(linkNote, async () => {
    const res = await api.telegramLink()
    openTelegramLink(res.url)
    return 'Ссылка открыта в Telegram: нажмите Start в боте, затем «Обновить» здесь.'
  })
}

async function refreshMe(): Promise<void> {
  await session.refresh()
  if (session.me && session.me.id >= 0) linkNote.value = null
}
</script>

<template>
  <main class="my container py-3">
    <h1 class="h4 mb-3">Мои уроки</h1>
    <nav class="mb-3">
      <RouterLink :to="{ name: 'my-tests' }" class="btn btn-outline-secondary btn-sm"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Мои тесты</RouterLink>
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
        <!-- Срок и факт сдачи ДЗ («Готово»); строки API — местное время репетитора. -->
        <p v-if="l.homework_due !== null" class="mb-0 mt-2"><i class="bi bi-clock" aria-hidden="true"></i> Срок ДЗ: {{ moment(l.homework_due) }}</p>
        <p v-if="l.homework > 0 || l.homework_due !== null" class="mb-0 mt-2">
          <template v-if="l.homework_submitted"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> ДЗ сдано</template>
          <template v-else><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> ДЗ не сдано</template>
        </p>
        <div class="d-flex flex-wrap gap-2 mt-2">
          <button v-if="l.locked === null" class="btn btn-outline-danger btn-sm" :disabled="pending !== null" @click="cantCome(l)">
            Не смогу прийти
          </button>
          <template v-if="telegram">
            <button v-if="l.materials > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendMaterials(l)">
              <i class="bi bi-paperclip" aria-hidden="true"></i> Материалы
            </button>
            <button v-if="l.homework > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendHomework(l)">
              <i class="bi bi-pencil-square" aria-hidden="true"></i> ДЗ
            </button>
            <button v-if="l.works > 0" class="btn btn-outline-secondary btn-sm" :disabled="pending !== null" @click="sendWorks(l)">
              Домашнее задание
            </button>
          </template>
          <button v-if="l.stream_url" class="btn btn-outline-secondary btn-sm" @click="join(l)"><i class="bi bi-camera-video" aria-hidden="true"></i> Подключиться</button>
        </div>
        <p v-if="l.locked" class="text-body-secondary mt-2 mb-0">{{ l.locked }}</p>
        <p v-if="notes[l.id]" class="mt-2 mb-0" :class="notes[l.id].ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ notes[l.id].text }}</p>
        <FilesBlock v-if="l.materials > 0" :lesson-id="l.id" source="materials" mode="view" title="Материалы" @changed="load" />
        <FilesBlock v-if="l.homework > 0" :lesson-id="l.id" source="homework" mode="view" title="ДЗ" @changed="load" />
        <!-- Сдача доступна и прошедшему уроку; работы можно сдать и без задания -->
        <FilesBlock v-if="l.status !== 'cancelled'" :lesson-id="l.id" source="works" mode="edit" title="Домашнее задание" @changed="load" />
      </li>
    </ul>
    <section v-if="session.me && session.me.login !== null">
      <h2 class="h6 text-uppercase mt-4 mb-2">Сменить пароль</h2>
      <form class="vstack gap-2" @submit.prevent="changePassword">
        <input v-model="current" type="password" class="form-control" placeholder="Текущий пароль" autocomplete="current-password" />
        <input v-model="newPassword" type="password" class="form-control" placeholder="Новый пароль" autocomplete="new-password" />
        <input v-model="repeat" type="password" class="form-control" placeholder="Повторите новый пароль" autocomplete="new-password" />
        <button type="submit" class="btn btn-outline-primary btn-sm" :disabled="accountBusy || !current || !newPassword || !repeat">Сменить пароль</button>
        <p v-if="note" class="mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
      </form>
      <div v-if="session.me && session.me.id < 0" class="mt-2">
        <button type="button" class="btn btn-outline-primary btn-sm" :disabled="accountBusy" @click="linkTelegram">Привязать Telegram</button>
        <button v-if="linkNote && linkNote.ok" type="button" class="btn btn-outline-secondary btn-sm ms-2" @click="refreshMe">Обновить</button>
        <p v-if="linkNote" class="mb-0 mt-2" :class="linkNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ linkNote.text }}</p>
      </div>
    </section>
  </main>
</template>
