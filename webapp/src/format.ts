// Даты и время по-русски, как в боте (src/text.rs). Строки API — местное время репетитора,
// поэтому здесь нет Date в местном поясе устройства: только разбор строк и UTC-арифметика.
import type { DateStr, DateTimeStr, LessonPaymentStatus, SubmissionStatus } from './types'

// Индекс — getUTCDay(): 0 = воскресенье.
const SHORT = ['вс', 'пн', 'вт', 'ср', 'чт', 'пт', 'сб']
const NAME = ['воскресенье', 'понедельник', 'вторник', 'среда', 'четверг', 'пятница', 'суббота']
const EVERY = [
  'каждое воскресенье', 'каждый понедельник', 'каждый вторник', 'каждую среду',
  'каждый четверг', 'каждую пятницу', 'каждую субботу',
]

// Индекс — номер месяца минус 1.
const MONTHS = [
  'январь', 'февраль', 'март', 'апрель', 'май', 'июнь',
  'июль', 'август', 'сентябрь', 'октябрь', 'ноябрь', 'декабрь',
]

function utc(day: DateStr): Date {
  const [y, m, d] = day.split('-').map(Number)
  return new Date(Date.UTC(y, m - 1, d))
}

function weekday(day: DateStr): number {
  return utc(day).getUTCDay()
}

/** «2026-11-03T17:00:00» → «2026-11-03». */
export function dayOf(at: DateTimeStr): DateStr {
  return at.slice(0, 10)
}

export function addDays(day: DateStr, n: number): DateStr {
  const d = utc(day)
  d.setUTCDate(d.getUTCDate() + n)
  return d.toISOString().slice(0, 10)
}

/** Понедельник недели, в которую попадает день. */
export function mondayOf(day: DateStr): DateStr {
  return addDays(day, -((weekday(day) + 6) % 7))
}

/** «2026-11» → «ноябрь». */
export function monthName(month: string): string {
  return MONTHS[Number(month.slice(5, 7)) - 1]
}

/** Сдвиг месяца «YYYY-MM» на n месяцев, в том числе назад через границу года. */
export function addMonths(month: string, n: number): string {
  const t = Number(month.slice(0, 4)) * 12 + Number(month.slice(5, 7)) - 1 + n
  const y = Math.floor(t / 12)
  const m = (t % 12) + 1
  return `${String(y).padStart(4, '0')}-${String(m).padStart(2, '0')}`
}

/** «пн», «вт», ... */
export function weekdayShort(day: DateStr): string {
  return SHORT[weekday(day)]
}

/** «понедельник», «вторник», ... */
export function weekdayName(day: DateStr): string {
  return NAME[weekday(day)]
}

/** «каждый вторник», «каждую среду», «каждое воскресенье». */
export function everyWeekday(day: DateStr): string {
  return EVERY[weekday(day)]
}

/** «3.11», «2.01»: день без нуля, месяц с нулём. */
export function date(day: DateStr): string {
  return `${Number(day.slice(8, 10))}.${day.slice(5, 7)}`
}

/** «3.11, 10.11»: даты через запятую, как text::dates в боте. */
export function dates(items: DateTimeStr[]): string {
  return items.map((at) => date(dayOf(at))).join(', ')
}

/** «вт 3.11». */
export function dayButton(day: DateStr): string {
  return `${weekdayShort(day)} ${date(day)}`
}

/** «17:00». */
export function time(at: DateTimeStr): string {
  return at.slice(11, 16)
}

/** «вт 3.11 17:00». */
export function shortMoment(at: DateTimeStr): string {
  return `${dayButton(dayOf(at))} ${time(at)}`
}

/** «вторник, 3.11 в 17:00». */
export function moment(at: DateTimeStr): string {
  const day = dayOf(at)
  return `${weekdayName(day)}, ${date(day)} в ${time(at)}`
}

/** Число со словом в нужной форме: count(8, ['урок', 'урока', 'уроков']) → «8 уроков». */
export function count(n: number, forms: [string, string, string]): string {
  const form = n % 100 >= 11 && n % 100 <= 14 ? forms[2]
    : n % 10 === 1 ? forms[0]
    : n % 10 >= 2 && n % 10 <= 4 ? forms[1]
    : forms[2]
  return `${n} ${form}`
}

/** Подпись статуса назначения теста по-русски. */
export function statusLabel(status: SubmissionStatus): string {
  switch (status) {
    case 'assigned': return 'Назначен'
    case 'submitted': return 'Сдан'
    case 'reviewed': return 'Проверен'
  }
}

/** Класс бейджа Bootstrap для статуса назначения. */
export function statusBadge(status: SubmissionStatus): string {
  switch (status) {
    case 'assigned': return 'text-bg-secondary'
    case 'submitted': return 'text-bg-info'
    case 'reviewed': return 'text-bg-success'
  }
}

/** Подпись статуса оплаты урока по-русски. */
export function paymentLabel(status: LessonPaymentStatus): string {
  switch (status) {
    case 'paid': return 'Оплачено занятие'
    case 'unpaid': return 'Не оплачено'
    case 'no_invoices': return 'Не выставлены счета'
    case 'consumed': return 'Списано занятие'
    case 'pending': return 'Пропуск, ждёт решения'
  }
}

/** Класс бейджа Bootstrap для статуса оплаты: оплачено — залитый чип, иначе контурный. */
export function paymentBadge(status: LessonPaymentStatus): string {
  switch (status) {
    case 'paid': return 'text-bg-success'
    case 'unpaid': return 'text-bg-secondary'
    case 'no_invoices': return 'text-bg-secondary'
    case 'consumed': return 'text-bg-success'
    case 'pending': return 'text-bg-warning'
  }
}

/** «2 из 2» или пустая строка, если автопроверки не было. */
export function scoreText(score: number | null, total: number | null): string {
  return score === null || total === null ? '' : `${score} из ${total}`
}

/** Размер файла: КБ/МБ; null — пустая строка. */
export function sizeText(size: number | null): string {
  if (size === null) return ''
  if (size < 1024 * 1024) return `${Math.max(1, Math.round(size / 1024))} КБ`
  return `${(size / 1024 / 1024).toFixed(1)} МБ`
}
