// Node-only helpers for development authentication. The dev bot token is generated
// separately from the production Telegram token and stored in webapp/.dev-auth.local
// with mode 0600. Values from this module must never be logged or exposed to clients.
import { createHmac, randomBytes } from 'node:crypto'
import {
  chmodSync,
  closeSync,
  openSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs'
import { basename, dirname, join } from 'node:path'

export const DEV_AUTH_FILE = '.dev-auth.local'
export const DEV_BOT_TOKEN = 'DEV_BOT_TOKEN'
export const DEV_ADMIN_ID = 'DEV_ADMIN_ID'
export const BOT_DEV_INIT_DATA = 'BOT_DEV_INIT_DATA'

// Path-boundary /api match shared by the Vite guard middleware and proxy context.
export const API_PROXY_CONTEXT = '^/api(?:[/?#]|$)'

export function isApiPath(url) {
  const path = String(url ?? '').split(/[?#]/)[0]
  return /^\/api(?:\/|$)/.test(path)
}

// Vite fs.deny entries for the dev credential file and both the current and legacy
// double-dot temporary names (stale temps may still exist on disk).
export const DEV_AUTH_FS_DENY = [
  '**/.dev-auth.local',
  '**/.dev-auth.local.*',
  '**/..dev-auth.local.*',
]

export function checkDevRequestGuard(headers, { url, port, method = 'GET', devCredentialMode = false } = {}) {
  const apiRequest = isApiPath(url)
  // In dev-credential mode the proxy is the only auth injector, so strip any client
  // Authorization before proxying. Without a configured dev credential, genuine
  // Telegram tma / Bearer headers pass through untouched.
  if (apiRequest && devCredentialMode) delete headers.authorization
  if (!isAllowedDevHost(headers?.host, port)) return true
  return apiRequest && isDefinitelyUntrustedDevRequest(headers, port, method)
}

export function applyDevProxyAuthorization(
  proxyReq,
  headers,
  { port, method = 'GET', devInitData = '', devCredentialMode = devInitData !== '' } = {},
) {
  if (!devCredentialMode) return
  proxyReq.removeHeader('authorization')
  if (shouldInjectDevAuth(headers, port, method)) {
    proxyReq.setHeader('Authorization', `tma ${devInitData}`)
  }
}

export function parseEnvLines(text) {
  const result = {}
  for (const rawLine of String(text).split(/\r?\n/)) {
    const line = rawLine.trim()
    if (!line || line.startsWith('#') || !line.includes('=')) continue
    const at = line.indexOf('=')
    const key = line.slice(0, at).trim()
    if (!key) continue
    let value = line.slice(at + 1).trim()
    if (value.length >= 2 && (value[0] === '"' || value[0] === "'") && value[value.length - 1] === value[0]) {
      value = value.slice(1, -1)
    }
    result[key] = value
  }
  return result
}

export function readDevAuth(file) {
  try {
    return parseEnvLines(readFileSync(file, 'utf8'))
  } catch (err) {
    if (err && err.code === 'ENOENT') return {}
    throw err
  }
}

/** Read a single non-secret key from an env-style file without retaining other keys. */
export function readEnvSetting(file, key) {
  let text
  try {
    text = readFileSync(file, 'utf8')
  } catch (err) {
    if (err && err.code === 'ENOENT') return undefined
    throw err
  }
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim()
    if (!line || line.startsWith('#') || !line.includes('=')) continue
    const parsed = parseEnvLines(line)
    if (Object.prototype.hasOwnProperty.call(parsed, key)) return parsed[key]
  }
  return undefined
}

export function signInitData(token, id, name = 'Dev', authDateSeconds = Math.floor(Date.now() / 1000)) {
  if (typeof token !== 'string' || token === '') throw new Error('dev bot token is empty')
  if (!Number.isSafeInteger(id)) throw new Error('Pass a Telegram id')
  if (typeof name !== 'string' || name === '') throw new Error('Pass a name')
  if (!Number.isSafeInteger(authDateSeconds)) throw new Error('Pass authDateSeconds as an integer')
  const fields = {
    auth_date: String(authDateSeconds),
    user: JSON.stringify({ id, first_name: name }),
  }
  const checkString = Object.keys(fields)
    .sort()
    .map((key) => `${key}=${fields[key]}`)
    .join('\n')
  const secret = createHmac('sha256', 'WebAppData').update(token).digest()
  const hash = createHmac('sha256', secret).update(checkString).digest('hex')
  return new URLSearchParams({ ...fields, hash }).toString()
}

export function devAuthTempPath(file) {
  const dir = dirname(file)
  return join(dir, `${basename(file)}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`)
}

function writeAtomic0600(file, content) {
  const tmp = devAuthTempPath(file)
  let fd
  try {
    fd = openSync(tmp, 'wx', 0o600)
    writeFileSync(fd, content)
    closeSync(fd)
    fd = undefined
    chmodSync(tmp, 0o600)
    renameSync(tmp, file)
  } catch (err) {
    if (fd !== undefined) {
      try { closeSync(fd) } catch {}
    }
    try { unlinkSync(tmp) } catch {}
    throw err
  }
}

export function ensureDevAuth({ webappDir, adminId, token, name = 'Dev', authDateSeconds } = {}) {
  if (!webappDir) throw new Error('webappDir is required')
  const file = join(webappDir, DEV_AUTH_FILE)
  const existing = readDevAuth(file)
  const resolvedToken = token || existing[DEV_BOT_TOKEN] || randomBytes(32).toString('hex')
  const resolvedAdminId = Number(adminId ?? existing[DEV_ADMIN_ID])
  if (!Number.isSafeInteger(resolvedAdminId)) {
    throw new Error('Pass a Telegram id or set ADMIN_ID in the environment or ../.env')
  }
  const initData = signInitData(resolvedToken, resolvedAdminId, name, authDateSeconds)
  const content =
    `${DEV_BOT_TOKEN}=${resolvedToken}\n` +
    `${DEV_ADMIN_ID}=${resolvedAdminId}\n` +
    `${BOT_DEV_INIT_DATA}=${initData}\n`
  writeAtomic0600(file, content)
  return { file, token: resolvedToken, adminId: resolvedAdminId, initData }
}

function headerValue(headers, name) {
  if (!headers || typeof headers !== 'object') return undefined
  const target = name.toLowerCase()
  for (const [key, value] of Object.entries(headers)) {
    if (key.toLowerCase() !== target) continue
    if (Array.isArray(value)) return value.join(', ')
    return value === undefined ? undefined : String(value)
  }
  return undefined
}

export function isAllowedDevHost(hostHeader, port) {
  const portText = String(port)
  if (!/^\d+$/.test(portText)) return false
  if (typeof hostHeader !== 'string' || hostHeader === '') return false
  return (
    hostHeader === `localhost:${portText}` ||
    hostHeader === `127.0.0.1:${portText}` ||
    hostHeader === `[::1]:${portText}`
  )
}

export function shouldInjectDevAuth(headers, port, method = 'GET') {
  const host = headerValue(headers, 'host')
  if (!isAllowedDevHost(host, port)) return false
  if (headerValue(headers, 'sec-fetch-site') !== 'same-origin') return false
  const origin = headerValue(headers, 'origin')
  if (origin !== undefined && origin !== `http://${host}`) return false
  const normalizedMethod = String(method ?? 'GET').toUpperCase()
  if (normalizedMethod !== 'GET' && normalizedMethod !== 'HEAD' && origin === undefined) return false
  return true
}

export function isDefinitelyUntrustedDevRequest(headers, port, method = 'GET') {
  void method
  const host = headerValue(headers, 'host')
  if (!isAllowedDevHost(host, port)) return true
  const origin = headerValue(headers, 'origin')
  if (origin !== undefined && origin !== `http://${host}`) return true
  const secFetchSite = headerValue(headers, 'sec-fetch-site')
  if (secFetchSite !== undefined && secFetchSite !== 'same-origin') return true
  return false
}
