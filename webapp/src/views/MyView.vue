<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { useAction, type Note } from '../action'
import { api, downloadQr, errorText } from '../api'
import FilesBlock from '../components/FilesBlock.vue'
import ReceiptUpload from '../components/ReceiptUpload.vue'
import WeekTimetable from '../components/WeekTimetable.vue'
import { addDays, count, date, dayOf, moment, mondayOf, weekdayName, weekdayShort } from '../format'
import { useSessionStore } from '../stores/session'
import { confirm, haptic, inTelegram, openLink, openTelegramLink } from '../telegram'
import { readMyCalendar, writeMyCalendar, type CalendarMode } from '../viewState'
import type { DateStr, Lesson, Message, Payment, PaymentDetails } from '../types'

const session = useSessionStore()
const router = useRouter()

// Файлы загружаются прямо здесь; в Telegram их можно также получить в чате бота.
const telegram = inTelegram()

const lessons = ref<Lesson[] | null>(null)
// Последний неоплаченный счёт для баннера; null — долгов нет
const payment = ref<Payment | null>(null)
// Реквизиты репетитора и «чек отправлен» из того же ответа баннера.
const details = ref<PaymentDetails>({ phone: null, qr_url: null })
const receiptSent = ref(false)
const error = ref<string | null>(null)
// id урока, чей запрос выполняется
const pending = ref<number | null>(null)
// Последний ответ по каждому уроку
const notes = ref<Record<number, { text: string; ok: boolean }>>({})

// Вид «Мои уроки» помнится на аккаунт: возврат с карточки урока и Back в Telegram
// не теряют режим, неделю и день. Первый заход — прежний список (viewState.ts).
const savedView = readMyCalendar(session.me?.id ?? 0)
// «Сегодня» — me.today в поясе зрителя (как и времена уроков); часы устройства —
// запасной вариант, если профиль ещё не пришёл.
const today = session.me?.today ?? localToday()
const mode = ref<CalendarMode>(savedView?.mode ?? 'list')
const weekStart = ref<DateStr>(savedView?.week ?? mondayOf(today))
const selected = ref<DateStr>(savedView?.day ?? today)

// QR-превью: blob с подписью → object URL; plain src="/api/..." в TMA не откроется.
const qrSrc = ref<string | null>(null)
const qrError = ref<string | null>(null)
// Номер запроса превью: ответ про прежний QR не перекрывает новый.
let qrSeq = 0
// Экран размонтирован: запоздавшие ответы не создают blob-ссылки.
let disposed = false

function setQrSrc(url: string | null): void {
  if (qrSrc.value !== null) URL.revokeObjectURL(qrSrc.value)
  qrSrc.value = url
}

async function loadQr(): Promise<void> {
  const my = ++qrSeq
  qrError.value = null
  if (details.value.qr_url === null) {
    setQrSrc(null)
    return
  }
  try {
    const blob = await downloadQr()
    if (disposed || my !== qrSeq) return
    setQrSrc(URL.createObjectURL(blob))
  } catch (err) {
    if (disposed || my !== qrSeq) return
    setQrSrc(null)
    qrError.value = errorText(err)
  }
}

// День по устройству в «ГГГГ-ММ-ДД»: запасной вариант к me.today.
function localToday(): DateStr {
  const now = new Date()
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`
}

// Лента ученика — только предстоящие уроки, прошлых недель в ней нет: назад
// листаем до текущей недели, вперёд — до последней недели с уроком.
const firstWeek = mondayOf(today)
const lastWeek = computed<DateStr>(() => {
  const days = (lessons.value ?? []).map((l) => dayOf(l.start)).sort()
  const last = days[days.length - 1]
  return last === undefined ? firstWeek : mondayOf(last)
})
const canPrevWeek = computed(() => weekStart.value > firstWeek)
const canNextWeek = computed(() => weekStart.value < lastWeek.value)

interface CalendarDay {
  day: DateStr
  lessons: Lesson[]
}

const calendarDays = computed<CalendarDay[]>(() => {
  const byDay = new Map<DateStr, Lesson[]>()
  for (const l of lessons.value ?? []) {
    const day = dayOf(l.start)
    const list = byDay.get(day)
    if (list) list.push(l)
    else byDay.set(day, [l])
  }
  return Array.from({ length: 7 }, (_, i) => {
    const day = addDays(weekStart.value, i)
    return { day, lessons: byDay.get(day) ?? [] }
  })
})

// День по умолчанию: текущая неделя — сегодня, остальные — первый день с уроком.
function defaultDay(week: DateStr): DateStr {
  if (week === firstWeek) return today
  const last = addDays(week, 6)
  return (lessons.value ?? []).map((l) => dayOf(l.start)).find((d) => d >= week && d <= last) ?? week
}

// Повторная загрузка ленты не должна оставить календарь на неделе, которой в ней нет.
function reconcile(): void {
  if (lessons.value === null) return
  if (weekStart.value < firstWeek) weekStart.value = firstWeek
  if (weekStart.value > lastWeek.value) weekStart.value = lastWeek.value
  if (selected.value < weekStart.value || selected.value > addDays(weekStart.value, 6)) {
    selected.value = defaultDay(weekStart.value)
  }
}

function stepWeek(delta: number): void {
  const next = addDays(weekStart.value, delta)
  if (next < firstWeek || next > lastWeek.value) return
  weekStart.value = next
  selected.value = defaultDay(next)
}

// Клик по дню в сетке недели открывает этот день, как в WeekView.
function selectDay(day: DateStr): void {
  selected.value = day
  mode.value = 'day'
}

function lessonHref(l: Lesson): string {
  return router.resolve({ name: 'my-lesson', params: { id: l.id } }).href
}

watch([mode, weekStart, selected], () => {
  writeMyCalendar(session.me?.id ?? 0, { mode: mode.value, week: weekStart.value, day: selected.value })
})

async function load(): Promise<void> {
  error.value = null
  try {
    const [my, payments] = await Promise.all([api.my(), api.myPayments()])
    if (disposed) return
    lessons.value = my.lessons
    reconcile()
    payment.value = payments.payment
    details.value = payments.details
    receiptSent.value = payments.receipt_sent
    await loadQr()
  } catch (err) {
    if (disposed) return
    error.value = errorText(err)
  }
}
load()

onUnmounted(() => {
  disposed = true
  qrSeq++
  setQrSrc(null)
})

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

function board(l: Lesson): void {
  if (l.board_url) openLink(l.board_url)
}

// Смена пароля: своя пара busy/run, чтобы не пересекаться с действиями уроков.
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
    <!-- Панель-остров под заголовком вместо нижней кнопки: «Мои уроки» — текущий
         раздел (подчёркивание, не заливка), «Мои тесты» — переход. Кнопки уроков
         остались внутри строк списка. -->
    <nav class="island-nav mb-3" aria-label="Разделы">
      <RouterLink :to="{ name: 'my' }" class="btn btn-outline-secondary active" aria-current="page">Мои уроки</RouterLink>
      <RouterLink :to="{ name: 'my-tests' }" class="btn btn-outline-secondary"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Мои тесты</RouterLink>
    </nav>
    <section v-if="payment !== null" class="alert alert-warning">
      <p class="mb-2">Пора оплатить: {{ count(payment.lessons, ['занятие', 'занятия', 'занятий']) }}, {{ payment.amount }} ₽, до {{ date(payment.due) }}</p>
      <p class="mb-2 small">Оплатите не позднее чем за 24 часа до занятия</p>
      <p v-if="details.phone !== null" class="mb-2">Телефон для перевода: {{ details.phone }}</p>
      <template v-if="details.qr_url !== null">
        <img v-if="qrSrc" :src="qrSrc" alt="QR-код для оплаты" class="img-fluid rounded border" style="max-width: 280px">
        <p v-else-if="qrError" class="text-danger-emphasis mb-2">{{ qrError }}</p>
        <p v-else class="text-body-secondary mb-2">Загрузка QR…</p>
      </template>
      <ReceiptUpload :payment-id="payment.id" :receipt-sent="receiptSent" @uploaded="load" />
    </section>
    <p v-if="lessons === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <!-- Вид «Мои уроки»: список по умолчанию, календарь — дополнительный вид
         той же ленты api.my(). Режим, неделя и день помнятся на аккаунт. -->
    <template v-if="lessons !== null">
      <div class="calendar-controls d-flex flex-wrap gap-2 mb-3" role="group" aria-label="Вид расписания">
        <button type="button" class="btn btn-outline-secondary btn-sm" :class="{ active: mode === 'list' }" :aria-pressed="mode === 'list'" @click="mode = 'list'">Список</button>
        <button type="button" class="btn btn-outline-secondary btn-sm" :class="{ active: mode === 'week' }" :aria-pressed="mode === 'week'" @click="mode = 'week'">Неделя</button>
        <button type="button" class="btn btn-outline-secondary btn-sm" :class="{ active: mode === 'day' }" :aria-pressed="mode === 'day'" @click="mode = 'day'">День</button>
      </div>
      <section v-if="mode !== 'list'" class="mb-3" aria-label="Расписание">
        <div class="d-flex flex-wrap align-items-center gap-2 mb-2">
          <h2 class="h6 text-uppercase mb-0">Неделя {{ date(weekStart) }} – {{ date(addDays(weekStart, 6)) }}</h2>
          <div class="d-flex gap-2" role="group" aria-label="Недели">
            <button type="button" class="btn btn-outline-secondary btn-icon" aria-label="Предыдущая неделя" :disabled="!canPrevWeek" @click="stepWeek(-7)">
              <i class="bi bi-chevron-left" aria-hidden="true"></i>
            </button>
            <button type="button" class="btn btn-outline-secondary btn-icon" aria-label="Следующая неделя" :disabled="!canNextWeek" @click="stepWeek(7)">
              <i class="bi bi-chevron-right" aria-hidden="true"></i>
            </button>
          </div>
        </div>
        <div v-if="mode === 'day'" class="calendar-days mb-2" role="group" aria-label="Дни недели">
          <button v-for="d in calendarDays" :key="d.day" type="button"
            :aria-pressed="d.day === selected"
            :aria-current="d.day === today ? 'date' : undefined"
            :aria-label="`${weekdayName(d.day)}, ${date(d.day)}${d.day === today ? ', сегодня' : ''}`"
            @click="selected = d.day">
            <span class="dow">{{ weekdayShort(d.day) }}</span>
            <span>{{ Number(d.day.slice(8, 10)) }}</span>
          </button>
        </div>
        <WeekTimetable
          :days="calendarDays"
          :selected="selected"
          :today="today"
          :mode="mode === 'week' ? 'week' : 'day'"
          :start="session.me?.work_start"
          :end="session.me?.work_end"
          :lesson-href="lessonHref"
          @select-day="selectDay"
        />
      </section>
    </template>
    <p v-if="mode === 'list' && lessons !== null && lessons.length === 0" class="text-body-secondary">Ближайших уроков нет</p>
    <ul v-if="mode === 'list' && lessons !== null && lessons.length > 0" class="list-group">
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
          <button v-if="l.board_url" class="btn btn-outline-secondary btn-sm" @click="board(l)"><i class="bi bi-easel" aria-hidden="true"></i> Доска</button>
          <RouterLink :to="{ name: 'my-lesson', params: { id: l.id } }" class="btn btn-outline-secondary btn-sm"><i class="bi bi-info-circle" aria-hidden="true"></i> Подробнее</RouterLink>
        </div>
        <p v-if="l.locked" class="text-body-secondary mt-2 mb-0">{{ l.locked }}</p>
        <p v-if="notes[l.id]" class="mt-2 mb-0" :class="notes[l.id].ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ notes[l.id].text }}</p>
        <FilesBlock v-if="l.materials > 0" :lesson-id="l.id" source="materials" mode="view" title="Материалы" @changed="load" />
        <FilesBlock v-if="l.homework > 0" :lesson-id="l.id" source="homework" :submitted="l.homework_submitted" :cancelled="l.status === 'cancelled'" mode="view" title="ДЗ" @changed="load" />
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

<style scoped>
/* Вид «Мои уроки»: кнопки вида и листалка недель — тач-цели 44px, как у
   панели недели репетитора; полоса дней — та же сетка 7 колонок. */
.calendar-controls .btn {
  min-height: 44px;
}

.calendar-controls .btn-icon {
  min-width: 44px;
}

.calendar-days {
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 4px;
}

.calendar-days button {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 2px;
  min-height: 56px;
  padding: 4px 2px;
  font: inherit;
  font-size: 0.75rem;
  line-height: 1.1;
  color: var(--island-ink);
  background-color: var(--island-surface);
  border: 1px solid var(--island-line);
  border-radius: var(--island-radius-sm);
}

.calendar-days button:hover {
  background-color: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
}

.calendar-days button:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: 2px;
}

.calendar-days button[aria-pressed='true'] {
  color: var(--island-btn-text);
  background-color: var(--island-btn-bg);
  border-color: var(--island-btn-bg);
}

.calendar-days button[aria-current='date'] {
  box-shadow: inset 0 0 0 2px var(--island-ink);
}

/* В выбранном дне кольцо «сегодня» перекрашивается в цвет текста заливки. */
.calendar-days button[aria-pressed='true'][aria-current='date'] {
  box-shadow: inset 0 0 0 2px var(--island-btn-text);
}

.calendar-days .dow {
  letter-spacing: 0.04em;
  text-transform: uppercase;
  opacity: 0.7;
}

@media (hover: none) {
  .calendar-days button:hover {
    background-color: var(--island-surface);
  }

  .calendar-days button[aria-pressed='true']:hover {
    background-color: var(--island-btn-bg);
  }
}
</style>
