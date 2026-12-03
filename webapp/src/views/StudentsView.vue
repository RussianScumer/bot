<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useAction, whole } from '../action'
import type { Note } from '../action'
import { api, errorText } from '../api'
import { addMonths, count, date, moment, monthName } from '../format'
import { confirm, haptic, openTelegramLink } from '../telegram'
import RoleNav from '../components/RoleNav.vue'
import type { Invite, PaymentStats, Student, StudentComment } from '../types'

const route = useRoute()
const router = useRouter()

type Tab = 'students' | 'invite'
const TABS: { id: Tab; title: string }[] = [
  { id: 'students', title: 'Ученики' },
  { id: 'invite', title: 'Приглашение' },
]
// Активная вкладка — в query: переключение сохраняет остальные параметры адреса.
const tab = computed<Tab>(() => {
  const q = route.query.tab
  return q === 'invite' ? q : 'students'
})
function openTab(t: Tab): void {
  void router.replace({ query: { ...route.query, tab: t } })
}

// Данные входа, которые показываются один раз (создание или сброс пароля).
type Creds = { name: string; login: string; password: string }

// Лента заметок ученика: раскрывается кнопкой, грузится при первом открытии.
type Feed = { items: StudentComment[] | null; error: string | null; note: Note | null; text: string }

const students = ref<Student[] | null>(null)
const error = ref<string | null>(null)
const { busy, run } = useAction()
const listNote = ref<Note | null>(null)
const addNote = ref<Note | null>(null)
const inviteNote = ref<Note | null>(null)
const copyNote = ref<Note | null>(null)

const user = ref('')
const name = ref('')
const inviteName = ref('')
const inviteNoteText = ref('')
const invite = ref<{ name: string; link: string; expires: string } | null>(null)
const webName = ref('')
const webPhone = ref('')
const webNoteText = ref('')
const webNote = ref<Note | null>(null)
const creds = ref<Creds | null>(null)
const credsCopyNote = ref<Note | null>(null)

const feeds = ref<Record<number, Feed>>({})
const feedOpen = ref<Record<number, boolean>>({})

// Черновики цены по id ученика: строки, чтобы пустое поле означало «убрать цену».
// Между перезагрузками списка сохраняются — стираются только после успешного сохранения.
const priceText = ref<Record<number, string>>({})

// Черновики длительности по id ученика: строки, чтобы пустое поле означало «стандартная длительность».
// Между перезагрузками списка сохраняются — стираются только после успешного сохранения.
const minutesText = ref<Record<number, string>>({})

// Статистика оплат: месяц «YYYY-MM» и ответ сервера за него.
const month = ref(new Date().toISOString().slice(0, 7))
const stats = ref<PaymentStats | null>(null)
const statsError = ref<string | null>(null)
const PAYMENTS: [string, string, string] = ['счёт', 'счёта', 'счетов']

async function load(): Promise<void> {
  error.value = null
  try {
    students.value = await api.students()
    // Черновики цены и длительности заводим только для новых строк: несохранённый ввод не затираем.
    for (const s of students.value) {
      if (!(s.id in priceText.value)) priceText.value[s.id] = s.price === null ? '' : String(s.price)
      if (!(s.id in minutesText.value)) minutesText.value[s.id] = s.lesson_minutes === null ? '' : String(s.lesson_minutes)
    }
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Номер запроса: медленный ответ про старый месяц не затирает новый (как в WeekView).
let statsSeq = 0

async function loadStats(): Promise<void> {
  const my = ++statsSeq
  statsError.value = null
  try {
    const st = await api.paymentStats(month.value)
    if (my === statsSeq) stats.value = st
  } catch (err) {
    if (my === statsSeq) statsError.value = errorText(err)
  }
}
watch(month, loadStats, { immediate: true })

function shift(delta: number): void {
  month.value = addMonths(month.value, delta)
}

// Цена сохраняется по change (blur/Enter): пусто — убрать, целое >= 0 — задать.
async function savePrice(s: Student): Promise<void> {
  if (busy.value) {
    // Правка во время другого действия не теряется молча: черновик возвращаем и подсказываем.
    priceText.value[s.id] = s.price === null ? '' : String(s.price)
    listNote.value = { text: 'Цена не сохранена: сейчас выполняется другое действие — повторите ввод', ok: false }
    haptic('error')
    return
  }
  const text = String(priceText.value[s.id] ?? '')
  const value = whole(text)
  if (text.trim() !== '' && (value === null || value < 0)) {
    priceText.value[s.id] = s.price === null ? '' : String(s.price)
    listNote.value = { text: 'Цена — целое число рублей, 0 или больше; пустое поле убирает цену', ok: false }
    haptic('error')
    return
  }
  if (value === s.price) return
  const ok = await run(listNote, async () => {
    const res = await api.setStudentPrice(s.id, value)
    s.price = res.price
    priceText.value[s.id] = res.price === null ? '' : String(res.price)
    return res.price === null ? `Цена убрана: ${s.name}` : `Цена задана: ${s.name} — ${res.price} ₽`
  })
  if (!ok) {
    priceText.value[s.id] = s.price === null ? '' : String(s.price)
    await load()
  }
}

// Длительность сохраняется по change (blur/Enter): пусто — стандартная, целое > 0 — задать.
async function saveMinutes(s: Student): Promise<void> {
  if (busy.value) {
    // Правка во время другого действия не теряется молча: черновик возвращаем и подсказываем.
    minutesText.value[s.id] = s.lesson_minutes === null ? '' : String(s.lesson_minutes)
    listNote.value = { text: 'Длительность не сохранена: сейчас выполняется другое действие — повторите ввод', ok: false }
    haptic('error')
    return
  }
  const text = String(minutesText.value[s.id] ?? '')
  const value = whole(text)
  if (text.trim() !== '' && (value === null || value <= 0)) {
    minutesText.value[s.id] = s.lesson_minutes === null ? '' : String(s.lesson_minutes)
    listNote.value = { text: 'Длительность — целое число минут больше нуля; пустое поле возвращает стандартную длительность', ok: false }
    haptic('error')
    return
  }
  if (value === s.lesson_minutes) return
  const ok = await run(listNote, async () => {
    const res = await api.setStudentLessonMinutes(s.id, value)
    s.lesson_minutes = res.lesson_minutes
    minutesText.value[s.id] = res.lesson_minutes === null ? '' : String(res.lesson_minutes)
    return res.lesson_minutes === null ? `Длительность сброшена: ${s.name}` : `Длительность задана: ${s.name} — ${res.lesson_minutes} мин`
  })
  if (!ok) {
    minutesText.value[s.id] = s.lesson_minutes === null ? '' : String(s.lesson_minutes)
    await load()
  }
}

// «+»/«−» действуют на текущий счёт; после перехода сервер может выбрать другой счёт,
// а статистика меняется всегда — перечитываем и список, и статистику.
async function togglePaid(s: Student, paid: boolean): Promise<void> {
  const p = s.payment
  if (busy.value || !p) return
  await run(listNote, async () => {
    await api.updatePayment(p.id, { paid })
    return paid ? `Счёт оплачен: ${s.name}` : `Оплата снята: ${s.name}`
  })
  await Promise.all([load(), loadStats()])
}

async function remove(s: Student): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Убрать ученика ${s.name} из списка? Уроки в расписании останутся.`))) return
  const ok = await run(listNote, async () => {
    await api.removeStudent(s.id)
    students.value = students.value?.filter((x) => x.id !== s.id) ?? null
    return `Ученик убран: ${s.name}`
  })
  if (!ok) await load()
}

async function add(): Promise<void> {
  await run(addNote, async () => {
    const added = await api.addStudent({ user: user.value.trim(), name: name.value.trim() || null })
    const { delivered, ...student } = added
    if (students.value) {
      const i = students.value.findIndex((x) => x.id === student.id)
      if (i >= 0) students.value[i] = student
      else students.value.push(student)
    }
    user.value = ''
    name.value = ''
    return delivered
      ? `Ученик добавлен: ${student.name}`
      : `Ученик добавлен: ${student.name}, но сообщение ему не доставлено`
  })
}

async function createInvite(): Promise<void> {
  if (busy.value) return
  invite.value = null
  copyNote.value = null
  inviteNote.value = null
  const nameText = inviteName.value.trim()
  await run(inviteNote, async () => {
    const res: Invite = await api.createInvite({
      name: nameText,
      note: inviteNoteText.value.trim() || null,
    })
    invite.value = { name: nameText, ...res }
    inviteName.value = ''
    inviteNoteText.value = ''
    return 'Ссылка готова'
  })
}

async function addWeb(): Promise<void> {
  creds.value = null
  credsCopyNote.value = null
  await run(webNote, async () => {
    const res = await api.addWebStudent({
      name: webName.value.trim(),
      phone: webPhone.value.trim(),
      note: webNoteText.value.trim() || null,
    })
    const { password, ...student } = res
    if (students.value) {
      const i = students.value.findIndex((x) => x.id === student.id)
      if (i >= 0) students.value[i] = student
      else students.value.push(student)
    }
    // Сервер всегда возвращает логин при создании; ?? '' — только для типа.
    creds.value = { name: student.name, login: student.login ?? '', password }
    webName.value = ''
    webPhone.value = ''
    webNoteText.value = ''
    return `Ученик добавлен: ${student.name}`
  })
}

async function resetPassword(s: Student): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Сбросить пароль ученика ${s.name}? Старый пароль сразу перестанет работать.`))) return
  creds.value = null
  credsCopyNote.value = null
  const ok = await run(listNote, async () => {
    const res = await api.resetStudentPassword(s.id)
    creds.value = { name: s.name, login: s.login ?? '', password: res.password }
    return `Пароль сброшен: ${s.name}. Новый пароль показан ниже.`
  })
  if (!ok) await load()
}

async function loadComments(studentId: number): Promise<void> {
  const feed = feeds.value[studentId]
  feed.error = null
  try {
    feed.items = (await api.studentComments(studentId)).comments
  } catch (err) {
    feed.error = errorText(err)
  }
}

async function toggleComments(s: Student): Promise<void> {
  if (feedOpen.value[s.id]) {
    feedOpen.value[s.id] = false
    return
  }
  feeds.value[s.id] ??= { items: null, error: null, note: null, text: '' }
  feedOpen.value[s.id] = true
  const feed = feeds.value[s.id]
  if (feed.items === null && feed.error === null) await loadComments(s.id)
}

// Зеркало run() выше, но пишет в note ленты (поле объекта, не Ref).
async function runFeed(feed: Feed, call: () => Promise<string>): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  try {
    feed.note = { text: await call(), ok: true }
    haptic('success')
    return true
  } catch (err) {
    feed.note = { text: errorText(err), ok: false }
    haptic('error')
    return false
  } finally {
    busy.value = false
  }
}

async function addComment(s: Student): Promise<void> {
  const feed = feeds.value[s.id]
  const text = feed.text.trim()
  if (!text) return
  const ok = await runFeed(feed, async () => {
    const added = await api.addStudentComment(s.id, text)
    feed.items = [added, ...(feed.items ?? [])]
    feed.text = ''
    return 'Заметка добавлена'
  })
  if (!ok) await loadComments(s.id)
}

async function deleteComment(s: Student, c: StudentComment): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Удалить заметку об ученике ${s.name}?`))) return
  const feed = feeds.value[s.id]
  const ok = await runFeed(feed, async () => {
    await api.deleteComment(c.id)
    feed.items = (feed.items ?? []).filter((x) => x.id !== c.id)
    return 'Заметка удалена'
  })
  if (!ok) await loadComments(s.id)
}

async function copyCreds(value: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(value)
    credsCopyNote.value = { text: 'Скопировано', ok: true }
    haptic('success')
  } catch {
    credsCopyNote.value = { text: 'Не удалось скопировать — выделите и скопируйте вручную', ok: false }
    haptic('error')
  }
}

function selectAll(e: FocusEvent): void {
  (e.target as HTMLInputElement).select()
}

async function copy(): Promise<void> {
  if (!invite.value) return
  try {
    await navigator.clipboard.writeText(invite.value.link)
    copyNote.value = { text: 'Ссылка скопирована', ok: true }
    haptic('success')
  } catch {
    copyNote.value = { text: 'Не удалось скопировать — выделите ссылку и скопируйте вручную', ok: false }
    haptic('error')
  }
}

function share(): void {
  if (!invite.value) return
  openTelegramLink(`https://t.me/share/url?url=${encodeURIComponent(invite.value.link)}`)
}
</script>

<template>
  <main class="students container py-3">
    <RoleNav />
    <h1 class="h4 mb-3">Ученики</h1>
    <ul class="nav nav-tabs island-nav mb-3">
      <li v-for="t in TABS" :key="t.id" class="nav-item">
        <button type="button" class="nav-link" :class="{ active: tab === t.id }" :aria-current="tab === t.id ? 'page' : undefined" @click="openTab(t.id)">{{ t.title }}</button>
      </li>
    </ul>
    <div v-show="tab === 'students'">
    <section class="island mb-3">
      <div class="d-flex align-items-center gap-2 mb-1">
        <button type="button" class="btn btn-outline-secondary btn-sm" aria-label="Предыдущий месяц" @click="shift(-1)">‹</button>
        <span class="fw-semibold">{{ monthName(month) }} {{ month.slice(0, 4) }}</span>
        <button type="button" class="btn btn-outline-secondary btn-sm" aria-label="Следующий месяц" @click="shift(1)">›</button>
      </div>
      <template v-if="stats && stats.month === month">
        <p class="mb-0 text-body-secondary">Оплачено за месяц: {{ count(stats.paid_count, PAYMENTS) }} на {{ stats.paid_amount }} ₽</p>
        <p class="mb-0 text-body-secondary">Не оплачено сейчас: {{ count(stats.unpaid_count, PAYMENTS) }} на {{ stats.unpaid_amount }} ₽</p>
      </template>
      <template v-else-if="statsError">
        <p class="alert alert-danger mb-2">{{ statsError }}</p>
        <button type="button" class="btn btn-outline-danger btn-sm" @click="loadStats">Повторить</button>
      </template>
      <p v-else class="text-body-secondary mb-0">Загрузка…</p>
    </section>
    <p v-if="!students && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="listNote" class="mb-2" :class="listNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ listNote.text }}</p>
    <p v-if="students && students.length === 0" class="text-body-secondary">Учеников пока нет</p>
    <ul v-else-if="students" class="list-group">
      <li v-for="s in students" :key="s.id" class="list-group-item">
        <div class="d-flex justify-content-between align-items-center gap-2">
          <div>
            <RouterLink :to="{ name: 'student-payments', params: { id: s.id } }">{{ s.name }}</RouterLink>
            <RouterLink :to="{ name: 'student-payments', params: { id: s.id } }" class="btn btn-outline-secondary btn-sm ms-2" aria-label="Открыть счета ученика"><i class="bi bi-cash-coin" aria-hidden="true"></i></RouterLink>
            <div class="text-body-secondary">{{ s.login ?? s.user_id }}<template v-if="s.note"> · {{ s.note }}</template></div>
          </div>
          <div class="d-flex gap-2 flex-shrink-0">
            <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="toggleComments(s)">Заметки</button>
            <button v-if="s.login !== null" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="resetPassword(s)">Сбросить пароль</button>
            <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="remove(s)">Убрать</button>
          </div>
        </div>
        <div class="d-flex flex-wrap align-items-center gap-2 mt-2">
          <input class="form-control form-control-sm" style="max-width: 9rem" v-model="priceText[s.id]" type="number" min="0" step="1" inputmode="numeric" placeholder="Цена, ₽" aria-label="Цена занятия, ₽" @change="savePrice(s)">
          <input class="form-control form-control-sm" style="max-width: 11rem" v-model="minutesText[s.id]" type="number" min="1" step="1" inputmode="numeric" placeholder="Длительность, мин" aria-label="Длительность занятия, мин" @change="saveMinutes(s)">
          <div class="d-flex align-items-center gap-2">
            <template v-if="s.payment">
              <span>{{ s.payment.amount }} ₽ · до {{ date(s.payment.due) }}</span>
              <span class="badge" :class="s.payment.paid ? 'text-bg-success' : 'text-bg-secondary'">{{ s.payment.paid ? 'Оплачен' : 'Не оплачен' }}</span>
            </template>
            <span v-else class="text-body-secondary">Счетов нет</span>
            <button type="button" class="btn btn-outline-success btn-sm" :disabled="busy || !s.payment || s.payment.paid" aria-label="Отметить оплаченным" @click="togglePaid(s, true)"><i class="bi bi-plus-lg" aria-hidden="true"></i></button>
            <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy || !s.payment || !s.payment.paid" aria-label="Вернуть в неоплаченные" @click="togglePaid(s, false)"><i class="bi bi-dash-lg" aria-hidden="true"></i></button>
          </div>
        </div>
        <!-- Лента заметок и форма заметки — один утопленный остров (уровень 2)
             внутри строки ученика; список ленты становится его телом (§4.3). -->
        <div v-if="feedOpen[s.id]" class="island island--inset mt-2">
          <template v-if="feeds[s.id].items !== null">
            <p v-if="feeds[s.id].items?.length === 0" class="text-body-secondary small mb-2">Заметок пока нет</p>
            <ul v-else class="list-group mb-2">
              <li v-for="c in feeds[s.id].items" :key="c.id" class="list-group-item">
                <div class="d-flex justify-content-between align-items-start gap-2">
                  <div>
                    <div class="small text-body-secondary">{{ moment(c.created_at) }}</div>
                    <div class="text-break" style="white-space: pre-wrap">{{ c.text }}</div>
                  </div>
                  <button type="button" class="btn btn-outline-danger btn-sm flex-shrink-0" :disabled="busy" @click="deleteComment(s, c)">Удалить</button>
                </div>
              </li>
            </ul>
          </template>
          <p v-else-if="feeds[s.id].error === null" class="text-body-secondary small mb-2">Загрузка…</p>
          <template v-if="feeds[s.id].error !== null">
            <p class="alert alert-danger mb-2">{{ feeds[s.id].error }}</p>
            <button type="button" class="btn btn-outline-danger btn-sm mb-2" @click="loadComments(s.id)">Повторить</button>
          </template>
          <form class="vstack gap-2" @submit.prevent="addComment(s)">
            <textarea v-model="feeds[s.id].text" rows="2" class="form-control form-control-sm" placeholder="Новая заметка об ученике"></textarea>
            <button type="submit" class="btn btn-primary btn-sm" :disabled="busy || !feeds[s.id].text.trim()">Добавить заметку</button>
          </form>
          <p v-if="feeds[s.id].note" class="small mt-2 mb-0" :class="feeds[s.id].note?.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ feeds[s.id].note?.text }}</p>
        </div>
      </li>
    </ul>

    <h2 class="h6 text-uppercase mt-4 mb-2">Добавить ученика</h2>
    <form class="island vstack gap-2" @submit.prevent="add">
      <input class="form-control" v-model="user" placeholder="@username или id" autocomplete="off">
      <input class="form-control" v-model="name" placeholder="Имя (необязательно)">
      <button type="submit" class="btn btn-primary" :disabled="busy || !user.trim()">Добавить</button>
    </form>
    <p class="text-body-secondary mt-2 mb-2">Ученик должен сначала написать боту /start. Если не писал — отправьте приглашение.</p>
    <p v-if="addNote" class="mb-0" :class="addNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ addNote.text }}</p>
    </div>

    <div v-show="tab === 'invite'">
    <h2 class="h6 text-uppercase mt-4 mb-2">Приглашение</h2>
    <form class="island vstack gap-2" @submit.prevent="createInvite">
      <input class="form-control" v-model="inviteName" placeholder="Имя ученика">
      <input class="form-control" v-model="inviteNoteText" placeholder="Заметка (необязательно)">
      <button type="submit" class="btn btn-primary" :disabled="busy || !inviteName.trim()">Создать ссылку</button>
    </form>
    <p v-if="inviteNote && !inviteNote.ok" class="text-danger-emphasis mt-2 mb-0">{{ inviteNote.text }}</p>
    <div v-if="invite" class="island invite mt-3">
      <p class="mb-2">Приглашение для ученика «{{ invite.name }}» действует до {{ moment(invite.expires) }}. Перешлите ему ссылку:</p>
      <div class="input-group">
        <input class="form-control" readonly :value="invite.link" @focus="selectAll">
        <button type="button" class="btn btn-outline-secondary" @click="copy">Скопировать</button>
        <button type="button" class="btn btn-outline-secondary" @click="share">Переслать</button>
      </div>
      <p v-if="copyNote" class="mt-2 mb-0" :class="copyNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ copyNote.text }}</p>
    </div>

    <h2 class="h6 text-uppercase mt-4 mb-2">Ученик без Telegram</h2>
    <form class="island vstack gap-2" @submit.prevent="addWeb">
      <input class="form-control" v-model="webName" placeholder="Имя ученика">
      <input class="form-control" v-model="webPhone" placeholder="Телефон, например +7 999 123-45-67" autocomplete="off" inputmode="tel">
      <input class="form-control" v-model="webNoteText" placeholder="Заметка (необязательно)">
      <button type="submit" class="btn btn-primary" :disabled="busy || !webName.trim() || !webPhone.trim()">Добавить</button>
    </form>
    <p class="text-body-secondary mt-2 mb-2">Ученик войдёт в браузере по телефону и паролю, без Telegram.</p>
    <p v-if="webNote" class="mb-0" :class="webNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ webNote.text }}</p>
    </div>
    <!-- Выданные логин/пароль — остров, симметрично ParentsView: каждый блок
         контента — отдельный остров (решение диспетчера сверх строки артефакта). -->
    <div v-if="creds" class="island mt-3">
      <p class="mb-2">Вход для ученика «{{ creds.name }}»: передайте ему логин и пароль. Пароль показывается один раз.</p>
      <div class="input-group mb-2">
        <span class="input-group-text">Логин</span>
        <input class="form-control" readonly :value="creds.login" @focus="selectAll">
        <button type="button" class="btn btn-outline-secondary" @click="copyCreds(creds.login)">Скопировать</button>
      </div>
      <div class="input-group">
        <span class="input-group-text">Пароль</span>
        <input class="form-control" readonly :value="creds.password" @focus="selectAll">
        <button type="button" class="btn btn-outline-secondary" @click="copyCreds(creds.password)">Скопировать</button>
      </div>
      <p v-if="credsCopyNote" class="mt-2 mb-0" :class="credsCopyNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ credsCopyNote.text }}</p>
    </div>
  </main>
</template>
