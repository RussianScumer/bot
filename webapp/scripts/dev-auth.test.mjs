import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { createHmac } from 'node:crypto'
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { basename, dirname, join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  API_PROXY_CONTEXT,
  DEV_ADMIN_ID,
  DEV_AUTH_FILE,
  DEV_AUTH_FS_DENY,
  DEV_BOT_TOKEN,
  BOT_DEV_INIT_DATA,
  applyDevProxyAuthorization,
  checkDevRequestGuard,
  devAuthTempPath,
  ensureDevAuth,
  isAllowedDevHost,
  isApiPath,
  isDefinitelyUntrustedDevRequest,
  parseEnvLines,
  readDevAuth,
  shouldInjectDevAuth,
  signInitData,
} from './dev-auth-lib.mjs'

const SYNTHETIC_PROD_TOKEN = 'synthetic-production-token-fixture-not-real'
const SYNTHETIC_DEV_TOKEN = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'

function tempWebapp(t) {
  const root = mkdtempSync(join(tmpdir(), 'bot-dev-auth-test-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const webappDir = join(root, 'webapp')
  mkdirSync(webappDir, { recursive: true })
  // The parent directory fixture mimics a production ../.env with a planted token.
  writeFileSync(join(root, '.env'), `TELOXIDE_TOKEN=${SYNTHETIC_PROD_TOKEN}\nADMIN_ID=424242\n`)
  return { root, webappDir }
}

function tempCliWebapp(t) {
  const fixture = tempWebapp(t)
  const scriptsDir = join(fixture.webappDir, 'scripts')
  mkdirSync(scriptsDir, { recursive: true })
  const sourceDir = dirname(fileURLToPath(import.meta.url))
  for (const name of ['dev-auth-lib.mjs', 'dev-init-data.mjs']) {
    copyFileSync(join(sourceDir, name), join(scriptsDir, name))
  }
  return fixture
}

function runCli(webappDir, args, extraEnv = {}) {
  return spawnSync(process.execPath, ['scripts/dev-init-data.mjs', ...args], {
    cwd: webappDir,
    env: { PATH: process.env.PATH ?? '', ...extraEnv },
    encoding: 'utf8',
  })
}

test('parseEnvLines ignores comments/blank lines and strips matching quotes', () => {
  assert.deepEqual(
    parseEnvLines('# comment\n\nA=1\nB = "two words"\nC=\'three\'\nD="mismatch\'\n'),
    { A: '1', B: 'two words', C: 'three', D: '"mismatch\'' },
  )
})

test('ensureDevAuth creates mode 0600 file, keeps token separate from planted env, and does not print it', (t) => {
  const { webappDir } = tempWebapp(t)
  const printed = []
  const originalWrite = process.stdout.write
  const originalErrorWrite = process.stderr.write
  const originalConsoleLog = console.log
  process.stdout.write = (chunk) => {
    printed.push(String(chunk))
    return true
  }
  process.stderr.write = (chunk) => {
    printed.push(String(chunk))
    return true
  }
  console.log = (...args) => {
    printed.push(args.map(String).join(' '))
  }
  let ensured
  try {
    ensured = ensureDevAuth({ webappDir, adminId: 424242, authDateSeconds: 1700000000 })
  } finally {
    process.stdout.write = originalWrite
    process.stderr.write = originalErrorWrite
    console.log = originalConsoleLog
  }

  const file = join(webappDir, DEV_AUTH_FILE)
  const mode = statSync(file).mode & 0o777
  assert.equal(mode, 0o600)
  const parsed = parseEnvLines(readFileSync(file, 'utf8'))
  assert.equal(parsed[DEV_ADMIN_ID], '424242')
  assert.match(parsed[DEV_BOT_TOKEN], /^[0-9a-f]{64}$/)
  assert.notEqual(parsed[DEV_BOT_TOKEN], SYNTHETIC_PROD_TOKEN)
  assert.equal(parsed[BOT_DEV_INIT_DATA], signInitData(parsed[DEV_BOT_TOKEN], 424242, 'Dev', 1700000000))
  assert.notEqual(parsed[BOT_DEV_INIT_DATA], signInitData(SYNTHETIC_PROD_TOKEN, 424242, 'Dev', 1700000000))
  assert.ok(!readFileSync(file, 'utf8').includes(SYNTHETIC_PROD_TOKEN))
  assert.ok(!printed.join('').includes(parsed[DEV_BOT_TOKEN]))
  assert.equal(ensured.token, parsed[DEV_BOT_TOKEN])
})

test('ensureDevAuth reuses an existing token and corrects a permissive file mode', (t) => {
  const { webappDir } = tempWebapp(t)
  const file = join(webappDir, DEV_AUTH_FILE)
  mkdirSync(webappDir, { recursive: true })
  writeFileSync(file, `${DEV_BOT_TOKEN}=${SYNTHETIC_DEV_TOKEN}\n`, { mode: 0o644 })
  chmodSync(file, 0o644)
  assert.equal(statSync(file).mode & 0o777, 0o644)

  const first = ensureDevAuth({ webappDir, adminId: 424242, authDateSeconds: 1700000000 })
  assert.equal(first.token, SYNTHETIC_DEV_TOKEN)
  assert.equal(statSync(file).mode & 0o777, 0o600)
  const second = ensureDevAuth({ webappDir, adminId: 424242, authDateSeconds: 1700000001 })
  assert.equal(second.token, SYNTHETIC_DEV_TOKEN)
  assert.equal(readDevAuth(file)[DEV_BOT_TOKEN], SYNTHETIC_DEV_TOKEN)
  assert.equal(statSync(file).mode & 0o777, 0o600)
})

test('signInitData produces the Telegram WebApp shape and never includes the token', () => {
  const initData = signInitData(SYNTHETIC_DEV_TOKEN, 900001, 'Тест', 1700000000)
  const params = new URLSearchParams(initData)
  assert.equal(params.get('auth_date'), '1700000000')
  assert.deepEqual(JSON.parse(params.get('user')), { id: 900001, first_name: 'Тест' })
  const checkString = `auth_date=1700000000\nuser=${JSON.stringify({ id: 900001, first_name: 'Тест' })}`
  const secret = createHmac('sha256', 'WebAppData').update(SYNTHETIC_DEV_TOKEN).digest()
  const expectedHash = createHmac('sha256', secret).update(checkString).digest('hex')
  assert.equal(params.get('hash'), expectedHash)
  assert.match(params.get('hash'), /^[0-9a-f]{64}$/)
  assert.ok(!initData.includes(SYNTHETIC_DEV_TOKEN))
  assert.ok(!initData.includes(SYNTHETIC_PROD_TOKEN))
})

test('API proxy context and middleware matcher agree on the /api path boundary', () => {
  const proxyContext = new RegExp(API_PROXY_CONTEXT)
  for (const url of ['/api', '/api/', '/api/me', '/api?x=1', '/api/?x=1', '/api#frag']) {
    assert.equal(isApiPath(url), true, url)
    assert.equal(proxyContext.test(url), true, url)
  }
  for (const url of ['/apiary', '/apiary/me', '/api-v2', '/', '/ap', '/api%2Fme', '']) {
    assert.equal(isApiPath(url), false, url)
    assert.equal(proxyContext.test(url), false, url)
  }
})

test('dev auth temp filename matches ignore and Vite deny patterns for current and legacy names', () => {
  const file = join('/tmp', 'webapp', DEV_AUTH_FILE)
  const tempName = basename(devAuthTempPath(file))
  assert.match(tempName, /^\.dev-auth\.local\.\d+\.[0-9a-f]{12}\.tmp$/)
  assert.ok(!tempName.startsWith(`.${DEV_AUTH_FILE}`), 'unexpected legacy double-dot temp name')

  const webappDir = join(dirname(fileURLToPath(import.meta.url)), '..')
  const gitignore = readFileSync(join(webappDir, '..', '.gitignore'), 'utf8').split(/\r?\n/)
  assert.ok(gitignore.includes(`/webapp/${DEV_AUTH_FILE}.*`), 'gitignore must cover current temp names')
  assert.ok(gitignore.includes(`/webapp/.${DEV_AUTH_FILE}.*`), 'gitignore must cover legacy double-dot temps')
  assert.ok(DEV_AUTH_FS_DENY.includes(`**/${DEV_AUTH_FILE}`))
  assert.ok(DEV_AUTH_FS_DENY.includes(`**/${DEV_AUTH_FILE}.*`), 'Vite deny must cover current temp names')
  assert.ok(DEV_AUTH_FS_DENY.includes(`**/.${DEV_AUTH_FILE}.*`), 'Vite deny must cover legacy double-dot temps')
  const viteConfig = readFileSync(join(webappDir, 'vite.config.ts'), 'utf8')
  assert.ok(viteConfig.includes('...DEV_AUTH_FS_DENY'), 'Vite config must use the shared deny list')
})

test('dev request guard strips Authorization only when dev credential is configured', () => {
  const host = '127.0.0.1:5173'
  const sameOriginHeaders = (authorization) => ({
    host,
    'sec-fetch-site': 'same-origin',
    origin: `http://${host}`,
    authorization,
  })

  const configured = sameOriginHeaders('tma forged-client-value')
  assert.equal(
    checkDevRequestGuard(configured, {
      url: '/api/me',
      port: 5173,
      method: 'GET',
      devCredentialMode: true,
    }),
    false,
  )
  assert.equal(configured.authorization, undefined)

  const configuredNonApi = sameOriginHeaders('tma forged-client-value')
  assert.equal(
    checkDevRequestGuard(configuredNonApi, {
      url: '/assets/app.js',
      port: 5173,
      method: 'GET',
      devCredentialMode: true,
    }),
    false,
  )
  assert.equal(configuredNonApi.authorization, 'tma forged-client-value')

  const configuredUntrusted = sameOriginHeaders('tma forged-client-value')
  configuredUntrusted.origin = 'https://evil.example'
  assert.equal(
    checkDevRequestGuard(configuredUntrusted, {
      url: '/api/me',
      port: 5173,
      method: 'GET',
      devCredentialMode: true,
    }),
    true,
  )
  assert.equal(configuredUntrusted.authorization, undefined)

  for (const authorization of ['tma genuine-telegram-value', 'Bearer synthetic-bearer-value']) {
    const unconfigured = sameOriginHeaders(authorization)
    assert.equal(
      checkDevRequestGuard(unconfigured, {
        url: '/api/me',
        port: 5173,
        method: 'GET',
        devCredentialMode: false,
      }),
      false,
    )
    assert.equal(unconfigured.authorization, authorization)
  }
})

test('dev proxy authorization preserves client header outside mode and injects only same-origin in mode', () => {
  const makeProxyReq = () => {
    const calls = []
    return {
      calls,
      removeHeader: (name) => calls.push(['remove', name]),
      setHeader: (name, value) => calls.push(['set', name, value]),
    }
  }
  const host = '127.0.0.1:5173'
  const headers = {
    host,
    'sec-fetch-site': 'same-origin',
    origin: `http://${host}`,
  }
  const syntheticInitData = 'synthetic-init-data-fixture'

  const unconfigured = makeProxyReq()
  applyDevProxyAuthorization(unconfigured, headers, {
    port: 5173,
    method: 'GET',
    devInitData: '',
    devCredentialMode: false,
  })
  assert.deepEqual(unconfigured.calls, [])

  const configured = makeProxyReq()
  applyDevProxyAuthorization(configured, headers, {
    port: 5173,
    method: 'GET',
    devInitData: syntheticInitData,
  })
  assert.deepEqual(configured.calls, [
    ['remove', 'authorization'],
    ['set', 'Authorization', `tma ${syntheticInitData}`],
  ])

  const untrusted = makeProxyReq()
  applyDevProxyAuthorization(
    untrusted,
    { ...headers, 'sec-fetch-site': 'cross-site' },
    { port: 5173, method: 'GET', devInitData: syntheticInitData },
  )
  assert.deepEqual(untrusted.calls, [['remove', 'authorization']])
})

test('CLI --print signs with the dev token fixture and keeps tutor identity untouched', (t) => {
  const { webappDir } = tempCliWebapp(t)
  const init = runCli(webappDir, [])
  assert.equal(init.status, 0, init.stderr)
  assert.ok(!init.stdout.includes(SYNTHETIC_PROD_TOKEN))

  const file = join(webappDir, DEV_AUTH_FILE)
  const before = readFileSync(file, 'utf8')
  const parsed = parseEnvLines(before)
  const tutorAuthDate = Number(new URLSearchParams(parsed[BOT_DEV_INIT_DATA]).get('auth_date'))
  assert.equal(statSync(file).mode & 0o777, 0o600)
  assert.match(parsed[DEV_BOT_TOKEN], /^[0-9a-f]{64}$/)
  assert.notEqual(parsed[DEV_BOT_TOKEN], SYNTHETIC_PROD_TOKEN)
  assert.ok(!before.includes(SYNTHETIC_PROD_TOKEN))
  assert.equal(
    parsed[BOT_DEV_INIT_DATA],
    signInitData(parsed[DEV_BOT_TOKEN], 424242, 'Dev', tutorAuthDate),
  )

  const printed = runCli(webappDir, ['--print', '900001', 'Иван'], { ADMIN_ID: '777777' })
  assert.equal(printed.status, 0, printed.stderr)
  assert.ok(!printed.stdout.includes(SYNTHETIC_PROD_TOKEN))
  assert.ok(!printed.stdout.includes(parsed[DEV_BOT_TOKEN]))
  const params = new URLSearchParams(printed.stdout)
  assert.deepEqual(JSON.parse(params.get('user')), { id: 900001, first_name: 'Иван' })
  const authDate = Number(params.get('auth_date'))
  assert.equal(printed.stdout, signInitData(parsed[DEV_BOT_TOKEN], 900001, 'Иван', authDate))
  assert.notEqual(printed.stdout, signInitData(SYNTHETIC_PROD_TOKEN, 900001, 'Иван', authDate))
  assert.equal(readFileSync(file, 'utf8'), before)
  assert.equal(statSync(file).mode & 0o777, 0o600)
})

test('CLI --print honors DEV_BOT_TOKEN without reading a planted production token', (t) => {
  const { webappDir } = tempCliWebapp(t)
  const printed = runCli(webappDir, ['--print', '900001', 'Иван'], {
    DEV_BOT_TOKEN: SYNTHETIC_DEV_TOKEN,
    ADMIN_ID: '777777',
  })
  assert.equal(printed.status, 0, printed.stderr)
  assert.ok(!printed.stdout.includes(SYNTHETIC_PROD_TOKEN))
  assert.ok(!printed.stdout.includes(SYNTHETIC_DEV_TOKEN))
  const params = new URLSearchParams(printed.stdout)
  const authDate = Number(params.get('auth_date'))
  assert.equal(printed.stdout, signInitData(SYNTHETIC_DEV_TOKEN, 900001, 'Иван', authDate))
  assert.notEqual(printed.stdout, signInitData(SYNTHETIC_PROD_TOKEN, 900001, 'Иван', authDate))
  assert.equal(existsSync(join(webappDir, DEV_AUTH_FILE)), false)
})

test('isAllowedDevHost accepts only exact loopback hosts on the dev port', () => {
  for (const host of ['localhost:5173', '127.0.0.1:5173', '[::1]:5173']) {
    assert.equal(isAllowedDevHost(host, 5173), true, host)
    assert.equal(isAllowedDevHost(host, '5173'), true, host)
  }
  for (const host of [
    'evil.example:5173',
    'localhost:5174',
    'localhost',
    '127.0.0.1:5173.evil.example',
    'localhost.evil.example:5173',
    '127.0.0.2:5173',
    '[::2]:5173',
    '',
    undefined,
  ]) {
    assert.equal(isAllowedDevHost(host, 5173), false, String(host))
  }
})

test('shouldInjectDevAuth injects only for same-origin loopback browser requests', () => {
  for (const host of ['localhost:5173', '127.0.0.1:5173', '[::1]:5173']) {
    const headers = {
      host,
      'sec-fetch-site': 'same-origin',
      origin: `http://${host}`,
    }
    assert.equal(shouldInjectDevAuth(headers, 5173, 'GET'), true, host)
    assert.equal(shouldInjectDevAuth(headers, 5173, 'HEAD'), true, host)
    assert.equal(shouldInjectDevAuth(headers, 5173, 'POST'), true, host)
    assert.equal(shouldInjectDevAuth({ Host: host, 'Sec-Fetch-Site': 'same-origin', Origin: `http://${host}` }, 5173, 'GET'), true, host)
    assert.equal(shouldInjectDevAuth({ host, 'sec-fetch-site': 'same-origin' }, 5173, 'GET'), true, host)
    assert.equal(shouldInjectDevAuth({ host, 'sec-fetch-site': 'same-origin', 'x-forwarded-host': 'evil.example' }, 5173, 'GET'), true, host)
  }

  const host = 'localhost:5173'
  for (const origin of ['http://localhost:5174', 'http://127.0.0.1:5173', 'https://evil.example', 'null']) {
    assert.equal(shouldInjectDevAuth({ host, 'sec-fetch-site': 'same-origin', origin }, 5173, 'GET'), false, origin)
  }
  for (const site of ['same-site', 'cross-site', 'none']) {
    assert.equal(
      shouldInjectDevAuth({ host, 'sec-fetch-site': site, origin: `http://${host}` }, 5173, 'GET'),
      false,
      site,
    )
  }
  assert.equal(shouldInjectDevAuth({ host, origin: `http://${host}` }, 5173, 'GET'), false)
  assert.equal(shouldInjectDevAuth({ host }, 5173, 'GET'), false)
  assert.equal(shouldInjectDevAuth({ host: 'evil.example', 'sec-fetch-site': 'same-origin', origin: 'http://evil.example' }, 5173, 'GET'), false)
  assert.equal(
    shouldInjectDevAuth({ host: 'evil.example', 'sec-fetch-site': 'same-origin', 'x-forwarded-host': host, origin: `http://${host}` }, 5173, 'GET'),
    false,
  )
  assert.equal(shouldInjectDevAuth({ host, 'sec-fetch-site': 'same-origin' }, 5173, 'POST'), false)
})

test('middleware classification rejects untrusted hosts/origins and passes ambiguous plain requests', () => {
  const host = '127.0.0.1:5173'

  assert.equal(isDefinitelyUntrustedDevRequest({ host }, 5173, 'GET'), false)
  assert.equal(isDefinitelyUntrustedDevRequest({ host }, 5173, 'POST'), false)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, origin: `http://${host}` }, 5173, 'GET'), false)

  assert.equal(isDefinitelyUntrustedDevRequest({ host: 'evil.example', 'x-forwarded-host': host }, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({}, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, 'sec-fetch-site': 'same-origin', origin: 'http://localhost:5174' }, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, 'sec-fetch-site': 'same-origin', origin: 'https://evil.example' }, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, 'sec-fetch-site': 'same-site', origin: `http://${host}` }, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, 'sec-fetch-site': 'cross-site' }, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, 'sec-fetch-site': 'none' }, 5173, 'GET'), true)
  assert.equal(isDefinitelyUntrustedDevRequest({ host, 'sec-fetch-site': 'same-origin' }, 5173, 'POST'), false)
})
