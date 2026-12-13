// Единственное место, где приложение ходит на сервер.
import { inTelegram, initData } from './telegram'
import type {
  AddedStudent, AppSettings, AssignBody, Assigned, AssignmentDetail, AssignmentIdentity, Attempt,
  Attendance, AuthInfo, Booked,
  BookingCheck, BookingChecked, BookingRequest, Cancelled, Consumption, DateStr,
  DurationChanged, DurationRequest, FileAdded, FileItem, FileSource, Group, HomeworkOverview,
  HomeworkStatus, Invite, Lesson, LessonCard, LessonTests, ManualBody, Me, Membership, Message,
  MoveCheck, MoveChecked, Moved, MoveRequest, MyLessons, MyTests, NewInvite, NewPayment,
  NewStudent, NewWebParent, NewWebStudent, NewWorkspace, ParentChildren, ParentHomework, ParentLessons,
  ParentTests, Parents, PasswordReset, Payment, PaymentDetails, PaymentPatch, PaymentsBanner,
  PaymentStats, PhoneBody, QrAdded, Receipt, ReceiptAdded, ResolveBody, ReviewBody, SavedTimezone,
  Slots, Student, StudentComment, StudentComments, StudentPaymentSettings,
  StudentPaymentSettingsPatch, StudentPayments, StreamUrl, Submission, TargetLessons, TelegramLink,
  TestBody, TestFolder, TestFull, TestListItem, TestResults, Uploaded, WebParent, WebStudent,
  Week, Who, WidgetUser, WorkItem, Workspace,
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

/** quiet — не звать onAuthFailure на 401/403: только для фонового сохранения пояса,
 *  в остальных запросах это скроет истечение сессии. */
async function request<T>(
  method: string,
  path: string,
  body?: unknown,
  query?: Query,
  quiet = false,
): Promise<T> {
  const headers: Record<string, string> = {}
  const data = initData()
  // В браузере без initData работает cookie-сессия; заголовок нужен только в Telegram.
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
  if (!quiet && (res.status === 401 || res.status === 403)) onAuthFailure(err)
  throw err
}

export const api = {
  me: () => request<Me>('GET', '/me'),
  /** Пояс устройства один раз за загрузку страницы; ответ всегда содержит tz и today. */
  setMyTimezone: (tz: string) =>
    request<SavedTimezone>('PUT', '/me/timezone', { tz }, undefined, true),

  // браузерный вход
  authInfo: () => request<AuthInfo>('GET', '/auth/info'),
  authTelegram: (body: WidgetUser) => request<void>('POST', '/auth/telegram', body),
  authLink: (token: string) => request<void>('POST', '/auth/link', { token }),
  authPassword: (login: string, password: string) =>
    request<void>('POST', '/auth/password', { login, password }),
  /** Самостоятельная смена пароля: сервер отзовёт старые сессии и выдаст новую. */
  changePassword: (current: string, newPassword: string) =>
    request<void>('POST', '/auth/password/change', { current, new: newPassword }),
  /** Привязка web-аккаунта к Telegram: одноразовая ссылка t.me для бота. */
  telegramLink: () => request<TelegramLink>('POST', '/auth/telegram/link'),
  logout: () => request<void>('POST', '/auth/logout'),

  /** Кабинет репетитора: только подпись Telegram, тело без идентичности и роли. */
  createWorkspace: (body: NewWorkspace) =>
    request<Workspace>('POST', '/workspaces', body, undefined, true),

  // ученик
  my: () => request<MyLessons>('GET', '/my'),
  /** Один свой урок в любом статусе: прошедший или идущий тоже открывается. */
  myLesson: (lessonId: number) => request<Lesson>('GET', `/my/lessons/${lessonId}`),
  /** Баннер оплат ученика: последний неоплаченный счёт, реквизиты и «чек отправлен». */
  myPayments: () => request<PaymentsBanner>('GET', '/my/payments'),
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
  /** Репетитор: задание на доске с обязательным описанием; ученики получают уведомление. */
  addBoardHomework: (lessonId: number, text: string) =>
    request<void>('POST', `/lessons/${lessonId}/homework/board`, { text }),
  /** Ученик: отметить сдачу на доске; повтор ответит «Уже отмечено». */
  submitBoard: (lessonId: number) =>
    request<Message>('POST', `/lessons/${lessonId}/homework/board/submit`),
  /** Репетитор: конец черновика задания; тот же путь, но ответ 204 без сообщения. */
  finishHomeworkTutor: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/finish`),
  /** Ученику его работы, репетитору все. */
  sendWorks: (lessonId: number) =>
    request<Message>('POST', `/lessons/${lessonId}/homework/works/send`),

  // файлы: списки, текст, готово, очистка
  materials: (lessonId: number) =>
    request<{ materials: FileItem[] }>('GET', `/lessons/${lessonId}/materials`),
  homework: (lessonId: number) =>
    request<{ homework: FileItem[] }>('GET', `/lessons/${lessonId}/homework`),
  works: (lessonId: number) =>
    request<{ works: WorkItem[] }>('GET', `/lessons/${lessonId}/homework/works`),
  addMaterialText: (lessonId: number, text: string) =>
    request<FileAdded>('POST', `/lessons/${lessonId}/materials/text`, { text }),
  addHomeworkText: (lessonId: number, text: string) =>
    request<FileAdded>('POST', `/lessons/${lessonId}/homework/text`, { text }),
  addWorkText: (lessonId: number, text: string) =>
    request<FileAdded>('POST', `/lessons/${lessonId}/homework/works/text`, { text }),
  finishMaterials: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/materials/finish`),
  clearMaterials: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/materials/clear`),
  clearWorks: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/works/clear`),

  // репетитор: уроки
  week: (start?: DateStr) => request<Week>('GET', '/week', undefined, { start }),
  lesson: (id: number) => request<LessonCard>('GET', `/lessons/${id}`),
  /** Свободное время; who — JSON WhoDto в query (кодирует request), без who — глобальная длительность. */
  slots: (who?: Who, from?: DateStr, days?: number) =>
    request<Slots>('GET', '/slots', undefined, {
      who: who === undefined ? undefined : JSON.stringify(who), from, days,
    }),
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
  /** Длительность урока или всей будущей серии: меняется только конец; занятое время — 409. */
  setLessonDuration: (lessonId: number, body: DurationRequest) =>
    request<DurationChanged>('PUT', `/lessons/${lessonId}/duration`, body),
  cancel: (lessonId: number, wholeSeries: boolean) =>
    request<Cancelled>('POST', `/lessons/${lessonId}/cancel`, { whole_series: wholeSeries }),
  startMaterials: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/materials/start`),
  startHomework: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/start`),
  clearHomework: (lessonId: number) =>
    request<void>('POST', `/lessons/${lessonId}/homework/clear`),

  // репетитор: срок и статус ДЗ
  /** Срок сдачи ДЗ: местное время репетитора «ГГГГ-ММ-ДДTЧЧ:ММ»; null убирает срок. Ключ due всегда присутствует в теле. */
  setHomeworkDue: (lessonId: number, due: string | null) =>
    request<void>('PUT', `/lessons/${lessonId}/homework/due`, { due }),
  /** Кто сдал ДЗ урока: срок, счётчики и список учеников. */
  homeworkStatus: (lessonId: number) =>
    request<{ status: HomeworkStatus }>('GET', `/lessons/${lessonId}/homework/status`),
  /** Обзор ДЗ репетитора: уроки с заданием по сроку, без срока — в конце, не больше 30. */
  homeworkOverview: () => request<HomeworkOverview>('GET', '/homework'),

  // репетитор: люди
  students: () => request<Student[]>('GET', '/students'),
  addStudent: (body: NewStudent) => request<AddedStudent>('POST', '/students', body),
  removeStudent: (studentId: number) => request<void>('DELETE', `/students/${studentId}`),
  addWebStudent: (body: NewWebStudent) => request<WebStudent>('POST', '/web-students', body),
  resetStudentPassword: (studentId: number) =>
    request<PasswordReset>('POST', `/students/${studentId}/password`),
  createInvite: (body: NewInvite) => request<Invite>('POST', '/invites', body),
  groups: () => request<Group[]>('GET', '/groups'),
  addGroup: (name: string) => request<Group>('POST', '/groups', { name }),
  setMember: (groupId: number, studentId: number, member: boolean) =>
    request<Membership>('PUT', `/groups/${groupId}/members/${studentId}`, { member }),
  setStreamUrl: (who: Who, url: string | null) =>
    request<StreamUrl>('PUT', '/stream-url', { who, url }),
  /** Ссылка на доску ученика или группы; null убирает её. */
  setBoardUrl: (who: Who, url: string | null) =>
    request<StreamUrl>('PUT', '/board-url', { who, url }),
  /** Длительность занятия ученика в целых минутах; null возвращает стандартную. Поле всегда присутствует в теле. */
  setStudentLessonMinutes: (studentId: number, minutes: number | null) =>
    request<{ lesson_minutes: number | null }>('PUT', `/students/${studentId}/lesson-minutes`, { lesson_minutes: minutes }),
  /** Длительность занятия группы в целых минутах; null возвращает стандартную. Поле всегда присутствует в теле. */
  setGroupLessonMinutes: (groupId: number, minutes: number | null) =>
    request<{ lesson_minutes: number | null }>('PUT', `/groups/${groupId}/lesson-minutes`, { lesson_minutes: minutes }),

  // репетитор: родители
  parents: () => request<Parents>('GET', '/parents'),
  addWebParent: (body: NewWebParent) => request<WebParent>('POST', '/parents', body),
  removeParent: (parentId: number) => request<void>('DELETE', `/parents/${parentId}`),
  resetParentPassword: (parentId: number) =>
    request<PasswordReset>('POST', `/parents/${parentId}/password`),
  linkChild: (parentId: number, studentId: number) =>
    request<void>('PUT', `/parents/${parentId}/children/${studentId}`),
  unlinkChild: (parentId: number, studentId: number) =>
    request<void>('DELETE', `/parents/${parentId}/children/${studentId}`),

  // репетитор: посещаемость и комментарии
  setAttendance: (lessonId: number, attendance: Attendance | null) =>
    request<void>('POST', `/lessons/${lessonId}/attendance`, { attendance }),
  studentComments: (studentId: number) =>
    request<StudentComments>('GET', `/students/${studentId}/comments`),
  addStudentComment: (studentId: number, text: string) =>
    request<StudentComment>('POST', `/students/${studentId}/comments`, { text }),
  deleteComment: (commentId: number) => request<void>('DELETE', `/comments/${commentId}`),
  setWorkComment: (workId: number, comment: string | null) =>
    request<void>('POST', `/works/${workId}/comment`, { comment }),

  // репетитор: оплаты
  /** Цена ученика; null стирает цену. Поле price всегда присутствует в теле. */
  setStudentPrice: (studentId: number, price: number | null) =>
    request<{ price: number | null }>('PUT', `/students/${studentId}/price`, { price }),
  /** Счета (по убыванию id), цена, серии, настройки оплаты, журнал списаний и очередь. */
  studentPayments: (studentId: number) =>
    request<StudentPayments>('GET', `/students/${studentId}/payments`),
  addPayment: (studentId: number, body: NewPayment) =>
    request<Payment>('POST', `/students/${studentId}/payments`, body),
  /** Правка счёта: передавать только меняемые поля. */
  updatePayment: (paymentId: number, patch: PaymentPatch) =>
    request<Payment>('PUT', `/payments/${paymentId}`, patch),
  deletePayment: (paymentId: number) => request<void>('DELETE', `/payments/${paymentId}`),
  /** month — "YYYY-MM"; сервер нормализует его в ответе. */
  paymentStats: (month: string) =>
    request<PaymentStats>('GET', '/payments/stats', undefined, { month }),
  /** Настройки оплаты ученика: передавать только меняемые поля; ответ — все настройки. */
  setStudentPaymentSettings: (studentId: number, body: StudentPaymentSettingsPatch) =>
    request<StudentPaymentSettings>('PUT', `/students/${studentId}/payment-settings`, body),
  /** Ручная правка остатка ±1 (delta: 1 | -1); в пути id ученика, в теле payment_id. Ответ — строка журнала. */
  adjustConsumption: (studentId: number, body: ManualBody) =>
    request<Consumption>('POST', `/students/${studentId}/consumptions`, body),
  /** Решение по pending-строке («списать»/«простить»); ответ — та же строка журнала после решения. */
  resolveConsumption: (consumptionId: number, body: ResolveBody) =>
    request<Consumption>('POST', `/consumptions/${consumptionId}/resolve`, body),
  /** Чеки счёта, новые сверху; только репетитору. */
  paymentReceipts: (paymentId: number) =>
    request<{ receipts: Receipt[] }>('GET', `/payments/${paymentId}/receipts`),

  // реквизиты оплаты: чтение любому авторизованному, запись репетитору
  paymentDetails: () => request<PaymentDetails>('GET', '/payment-settings'),
  /** Телефон; null стирает. Поле phone всегда присутствует в теле. */
  setPaymentPhone: (body: PhoneBody) => request<PaymentDetails>('PUT', '/payment-settings', body),
  /** Убирает QR из настроек и с диска; идемпотентно, 204. */
  removeQr: () => request<void>('DELETE', '/payment-settings/qr'),

  // настройки расписания: только репетитору
  settings: () => request<AppSettings>('GET', '/settings'),
  /** Полная замена девяти настроек; ответ — сохранённый снимок. */
  saveSettings: (body: AppSettings) => request<AppSettings>('PUT', '/settings', body),

  // репетитор: тесты
  tests: () => request<TestListItem[]>('GET', '/tests'),
  /** Папки библиотеки тестов. */
  testFolders: () => request<TestFolder[]>('GET', '/test-folders'),
  createTestFolder: (name: string) => request<TestFolder>('POST', '/test-folders', { name }),
  /** Перенос теста в папку или из неё (`null`). */
  setTestFolder: (id: number, folderId: number | null) =>
    request<void>('PUT', `/tests/${id}/folder`, { folder_id: folderId }),
  test: (id: number) => request<TestFull>('GET', `/tests/${id}`),
  createTest: (body: TestBody) => request<TestFull>('POST', '/tests', body),
  updateTest: (id: number, body: TestBody) => request<void>('PUT', `/tests/${id}`, body),
  deleteTest: (id: number) => request<void>('DELETE', `/tests/${id}`),
  assignTest: (id: number, body: AssignBody) =>
    request<Assigned>('POST', `/tests/${id}/assign`, body),
  testResults: (id: number) => request<TestResults>('GET', `/tests/${id}/results`),
  reviewAssignment: (id: number, body: ReviewBody) =>
    request<Submission>('POST', `/assignments/${id}/review`, body),
  unassign: (id: number) => request<void>('DELETE', `/assignments/${id}`),
  /** Уроки ученика или группы для выбора при назначении. */
  targetLessons: (who: Who) =>
    request<TargetLessons>('GET', '/lessons', undefined, { kind: who.kind, id: who.id }),

  // общее: назначения и файлы
  assignment: (id: number) => request<AssignmentDetail>('GET', `/assignments/${id}`),
  lessonTests: (lessonId: number) => request<LessonTests>('GET', `/lessons/${lessonId}/tests`),

  // ученик: тесты
  myTests: () => request<MyTests>('GET', '/my/tests'),
  submitTest: (
    id: number,
    answers: Record<string, unknown>,
    version?: number,
    identity?: AssignmentIdentity,
  ) =>
    request<Submission>('POST', `/assignments/${id}/submit`, {
      answers, version, ...(identity ?? {}),
    }),
  /** Пауза: сохраняет ответы и скрывает вопросы. */
  pauseTest: (
    id: number,
    answers: Record<string, unknown>,
    version: number,
    identity: AssignmentIdentity,
  ) =>
    request<Attempt>('POST', `/assignments/${id}/pause`, {
      answers, version, token: identity.token,
    }),
  /** Продолжение после паузы; черновик ответов остаётся до сдачи. */
  resumeTest: (id: number, version: number, identity: AssignmentIdentity) =>
    request<Attempt>('POST', `/assignments/${id}/resume`, {
      version, token: identity.token,
    }),

  // родитель: только чтение о своих детях
  parentChildren: () => request<ParentChildren>('GET', '/parent/children'),
  parentLessons: (childId: number, from?: DateStr) =>
    request<ParentLessons>('GET', `/parent/children/${childId}/lessons`, undefined, { from }),
  parentHomework: (childId: number, from?: DateStr) =>
    request<ParentHomework>('GET', `/parent/children/${childId}/homework`, undefined, { from }),
  parentTests: (childId: number) =>
    request<ParentTests>('GET', `/parent/children/${childId}/tests`),
  parentComments: (childId: number) =>
    request<StudentComments>('GET', `/parent/children/${childId}/comments`),
  /** Баннер оплат ребёнка: та же форма, что у ученика (myPayments). */
  parentPayments: (childId: number) =>
    request<PaymentsBanner>('GET', `/parent/children/${childId}/payments`),
}

/** Заголовок подписи для запросов с телом не-JSON (загрузка файлов). */
function authHeaders(): Record<string, string> {
  const headers: Record<string, string> = {}
  const data = initData()
  if (data) headers.Authorization = `tma ${data}`
  return headers
}

/** Текст ошибки из ответа сервера, как в request. */
async function responseError(res: Response): Promise<ApiError> {
  let message = SERVER_ERROR
  try {
    const json: unknown = await res.json()
    if (json && typeof json === 'object' && 'error' in json && typeof json.error === 'string') {
      message = json.error
    }
  } catch {
    // не JSON — остаётся общий текст
  }
  const err = new ApiError(res.status, message)
  if (res.status === 401 || res.status === 403) onAuthFailure(err)
  return err
}

/** Ученик: загрузка файла ответа (multipart), возвращает id и ссылку. */
export async function uploadTestFile(
  assignmentId: number,
  identity: AssignmentIdentity | undefined,
  question: string,
  file: File,
): Promise<Uploaded> {
  const form = new FormData()
  form.append('question', question)
  if (identity) form.append('token', identity.token)
  form.append('file', file)
  let res: Response
  try {
    res = await fetch(`/api/assignments/${assignmentId}/upload`, {
      method: 'POST',
      headers: authHeaders(),
      body: form,
    })
  } catch {
    throw new ApiError(0, NETWORK_ERROR)
  }
  if (!res.ok) throw await responseError(res)
  return (await res.json()) as Uploaded
}

/** Загрузка файла (multipart): поле file и необязательная подпись text; форма ответа — T. */
async function uploadLessonFile<T = FileAdded>(path: string, file: File, text?: string): Promise<T> {
  const form = new FormData()
  form.append('file', file)
  const caption = text?.trim()
  if (caption) form.append('text', caption)
  let res: Response
  try {
    res = await fetch(`/api${path}`, {
      method: 'POST',
      headers: authHeaders(),
      body: form,
    })
  } catch {
    throw new ApiError(0, NETWORK_ERROR)
  }
  if (!res.ok) throw await responseError(res)
  return (await res.json()) as T
}

/** Репетитор: файл материала к уроку. */
export function uploadMaterial(lessonId: number, file: File, text?: string): Promise<FileAdded> {
  return uploadLessonFile(`/lessons/${lessonId}/materials/upload`, file, text)
}

/** Репетитор: файл задания к уроку. */
export function uploadHomework(lessonId: number, file: File, text?: string): Promise<FileAdded> {
  return uploadLessonFile(`/lessons/${lessonId}/homework/upload`, file, text)
}

/** Ученик: файл работы к уроку. */
export function uploadWork(lessonId: number, file: File, text?: string): Promise<FileAdded> {
  return uploadLessonFile(`/lessons/${lessonId}/homework/works/upload`, file, text)
}

export function replaceLessonFile(source: FileSource, id: number, file: File): Promise<FileAdded> {
  return uploadLessonFile(`/files/${source}/${id}/replace`, file)
}

/** Ученик или родитель: чек об оплате счёта (multipart, поле file). Репетитору — 403. */
export function uploadReceipt(paymentId: number, file: File): Promise<ReceiptAdded> {
  return uploadLessonFile<ReceiptAdded>(`/payments/${paymentId}/receipts`, file)
}

/** Репетитор: QR-файл реквизитов (multipart, поле file, только картинка). */
export function uploadQr(file: File): Promise<QrAdded> {
  return uploadLessonFile<QrAdded>('/payment-settings/qr', file)
}

/** Скачанный файл и имя, под которым его нужно сохранить. */
interface Downloaded {
  blob: Blob
  filename: string
}

/** Имя из Content-Disposition: сначала RFC 5987 (filename*), затем quoted filename.
 *  Пустой параметр именем не считается, и в quoted-строке понимаем экранирование
 *  кавычки и обратной косой черты по RFC 6266: иначе имя обрезается на \". Пробелы
 *  по краям непустого имени — часть имени, их не срезаем: trim только отличает
 *  пустой параметр от имени. */
function dispositionFilename(header: string | null): string | null {
  if (header === null) return null
  const utf8 = /filename\*\s*=\s*UTF-8''([^;]+)/i.exec(header)
  if (utf8 !== null) {
    try {
      const name = decodeURIComponent(utf8[1].trim())
      if (name.trim()) return name
    } catch {
      // битое процентное кодирование — пробуем обычный filename
    }
  }
  const quoted = /filename\s*=\s*"((?:[^"\\]|\\.)*)"/i.exec(header)
  if (quoted === null) return null
  const name = quoted[1].replace(/\\(.)/g, '$1')
  return name.trim() ? name : null
}

/** Хвост после последней точки — уже расширение, в том числе длинное или не-ASCII:
 *  такое имя не дополняем. Пустой хвост и «5. задание» расширением не считаем. */
function hasExtension(name: string): boolean {
  return /\.[^\s./\\]+$/u.test(name)
}

/** PDF без расширения в имени получает .pdf: строки Telegram часто без типа файла.
 *  Расширение ищем в имени без крайних пробелов, но само имя не трогаем: «отчёт.pdf »
 *  уже с расширением и второго .pdf не получает. */
function pdfExtension(name: string, type: string): string {
  const mime = type.split(';')[0].trim().toLowerCase()
  if (mime !== 'application/pdf') return name
  return hasExtension(name.trim()) ? name : `${name}.pdf`
}

/** Скачивание файла по пути /api с подписью: имя берём из заголовка, затем запасное.
 *  Запасное имя из строки без крайних пробелов непустое — отдаём его как есть. */
async function downloadPath(path: string, fallback?: string | null): Promise<Downloaded> {
  let res: Response
  try {
    res = await fetch(`/api${path}`, { headers: authHeaders() })
  } catch {
    throw new ApiError(0, NETWORK_ERROR)
  }
  if (!res.ok) throw await responseError(res)
  const blob = await res.blob()
  const name = dispositionFilename(res.headers.get('Content-Disposition'))
    ?? (fallback?.trim() ? fallback : 'файл')
  return { blob, filename: pdfExtension(name, blob.type) }
}

/** Открывает blob в новой вкладке; ссылка живёт минуту. */
function openBlob(blob: Blob): void {
  const url = URL.createObjectURL(blob)
  window.open(url, '_blank', 'noopener')
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
}

/** Сохраняет blob: временная ссылка с атрибутом download. */
function saveBlob(blob: Blob, filename?: string | null): void {
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = filename || 'файл'
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
}

/** Скачивание файла ответа с подписью: ссылка без заголовка не откроется. */
export async function downloadUpload(id: number): Promise<Blob> {
  return (await downloadPath(`/uploads/${id}`)).blob
}

/** Открывает файл ответа в новой вкладке: скачивает с подписью и отдаёт blob-ссылке. */
export async function openUpload(id: number): Promise<void> {
  openBlob(await downloadUpload(id))
}

/** Скачивание файла урока с подписью: имя приходит в Content-Disposition. */
export async function downloadFile(
  source: FileSource,
  id: number,
  fallback?: string | null,
): Promise<Downloaded> {
  return downloadPath(`/files/${source}/${id}`, fallback)
}

export function canDownloadWithSession(): boolean {
  return !initData()
}

export function useNativeLessonDownload(size: number | null): boolean {
  return canDownloadWithSession() && (size ?? 0) > 20 * 1024 * 1024
}

export function lessonArchiveUrl(lessonId: number, source: FileSource): string {
  return `/api/lessons/${lessonId}/files/${source}/zip`
}

export async function saveLessonArchive(lessonId: number, source: FileSource): Promise<void> {
  const path = `/lessons/${lessonId}/files/${source}/zip`
  saveBlob((await downloadPath(path)).blob, 'файлы урока.zip')
}

/** Что можно показать во вкладке: медиа и обычный текст — везде, PDF — только вне
 *  Telegram, где вкладка остаётся живым предпросмотром. Документы в Mini App сразу
 *  скачиваются: blob: ссылка не несёт имени, и Telegram придумывает случайное. */
function previewInTab(blob: Blob): boolean {
  const mime = blob.type.split(';')[0].trim().toLowerCase()
  if (mime.startsWith('image/') || mime.startsWith('audio/') || mime.startsWith('video/')) return true
  if (mime === 'text/plain') return true
  return mime === 'application/pdf' && !inTelegram()
}

/** Открывает файл урока: медиа во вкладке, документы — именованным скачиванием. */
export async function openFile(
  source: FileSource,
  id: number,
  fallback?: string | null,
): Promise<void> {
  const file = await downloadFile(source, id, fallback)
  if (previewInTab(file.blob)) openBlob(file.blob)
  else saveBlob(file.blob, file.filename)
}

/** Сохраняет файл урока: blob-ссылка и временная ссылка с атрибутом download. */
export async function saveFile(
  source: FileSource,
  id: number,
  fallback?: string | null,
): Promise<void> {
  const file = await downloadFile(source, id, fallback)
  saveBlob(file.blob, file.filename)
}

/** Скачивание чека с подписью: ссылка без заголовка не откроется. */
export async function downloadReceipt(id: number): Promise<Blob> {
  return (await downloadPath(`/receipts/${id}/file`)).blob
}

/** Открывает чек в новой вкладке: скачивает с подписью и отдаёт blob-ссылке. */
export async function openReceipt(id: number): Promise<void> {
  openBlob(await downloadReceipt(id))
}

/** Сохраняет чек: blob-ссылка и временная ссылка с атрибутом download. */
export async function saveReceipt(id: number, filename?: string | null): Promise<void> {
  saveBlob(await downloadReceipt(id), filename)
}

/** Скачивание QR-файла с подписью; 404 «Файл не найден», когда QR не сохранён. */
export async function downloadQr(): Promise<Blob> {
  return (await downloadPath('/payment-settings/qr')).blob
}

/** Открывает QR в новой вкладке: скачивает с подписью и отдаёт blob-ссылке. */
export async function openQr(): Promise<void> {
  openBlob(await downloadQr())
}
