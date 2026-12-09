<script setup lang="ts">
import { computed, ref, watchPostEffect } from 'vue'
import { date, dayOf, paymentLabel, time, weekdayName, weekdayShort } from '../format'
import type { DateStr, Lesson } from '../types'

interface TimetableDay {
  day: DateStr
  lessons: Lesson[]
}

const props = defineProps<{
  days: TimetableDay[]
  selected: DateStr | null
  today: DateStr
  mode: 'week' | 'day'
  /** Рабочий диапазон «HH:MM»; уроки расширяют его, по умолчанию 08:00–20:00. */
  start?: string
  end?: string
  /** Готовая ссылка на урок; без неё карточка — кнопка, родитель ловит activate. */
  lessonHref?: (lesson: Lesson) => string
}>()

const emit = defineEmits<{
  (e: 'select-day', day: DateStr): void
  (e: 'activate', lesson: Lesson): void
}>()

// 56px на час: карточка часа остаётся читаемой и в семи колонках, и в дневной.
const HOUR = 56
const PX_PER_MIN = HOUR / 60
const MIN_CARD_HEIGHT = 20
const GUTTER_WIDTH = 44
const MIN_WEEK_COLUMN_WIDTH = 96
const scrollArea = ref<HTMLElement | null>(null)
const selectedHeader = ref<HTMLButtonElement | null>(null)

// Времена API — строки местного времени репетитора; минуты считаем по строке,
// без Date и без часового пояса устройства (как format.ts).
function minutesOf(at: string): number {
  return Number(at.slice(11, 13)) * 60 + Number(at.slice(14, 16))
}

function endMinute(lesson: Lesson): number {
  return dayOf(lesson.end) > dayOf(lesson.start) ? 24 * 60 : minutesOf(lesson.end)
}

function clock(minutes: number): string {
  return `${String(Math.floor(minutes / 60)).padStart(2, '0')}:${String(minutes % 60).padStart(2, '0')}`
}

// Неделя — все переданные дни; день — только выбранный, но данные те же,
// поэтому пустая неделя и пустой день различаются по weekLessonCount.
const shownDays = computed<TimetableDay[]>(() =>
  props.mode === 'day' ? props.days.filter((d) => d.day === props.selected) : props.days,
)

const weekLessonCount = computed(() => props.days.reduce((n, d) => n + d.lessons.length, 0))
const shownLessonCount = computed(() => shownDays.value.reduce((n, d) => n + d.lessons.length, 0))

function clockMinutes(value: string | undefined, fallback: number): number {
  if (!value) return fallback
  const [h, m] = value.split(':').map(Number)
  return Number.isFinite(h) && Number.isFinite(m) ? Math.max(0, Math.min(24 * 60, h * 60 + m)) : fallback
}

// Границы сетки: рабочий диапазон родителя (08:00–20:00 по умолчанию),
// расширенный до целых часов уроков.
const bounds = computed(() => {
  const workStart = clockMinutes(props.start, 8 * 60)
  const workEnd = clockMinutes(props.end, 20 * 60)
  let start = workStart
  let end = workEnd > workStart ? workEnd : workStart + 6 * 60
  for (const d of shownDays.value) {
    for (const l of d.lessons) {
      start = Math.min(start, minutesOf(l.start))
      end = Math.max(end, endMinute(l))
    }
  }
  start = Math.max(0, Math.floor(start / 60) * 60)
  end = Math.min(24 * 60, Math.ceil(end / 60) * 60)
  return { start, end }
})

const hourMarks = computed(() => {
  const marks: { at: number; top: number; label: string }[] = []
  for (let at = bounds.value.start; at < bounds.value.end; at += 60) {
    marks.push({ at, top: (at - bounds.value.start) * PX_PER_MIN, label: clock(at) })
  }
  return marks
})

const gridHeight = computed(() => (bounds.value.end - bounds.value.start) * PX_PER_MIN)

const gridColumns = computed(() => {
  const minColumn = props.mode === 'week' ? MIN_WEEK_COLUMN_WIDTH : 0
  return {
    gridTemplateColumns: `${GUTTER_WIDTH}px repeat(${shownDays.value.length}, minmax(${minColumn}px, 1fr))`,
    minWidth: `${GUTTER_WIDTH + shownDays.value.length * minColumn}px`,
    '--tt-hour': `${HOUR}px`,
  }
})

watchPostEffect(() => {
  const region = scrollArea.value
  const header = selectedHeader.value
  if (!region || !header || props.mode !== 'week') return
  const column = header.getBoundingClientRect()
  const viewport = region.getBoundingClientRect()
  const gutter = region.querySelector('.tt-corner')?.getBoundingClientRect().width ?? 0
  if (column.left < viewport.left + gutter || column.right > viewport.right) {
    region.scrollLeft += column.left - viewport.left - gutter
  }
})

interface PlacedLesson {
  lesson: Lesson
  top: number
  height: number
  lane: number
  lanes: number
}

// Кластеры пересекающихся уроков и дорожки внутри кластера: перекрывающиеся
// уроки делят ширину колонки и не заслоняют друг друга.
function place(lessons: Lesson[]): PlacedLesson[] {
  const items = lessons
    .map((lesson) => {
      const start = minutesOf(lesson.start)
      const end = Math.max(endMinute(lesson), start + MIN_CARD_HEIGHT / PX_PER_MIN)
      return { lesson, start, end }
    })
    .sort((a, b) => a.start - b.start || a.end - b.end)
  const placed: PlacedLesson[] = []
  let i = 0
  while (i < items.length) {
    let j = i
    let clusterEnd = items[i].end
    while (j + 1 < items.length && items[j + 1].start < clusterEnd) {
      j += 1
      clusterEnd = Math.max(clusterEnd, items[j].end)
    }
    const laneEnds: number[] = []
    const cluster: { item: { lesson: Lesson; start: number; end: number }; lane: number }[] = []
    for (let k = i; k <= j; k += 1) {
      const item = items[k]
      let lane = laneEnds.findIndex((end) => end <= item.start)
      if (lane === -1) {
        lane = laneEnds.length
        laneEnds.push(item.end)
      } else {
        laneEnds[lane] = item.end
      }
      cluster.push({ item, lane })
    }
    for (const { item, lane } of cluster) {
      placed.push({
        lesson: item.lesson,
        top: (item.start - bounds.value.start) * PX_PER_MIN,
        height: Math.max(MIN_CARD_HEIGHT, (item.end - item.start) * PX_PER_MIN - 2),
        lane,
        lanes: laneEnds.length,
      })
    }
    i = j + 1
  }
  return placed
}

const dayLessons = computed(() => new Map(shownDays.value.map((d) => [d.day, place(d.lessons)])))

// Значки статуса оплаты — по одному на каждый LessonPaymentStatus; цвет несёт
// подпись рядом, глиф только дублирует её (WCAG 1.4.1).
const glyph: Record<Lesson['payment_status'], string> = {
  paid: 'bi-check2-circle',
  consumed: 'bi-check2-all',
  unpaid: 'bi-dash-circle',
  no_invoices: 'bi-slash-circle',
  pending: 'bi-exclamation-circle',
}

function cardStyle(p: PlacedLesson): Record<string, string> {
  return {
    top: `${p.top}px`,
    height: `${p.height}px`,
    left: `calc(${(p.lane * 100) / p.lanes}% + 1px)`,
    width: `calc(${100 / p.lanes}% - 2px)`,
  }
}

function cardLabel(lesson: Lesson): string {
  const parts = [`${time(lesson.start)}–${time(lesson.end)}`, lesson.title, paymentLabel(lesson.payment_status)]
  if (lesson.series_id !== null) parts.push('повторяющийся урок')
  if (lesson.locked !== null) parts.push(lesson.locked)
  return parts.join(', ')
}
</script>

<template>
  <div class="week-timetable">
    <p v-if="weekLessonCount === 0" class="tt-empty">На этой неделе уроков нет</p>
    <p v-else-if="shownLessonCount === 0" class="tt-empty">В этот день уроков нет</p>
    <div
      v-if="shownDays.length"
      ref="scrollArea"
      class="tt-scroll"
      role="region"
      tabindex="0"
      :aria-label="mode === 'week' ? 'Расписание на неделю' : 'Расписание на день'"
    >
      <div
        class="tt-grid"
        :style="gridColumns"
      >
        <div class="tt-corner" aria-hidden="true"></div>
        <template v-for="d in shownDays" :key="`head-${d.day}`">
          <button
            v-if="mode === 'week'"
            :ref="(el) => { if (d.day === selected) selectedHeader = el as HTMLButtonElement | null }"
            type="button"
            class="tt-head"
            :class="{ 'tt-head--today': d.day === today }"
            :aria-current="d.day === today ? 'date' : undefined"
            :aria-label="`${weekdayName(d.day)}, ${date(d.day)} — открыть день`"
            @click="emit('select-day', d.day)"
          >
            <span class="tt-head-day">{{ weekdayShort(d.day) }}</span>
            <span class="tt-head-date">{{ date(d.day) }}</span>
          </button>
          <div
            v-else
            class="tt-head tt-head--static"
            :class="{ 'tt-head--today': d.day === today }"
          >
            <span class="tt-head-day">{{ weekdayShort(d.day) }}</span>
            <span class="tt-head-date">{{ date(d.day) }}</span>
          </div>
        </template>
        <div class="tt-gutter" :style="{ height: `${gridHeight}px` }" aria-hidden="true">
          <span
            v-for="m in hourMarks"
            :key="m.at"
            class="tt-hour-label"
            :style="{ top: `${m.top}px` }"
          >{{ m.label }}</span>
        </div>
        <div
          v-for="d in shownDays"
          :key="`day-${d.day}`"
          class="tt-day"
          :class="{ 'tt-day--today': d.day === today }"
          :style="{ height: `${gridHeight}px` }"
        >
          <component
            :is="lessonHref ? 'a' : 'button'"
            v-for="p in dayLessons.get(d.day) ?? []"
            :key="p.lesson.id"
            v-bind="lessonHref ? { href: lessonHref(p.lesson) } : { type: 'button' }"
            class="tt-card"
            :class="{
              'tt-card--locked': p.lesson.locked !== null,
              'tt-card--short': p.height < 40,
              'tt-card--tiny': p.height < 24,
            }"
            :style="cardStyle(p)"
            :aria-label="cardLabel(p.lesson)"
            @click="!lessonHref && emit('activate', p.lesson)"
          >
            <span class="tt-card-time">{{ time(p.lesson.start) }}–{{ time(p.lesson.end) }}</span>
            <span class="tt-card-title">{{ p.lesson.title }}</span>
            <span class="tt-card-meta" aria-hidden="true">
              <i class="bi" :class="glyph[p.lesson.payment_status]"></i>
              <i v-if="p.lesson.series_id !== null" class="bi bi-arrow-repeat"></i>
              <i v-if="p.lesson.locked !== null" class="bi bi-lock"></i>
            </span>
          </component>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* Остров календаря: непрозрачная поверхность, волосяной контур, один радиус
   системы. Внутренняя прокрутка — только у сетки, документ не растягиваем. */
.week-timetable {
  background-color: var(--island-surface);
  border: 1px solid var(--island-line);
  border-radius: var(--island-radius-sm);
  overflow: hidden;
}

.tt-empty {
  margin: 0;
  padding: 20px 16px;
  color: var(--island-soft);
}

.tt-scroll {
  max-height: min(68vh, 620px);
  overflow: auto;
  -webkit-overflow-scrolling: touch;
}

.tt-grid {
  display: grid;
  background-color: var(--island-surface);
}

/* Угол и заголовки дней липнут к верху; угол — ещё и слева. */
.tt-corner {
  position: sticky;
  top: 0;
  left: 0;
  z-index: 4;
  background-color: var(--island-surface);
  border-right: 1px solid var(--island-line);
  border-bottom: 1px solid var(--island-line);
}

.tt-head {
  position: sticky;
  top: 0;
  z-index: 3;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 2px;
  min-height: 44px;
  padding: 4px 2px 6px;
  font: inherit;
  line-height: 1.1;
  color: var(--island-ink);
  background-color: var(--island-surface);
  border: 0;
  border-right: 1px solid var(--island-line);
  border-bottom: 1px solid var(--island-line);
  transition: background-color var(--island-dur-1) var(--island-ease);
}

.tt-head:not(.tt-head--static) {
  cursor: pointer;
}

.tt-head:not(.tt-head--static):hover {
  background-color: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
}

.tt-head:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: -2px;
}

/* Сегодня — чернильная полоса под датой: единственный несемантический акцент. */
.tt-head--today {
  box-shadow: inset 0 -3px 0 var(--island-ink);
}

.tt-head-day {
  font-size: 0.75rem;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--island-soft);
}

.tt-head-date {
  font-size: 0.9375rem;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

/* Жёлоб часов липнет слева при горизонтальной прокрутке телефона. */
.tt-gutter {
  position: sticky;
  left: 0;
  z-index: 2;
  background-color: var(--island-surface);
  border-right: 1px solid var(--island-line);
}

.tt-hour-label {
  position: absolute;
  right: 4px;
  font-size: 0.75rem;
  line-height: 1;
  color: var(--island-soft);
  font-variant-numeric: tabular-nums;
}

.tt-hour-label:not(:first-child) {
  transform: translateY(-50%);
}

/* Часовые линии — волосяной --island-line поверх непрозрачной колонки. */
.tt-day {
  position: relative;
  background-color: var(--island-surface);
  background-image: repeating-linear-gradient(
    to bottom,
    var(--island-line) 0 1px,
    transparent 1px var(--tt-hour)
  );
  border-right: 1px solid var(--island-line);
}

.tt-day--today {
  background-color: color-mix(in srgb, var(--island-ink) 3%, var(--island-surface));
}

/* Карточка урока: непрозрачный остров на поверхности, чернильная левая полоса. */
.tt-card {
  position: absolute;
  z-index: 1;
  display: flex;
  flex-direction: column;
  gap: 1px;
  padding: 2px 5px 3px;
  font: inherit;
  text-align: left;
  overflow: hidden;
  color: var(--island-ink);
  text-decoration: none;
  cursor: pointer;
  background-color: var(--island-bg);
  border: 1px solid var(--island-edge);
  border-left: 2px solid var(--island-ink);
  border-radius: var(--island-radius-sm);
  transition:
    background-color var(--island-dur-1) var(--island-ease),
    border-color var(--island-dur-1) var(--island-ease),
    color var(--island-dur-1) var(--island-ease);
}

.tt-card:hover {
  background-color: color-mix(in srgb, var(--island-ink) 6%, var(--island-bg));
}

.tt-card:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: -2px;
}

.tt-card--locked {
  color: var(--island-soft);
}

.tt-card-time {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
  font-size: 0.6875rem;
  line-height: 1.15;
  color: var(--island-soft);
  font-variant-numeric: tabular-nums;
}

.tt-card-title {
  display: -webkit-box;
  overflow: hidden;
  font-size: 0.75rem;
  font-weight: 600;
  line-height: 1.2;
  overflow-wrap: anywhere;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
}

.tt-card-meta {
  display: flex;
  gap: 3px;
  margin-top: auto;
  font-size: 0.6875rem;
  line-height: 1;
  color: var(--island-soft);
}

.tt-card--short {
  padding-top: 1px;
  padding-bottom: 1px;
}

.tt-card--short .tt-card-time,
.tt-card--short .tt-card-meta {
  display: none;
}

.tt-card--short .tt-card-title {
  font-size: 0.6875rem;
  -webkit-line-clamp: 1;
}

.tt-card--tiny {
  padding: 0 4px;
}

.tt-card--tiny .tt-card-title {
  font-size: 0.625rem;
}

/* Тач-экраны: залипший hover не должен выглядеть выбранным. */
@media (hover: none) {
  .tt-head:not(.tt-head--static):hover,
  .tt-card:hover {
    background-color: var(--island-surface);
  }

  .tt-card:hover {
    background-color: var(--island-bg);
  }
}

@media (prefers-reduced-motion: reduce) {
  .tt-head,
  .tt-card {
    transition: none;
  }
}
</style>
