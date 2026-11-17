// Signs a Telegram WebApp initData with the bot token from ../.env so the webapp can be
// opened in a plain browser under `pnpm dev`. Writes VITE_DEV_INIT_DATA to
// .env.development.local (git-ignored). The server accepts it for 24 hours.
//
// Usage: pnpm dev:auth [<telegram id> [name]]   (default id: ADMIN_ID, i.e. the tutor)
//        node scripts/dev-init-data.mjs --print [<telegram id> [name]]
// With --print the initData goes to stdout instead of the env file, e.g. for a second
// vite instance as a student:
//   VITE_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print 900001 Иван) \
//     pnpm dev --port 5174 --strictPort
import { createHmac } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const webapp = join(dirname(fileURLToPath(import.meta.url)), '..')
const env = Object.fromEntries(
  readFileSync(join(webapp, '..', '.env'), 'utf8')
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith('#') && line.includes('='))
    .map((line) => {
      const at = line.indexOf('=')
      return [line.slice(0, at).trim(), line.slice(at + 1).trim().replace(/^["']|["']$/g, '')]
    }),
)
const token = process.env.TELOXIDE_TOKEN ?? env.TELOXIDE_TOKEN
if (!token) throw new Error('TELOXIDE_TOKEN not found in ../.env')
const args = process.argv.slice(2).filter((a) => a !== '--print')
const print = process.argv.includes('--print')
const id = Number(args[0] ?? process.env.ADMIN_ID ?? env.ADMIN_ID)
if (!Number.isSafeInteger(id)) throw new Error('Pass a Telegram id or set ADMIN_ID in ../.env')
const name = args[1] ?? 'Dev'

const fields = {
  auth_date: String(Math.floor(Date.now() / 1000)),
  user: JSON.stringify({ id, first_name: name }),
}
const checkString = Object.keys(fields)
  .sort()
  .map((key) => `${key}=${fields[key]}`)
  .join('\n')
const secret = createHmac('sha256', 'WebAppData').update(token).digest()
const hash = createHmac('sha256', secret).update(checkString).digest('hex')
const initData = new URLSearchParams({ ...fields, hash }).toString()

if (print) {
  process.stdout.write(initData)
} else {
  writeFileSync(join(webapp, '.env.development.local'), `VITE_DEV_INIT_DATA=${initData}\n`)
  console.log(`Signed initData for id ${id} (${name}), valid 24 h. Restart \`pnpm dev\` to pick it up.`)
}
