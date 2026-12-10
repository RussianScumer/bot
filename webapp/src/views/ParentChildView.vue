<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, ApiError, downloadQr, errorText, openFile, saveFile, useNativeLessonDownload } from '../api'
import { count, date, moment, scoreText, sizeText, statusBadge, statusLabel } from '../format'
import BackLink from '../components/BackLink.vue'
import ReceiptUpload from '../components/ReceiptUpload.vue'
import type {
  Assignment, Child, FileItem, FileSource, Lesson, ParentHomeworkItem, PaymentsBanner, StudentComment, WorkItem,
} from '../types'

type Tab = 'lessons' | 'homework' | 'tests' | 'notes' | 'payments'
const TABS: { id: Tab; title: string }[] = [
  { id: 'lessons', title: 'Занятия' },
  { id: 'homework', title: 'ДЗ' },
  { id: 'tests', title: 'Тесты' },
  { id: 'notes', title: 'Заметки' },
  { id: 'payments', title: 'Оплаты' },
]

const route = useRoute()
const router = useRouter()
const childId = computed(() => Number(route.params.id))
// Активная вкладка — в query: возврат из карточки урока/теста попадает на нужную.
const tab = computed<Tab>(() => {
  const q = route.query.tab
  return q === 'homework' || q === 'tests' || q === 'notes' || q === 'payments' ? q : 'lessons'
})
function openTab(t: Tab): void {
  void router.replace({ query: { ...route.query, tab: t } })
}

const child = ref<Child | null>(null)
const childError = ref<string | null>(null)
const lessons = ref<Lesson[] | null>(null)
const lessonsError = ref<string | null>(null)
const homework = ref<ParentHomeworkItem[] | null>(null)
const homeworkError = ref<string | null>(null)
const tests = ref<Assignment[] | null>(null)
const testsError = ref<string | null>(null)
const comments = ref<StudentComment[] | null>(null)
const commentsError = ref<string | null>(null)
// Баннер оплат ребёнка: null — вкладка ещё не загружена (ленивая загрузка, как у остальных).
const payments = ref<PaymentsBanner | null>(null)
const paymentsError = ref<string | null>(null)
// Открытие/скачивание файла: один запрос за раз, ошибка под списком ДЗ.
const busy = ref(false)
const fileError = ref<string | null>(null)

// Номер запроса: ответ про прежнего ребёнка не перекрывает нового (образец LessonView).
let seq = 0

// Так же, как в боте: у группового урока после времени идёт название
function line(l: Lesson): string {
  return l.group_id !== null ? `${moment(l.start)} ${l.title}` : moment(l.start)
}

// QR-превью баннера оплат: blob с подписью → object URL; plain src="/api/..." в TMA не откроется.
const qrSrc = ref<string | null>(null)
const qrError = ref<string | null>(null)
// Номер запроса превью: ответ про прежний QR или прежнего ребёнка не перекрывает новый.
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
  if (payments.value === null || payments.value.details.qr_url === null) {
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

async function loadLessons(): Promise<void> {
  const my = seq
  lessonsError.value = null
  try {
    const res = await api.parentLessons(childId.value)
    if (my === seq) lessons.value = res.lessons
  } catch (err) {
    if (my === seq) lessonsError.value = errorText(err)
  }
}

async function loadHomework(): Promise<void> {
  const my = seq
  homeworkError.value = null
  try {
    const res = await api.parentHomework(childId.value)
    if (my === seq) homework.value = res.items
  } catch (err) {
    if (my === seq) homeworkError.value = errorText(err)
  }
}

async function loadTests(): Promise<void> {
  const my = seq
  testsError.value = null
  try {
    const res = await api.parentTests(childId.value)
    if (my === seq) tests.value = res.tests
  } catch (err) {
    if (my === seq) testsError.value = errorText(err)
  }
}

async function loadComments(): Promise<void> {
  const my = seq
  commentsError.value = null
  try {
    const res = await api.parentComments(childId.value)
    if (my === seq) comments.value = res.comments
  } catch (err) {
    if (my === seq) commentsError.value = errorText(err)
  }
}

async function loadPayments(): Promise<void> {
  const my = seq
  paymentsError.value = null
  try {
    const res = await api.parentPayments(childId.value)
    if (my !== seq) return
    payments.value = res
    await loadQr()
  } catch (err) {
    if (my === seq) paymentsError.value = errorText(err)
  }
}

// Ленивая загрузка: только если данных ещё нет и не было ошибки; иначе — кнопка «Повторить».
function loadTab(t: Tab): Promise<void> {
  if (t === 'lessons' && lessons.value === null && lessonsError.value === null) return loadLessons()
  if (t === 'homework' && homework.value === null && homeworkError.value === null) return loadHomework()
  if (t === 'tests' && tests.value === null && testsError.value === null) return loadTests()
  if (t === 'notes' && comments.value === null && commentsError.value === null) return loadComments()
  if (t === 'payments' && payments.value === null && paymentsError.value === null) return loadPayments()
  return Promise.resolve()
}

// Имя ребёнка — из списка детей (список мал, один запрос), затем активная вкладка.
async function init(): Promise<void> {
  const my = seq
  childError.value = null
  try {
    const res = await api.parentChildren()
    if (my !== seq) return
    const found = res.children.find((c) => c.id === childId.value)
    if (!found) {
      childError.value = 'Ученик не найден'
      return
    }
    child.value = found
    await loadTab(tab.value)
  } catch (err) {
    if (my === seq) childError.value = errorText(err)
  }
}

watch(childId, () => {
  seq++
  child.value = null
  childError.value = null
  lessons.value = null
  lessonsError.value = null
  homework.value = null
  homeworkError.value = null
  tests.value = null
  testsError.value = null
  comments.value = null
  commentsError.value = null
  payments.value = null
  paymentsError.value = null
  qrError.value = null
  qrSeq++
  setQrSrc(null)
  fileError.value = null
  void init()
}, { immediate: true })

watch(tab, (t) => {
  if (child.value !== null) void loadTab(t)
})

onUnmounted(() => {
  disposed = true
  qrSeq++
  setQrSrc(null)
})

// Файлы ДЗ: source передаётся явно — задание 'homework', работы 'works'.
async function open(source: FileSource, item: FileItem | WorkItem): Promise<void> {
  if (busy.value) return
  busy.value = true
  fileError.value = null
  try {
    await openFile(source, item.id, item.filename)
  } catch (err) {
    fileError.value = errorText(err)
    if (err instanceof ApiError && err.status === 422) await loadHomework()
  } finally {
    busy.value = false
  }
}

async function save(source: FileSource, item: FileItem | WorkItem): Promise<void> {
  if (busy.value) return
  busy.value = true
  fileError.value = null
  try {
    await saveFile(source, item.id, item.filename)
  } catch (err) {
    fileError.value = errorText(err)
    if (err instanceof ApiError && err.status === 422) await loadHomework()
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <main class="parent-child container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'parent-children' }" label="Мои дети" /></nav>
    <template v-if="child">
      <h1 class="h4 mb-3">{{ child.name }}</h1>
      <!-- Вкладки карточки ребёнка — островная панель (.island-nav, вариант вкладок
           §4.12 main.scss): семантика вкладок и query-переключение сохранены. -->
      <ul class="nav nav-tabs island-nav mb-3">
        <li v-for="t in TABS" :key="t.id" class="nav-item">
          <button type="button" class="nav-link" :class="{ active: tab === t.id }" @click="openTab(t.id)">{{ t.title }}</button>
        </li>
      </ul>
      <template v-if="tab === 'lessons'">
        <p v-if="lessons === null && lessonsError === null" class="text-body-secondary">Загрузка…</p>
        <template v-if="lessonsError !== null">
          <p class="alert alert-danger mb-2">{{ lessonsError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadLessons">Повторить</button>
        </template>
        <p v-if="lessons !== null && lessons.length === 0" class="text-body-secondary">Уроков пока нет</p>
        <ul v-if="lessons !== null && lessons.length > 0" class="list-group">
          <li v-for="l in lessons" :key="l.id" class="list-group-item">
            <div class="d-flex flex-wrap justify-content-between align-items-center gap-2">
              <span>{{ line(l) }}</span>
              <span v-if="l.attendance === 'attended'" class="text-nowrap"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> был</span>
              <span v-else-if="l.attendance === 'absent'" class="text-nowrap"><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> пропустил</span>
            </div>
            <RouterLink :to="{ name: 'lesson', params: { id: l.id }, query: { child: childId } }" class="btn btn-outline-secondary btn-sm mt-2">Открыть</RouterLink>
          </li>
        </ul>
      </template>
      <template v-if="tab === 'homework'">
        <p v-if="homework === null && homeworkError === null" class="text-body-secondary">Загрузка…</p>
        <template v-if="homeworkError !== null">
          <p class="alert alert-danger mb-2">{{ homeworkError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadHomework">Повторить</button>
        </template>
        <p v-if="homework !== null && homework.length === 0" class="text-body-secondary">Домашних заданий пока нет</p>
        <ul v-if="homework !== null && homework.length > 0" class="list-group">
          <li v-for="item in homework" :key="item.lesson.id" class="list-group-item">
            <p class="mb-1">{{ line(item.lesson) }}</p>
            <p v-if="item.lesson.homework_due !== null" class="mb-1"><i class="bi bi-clock" aria-hidden="true"></i> Срок ДЗ: {{ moment(item.lesson.homework_due) }}</p>
            <!-- Факт сдачи («Готово») именно этого ребёнка; прикреплённые работы — отдельный блок ниже. -->
            <p class="mb-1">
              <template v-if="item.lesson.homework_submitted"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> ДЗ сдано</template>
              <template v-else><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> ДЗ не сдано</template>
            </p>
            <template v-if="item.homework.length > 0">
              <h3 class="h6 mt-2 mb-1"><i class="bi bi-pencil-square" aria-hidden="true"></i> Задано</h3>
              <ul class="list-group">
                <li v-for="f in item.homework" :key="f.id" class="list-group-item">
                  <p v-if="f.kind === 'text' || f.kind === 'board'" class="mb-0 text-break" style="white-space: pre-wrap">{{ f.text }}<span v-if="f.kind === 'board'" class="badge text-bg-secondary ms-2">На доске</span></p>
                  <template v-else>
                    <p class="mb-0 text-break">
                      {{ f.filename ?? 'файл' }}
                      <span v-if="f.size !== null" class="text-body-secondary"> · {{ sizeText(f.size) }}</span>
                    </p>
                    <p v-if="f.needs_web_upload" class="small text-body-secondary mt-2 mb-0">Файл пока недоступен. Отправителю нужно загрузить его через сайт.</p>
                    <div v-else-if="f.url !== null" class="d-flex flex-wrap gap-2 mt-2">
                      <button v-if="!useNativeLessonDownload(f.size)" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="open('homework', f)">Открыть</button>
                      <a v-if="useNativeLessonDownload(f.size)" class="btn btn-outline-secondary btn-sm" :href="f.url">Скачать</a>
                      <button v-else type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="save('homework', f)">Скачать</button>
                    </div>
                  </template>
                </li>
              </ul>
            </template>
            <p v-else class="text-body-secondary small mb-1">Задания нет</p>
            <template v-if="item.works.length > 0">
              <h3 class="h6 mt-2 mb-1"><i class="bi bi-inbox" aria-hidden="true"></i> Сдано</h3>
              <ul class="list-group">
                <li v-for="w in item.works" :key="w.id" class="list-group-item">
                  <p v-if="w.kind === 'text'" class="mb-0 text-break" style="white-space: pre-wrap">{{ w.text }}</p>
                  <template v-else>
                    <p class="mb-0 text-break">
                      {{ w.filename ?? 'файл' }}
                      <span v-if="w.size !== null" class="text-body-secondary"> · {{ sizeText(w.size) }}</span>
                    </p>
                    <p v-if="w.needs_web_upload" class="small text-body-secondary mt-2 mb-0">Файл пока недоступен. Отправителю нужно загрузить его через сайт.</p>
                    <div v-else-if="w.url !== null" class="d-flex flex-wrap gap-2 mt-2">
                      <button v-if="!useNativeLessonDownload(w.size)" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="open('works', w)">Открыть</button>
                      <a v-if="useNativeLessonDownload(w.size)" class="btn btn-outline-secondary btn-sm" :href="w.url">Скачать</a>
                      <button v-else type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="save('works', w)">Скачать</button>
                    </div>
                  </template>
                  <p v-if="w.comment !== null" class="mb-0 mt-2 text-break" style="white-space: pre-wrap"><i class="bi bi-chat-left-text" aria-hidden="true"></i> {{ w.comment }}</p>
                </li>
              </ul>
            </template>
            <p v-else class="text-body-secondary small mb-0">Не сдано</p>
          </li>
        </ul>
        <p v-if="fileError !== null" class="text-danger-emphasis mt-2 mb-0">{{ fileError }}</p>
      </template>
      <template v-if="tab === 'tests'">
        <p v-if="tests === null && testsError === null" class="text-body-secondary">Загрузка…</p>
        <template v-if="testsError !== null">
          <p class="alert alert-danger mb-2">{{ testsError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadTests">Повторить</button>
        </template>
        <p v-if="tests !== null && tests.length === 0" class="text-body-secondary">Тестов пока нет</p>
        <ul v-if="tests !== null && tests.length > 0" class="list-group">
          <li v-for="t in tests" :key="t.id" class="list-group-item">
            <div class="d-flex flex-wrap align-items-center gap-2">
              <span class="fw-semibold">{{ t.title }}</span>
              <span class="badge" :class="statusBadge(t.status)">{{ statusLabel(t.status) }}</span>
            </div>
            <p class="text-body-secondary small mb-2 mt-1">
              <template v-if="t.lesson_start">к уроку {{ moment(t.lesson_start) }} · </template>
              назначен {{ moment(t.created_at) }}
            </p>
            <p v-if="scoreText(t.auto_score, t.auto_total)" class="small mb-1">Баллы: {{ scoreText(t.auto_score, t.auto_total) }}</p>
            <p v-if="t.grade" class="small mb-1">Оценка: {{ t.grade }}</p>
            <p v-if="t.comment" class="small mb-1 text-break" style="white-space: pre-wrap"><i class="bi bi-chat-left-text" aria-hidden="true"></i> {{ t.comment }}</p>
            <RouterLink v-if="t.status !== 'assigned'" :to="{ name: 'test-take', params: { assignmentId: t.id }, query: { child: childId } }" class="btn btn-outline-secondary btn-sm">Открыть</RouterLink>
          </li>
        </ul>
      </template>
      <template v-if="tab === 'notes'">
        <p v-if="comments === null && commentsError === null" class="text-body-secondary">Загрузка…</p>
        <template v-if="commentsError !== null">
          <p class="alert alert-danger mb-2">{{ commentsError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadComments">Повторить</button>
        </template>
        <p v-if="comments !== null && comments.length === 0" class="text-body-secondary">Заметок пока нет</p>
        <ul v-if="comments !== null && comments.length > 0" class="list-group">
          <li v-for="c in comments" :key="c.id" class="list-group-item">
            <div class="small text-body-secondary">{{ moment(c.created_at) }}</div>
            <div class="text-break" style="white-space: pre-wrap">{{ c.text }}</div>
          </li>
        </ul>
      </template>
      <template v-if="tab === 'payments'">
        <p v-if="payments === null && paymentsError === null" class="text-body-secondary">Загрузка…</p>
        <template v-if="paymentsError !== null">
          <p class="alert alert-danger mb-2">{{ paymentsError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadPayments">Повторить</button>
        </template>
        <p v-if="payments !== null && payments.payment === null" class="text-body-secondary">Неоплаченных счетов нет</p>
        <section v-if="payments !== null && payments.payment !== null" class="alert alert-warning">
          <p class="mb-2">Пора оплатить: {{ count(payments.payment.lessons, ['занятие', 'занятия', 'занятий']) }}, {{ payments.payment.amount }} ₽, до {{ date(payments.payment.due) }}</p>
          <p class="mb-2 small">Оплатите не позднее чем за 24 часа до занятия</p>
          <p v-if="payments.details.phone !== null" class="mb-2">Телефон для перевода: {{ payments.details.phone }}</p>
          <template v-if="payments.details.qr_url !== null">
            <img v-if="qrSrc" :src="qrSrc" alt="QR-код для оплаты" class="img-fluid rounded border" style="max-width: 280px">
            <p v-else-if="qrError" class="text-danger-emphasis mb-2">{{ qrError }}</p>
            <p v-else class="text-body-secondary mb-2">Загрузка QR…</p>
          </template>
          <ReceiptUpload :payment-id="payments.payment.id" :receipt-sent="payments.receipt_sent" @uploaded="loadPayments" />
        </section>
      </template>
    </template>
    <p v-else-if="childError === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="childError !== null">
      <p class="alert alert-danger mb-2">{{ childError }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="init">Повторить</button>
    </template>
  </main>
</template>
