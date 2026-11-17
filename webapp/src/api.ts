// Единственное место, где приложение ходит на сервер.
import { initData } from './telegram'
import type {
  AddedStudent, Booked, BookingCheck, BookingChecked, BookingRequest, Cancelled, DateStr,
  Group, Invite, LessonCard, Me, Membership, Message, MoveCheck, MoveChecked, Moved,
  MoveRequest, MyLessons, NewInvite, NewStudent, Slots, Student, StreamUrl, Week, Who,
} from './types'

export const NETWORK_ERROR = 'Нет связи с сервером. Проверьте интернет и попробуйте ещё раз'
export const SERVER_ERROR = 'Сервер ответил ошибкой. Попробуйте ещё раз'

export class ApiError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }
}

/** Текст для показа пользователю по любой пойманной ошибке. */
export function errorText(err: unknown): string {
  return err instanceof ApiError ? err.message : SERVER_ERROR
}

let onAuthFailure: (err: ApiError) => void = () => {}

/** Кого позвать при 401/403 (сессия устарела, роль не подходит). */
export function setAuthFailureHandler(handler: (err: ApiError) => void): void {
  onAuthFailure = handler
}

type Query = Record<string, string | number | boolean | undefined>

async function request<T>(method: string, path: string, body?: unknown, query?: Query): Promise<T> {
  const headers: Record<string, string> = {}
  const data = initData()
  // Без initData сервер сам ответит «Откройте приложение из Telegram».
  if (data) headers.Authorization = `tma ${data}`
  if (body !== undefined) headers['Content-Type'] = 'application/json'
  let url = '/api' + path
  if (query) {
    const params = new URLSearchParams()
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined) params.set(key, String(value))
    }
    const qs = params.toString()
    if (qs) url += '?' + qs
  }
  let res: Response
  try {
    res = await fetch(url, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    })
  } catch {
    throw new ApiError(0, NETWORK_ERROR)
  }
  if (res.ok) {
    if (res.status === 204) return undefined as T
    return (await res.json()) as T
  }
  let message = SERVER_ERROR
  try {
    const json: unknown = await res.json()
    if (json && typeof json === 'object' && 'error' in json && typeof json.error === 'string') {
      message = json.error
    }
  } catch {
    // не JSON (например, страница ошибки прокси) — остаётся общий текст
  }
  const err = new ApiError(res.status, message)
  if (res.status === 401 || res.status === 403) onAuthFailure(err)
  throw err
}

export const api = {
  me: () => request<Me>('GET', '/me'),

  // ученик
  my: () => request<MyLessons>('GET', '/my'),
  cantCome: (lessonId: number) => request<Message>('POST', `/lessons/${lessonId}/cant-come`),
  /** Ученику и репетитору: бот пришлёт материалы в чат. */
  sendMaterials: (lessonId: number) =>
    request<Message>('POST', `/lessons/${lessonId}/materials/send`),
  /** Ученику и репетитору: бот пришлёт задание в чат. */
  sendHomework: (lessonId: number) =>
    request<Message>('POST', `/lessons/${lessonId}/homework/send`),
  /** Ученик: начать сдачу (черновик), файлы шлются боту в чат. */
  submitHomework: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/submit`),
  /** Ученик: конец сдачи, репетитор получит уведомление. */
  finishHomework: (lessonId: number) =>
    request<Message>('POST', `/lessons/${lessonId}/homework/finish`),
  /** Ученику его работы, репетитору все. */
  sendWorks: (lessonId: number) =>
    request<Message>('POST', `/lessons/${lessonId}/homework/works/send`),

  // репетитор: уроки
  week: (start?: DateStr) => request<Week>('GET', '/week', undefined, { start }),
  lesson: (id: number) => request<LessonCard>('GET', `/lessons/${id}`),
  slots: (from?: DateStr, days?: number) =>
    request<Slots>('GET', '/slots', undefined, { from, days }),
  moveSlots: (lessonId: number, wholeSeries: boolean, from?: DateStr, days?: number) =>
    request<Slots>('GET', `/lessons/${lessonId}/move/slots`, undefined, {
      whole_series: wholeSeries, from, days,
    }),
  checkBooking: (body: BookingCheck) => request<BookingChecked>('POST', '/bookings/check', body),
  book: (body: BookingRequest) => request<Booked>('POST', '/bookings', body),
  checkMove: (lessonId: number, body: MoveCheck) =>
    request<MoveChecked>('POST', `/lessons/${lessonId}/move/check`, body),
  move: (lessonId: number, body: MoveRequest) =>
    request<Moved>('POST', `/lessons/${lessonId}/move`, body),
  cancel: (lessonId: number, wholeSeries: boolean) =>
    request<Cancelled>('POST', `/lessons/${lessonId}/cancel`, { whole_series: wholeSeries }),
  startMaterials: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/materials/start`),
  startHomework: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/start`),
  clearHomework: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/clear`),

  // репетитор: люди
  students: () => request<Student[]>('GET', '/students'),
  addStudent: (body: NewStudent) => request<AddedStudent>('POST', '/students', body),
  removeStudent: (studentId: number) => request<void>('DELETE', `/students/${studentId}`),
  createInvite: (body: NewInvite) => request<Invite>('POST', '/invites', body),
  groups: () => request<Group[]>('GET', '/groups'),
  addGroup: (name: string) => request<Group>('POST', '/groups', { name }),
  setMember: (groupId: number, studentId: number, member: boolean) =>
    request<Membership>('PUT', `/groups/${groupId}/members/${studentId}`, { member }),
  setStreamUrl: (who: Who, url: string | null) =>
    request<StreamUrl>('PUT', '/stream-url', { who, url }),
}
