// Seeds two dev students, a dev group with both, and a dev parent (fake id 900003)
// linked to both students, with rich past data — for hands-on testing of the webapp
// as tutor, student and parent side by side. Run with the backend up (cargo run):
//
//   node scripts/dev-seed.mjs
//
// Students are created through the tutor API. That API only accepts users who have
// written to the bot, so the fake Telegram users are inserted into SQLite directly
// (dev only, node:sqlite). The parent row and the past lessons go into SQLite directly
// too: the prod parent paths cannot make a positive-id Telegram parent, and the booking
// API refuses past times while attendance marks need past lessons. Everything else —
// attendance, homework, submitted works, a reviewed test, feed comments — goes through
// the API with signed initData for the tutor and the students. Notifications to the fake
// ids fail silently — the whole webapp flow stays testable. Prints the commands for the
// student and parent vite instances.
import { createHmac } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { DatabaseSync } from 'node:sqlite'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..')
const env = Object.fromEntries(
  readFileSync(join(root, '.env'), 'utf8')
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith('#') && line.includes('='))
    .map((line) => {
      const at = line.indexOf('=')
      return [line.slice(0, at).trim(), line.slice(at + 1).trim().replace(/^["']|["']$/g, '')]
    }),
)
const token = process.env.TELOXIDE_TOKEN ?? env.TELOXIDE_TOKEN
const adminId = Number(process.env.ADMIN_ID ?? env.ADMIN_ID)
if (!token || !Number.isSafeInteger(adminId)) throw new Error('TELOXIDE_TOKEN and ADMIN_ID must be set in ../.env')
const api = process.env.API_URL ?? 'http://localhost:8080'

// Same signing as dev-init-data.mjs: initData for the tutor, valid 24 h.
function initData(id, name) {
  const fields = {
    auth_date: String(Math.floor(Date.now() / 1000)),
    user: JSON.stringify({ id, first_name: name }),
  }
  const checkString = Object.keys(fields).sort().map((key) => `${key}=${fields[key]}`).join('\n')
  const secret = createHmac('sha256', 'WebAppData').update(token).digest()
  const hash = createHmac('sha256', secret).update(checkString).digest('hex')
  return new URLSearchParams({ ...fields, hash }).toString()
}

// Время в базе — RFC 3339 в UTC без долей секунды, суффикс «+00:00» (так пишет sqlx);
// SQL сравнивает строки посимвольно, поэтому формат обязан совпадать.
function stamp(d) { return d.toISOString().replace(/\.\d{3}Z$/, '+00:00') }
function utcStamp(daysAgo, hour) {
  const d = new Date()
  d.setUTCDate(d.getUTCDate() - daysAgo)
  d.setUTCHours(hour, 0, 0, 0)
  return stamp(d)
}

async function callAs(id, name, method, path, body) {
  const res = await fetch(api + '/api' + path, {
    method,
    headers: {
      Authorization: `tma ${initData(id, name)}`,
      ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  const json = await res.json().catch(() => null)
  if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${JSON.stringify(json)}`)
  return json
}
function call(method, path, body) { return callAs(adminId, 'Tutor', method, path, body) }

// Fake Telegram users: the tutor API adds students only among those who wrote the bot.
const dbUrl = process.env.DATABASE_URL ?? env.DATABASE_URL ?? 'sqlite://bot.db'
const dbPath = resolve(root, dbUrl.replace(/^sqlite:\/\//, '').split('?')[0])
const db = new DatabaseSync(dbPath)
const tutor = db.prepare('SELECT id FROM tutors WHERE id = ?').get(adminId)
if (!tutor) throw new Error('нет кабинета ADMIN_ID: сначала поднимите бэкенд (make dev)')
const students = [
  { id: 900001, name: 'Иван Dev' },
  { id: 900002, name: 'Мария Dev' },
]
const parent = { id: 900003, name: 'Ольга Dev' }
for (const s of [...students, parent]) {
  db.prepare('INSERT INTO users (id, username, name) VALUES (?, NULL, ?) ON CONFLICT(id) DO UPDATE SET name = excluded.name')
    .run(s.id, s.name)
}
// Родитель — напрямую в SQLite, как add_parent: боевые пути (/inviteparent, POST /api/parents)
// не дают родителя с положительным Telegram id, пригодным для initData. Строка принадлежит
// кабинету репетитора (owner_id = ADMIN_ID): чтения людей и посещаемости фильтруют по владельцу.
const parentRow = db.prepare(
  'INSERT INTO parents (user_id, name, created_at, owner_id) VALUES (?, ?, ?, ?) ' +
  'ON CONFLICT(owner_id, user_id) DO UPDATE SET name = excluded.name, active = 1 RETURNING id',
).get(parent.id, parent.name, stamp(new Date()), adminId)

const added = []
for (const s of students) {
  // AddedDto: поля ученика плюс delivered, id на верхнем уровне.
  const reply = await call('POST', '/students', { user: String(s.id), name: s.name })
  added.push(reply)
  console.log(`Student: ${s.name} (students.id ${reply.id}, telegram id ${s.id})`)
}
const group = await call('POST', '/groups', { name: 'Dev группа' })
for (const s of added) {
  await call('PUT', `/groups/${group.id}/members/${s.id}`, { member: true })
}
console.log(`Group: Dev группа (groups.id ${group.id}) with both students`)

for (const s of added) {
  db.prepare('INSERT INTO parent_students (parent_id, student_id, owner_id) VALUES (?, ?, ?) ON CONFLICT DO NOTHING')
    .run(parentRow.id, s.id, adminId)
}
// Прошедшие уроки — напрямую в SQLite: API записи отказывает на прошлое время,
// а посещаемость ставится только у прошедших уроков. Id 900001–900003 зарезервированы
// за dev-данными; повторный seed обновляет время, чтобы уроки оставались в 30-дневном
// окне родителя, и возвращает статус active (урок могли отменить руками).
const lessons = [
  { id: 900001, student_id: added[0].id, group_id: null, daysAgo: 7, attendance: 'attended' },
  { id: 900002, student_id: added[1].id, group_id: null, daysAgo: 5, attendance: 'absent' },
  { id: 900003, student_id: null, group_id: group.id, daysAgo: 3, attendance: 'absent' },
]
for (const l of lessons) {
  db.prepare(
    'INSERT INTO lessons (id, student_id, group_id, starts_at, ends_at, owner_id) VALUES (?, ?, ?, ?, ?, ?) ' +
    'ON CONFLICT(id) DO UPDATE SET student_id = excluded.student_id, group_id = excluded.group_id, ' +
    'starts_at = excluded.starts_at, ends_at = excluded.ends_at, owner_id = excluded.owner_id, status = \'active\'',
  ).run(l.id, l.student_id, l.group_id, utcStamp(l.daysAgo, 15), utcStamp(l.daysAgo, 16), adminId)
}
db.close()
console.log(`Parent: ${parent.name} (parents.id ${parentRow.id}, telegram id ${parent.id}) with both students`)

// Посещаемость — через API репетитора; повторный absent не уведомляет заново.
for (const l of lessons) {
  await call('POST', `/lessons/${l.id}/attendance`, { attendance: l.attendance })
}

// ДЗ на прошедших уроках API разрешает; создаём только если ещё нет (идемпотентность).
const homeworkTexts = [
  { lessonId: 900001, text: 'Прочитать главу 1 и решить задачи 1–3.' },
  { lessonId: 900003, text: 'Подготовить пересказ параграфа 2.' },
]
for (const h of homeworkTexts) {
  const { homework } = await call('GET', `/lessons/${h.lessonId}/homework`)
  if (homework.length === 0) {
    await call('POST', `/lessons/${h.lessonId}/homework/start`)
    await call('POST', `/lessons/${h.lessonId}/homework/text`, { text: h.text })
    await call('POST', `/lessons/${h.lessonId}/homework/finish`)
  }
}

// Работы учеников: Иван на своём уроке, оба — на групповом. Подпись ученика.
const works = [
  { lessonId: 900001, s: students[0], text: 'Задачи 1–3 решены. Ответы: 12, 7, 3.' },
  { lessonId: 900003, s: students[0], text: 'Пересказ параграфа 2 готов.' },
  { lessonId: 900003, s: students[1], text: 'Пересказ параграфа 2 готов.' },
]
for (const w of works) {
  const own = await callAs(w.s.id, w.s.name, 'GET', `/lessons/${w.lessonId}/homework/works`)
  if (own.works.length === 0) {
    await callAs(w.s.id, w.s.name, 'POST', `/lessons/${w.lessonId}/homework/submit`)
    await callAs(w.s.id, w.s.name, 'POST', `/lessons/${w.lessonId}/homework/works/text`, { text: w.text })
    await callAs(w.s.id, w.s.name, 'POST', `/lessons/${w.lessonId}/homework/finish`)
  }
}
// Комментарий репетитора к работе Ивана — только если ещё не комментировали.
const { works: listed } = await call('GET', '/lessons/900001/homework/works')
const work = listed.find((w) => w.student_name === students[0].name)
if (work && work.comment === null) {
  await call('POST', `/works/${work.id}/comment`, { comment: 'Молодец, всё верно!' })
}

// Библиотечный тест: назначение каждому ученику на его индивидуальный урок,
// сдача и проверка. Форма как в survey.ts, ответы удовлетворяют validate_data.
const TEST_TITLE = 'Dev тест'
const survey = { pages: [{ name: 'page1', elements: [
  { type: 'radiogroup', name: 'q1', title: 'Столица Франции?', isRequired: true,
    choices: [{ value: 'a', text: 'Париж' }, { value: 'b', text: 'Лондон' }] },
  { type: 'checkbox', name: 'q2', title: 'Чётные числа?', isRequired: true,
    choices: [{ value: 'a', text: '2' }, { value: 'b', text: '3' }, { value: 'c', text: '4' }] },
  { type: 'comment', name: 'q3', title: 'Решение задачи', isRequired: true },
  { type: 'file', name: 'q3_file', title: 'Файл к ответу (необязательно)',
    allowMultiple: true, allowImagesPreview: false },
] }] }
const key = { q1: 'a', q2: ['a', 'c'] }
let test = (await call('GET', '/tests')).find((t) => t.title === TEST_TITLE)
if (!test) {
  test = await call('POST', '/tests', { title: TEST_TITLE, json: survey, answers: key, allow_retakes: false })
}
const answers = { q1: 'a', q2: ['a', 'c'], q3: 'Решение: x = 2.' }
for (const [i, s] of students.entries()) {
  const lessonId = 900001 + i // индивидуальный урок ученика
  const { assignments } = await call('GET', `/tests/${test.id}/results`)
  let a = assignments.find((x) => x.student_id === added[i].id)
  if (!a) {
    const res = await call('POST', `/tests/${test.id}/assign`,
      { who: { kind: 'student', id: added[i].id }, lesson_id: lessonId })
    a = { id: res.assignment_ids[0], status: 'assigned' }
  }
  if (a.status === 'assigned') {
    await callAs(s.id, s.name, 'POST', `/assignments/${a.id}/submit`, { answers })
    a.status = 'submitted'
  }
  if (a.status === 'submitted') {
    await call('POST', `/assignments/${a.id}/review`, { grade: '5', comment: 'Отличная работа!' })
  }
}

// Заметки в ленту ученика — по одной на ученика, без дублей при повторном seed.
const feed = [
  { student: added[0], text: 'Иван хорошо работает на уроках, ДЗ сдаёт вовремя.' },
  { student: added[1], text: 'Марии стоит повторить прошедшие темы.' },
]
for (const c of feed) {
  const { comments } = await call('GET', `/students/${c.student.id}/comments`)
  if (comments.length === 0) {
    await call('POST', `/students/${c.student.id}/comments`, { text: c.text })
  }
}
console.log('Rich data: 3 past lessons (attendance, group), homework + works + comment, test reviewed, feed comments')

console.log('\nStudent vite instance (24 h session):')
console.log(`  VITE_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print ${students[0].id} Иван) pnpm dev --port 5174 --strictPort`)
console.log('\nParent vite instance (24 h session):')
console.log(`  VITE_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print ${parent.id} Ольга) pnpm dev --port 5175 --strictPort`)