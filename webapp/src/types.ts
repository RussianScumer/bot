// Типы API (зеркало src/web/*.rs). Времена — местное время зрителя (ученика/родителя) без
// смещения, для репетитора — его часовой пояс; Me.tz — действующий пояс вызывающего.

/** "YYYY-MM-DD" */
export type DateStr = string
/** "YYYY-MM-DDTHH:MM:SS" */
export type DateTimeStr = string

export type Role = 'tutor' | 'student' | 'parent' | 'unregistered'

export interface Me {
  role: Role
  name: string
  /** Telegram id или синтетический отрицательный id web-аккаунта. */
  id: number
  /** Логин входа по паролю; null — вход только через Telegram. */
  login: string | null
  tz: string
  /** Пояс устройства сохранён за пользователем; у репетитора всегда false. */
  tz_set: boolean
  /** "HH:MM" */
  work_start: string
  /** "HH:MM" */
  work_end: string
  step_minutes: number
  lesson_minutes: number
  today: DateStr
  /** `true` только у role = "unregistered": роль свободна и регистрация открыта. */
  can_register?: boolean
}

/** Ответ PUT /api/me/timezone: сервер всегда присылает tz и today. */
export interface SavedTimezone {
  tz: string
  today: DateStr
}

/** Настройки расписания репетитора (GET/PUT /api/settings, snake_case). */
export interface AppSettings {
  digest_time: string | null
  timezone: string
  work_start: string
  work_end: string
  step_minutes: number
  lesson_minutes: number
  reminder_minutes: number[]
  payment_reminder_days: number[]
  homework_reminder_hours: number[]
}

export interface Who {
  kind: 'student' | 'group'
  id: number
}

export type LessonStatus = 'active' | 'cancelled'

export type LessonPaymentStatus = 'paid' | 'unpaid' | 'no_invoices' | 'consumed' | 'pending'

export type Attendance = 'attended' | 'absent'

export interface Lesson {
  id: number
  start: DateTimeStr
  end: DateTimeStr
  title: string
  series_id: number | null
  status: LessonStatus
  student_id: number | null
  group_id: number | null
  stream_url: string | null
  board_url: string | null
  /** Отметка о посещении; null, пока репетитор не отметил. */
  attendance: Attendance | null
  /** число материалов */
  materials: number
  /** число заданий ДЗ */
  homework: number
  /** Срок сдачи ДЗ в поясе репетитора; null — срок не задан. */
  homework_due: DateTimeStr | null
  /** Сдано ли ДЗ: ученику — его сдача, родителю — всех его детей в уроке, репетитору — false. */
  homework_submitted: boolean
  /** число работ: репетитору всего, ученику его собственных */
  works: number
  /** число назначенных тестов: репетитору всех к уроку, ученику своих */
  tests: number
  /** Статус оплаты: будущий урок — покрытие по счетам, прошлый — журнал списаний; у группы — свод по активным участникам. */
  payment_status: LessonPaymentStatus
  /** почему урок нельзя менять, или null */
  locked: string | null
}

export interface MyLessons {
  lessons: Lesson[]
}

export interface Message {
  message: string
}

export interface Week {
  monday: DateStr
  today: DateStr
  lessons: Lesson[]
}

export interface LessonCard {
  lesson: Lesson
  /** имена участников группы; для урока ученика пусто */
  members: string[]
}

export interface SlotDay {
  day: DateStr
  starts: DateTimeStr[]
}

export interface Slots {
  days: SlotDay[]
}

export interface BookingCheck {
  who: Who
  start: DateTimeStr
  /** 1..=26 */
  weeks: number
}

export interface BookingRequest extends BookingCheck {
  skip_taken: boolean
}

export interface BookingChecked {
  title: string
  starts: DateTimeStr[]
  free: DateTimeStr[]
  taken: DateTimeStr[]
  summary: string
}

export interface Booked {
  lesson_ids: number[]
  summary: string
  delivered: boolean
}

export interface MoveCheck {
  start: DateTimeStr
  whole_series: boolean
}

export interface MoveRequest extends MoveCheck {
  skip_taken: boolean
}

export interface LessonMove {
  lesson_id: number
  from: DateTimeStr
  to: DateTimeStr
}

export interface MoveChecked {
  title: string
  whole_series: boolean
  moves: LessonMove[]
  free: LessonMove[]
  taken: LessonMove[]
  summary: string
}

export interface Moved {
  lesson_ids: number[]
  summary: string
  delivered: boolean
}

export interface Cancelled {
  cancelled: DateTimeStr[]
  summary: string
  delivered: boolean
}

/** Тело PUT /api/lessons/{id}/duration: целые минуты больше нуля; whole_series — вся будущая серия. */
export interface DurationRequest {
  minutes: number
  whole_series: boolean
}

/** Ответ правки длительности: форма Moved. */
export interface DurationChanged {
  lesson_ids: number[]
  summary: string
  delivered: boolean
}

export interface Student {
  id: number
  user_id: number
  name: string
  note: string | null
  stream_url: string | null
  board_url: string | null
  /** Логин входа по паролю; null — ученик только через Telegram. */
  login: string | null
  /** Цена занятия в целых рублях; null — не задана. */
  price: number | null
  /** Длительность занятия в целых минутах; null — стандартная длительность. */
  lesson_minutes: number | null
  /** Текущий счёт: последний неоплаченный, иначе последний вообще; null — счетов нет. */
  payment: PaymentSummary | null
}

export interface NewStudent {
  /** "@username" или числовой id */
  user: string
  name: string | null
}

export interface AddedStudent extends Student {
  delivered: boolean
}

/** Тело POST /api/web-students: ученик без Telegram. */
export interface NewWebStudent {
  name: string
  phone: string
  note: string | null
}

/** Ответ создания: поля ученика плюс пароль, который показывается один раз. */
export interface WebStudent extends Student {
  password: string
}

/** Ответ сброса пароля: новый пароль один раз. */
export interface PasswordReset {
  password: string
}

// Родители (зеркало src/web/routes/people.rs и parent.rs).

/** Ребёнок родителя в списках: только id и имя. */
export interface Child {
  id: number
  name: string
}

export interface Parent {
  id: number
  user_id: number
  name: string
  /** Логин входа по паролю; null — родитель только через Telegram. */
  login: string | null
  children: Child[]
}

export interface Parents {
  parents: Parent[]
}

/** Тело POST /api/parents: родитель без Telegram (заметки у родителя нет). */
export interface NewWebParent {
  name: string
  phone: string
}

/** Ответ создания (201): поля родителя плюс пароль, который показывается один раз. */
export interface WebParent extends Parent {
  password: string
}

/** Заметка репетитора об ученике; время — местное репетитора. */
export interface StudentComment {
  id: number
  text: string
  created_at: DateTimeStr
}

export interface StudentComments {
  comments: StudentComment[]
}

/** Родитель: привязанные активные дети. */
export interface ParentChildren {
  children: Child[]
}

export interface ParentLessons {
  lessons: Lesson[]
}

/** Урок с заданием и работами ребёнка: карточка ДЗ родителя. */
export interface ParentHomeworkItem {
  lesson: Lesson
  homework: FileItem[]
  works: WorkItem[]
}

export interface ParentHomework {
  items: ParentHomeworkItem[]
}

export interface ParentTests {
  tests: Assignment[]
}

export interface NewInvite {
  name: string
  note: string | null
}

export interface Invite {
  link: string
  expires: DateTimeStr
}

export interface Group {
  id: number
  name: string
  /** Длительность занятия в целых минутах; null — стандартная длительность. */
  lesson_minutes: number | null
  stream_url: string | null
  board_url: string | null
  /** может содержать id неактивных учеников */
  member_ids: number[]
}

export interface Membership {
  member: boolean
  delivered: boolean
}

export interface StreamUrl {
  url: string | null
}

// Оплаты (зеркало src/web/routes/payments.rs, payment_settings.rs, receipts.rs и src/web/dto.rs).

/** Счёт за пакет занятий или за урок; время — местное время репетитора. */
export interface Payment {
  id: number
  student_id: number
  series_id: number | null
  /** Урок счёта per_lesson; null у пакетного счёта. */
  lesson_id: number | null
  /** число занятий в пакете, >= 1 */
  lessons: number
  /** сумма в целых рублях, >= 0 */
  amount: number
  due: DateStr
  paid: boolean
  paid_at: DateTimeStr | null
  created_at: DateTimeStr
  /** Остаток: lessons плюс знаковая сумма delta журнала списаний. */
  remaining: number
  /** Число загруженных чеков. */
  receipt_count: number
}

/** Сводка текущего счёта для столбца в списке учеников (Student.payment). */
export interface PaymentSummary {
  id: number
  lessons: number
  amount: number
  due: DateStr
  paid: boolean
}

/** Статистика: оплачено за месяц (по месяцу paid_at) и не оплачено сейчас. */
export interface PaymentStats {
  /** "YYYY-MM", нормализованный сервером */
  month: string
  paid_count: number
  paid_amount: number
  unpaid_count: number
  unpaid_amount: number
}

/** Серия для формы создания счёта; first — местная дата первого активного урока. */
export interface SeriesOption {
  series_id: number
  title: string
  /** число активных уроков серии (прошлых и будущих) */
  lessons: number
  first: DateStr
}

/** Тело POST /api/students/{id}/payments; серия и урок необязательны. */
export interface NewPayment {
  series_id?: number | null
  /** Счёт за один урок (per_lesson): lessons должен быть 1, урок активный и этого ученика. */
  lesson_id?: number | null
  lessons: number
  amount: number
  due: DateStr
}

/** Тело PUT /api/payments/{id}: отсутствующие поля не меняются. */
export interface PaymentPatch {
  paid?: boolean
  amount?: number
  due?: DateStr
  lessons?: number
}

/** Режим оплаты занятий ученика (models::PaymentMode, snake_case). */
export type PaymentMode = 'package' | 'per_lesson'

/** Получатель напоминаний об оплате (models::ReminderRecipient, lowercase). */
export type ReminderRecipient = 'student' | 'both' | 'parent'

/** Настройки оплаты ученика (SettingsDto); parent_linked — привязан активный родитель. */
export interface StudentPaymentSettings {
  individual: PaymentMode
  group: PaymentMode
  recipient: ReminderRecipient
  parent_linked: boolean
}

/** Тело PUT /api/students/{id}/payment-settings: отсутствующие поля не меняются. */
export interface StudentPaymentSettingsPatch {
  individual?: PaymentMode
  group?: PaymentMode
  recipient?: ReminderRecipient
}

/** Реквизиты оплаты репетитора (PaymentDetailsDto); qr_url — "/api/payment-settings/qr" или null. */
export interface PaymentDetails {
  phone: string | null
  qr_url: string | null
}

/** Причина строки журнала списаний (models::ConsumptionReason, snake_case). */
export type ConsumptionReason = 'attended' | 'absence_burn' | 'paid' | 'manual' | 'forgiven' | 'pending'

/** Строка журнала списаний (ConsumptionDto); время — местное репетитора. */
export interface Consumption {
  id: number
  payment_id: number
  /** Урок автоматической строки; null у ручной правки. */
  lesson_id: number | null
  student_id: number
  /** Знаковая дельта: списание −1, возврат +1, решения (pending/forgiven) 0. */
  delta: number
  reason: ConsumptionReason
  created_at: DateTimeStr
  lesson_start: DateTimeStr | null
}

/** Очередь «списать или простить» (PendingItem): pending-строка с именем ученика и уроком. */
export interface PendingItem {
  id: number
  student_id: number
  student_name: string
  lesson_id: number
  lesson_start: DateTimeStr
  lesson_title: string
  created_at: DateTimeStr
}

/** Чек в списке репетитора (ReceiptDto); url — "/api/receipts/{id}/file". */
export interface Receipt {
  id: number
  filename: string
  mime: string
  size: number
  url: string
  uploader_role: 'student' | 'parent'
  created_at: DateTimeStr
}

/** Ответ на загрузку чека (201, ReceiptAdded). */
export interface ReceiptAdded {
  id: number
  url: string
}

/** Ответ на загрузку QR (201, QrDto). */
export interface QrAdded {
  qr_url: string | null
}

/** Ответ GET /api/students/{id}/payments (StudentPayments). */
export interface StudentPayments {
  price: number | null
  payments: Payment[]
  series: SeriesOption[]
  settings: StudentPaymentSettings
  consumptions: Consumption[]
  pending: PendingItem[]
}

/** Баннер оплат ученика/родителя (PaymentsBanner): последний неоплаченный счёт, реквизиты, «чек отправлен». */
export interface PaymentsBanner {
  payment: Payment | null
  details: PaymentDetails
  receipt_sent: boolean
}

/** Тело POST /api/students/{id}/consumptions: ручная правка ±1; оба поля обязательны. */
export interface ManualBody {
  payment_id: number
  delta: number
}

/** Тело POST /api/consumptions/{id}/resolve (ResolveBody); неверная строка — 400. */
export interface ResolveBody {
  decision: 'consume' | 'forgive'
}

/** Тело PUT /api/payment-settings: поле обязательно, null стирает телефон. */
export interface PhoneBody {
  phone: string | null
}

// Тесты (зеркало src/web/routes/tests.rs).

export type SubmissionStatus = 'assigned' | 'submitted' | 'reviewed'

/** Папка библиотеки тестов репетитора. */
export interface TestFolder {
  id: number
  name: string
}

/** Тест в списке библиотеки. */
export interface TestListItem {
  id: number
  title: string
  questions: number
  assignments: number
  allow_retakes: boolean
  /** Папка библиотеки; null — без папки. */
  folder_id: number | null
  created_at: DateTimeStr
}

/** Полный тест для конструктора: SurveyJS JSON и ключ правильных ответов. */
export interface TestFull {
  id: number
  title: string
  json: SurveyJson
  answers: Record<string, string | string[]>
  allow_retakes: boolean
  /** Разрешена ли пауза во время прохождения. */
  pausable: boolean
  created_at: DateTimeStr
}

export interface TestBody {
  title: string
  json: SurveyJson
  answers: Record<string, string | string[]>
  allow_retakes: boolean
  pausable: boolean
}

/** Назначение теста ученику со статусом последней сдачи. */
export interface Assignment {
  id: number
  test_id: number
  title: string
  student_id: number
  student_name: string
  lesson_id: number | null
  lesson_start: DateTimeStr | null
  allow_retakes: boolean
  status: SubmissionStatus
  auto_score: number | null
  auto_total: number | null
  grade: string | null
  /** Комментарий проверки последней сдачи; null, если не оставлен. */
  comment: string | null
  created_at: DateTimeStr
  submitted_at: DateTimeStr | null
}

/** Сдача: данные SurveyJS, автопроверка и оценка репетитора. */
export interface Submission {
  id: number
  answers: Record<string, unknown>
  auto_score: number | null
  auto_total: number | null
  grade: string | null
  comment: string | null
  status: 'submitted' | 'reviewed'
  submitted_at: DateTimeStr
  reviewed_at: DateTimeStr | null
}

export interface TestUpload {
  id: number
  question: string
  filename: string
  mime: string
  size: number
  url: string
}

/**
 * Идентичность строки назначения: SQLite переиспользует id после удаления,
 * поэтому запросы записи возвращают случайную метку строки.
 */
export interface AssignmentIdentity {
  token: string
}

/** Состояние попытки: пауза, версия и черновик ответов. */
export interface Attempt extends AssignmentIdentity {
  /** Живой флаг теста или уже начатая пауза. */
  pausable: boolean
  paused_at: DateTimeStr | null
  /** Версия для защиты от устаревших вкладок. */
  version: number
  /** Черновик ответов; сервер отдаёт его только ученику-владельцу. */
  draft?: Record<string, unknown>
}

/** Детали назначения: ученику без правильных ответов. */
export interface AssignmentDetail {
  assignment: Assignment
  json: SurveyJson
  /** правильные ответы, только репетитору */
  answers?: Record<string, string | string[]>
  /** ожидаемые ответы точных вопросов; ученику и родителю только после сдачи */
  typed_answers?: Record<string, string>
  submission: Submission | null
  uploads: TestUpload[]
  attempt: Attempt
}

export interface AssignBody {
  who: Who
  lesson_id?: number | null
  student_ids?: number[]
}

export interface Assigned {
  assignment_ids: number[]
  delivered: boolean
}

export interface ReviewBody {
  grade: string
  comment?: string | null
}

export interface Uploaded {
  id: number
  url: string
}

export interface MyTests {
  tests: Assignment[]
}

export interface TestResults {
  title: string
  assignments: Assignment[]
}

export interface LessonTests {
  title: string
  start: DateTimeStr
  tests: Assignment[]
}

export interface TargetLessons {
  lessons: Lesson[]
}

// SurveyJS JSON, который собирает конструктор (src/service/tests.rs проверяет форму).

export interface SurveyChoice {
  value: string
  text: string
}

export interface SurveyElement {
  type: 'radiogroup' | 'checkbox' | 'comment' | 'file' | 'text'
  name: string
  title: string
  isRequired?: boolean
  choices?: SurveyChoice[]
  allowMultiple?: boolean
  allowImagesPreview?: boolean
  /** пояснение к вопросу; ученик видит его только после сдачи */
  explanation?: string
}

export interface SurveyJson {
  pages: { name: string; elements: SurveyElement[] }[]
}

// Браузерный вход (зеркало src/web/routes/auth.rs).

export interface AuthInfo {
  enabled: boolean
  bot_username: string | null
}

/** Ответ привязки: одноразовый токен и ссылка t.me для бота. */
export interface TelegramLink { token: string; url: string }

export interface WidgetUser {
  id: number
  first_name: string
  last_name?: string
  username?: string
  photo_url?: string
  auth_date: number
  hash: string
}

/** Тело POST /api/workspaces: имя кабинета и часовой пояс. */
export interface NewWorkspace {
  name: string
  timezone: string
}

/** Ответ POST /api/workspaces: id кабинета и признак первой записи. */
export interface Workspace {
  workspace_id: number
  created: boolean
}

// Файлы (зеркало src/web/routes/files.rs).

export type FileSource = 'materials' | 'homework' | 'works'

export type MaterialKind = 'text' | 'photo' | 'document' | 'video' | 'audio' | 'voice' | 'board'

/** Текст или вложение урока. У доступного файла есть ссылка на скачивание. */
export interface FileItem {
  id: number
  kind: MaterialKind
  text: string | null
  filename: string | null
  mime: string | null
  size: number | null
  url: string | null
  needs_web_upload: boolean
}

/** Работа ученика: файл, имя ученика и комментарий репетитора. */
export interface WorkItem extends FileItem {
  student_name: string
  /** Комментарий репетитора к работе; null, пока не оставлен. */
  comment: string | null
}

/** Ответ на успешное добавление файла или текста (201). */
export interface FileAdded {
  id: number
  url: string | null
}

// ДЗ: срок и статус сдачи (зеркало src/service/homework.rs и src/web/routes/lessons.rs).

/** Сдача ДЗ одним учеником: время местное репетитора, late — сдал после срока. */
export interface StudentStatus {
  student_id: number
  name: string
  submitted_at: DateTimeStr | null
  late: boolean
}

/** Статус сдачи ДЗ урока: срок, счётчики и список активных получателей. */
export interface HomeworkStatus {
  due: DateTimeStr | null
  submitted: number
  total: number
  students: StudentStatus[]
}

/** Урок с ДЗ для обзора репетитора: времена местные, счётчики сдачи. */
export interface HomeworkOverviewItem {
  lesson_id: number
  title: string
  start: DateTimeStr
  due: DateTimeStr | null
  submitted: number
  total: number
}

/** Ответ GET /api/homework: не больше 30 уроков, по сроку, без срока — в конце. */
export interface HomeworkOverview {
  items: HomeworkOverviewItem[]
}
