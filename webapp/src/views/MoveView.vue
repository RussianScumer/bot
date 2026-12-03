<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { dates, moment } from '../format'
import { haptic, inTelegram, useMainButton } from '../telegram'
import SlotPicker from '../components/SlotPicker.vue'
import BackLink from '../components/BackLink.vue'
import RoleNav from '../components/RoleNav.vue'
import { useSessionStore } from '../stores/session'
import type { DateTimeStr, Lesson, MoveChecked, Moved, Slots } from '../types'

type Note = { text: string; ok: boolean }

const DAYS_AHEAD = 14 // только для текста: сервер сам берёт 14 дней

const route = useRoute()
const router = useRouter()
const session = useSessionStore()
const id = computed(() => Number(route.params.id))

// Урок.
const lesson = ref<Lesson | null>(null)
const lessonError = ref<string | null>(null)
const wholeSeries = ref<boolean | null>(null)
const slots = ref<Slots | null>(null)
const slotsError = ref<string | null>(null)
const start = ref<DateTimeStr | null>(null)
const checked = ref<MoveChecked | null>(null)
const checkError = ref<string | null>(null)
const checking = ref(false)
const note = ref<Note | null>(null)
const committing = ref(false)
const done = ref(false)

const locked = computed(() => lesson.value?.locked ?? null)

// Номер запроса: ответ про прежний урок не перекрывает новый.
let lessonSeq = 0

async function loadLesson(): Promise<void> {
  const my = ++lessonSeq
  lessonError.value = null
  try {
    const card = await api.lesson(id.value)
    if (my !== lessonSeq) return
    lesson.value = card.lesson
    // Разовый урок: вопроса «какие переносить» нет.
    if (card.lesson.series_id === null) wholeSeries.value = false
  } catch (err) {
    if (my === lessonSeq) lessonError.value = errorText(err)
  }
}

watch(
  id,
  () => {
    lesson.value = null
    lessonError.value = null
    wholeSeries.value = null
    slots.value = null
    slotsError.value = null
    start.value = null
    checked.value = null
    checkError.value = null
    checking.value = false
    note.value = null
    committing.value = false
    done.value = false
    loadLesson()
  },
  { immediate: true },
)

// Свободное время для переноса.
let slotsSeq = 0

async function loadSlots(): Promise<void> {
  const my = ++slotsSeq
  slots.value = null
  slotsError.value = null
  if (wholeSeries.value === null || locked.value !== null || !lesson.value) return
  try {
    const res = await api.moveSlots(id.value, wholeSeries.value)
    if (my === slotsSeq) slots.value = res
  } catch (err) {
    if (my === slotsSeq) slotsError.value = errorText(err)
  }
}

watch(wholeSeries, () => {
  start.value = null
  loadSlots()
})

// Проверка: запускается при каждом изменении выбора, устаревший ответ не показываем.
let seq = 0

async function runCheck(): Promise<void> {
  const my = ++seq
  checked.value = null
  checkError.value = null
  const s = start.value
  const w = wholeSeries.value
  if (s === null || w === null) {
    checking.value = false
    return
  }
  checking.value = true
  try {
    const res = await api.checkMove(id.value, { start: s, whole_series: w })
    if (my === seq) checked.value = res
  } catch (err) {
    if (my === seq) checkError.value = errorText(err)
  } finally {
    if (my === seq) checking.value = false
  }
}

watch([start, wholeSeries], () => {
  if (done.value) return
  note.value = null
  runCheck()
})

const lines = computed<string[]>(() => {
  const c = checked.value
  if (!c) return []
  const head = `${c.title}: ${c.summary}`
  if (c.taken.length === 0) return [head, 'Перенести?']
  if (c.free.length === 0) return [head, 'Это время занято']
  return [
    head,
    `Заняты: ${dates(c.taken.map((m) => m.to))}`,
    `Свободны ${c.free.length} из ${c.moves.length}, остальные останутся на прежнем времени`,
  ]
})

function doneText(c: MoveChecked, m: Moved): string {
  const head = c.whole_series && c.moves.length > 1 ? 'Уроки перенесены.' : 'Урок перенесён.'
  const tail = m.delivered ? '' : '\nУченику сообщение не доставлено'
  return `${head} ${c.title}: ${m.summary}${tail}`
}

async function commit(): Promise<void> {
  const c = checked.value
  const s = start.value
  const w = wholeSeries.value
  if (committing.value || !c || c.free.length === 0 || s === null || w === null) return
  committing.value = true
  try {
    const m = await api.move(id.value, { start: s, whole_series: w, skip_taken: c.taken.length > 0 })
    done.value = true
    note.value = { text: doneText(c, m), ok: true }
    haptic('success')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
    await runCheck()
  } finally {
    committing.value = false
  }
}

// Закрытый урок или успешный перенос: единственное действие — вернуться к уроку.
const leaving = computed(() => done.value || locked.value !== null)
const mainText = computed(() => {
  if (leaving.value) return 'К уроку'
  const c = checked.value
  return c && c.taken.length > 0 && c.free.length > 0 ? 'Перенести только свободные' : 'Перенести'
})
const mainEnabled = computed(
  () => leaving.value || (!committing.value && checked.value !== null && checked.value.free.length > 0),
)

async function onMain(): Promise<void> {
  if (leaving.value) await router.replace({ name: 'lesson', params: { id: id.value } })
  else await commit()
}

useMainButton(mainText, onMain, mainEnabled)
const telegram = inTelegram()
</script>

<template>
  <main class="move container py-3">
    <RoleNav v-if="session.isTutor" />
    <nav v-else class="mb-3"><BackLink :to="{ name: 'lesson', params: { id } }" /></nav>
    <h1 class="h4 mb-3">Перенос урока</h1>
    <p v-if="!lesson && !lessonError" class="text-body-secondary mb-2">Загрузка…</p>
    <template v-if="lessonError">
      <p class="alert alert-danger mb-2">{{ lessonError }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="loadLesson">Повторить</button>
    </template>
    <p v-if="lesson" class="mb-2">{{ lesson.title }}, {{ moment(lesson.start) }}</p>
    <p v-if="lesson && locked" class="text-body-secondary mb-2">{{ locked }}</p>
    <p v-if="done && note" class="note mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>

    <fieldset v-if="lesson && !locked && !done" class="border-0 p-0 m-0" :disabled="committing">
      <template v-if="lesson.series_id !== null">
        <h2 class="h6 text-uppercase mt-4 mb-2">Какие уроки перенести?</h2>
        <!-- Ряд чипов серии — остров, как «Повторять?» в BookView. -->
        <div class="island d-flex flex-wrap gap-2 my-2">
          <button type="button" class="btn btn-outline-primary" :class="{ active: wholeSeries === false }" :aria-pressed="wholeSeries === false" @click="wholeSeries = false">
            Только этот
          </button>
          <button type="button" class="btn btn-outline-primary" :class="{ active: wholeSeries === true }" :aria-pressed="wholeSeries === true" @click="wholeSeries = true">
            Этот и следующие
          </button>
        </div>
      </template>

      <!-- «Когда?» — остров целиком даёт корень SlotPicker; обёртка вокруг него
           не нужна (второй остров поверх острова запрещён), статусы снаружи. -->
      <template v-if="wholeSeries !== null">
        <h2 class="h6 text-uppercase mt-4 mb-2">Когда?</h2>
        <p v-if="wholeSeries" class="text-body-secondary mb-2">Следующие уроки серии сдвинутся так же.</p>
        <p v-if="!slots && !slotsError" class="text-body-secondary mb-2">Загрузка…</p>
        <template v-if="slotsError">
          <p class="alert alert-danger mb-2">{{ slotsError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadSlots">Повторить</button>
        </template>
        <template v-if="slots">
          <p v-if="slots.days.length === 0" class="text-body-secondary mb-2">
            {{ lesson.title }}: в ближайшие {{ DAYS_AHEAD }} дней свободного времени нет
          </p>
          <SlotPicker v-else :key="String(wholeSeries)" v-model="start" :slots="slots" />
        </template>
      </template>
    </fieldset>

    <template v-if="lesson && !locked && !done">
      <p v-if="note && !note.ok" class="note text-danger-emphasis mb-2">{{ note.text }}</p>
      <p v-if="checking" class="text-body-secondary mb-2">Проверяю…</p>
      <template v-if="checkError">
        <p class="alert alert-danger mb-2">{{ checkError }}</p>
        <button type="button" class="btn btn-outline-danger btn-sm" @click="runCheck">Повторить</button>
      </template>
      <section v-if="checked" class="confirm card card-body gap-1 mt-3">
        <p v-for="line in lines" :key="line" class="mb-0">{{ line }}</p>
      </section>
    </template>

    <button
      v-if="!telegram && (leaving || checked)"
      type="button"
      class="btn btn-primary w-100 mt-3"
      :disabled="!mainEnabled"
      @click="onMain"
    >
      {{ mainText }}
    </button>
  </main>
</template>

<style scoped>
fieldset {
  min-width: 0;
}
.note {
  white-space: pre-line;
}
</style>
