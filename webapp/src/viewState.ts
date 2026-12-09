// Вспомненный вид экрана: режим календаря в sessionStorage под ключом
// «экран:аккаунт». Переживает переход на карточку урока, Back в Telegram и
// перезагрузку webview (main.ts создаёт приложение заново). Память модуля —
// запасной вариант, когда приватный режим запрещает sessionStorage (theme.ts).

export type CalendarMode = 'list' | 'week' | 'day'

/** «Мои уроки» ученика: режим, показанная неделя и выбранный день. */
export interface MyCalendarState {
  mode: CalendarMode
  /** Понедельник показанной недели. */
  week: string
  /** Выбранный день сетки/агенды. */
  day: string
}

interface WeekModeState {
  mode: CalendarMode
}

const MODES: readonly string[] = ['list', 'week', 'day']
const DAY = /^\d{4}-\d{2}-\d{2}$/

const memory = new Map<string, unknown>()

function read<T>(key: string, valid: (value: unknown) => value is T): T | null {
  if (memory.has(key)) return memory.get(key) as T
  try {
    const raw = sessionStorage.getItem(key)
    if (raw === null) return null
    const value: unknown = JSON.parse(raw)
    return valid(value) ? value : null
  } catch {
    return null // приватный режим или битый JSON
  }
}

function write(key: string, value: unknown): void {
  memory.set(key, value)
  try {
    sessionStorage.setItem(key, JSON.stringify(value))
  } catch {
    // Приватный режим: вид остаётся в памяти до перезагрузки webview.
  }
}

function isMode(value: unknown): value is CalendarMode {
  return typeof value === 'string' && MODES.includes(value)
}

function isDay(value: unknown): value is string {
  if (typeof value !== 'string' || !DAY.test(value)) return false
  const parsed = new Date(`${value}T00:00:00Z`)
  return Number.isFinite(parsed.getTime()) && parsed.toISOString().slice(0, 10) === value
}

// Ключи раздельные и на аккаунт: ученик и репетитор в одном браузере
// не перекрывают вид друг друга, смена аккаунта не наследует чужой выбор.
const myCalendarKey = (userId: number): string => `my-calendar:${userId}`
const weekViewKey = (userId: number): string => `week-view:${userId}`

export function readMyCalendar(userId: number): MyCalendarState | null {
  return read(myCalendarKey(userId), (value): value is MyCalendarState => {
    if (typeof value !== 'object' || value === null) return false
    const { mode, week, day } = value as Record<string, unknown>
    return isMode(mode) && isDay(week) && isDay(day)
  })
}

export function writeMyCalendar(userId: number, state: MyCalendarState): void {
  write(myCalendarKey(userId), state)
}

/** Режим экрана «Неделя» репетитора. */
export function readWeekMode(userId: number): CalendarMode | null {
  const saved = read(weekViewKey(userId), (value): value is WeekModeState => {
    if (typeof value !== 'object' || value === null) return false
    return isMode((value as Record<string, unknown>).mode)
  })
  return saved?.mode ?? null
}

export function writeWeekMode(userId: number, mode: CalendarMode): void {
  write(weekViewKey(userId), { mode })
}
