// Seeds two dev students and a dev group with both, for hands-on testing of the
// webapp as tutor and student side by side. Run with the backend up (cargo run):
//
//   node scripts/dev-seed.mjs
//
// Students are created through the tutor API. That API only accepts users who have
// written to the bot, so the fake Telegram users are inserted into SQLite directly
// (dev only, node:sqlite). Notifications to the fake ids fail silently — the whole
// webapp flow stays testable. Prints the commands for the student vite instance.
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

async function call(method, path, body) {
  const res = await fetch(api + '/api' + path, {
    method,
    headers: {
      Authorization: `tma ${initData(adminId, 'Tutor')}`,
      ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  const json = await res.json().catch(() => null)
  if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${JSON.stringify(json)}`)
  return json
}

// Fake Telegram users: the tutor API adds students only among those who wrote the bot.
const dbUrl = process.env.DATABASE_URL ?? env.DATABASE_URL ?? 'sqlite://bot.db'
const dbPath = resolve(root, dbUrl.replace(/^sqlite:\/\//, '').split('?')[0])
const db = new DatabaseSync(dbPath)
const students = [
  { id: 900001, name: 'Иван Dev' },
  { id: 900002, name: 'Мария Dev' },
]
for (const s of students) {
  db.prepare('INSERT INTO users (id, username, name) VALUES (?, NULL, ?) ON CONFLICT(id) DO UPDATE SET name = excluded.name')
    .run(s.id, s.name)
}
db.close()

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
console.log('\nStudent vite instance (24 h session):')
console.log(`  VITE_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print ${students[0].id} Иван) pnpm dev --port 5174 --strictPort`)