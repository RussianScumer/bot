// Initializes the separate development bot token and signs synthetic Telegram initData
// for opening the webapp in a plain browser under `pnpm dev`. The token is random and
// stored in webapp/.dev-auth.local (mode 0600, git-ignored); it is never read from the
// production token in ../.env and never printed. The server accepts initData for 24 h.
//
// Usage: pnpm dev:auth [<telegram id> [name]]   (default id: ADMIN_ID, i.e. the tutor)
//        node scripts/dev-init-data.mjs --print [<telegram id> [name]]
// With --print the signed initData goes to stdout and the token is not printed, e.g.
// for a second vite instance as a student:
//   BOT_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print 900001 Иван) \
//     pnpm dev --port 5174 --strictPort
import { chmodSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  DEV_AUTH_FILE,
  DEV_BOT_TOKEN,
  ensureDevAuth,
  readDevAuth,
  readEnvSetting,
  signInitData,
} from './dev-auth-lib.mjs'

const webapp = join(dirname(fileURLToPath(import.meta.url)), '..')
const envPath = join(webapp, '..', '.env')

function firstNonEmpty(...values) {
  for (const value of values) {
    if (value !== undefined && value !== null && String(value) !== '') return value
  }
  return undefined
}

const args = process.argv.slice(2).filter((a) => a !== '--print')
const print = process.argv.includes('--print')
const idRaw = firstNonEmpty(args[0], process.env.ADMIN_ID) ?? readEnvSetting(envPath, 'ADMIN_ID')
const id = Number(idRaw)
if (!Number.isSafeInteger(id)) throw new Error('Pass a Telegram id or set ADMIN_ID in the environment or ../.env')
const name = args[1] ?? 'Dev'
const explicitToken = firstNonEmpty(process.env.DEV_BOT_TOKEN)?.trim() || undefined

if (print) {
  let token = explicitToken
  if (!token) {
    const tutorIdRaw = firstNonEmpty(process.env.ADMIN_ID) ?? readEnvSetting(envPath, 'ADMIN_ID')
    const tutorId = Number(tutorIdRaw)
    if (tutorIdRaw !== undefined && Number.isSafeInteger(tutorId)) {
      token = ensureDevAuth({ webappDir: webapp, adminId: tutorId }).token
    } else {
      const file = join(webapp, DEV_AUTH_FILE)
      const existing = readDevAuth(file)
      if (existing[DEV_BOT_TOKEN]) {
        try { chmodSync(file, 0o600) } catch {}
        token = existing[DEV_BOT_TOKEN]
      }
    }
    if (!token) throw new Error('Run `pnpm dev:auth` or set DEV_BOT_TOKEN or ADMIN_ID')
  }
  process.stdout.write(signInitData(token, id, name))
} else {
  ensureDevAuth({ webappDir: webapp, adminId: id, token: explicitToken, name })
  console.log(`Saved tutor initData for id ${id} (${name}) to ${DEV_AUTH_FILE}. Restart \`pnpm dev\` to pick it up.`)
}
