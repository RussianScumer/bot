<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { count, dates, dayOf, mondayOf } from '../format'
import { haptic, inTelegram, useMainButton } from '../telegram'
import SlotPicker from '../components/SlotPicker.vue'
import BackLink from '../components/BackLink.vue'
import type { Booked, BookingChecked, DateStr, DateTimeStr, Group, Slots, Student, Who } from '../types'

type Note = { text: string; ok: boolean }
type Person = { who: Who; label: string }

const REPEATS = [1, 4, 8, 12]
const DAYS_AHEAD = 14 // только для текста: сервер сам берёт 14 дней

const router = useRouter()

function repeatLabel(w: number): string {
  return w === 1 ? 'Разово' : count(w, ['неделя', 'недели', 'недель'])
}

// Кого записывать: ученики, затем группы.
const students = ref<Student[] | null>(null)
const groups = ref<Group[] | null>(null)
const peopleError = ref<string | null>(null)

async function loadPeople(): Promise<void> {
  peopleError.value = null
  try {
    const [s, g] = await Promise.all([api.students(), api.groups()])
    students.value = s
    groups.value = g
  } catch (err) {
    peopleError.value = errorText(err)
  }
}
loadPeople()

const people = computed<Person[]>(() => [
  ...(students.value ?? []).map((s): Person => ({ who: { kind: 'student', id: s.id }, label: s.name })),
  ...(groups.value ?? []).map((g): Person => ({ who: { kind: 'group', id: g.id }, label: g.name })),
])

// Выбор.
const who = ref<Who | null>(null)
const whoLabel = ref('')
const start = ref<DateTimeStr | null>(null)
const weeks = ref<number | null>(null)

function pickWho(p: Person): void {
  who.value = p.who
  whoLabel.value = p.label
}

function isWho(p: Person): boolean {
  return who.value?.kind === p.who.kind && who.value.id === p.who.id
}

// Свободное время. Сетка зависит от длительности выбранного владельца.
const slots = ref<Slots | null>(null)
const slotsError = ref<string | null>(null)
let slotsSeq = 0

async function loadSlots(): Promise<void> {
  const my = ++slotsSeq
  slotsError.value = null
  const w = who.value
  try {
    const res = await api.slots(w ?? undefined)
    if (my === slotsSeq) slots.value = res
  } catch (err) {
    if (my === slotsSeq) slotsError.value = errorText(err)
  }
}
loadSlots()

// Проверка: запускается при каждом изменении выбора, устаревший ответ не показываем.
const checked = ref<BookingChecked | null>(null)
const checkError = ref<string | null>(null)
const checking = ref(false)
let seq = 0

async function runCheck(): Promise<void> {
  const my = ++seq
  checked.value = null
  checkError.value = null
  const w = who.value
  const s = start.value
  const k = weeks.value
  if (!w || !s || k === null) {
    checking.value = false
    return
  }
  checking.value = true
  try {
    const res = await api.checkBooking({ who: w, start: s, weeks: k })
    if (my === seq) checked.value = res
  } catch (err) {
    if (my === seq) checkError.value = errorText(err)
  } finally {
    if (my === seq) checking.value = false
  }
}

const lines = computed<string[]>(() => {
  const c = checked.value
  if (!c) return []
  const head = `${c.title}: ${c.summary}`
  if (c.taken.length === 0) return [head, 'Создать?']
  if (c.free.length === 0) return [head, 'Это время занято']
  return [head, `Заняты: ${dates(c.taken)}`, `Свободны ${c.free.length} из ${c.starts.length}`]
})

// Создание.
const note = ref<Note | null>(null)
const committing = ref(false)
const done = ref<{ monday: DateStr } | null>(null)

watch([who, start, weeks], () => {
  if (done.value) return
  note.value = null
  runCheck()
})

// Смена цели меняет сетку: сбрасываем выбранное начало и грузим заново;
// устаревший ответ не показываем (slotsSeq).
watch(who, () => {
  start.value = null
  slots.value = null
  loadSlots()
})

function doneText(kind: Who['kind'], title: string, b: Booked): string {
  const one = b.lesson_ids.length === 1
  const head =
    kind === 'student'
      ? one ? 'Урок добавлен.' : 'Уроки добавлены.'
      : one ? 'Занятие добавлено.' : 'Занятия добавлены.'
  const tail = kind === 'student' && !b.delivered ? '\nУченику сообщение не доставлено' : ''
  return `${head} ${title}: ${b.summary}${tail}`
}

async function commit(): Promise<void> {
  const c = checked.value
  const w = who.value
  const s = start.value
  const k = weeks.value
  if (committing.value || !c || c.free.length === 0 || !w || !s || k === null) return
  committing.value = true
  try {
    const b = await api.book({ who: w, start: s, weeks: k, skip_taken: c.taken.length > 0 })
    done.value = { monday: mondayOf(dayOf(c.free[0])) }
    note.value = { text: doneText(w.kind, c.title, b), ok: true }
    haptic('success')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
    await runCheck()
  } finally {
    committing.value = false
  }
}

const mainText = computed(() => {
  if (done.value) return 'К неделе'
  const c = checked.value
  return c && c.taken.length > 0 && c.free.length > 0 ? 'Создать только свободные' : 'Создать'
})
const mainEnabled = computed(
  () => done.value !== null || (!committing.value && checked.value !== null && checked.value.free.length > 0),
)

async function onMain(): Promise<void> {
  if (done.value) await router.replace({ name: 'week', params: { monday: done.value.monday } })
  else await commit()
}

useMainButton(mainText, onMain, mainEnabled)
const telegram = inTelegram()
</script>

<template>
  <main class="book container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'week' }" /></nav>
    <h1 class="h4 mb-3">Записать</h1>
    <p v-if="done && note" class="note mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>

    <fieldset v-if="!done" class="border-0 p-0 m-0" :disabled="committing">
      <h2 class="h6 text-uppercase mt-4 mb-2">Кого записать?</h2>
      <p v-if="!(students && groups) && !peopleError" class="text-body-secondary mb-2">Загрузка…</p>
      <template v-if="peopleError">
        <p class="alert alert-danger mb-2">{{ peopleError }}</p>
        <button type="button" class="btn btn-outline-danger btn-sm" @click="loadPeople">Повторить</button>
      </template>
      <template v-if="students && groups">
        <template v-if="people.length === 0">
          <p class="text-body-secondary mb-2">Учеников пока нет</p>
          <RouterLink :to="{ name: 'students' }" class="btn btn-outline-secondary">Добавить ученика</RouterLink>
        </template>
        <div v-else class="island d-flex flex-wrap gap-2 my-2">
          <button
            v-for="p in people"
            :key="p.who.kind + p.who.id"
            type="button"
            class="btn btn-outline-primary"
            :class="{ active: isWho(p) }"
            :aria-pressed="isWho(p)"
            @click="pickWho(p)"
          >
            <i v-if="p.who.kind === 'group'" class="bi bi-people" aria-hidden="true"></i> {{ p.label }}
          </button>
        </div>
      </template>

      <!-- «Когда?» — остров целиком даёт корень SlotPicker; своей обёртки здесь
           нет (второй остров поверх острова запрещён), заголовок и статусы снаружи. -->
      <template v-if="who">
        <h2 class="h6 text-uppercase mt-4 mb-2">Когда?</h2>
        <p v-if="!slots && !slotsError" class="text-body-secondary mb-2">Загрузка…</p>
        <template v-if="slotsError">
          <p class="alert alert-danger mb-2">{{ slotsError }}</p>
          <button type="button" class="btn btn-outline-danger btn-sm" @click="loadSlots">Повторить</button>
        </template>
        <template v-if="slots">
          <p v-if="slots.days.length === 0" class="text-body-secondary mb-2">
            {{ whoLabel }}: в ближайшие {{ DAYS_AHEAD }} дней свободного времени нет
          </p>
          <SlotPicker v-else v-model="start" :slots="slots" />
        </template>
      </template>

      <template v-if="who && start">
        <h2 class="h6 text-uppercase mt-4 mb-2">Повторять?</h2>
        <div class="island d-flex flex-wrap gap-2 my-2">
          <button
            v-for="w in REPEATS"
            :key="w"
            type="button"
            class="btn btn-outline-primary"
            :class="{ active: weeks === w }"
            :aria-pressed="weeks === w"
            @click="weeks = w"
          >
            {{ repeatLabel(w) }}
          </button>
        </div>
      </template>
    </fieldset>

    <template v-if="!done">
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
      v-if="!telegram && (done || checked)"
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
