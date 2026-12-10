<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, errorText } from '../api'
import {
  addDays, count, date, dayButton, dayOf, mondayOf, paymentBadge, paymentLabel, time,
  weekdayName, weekdayShort,
} from '../format'
import RoleNav from '../components/RoleNav.vue'
import WeekTimetable from '../components/WeekTimetable.vue'
import { useSessionStore } from '../stores/session'
import { readWeekMode, writeWeekMode, type CalendarMode } from '../viewState'
import type { DateStr, Lesson, Week } from '../types'

const route = useRoute()
const router = useRouter()
const session = useSessionStore()

const week = ref<Week | null>(null)
const error = ref<string | null>(null)
const heading = ref<HTMLHeadingElement | null>(null)
// Одноразовая метка «фокус после регистрации»: снимаем её на монтировании, до
// первого запроса, чтобы поздний ответ или уход со страницы не переносили фокус
// на другой экран и не оставляли метку в записи истории. Фокус обещан только
// исходному адресу регистрации: смена недели или маршрута до ответа отменяет его.
let pendingFocusPath: string | null = window.history.state?.focusWeekHeading === true
  ? route.fullPath
  : null
if (pendingFocusPath !== null) {
  window.history.replaceState({ ...window.history.state, focusWeekHeading: false }, '')
}
// Выбранный день календаря; при загрузке другой недели выбирается заново.
const selected = ref<DateStr | null>(null)
// Вид недели: агенда — по умолчанию, календарь — альтернативный вид той же недели.
// Режим помнится на аккаунт: возврат на «Неделю» не сбрасывает вид.
const mode = ref<CalendarMode>(readWeekMode(session.me?.id ?? 0) ?? 'list')
watch(mode, (value) => writeWeekMode(session.me?.id ?? 0, value))

const param = () => {
  const p = route.params.monday
  return typeof p === 'string' && p ? p : undefined
}

// Номер запроса: медленный ответ про старую неделю не затирает новый.
let seq = 0

// Смена маршрута или недели отменяет ещё не выполненный фокус: он относится
// к экрану, на который пришла регистрация, а не к следующему.
watch(() => route.fullPath, (path) => {
  if (pendingFocusPath !== null && path !== pendingFocusPath) pendingFocusPath = null
})

// День по умолчанию: на текущей неделе — сегодня, на прошедшей или будущей —
// первый день с уроками, пустая неделя — понедельник.
function defaultSelection(w: Week): DateStr {
  if (w.monday === mondayOf(w.today)) return w.today
  const last = addDays(w.monday, 6)
  const occupied = w.lessons
    .map((l) => dayOf(l.start))
    .filter((day) => day >= w.monday && day <= last)
    .sort()
  return occupied[0] ?? w.monday
}

async function load(): Promise<void> {
  const my = ++seq
  const target = route.fullPath
  // Фокус после регистрации — только этому адресу; уход на другую неделю
  // отменяет его до запроса, даже если пользователь успеет вернуться.
  if (pendingFocusPath !== null && pendingFocusPath !== target) pendingFocusPath = null
  error.value = null
  try {
    const w = await api.week(param())
    if (my !== seq) return
    week.value = w
    // Новая неделя — новый выбор; повторный ответ по той же неделе выбор не сбивает.
    if (selected.value === null || selected.value < w.monday || selected.value > addDays(w.monday, 6)) {
      selected.value = defaultSelection(w)
    }
    // После регистрации курсор переходит на заголовок расписания; обычный вход
    // на «Неделю» фокус не двигает. Ответ относится к тому же маршруту, а метка
    // снимается только после await и повторной проверки: смена маршрута, недели
    // или ответ новой загрузки за время nextTick отменяет фокус, а
    // размонтированный заголовок не фокусится.
    if (pendingFocusPath === target) {
      await nextTick()
      if (my === seq && route.fullPath === target && pendingFocusPath === target) {
        pendingFocusPath = null
        heading.value?.focus()
      }
    }
  } catch (err) {
    if (my === seq) error.value = errorText(err)
  }
}

watch(() => route.params.monday, load, { immediate: true })

interface Day {
  day: DateStr
  lessons: Lesson[]
  markers: number
}

// Группировка уроков по дням, как в week_screen бота.
const lessonsByDay = computed(() => {
  const out = new Map<DateStr, Lesson[]>()
  for (const l of week.value?.lessons ?? []) {
    const day = dayOf(l.start)
    const list = out.get(day)
    if (list) list.push(l)
    else out.set(day, [l])
  }
  return out
})

// Все семь дней показываются всегда, даже пустые: календарь не «схлопывается».
const weekDays = computed<Day[]>(() => {
  const w = week.value
  if (!w) return []
  return Array.from({ length: 7 }, (_, i) => {
    const day = addDays(w.monday, i)
    const lessons = lessonsByDay.value.get(day) ?? []
    return { day, lessons, markers: Math.min(lessons.length, 4) }
  })
})

const agendaDay = computed(() => weekDays.value.find((d) => d.day === selected.value) ?? null)
const isCurrent = computed(() => week.value !== null && week.value.monday === mondayOf(week.value.today))

function cellLabel(d: Day): string {
  const parts = [weekdayName(d.day), date(d.day)]
  if (week.value && d.day === week.value.today) parts.push('сегодня')
  parts.push(d.lessons.length === 0 ? 'уроков нет' : count(d.lessons.length, ['урок', 'урока', 'уроков']))
  return parts.join(', ')
}

function go(monday?: DateStr): void {
  router.replace(monday ? { name: 'week', params: { monday } } : { name: 'week' })
}

// Ссылка на урок решается здесь, поэтому WeekTimetable не знает маршрутов.
function lessonHref(l: Lesson): string {
  return router.resolve({ name: 'lesson', params: { id: l.id } }).href
}

// Клик по дню в сетке недели открывает этот день в однодневном виде.
function openDay(day: DateStr): void {
  selected.value = day
  mode.value = 'day'
}

// «Сегодня»: на текущей неделе достаточно переставить выбор, иначе идём на неё.
function goToday(): void {
  const currentWeek = week.value
  const requestedMonday = param()
  if (currentWeek && isCurrent.value && (!requestedMonday || requestedMonday === currentWeek.monday)) {
    selected.value = currentWeek.today
    return
  }
  go()
}
</script>

<template>
  <main class="week container py-3">
    <!-- Панель разделов — общий компонент; первый ряд main, поэтому видна
         и при загрузке, и при ошибке. Текущий раздел компонент берёт из маршрута. -->
    <RoleNav />
    <template v-if="week">
      <header class="mb-2">
        <h1 ref="heading" class="h4 mb-2" tabindex="-1">Неделя {{ date(week.monday) }} – {{ date(addDays(week.monday, 6)) }}</h1>
        <nav class="week-controls d-flex flex-wrap align-items-center gap-2" aria-label="Недели">
          <button
            type="button"
            class="btn btn-outline-secondary btn-icon"
            aria-label="Предыдущая неделя"
            @click="go(addDays(week.monday, -7))"
          >
            <i class="bi bi-chevron-left" aria-hidden="true"></i>
          </button>
          <button
            type="button"
            class="btn btn-outline-secondary"
            aria-label="Перейти к сегодняшнему дню"
            @click="goToday"
          >
            Сегодня
          </button>
          <button
            type="button"
            class="btn btn-outline-secondary btn-icon"
            aria-label="Следующая неделя"
            @click="go(addDays(week.monday, 7))"
          >
            <i class="bi bi-chevron-right" aria-hidden="true"></i>
          </button>
        </nav>
        <!-- Вид недели: агенда по умолчанию, сетка недели и однодневная сетка. -->
        <div class="view-switch mt-2" role="group" aria-label="Вид недели">
          <button
            type="button"
            class="view-switch__btn"
            :aria-pressed="mode === 'list'"
            @click="mode = 'list'"
          >Список</button>
          <button
            type="button"
            class="view-switch__btn"
            :aria-pressed="mode === 'week'"
            @click="mode = 'week'"
          >Неделя</button>
          <button
            type="button"
            class="view-switch__btn"
            :aria-pressed="mode === 'day'"
            @click="mode = 'day'"
          >День</button>
        </div>
      </header>

      <!-- Семь ячеек всегда: пустые дни остаются в сетке, точки показывают уроки.
           В режиме недели выбор дня идёт по заголовкам самой сетки. -->
      <div
        v-if="mode !== 'week'"
        class="week-grid island p-2 mt-3"
        role="group"
        aria-label="Дни недели"
      >
        <button
          v-for="d in weekDays"
          :key="d.day"
          type="button"
          class="day-cell"
          :class="{ selected: d.day === selected, today: d.day === week.today }"
          :aria-label="cellLabel(d)"
          :aria-pressed="d.day === selected"
          :aria-current="d.day === week.today ? 'date' : undefined"
          @click="selected = d.day"
        >
          <span class="day-name">{{ weekdayShort(d.day) }}</span>
          <span class="day-num">{{ Number(d.day.slice(8, 10)) }}</span>
          <span class="day-dots" aria-hidden="true">
            <span v-for="n in d.markers" :key="n" class="day-dot"></span>
            <span v-if="d.lessons.length > 4" class="day-more">+</span>
          </span>
        </button>
      </div>

      <WeekTimetable
        v-if="mode !== 'list'"
        class="mt-3"
        :days="weekDays"
        :selected="selected"
        :today="week.today"
        :mode="mode === 'week' ? 'week' : 'day'"
        :start="session.me?.work_start"
        :end="session.me?.work_end"
        :lesson-href="lessonHref"
        @select-day="openDay"
      />

      <section
        v-if="mode === 'list' && agendaDay"
        class="agenda mt-3"
        aria-labelledby="agenda-title"
      >
        <h2 id="agenda-title" class="h6 text-uppercase mb-2">
          {{ dayButton(agendaDay.day) }}<template v-if="agendaDay.day === week.today"> · сегодня</template>
        </h2>
        <p v-if="agendaDay.lessons.length === 0" class="text-body-secondary mb-0">
          {{ week.lessons.length === 0 ? 'На этой неделе уроков нет' : 'В этот день уроков нет' }}
        </p>
        <!-- Пустая неделя: приглашение — существующая вкладка «Ученики → Приглашение».
             Ни текста-заглушки, ни ссылки, которую нельзя открыть, здесь нет. -->
        <template v-if="week.lessons.length === 0">
          <p class="text-body-secondary mt-2 mb-2">Пригласите ученика, чтобы начать работу с расписанием.</p>
          <RouterLink
            :to="{ name: 'students', query: { tab: 'invite' } }"
            class="btn btn-outline-secondary"
          >Пригласить ученика</RouterLink>
        </template>
        <RouterLink
          v-for="l in agendaDay.lessons"
          :key="l.id"
          :to="{ name: 'lesson', params: { id: l.id } }"
          class="card lesson-card mb-2"
          :class="{ 'lesson-card--locked': l.locked !== null }"
        >
          <div class="card-body py-2">
            <p class="lesson-title mb-1">
              <span class="fw-semibold">{{ time(l.start) }}–{{ time(l.end) }}</span>
              {{ l.title }}
              <template v-if="l.series_id !== null">
                <i class="bi bi-arrow-repeat ms-1" aria-hidden="true"></i>
                <span class="visually-hidden">Повторяющийся урок</span>
              </template>
            </p>
            <p class="mb-0 d-flex flex-wrap align-items-center gap-2">
              <span class="badge" :class="paymentBadge(l.payment_status)">{{ paymentLabel(l.payment_status) }}</span>
              <span v-if="l.locked !== null" class="small">
                <i class="bi bi-lock" aria-hidden="true"></i> {{ l.locked }}
              </span>
            </p>
          </div>
        </RouterLink>
      </section>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <nav class="d-flex flex-wrap gap-2">
        <button type="button" class="btn btn-outline-danger btn-sm" @click="load()">Повторить</button>
        <button v-if="!week" type="button" class="btn btn-outline-secondary btn-sm" @click="go()">Сегодня</button>
      </nav>
    </template>
  </main>
</template>

<style scoped>
/* Сегментированный переключатель вида: тот же монохромный остров, выбранный
   сегмент — заливка кнопки системы. Не касается ThemeToggle: строка идёт ниже. */
.view-switch {
  display: inline-flex;
  overflow: hidden;
  background-color: var(--island-surface);
  border: 1px solid var(--island-line);
  border-radius: var(--island-radius-sm);
}

.view-switch__btn {
  min-height: 44px;
  padding: 0 14px;
  font: inherit;
  font-size: 0.875rem;
  color: var(--island-ink);
  background-color: transparent;
  border: 0;
  border-left: 1px solid var(--island-line);
  transition:
    background-color var(--island-dur-1) var(--island-ease),
    color var(--island-dur-1) var(--island-ease);
}

.view-switch__btn:first-child {
  border-left: 0;
}

.view-switch__btn[aria-pressed='true'] {
  color: var(--island-btn-text);
  background-color: var(--island-btn-bg);
}

.view-switch__btn:hover {
  background-color: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
}

.view-switch__btn[aria-pressed='true']:hover {
  background-color: var(--island-btn-bg);
}

.view-switch__btn:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: -2px;
}

@media (hover: none) {
  .view-switch__btn:hover {
    background-color: transparent;
  }

  .view-switch__btn[aria-pressed='true']:hover {
    background-color: var(--island-btn-bg);
  }
}

@media (prefers-reduced-motion: reduce) {
  .view-switch__btn {
    transition: none;
  }
}

.week-controls .btn {
  min-height: 44px;
}

.week-controls .btn-icon {
  min-width: 44px;
}

.week-grid {
  display: grid;
  grid-template-columns: repeat(7, minmax(0, 1fr));
  gap: 4px;
}

.day-cell {
  /* Сегодня — чернильное кольцо, выбранный — заливка; в выбранном кольцо
     перекрашивается в цвет текста заливки, чтобы оба признака были видны. */
  --day-today-ring: var(--island-ink);
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 2px;
  min-height: 56px;
  padding: 4px 2px;
  font: inherit;
  line-height: 1.1;
  color: var(--island-ink);
  background-color: var(--island-surface);
  border: 1px solid var(--island-line);
  border-radius: var(--island-radius-sm);
}

.day-cell:hover {
  background-color: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
}

.day-cell:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: 2px;
}

.day-cell.today {
  box-shadow: inset 0 0 0 2px var(--day-today-ring);
}

.day-cell.selected {
  --day-today-ring: var(--island-btn-text);
  color: var(--island-btn-text);
  background-color: var(--island-btn-bg);
  border-color: var(--island-btn-bg);
}

.day-cell.selected:hover {
  background-color: var(--island-btn-bg);
}

.day-name {
  font-size: 0.75rem;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  opacity: 0.7;
}

.day-cell.selected .day-name {
  opacity: 0.85;
}

.day-num {
  font-size: 1rem;
  font-weight: 600;
}

.day-dots {
  display: flex;
  align-items: center;
  gap: 2px;
  height: 6px;
}

.day-dot {
  width: 4px;
  height: 4px;
  border-radius: 50%;
  background-color: currentColor;
  opacity: 0.75;
}

.day-more {
  font-size: 0.6rem;
  line-height: 1;
}

.lesson-card {
  color: inherit;
  text-decoration: none;
  overflow-wrap: anywhere;
}

.lesson-card:hover {
  background-color: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
}

.lesson-card:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: 2px;
}

.lesson-card--locked {
  color: var(--bs-secondary-color);
}

.lesson-title {
  overflow-wrap: anywhere;
  word-break: break-word;
}
</style>
