// Типы API (зеркало src/web/*.rs). Времена — местное время репетитора без смещения.

/** "YYYY-MM-DD" */
export type DateStr = string
/** "YYYY-MM-DDTHH:MM:SS" */
export type DateTimeStr = string

export type Role = 'tutor' | 'student'

export interface Me {
  role: Role
  name: string
  tz: string
  /** "HH:MM" */
  work_start: string
  /** "HH:MM" */
  work_end: string
  step_minutes: number
  lesson_minutes: number
  today: DateStr
}

export interface Who {
  kind: 'student' | 'group'
  id: number
}

export type LessonStatus = 'active' | 'cancelled'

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
  /** число материалов */
  materials: number
  /** число заданий ДЗ */
  homework: number
  /** число работ: репетитору всего, ученику его собственных */
  works: number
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

export interface Student {
  id: number
  user_id: number
  name: string
  note: string | null
  stream_url: string | null
}

export interface NewStudent {
  /** "@username" или числовой id */
  user: string
  name: string | null
}

export interface AddedStudent extends Student {
  delivered: boolean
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
  stream_url: string | null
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
