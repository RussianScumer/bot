<script setup lang="ts">
import { ref } from 'vue'
import { useAction, whole } from '../action'
import type { Note } from '../action'
import { api, errorText } from '../api'
import RoleNav from '../components/RoleNav.vue'
import { useSessionStore } from '../stores/session'
import { haptic } from '../telegram'
import type { AppSettings } from '../types'

// Черновик формы: сервер принимает только полный набор, поэтому все девять
// полей живут здесь; числа и списки — текстом до проверки.
interface Draft {
  digest: boolean
  digestAt: string
  timezone: string
  workStart: string
  workEnd: string
  step: string | number
  lesson: string | number
  reminders: string
  paymentDays: string
  homeworkHours: string
}

function emptyDraft(): Draft {
  return {
    digest: false, digestAt: '', timezone: '', workStart: '', workEnd: '',
    step: '', lesson: '', reminders: '', paymentDays: '', homeworkHours: '',
  }
}

// Ответ сервера — источник черновика: списки уже отсортированы и без повторов.
function fromSettings(s: AppSettings): Draft {
  return {
    digest: s.digest_time !== null,
    digestAt: s.digest_time ?? '',
    timezone: s.timezone,
    workStart: s.work_start,
    workEnd: s.work_end,
    step: String(s.step_minutes),
    lesson: String(s.lesson_minutes),
    reminders: s.reminder_minutes.join(','),
    paymentDays: s.payment_reminder_days.join(','),
    homeworkHours: s.homework_reminder_hours.join(','),
  }
}

const draft = ref<Draft>(emptyDraft())
const loaded = ref(false)
const error = ref<string | null>(null)
const note = ref<Note | null>(null)
const { busy, run } = useAction()
const session = useSessionStore()

async function load(): Promise<void> {
  error.value = null
  try {
    draft.value = fromSettings(await api.settings())
    loaded.value = true
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Список из поля: каждый токен через запятую — целое больше нуля. Ничего не
// выбрасываем молча; пустой список на сервер не уходит (там он тоже 400).
function list(text: string): number[] | null {
  const values: number[] = []
  for (const token of text.split(',')) {
    const value = whole(token.trim())
    if (value === null || value <= 0) return null
    values.push(value)
  }
  return values.length === 0 ? null : values
}

// Время из поля: 24 часа, часы можно набрать одной цифрой. Возвращает
// нормализованное «ЧЧ:ММ» для сервера или null, если формат или значение не те.
function clock(text: string): string | null {
  const match = /^(\d{1,2}):(\d{2})$/.exec(text.trim())
  if (match === null) return null
  const hours = Number(match[1])
  const minutes = Number(match[2])
  if (hours > 23 || minutes > 59) return null
  return `${String(hours).padStart(2, '0')}:${match[2]}`
}

// Отказ до запроса — та же заметка, что у ошибки сервера.
function invalid(text: string): void {
  note.value = { text, ok: false }
  haptic('error')
}

async function save(): Promise<void> {
  if (busy.value) return
  const d = draft.value
  const timezone = d.timezone.trim()
  if (timezone === '') {
    invalid('Укажите часовой пояс, например Europe/Moscow')
    return
  }
  const workStart = clock(d.workStart)
  if (workStart === null) {
    invalid('Начало рабочего дня — время в формате ЧЧ:ММ, например 09:00')
    return
  }
  const workEnd = clock(d.workEnd)
  if (workEnd === null) {
    invalid('Конец рабочего дня — время в формате ЧЧ:ММ, например 21:00')
    return
  }
  const step = whole(d.step)
  if (step === null || step <= 0) {
    invalid('Шаг сетки — целое число минут больше нуля')
    return
  }
  const lesson = whole(d.lesson)
  if (lesson === null || lesson <= 0) {
    invalid('Длительность урока — целое число минут больше нуля')
    return
  }
  const reminders = list(d.reminders)
  if (reminders === null) {
    invalid('Напоминания об уроке — числа больше нуля через запятую')
    return
  }
  const paymentDays = list(d.paymentDays)
  if (paymentDays === null) {
    invalid('Напоминания об оплате — числа больше нуля через запятую')
    return
  }
  const homeworkHours = list(d.homeworkHours)
  if (homeworkHours === null) {
    invalid('Напоминания о ДЗ — числа больше нуля через запятую')
    return
  }
  let digestAt: string | null = null
  if (d.digest) {
    digestAt = clock(d.digestAt)
    if (digestAt === null) {
      invalid('Время сводки — время в формате ЧЧ:ММ, например 07:30')
      return
    }
  }
  const body: AppSettings = {
    digest_time: digestAt,
    timezone,
    work_start: workStart,
    work_end: workEnd,
    step_minutes: step,
    lesson_minutes: lesson,
    reminder_minutes: reminders,
    payment_reminder_days: paymentDays,
    homework_reminder_hours: homeworkHours,
  }
  await run(note, async () => {
    draft.value = fromSettings(await api.saveSettings(body))
    // /api/me читает тот же снимок: шапка и «Неделя» увидят новые часы и пояс.
    await session.refresh()
    return 'Настройки сохранены'
  })
}
</script>

<template>
  <main class="settings container py-3">
    <RoleNav />
    <h1 class="h4 mb-3">Настройки</h1>
    <p v-if="!loaded && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <form v-if="loaded" class="island vstack gap-3" @submit.prevent="save">
      <section>
        <h2 class="h6 text-uppercase mb-2">Рабочее время</h2>
        <div class="vstack gap-2">
          <div>
            <label class="form-label" for="settings-timezone">Часовой пояс</label>
            <input id="settings-timezone" v-model="draft.timezone" class="form-control" placeholder="Europe/Moscow" autocomplete="off" aria-describedby="settings-timezone-hint">
            <p id="settings-timezone-hint" class="text-body-secondary small mb-0">Название пояса IANA, например Europe/Moscow. Он задаёт местное время уроков и напоминаний.</p>
          </div>
          <div>
            <label class="form-label" for="settings-work-start">Начало рабочего дня</label>
            <input id="settings-work-start" v-model="draft.workStart" class="form-control" type="text" placeholder="09:00" autocomplete="off" aria-describedby="settings-clock-hint">
          </div>
          <div>
            <label class="form-label" for="settings-work-end">Конец рабочего дня</label>
            <input id="settings-work-end" v-model="draft.workEnd" class="form-control" type="text" placeholder="21:00" autocomplete="off" aria-describedby="settings-clock-hint">
            <p id="settings-clock-hint" class="text-body-secondary small mb-0">Время в 24-часовом формате ЧЧ:ММ, например 09:00.</p>
          </div>
          <div>
            <label class="form-label" for="settings-step">Шаг сетки, мин</label>
            <input id="settings-step" v-model="draft.step" class="form-control" type="number" min="1" step="1" inputmode="numeric">
          </div>
          <div>
            <label class="form-label" for="settings-lesson">Длительность урока по умолчанию, мин</label>
            <input id="settings-lesson" v-model="draft.lesson" class="form-control" type="number" min="1" step="1" inputmode="numeric">
          </div>
        </div>
      </section>
      <section>
        <h2 class="h6 text-uppercase mb-2">Напоминания</h2>
        <div class="vstack gap-2">
          <div>
            <label class="form-label" for="settings-reminders">Об уроке, минут до начала</label>
            <input id="settings-reminders" v-model="draft.reminders" class="form-control" placeholder="5,30,1440" autocomplete="off">
          </div>
          <div>
            <label class="form-label" for="settings-payment-days">Об оплате, дней до срока</label>
            <input id="settings-payment-days" v-model="draft.paymentDays" class="form-control" placeholder="1,3" autocomplete="off">
          </div>
          <div>
            <label class="form-label" for="settings-homework-hours">О ДЗ, часов до срока</label>
            <input id="settings-homework-hours" v-model="draft.homeworkHours" class="form-control" placeholder="3,24" autocomplete="off">
          </div>
        </div>
        <p class="text-body-secondary small mt-2 mb-0">Числа больше нуля через запятую. Порядок и повторы сервер приводит сам; пустой список не сохраняется.</p>
      </section>
      <section>
        <h2 class="h6 text-uppercase mb-2">Сводка</h2>
        <div class="form-check">
          <input id="settings-digest" v-model="draft.digest" class="form-check-input" type="checkbox">
          <label class="form-check-label" for="settings-digest">Присылать ежедневную сводку</label>
        </div>
        <div v-if="draft.digest" class="mt-2">
          <label class="form-label" for="settings-digest-at">Время сводки</label>
          <input id="settings-digest-at" v-model="draft.digestAt" class="form-control" type="text" placeholder="07:30" autocomplete="off" aria-describedby="settings-clock-hint">
        </div>
      </section>
      <div>
        <button type="submit" class="btn btn-primary" :disabled="busy">Сохранить</button>
      </div>
      <p v-if="note" class="mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
    </form>
  </main>
</template>
