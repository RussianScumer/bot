# Slice 6, Task 1 — native transport: API base, Bearer header, token storage

Repo root: `/home/ilia/ruststudy/bot`, branch `mobile-app-tauri` (HEAD `bbe3bd6`).
Plan for one task; task 2 of this slice (native UI + push/deep-link lifecycle) is designed separately.

## Context

The webapp has exactly one server transport, `webapp/src/api.ts`. Today every request is built as a
relative `'/api' + path` (`request:43`, fetch at `:60`) or ``fetch(`/api...`)``
(`uploadTestFile:340`, `uploadLessonFile:360`, `downloadPath:401`), and authorization is either the
Telegram signature (`tma <initData>`, built in `request:45-47` and in `authHeaders:306-311`) or, in a
plain browser, the `session` cookie. There are exactly four `fetch(` call sites in `webapp/src`, all
in `api.ts` (verified by grep); no other file builds an `/api` URL — QR previews, receipts and files
all go through `downloadQr`/`downloadFile` blobs.

Slice 1 (`471ab74`, already in this branch's history) made the backend accept
`Authorization: Bearer <raw session token>` (`src/web/auth.rs:207-213`, precedence `tma` > `Bearer` >
cookie, `src/web/auth.rs:249`) and made the four login routes answer `200` with
`{"token": "<raw token>"}` plus the unchanged `Set-Cookie` (`src/web/routes/auth.rs:53-57, 88-92,
156-160, 221-238`); `logout` accepts Bearer (`src/web/routes/auth.rs:23`). CORS allows exactly
`https://tauri.localhost` / `http://tauri.localhost` with `Authorization` and `Content-Type`.

In the Android WebView (`https://tauri.localhost`, `webapp/src-tauri/tauri.conf.json`) the relative
`/api` would hit the WebView's own origin and the `HttpOnly; Secure; SameSite=Lax` cookie is never
sent cross-origin. So native mode needs an absolute base and an explicit Bearer header from a token
persisted in `localStorage`. This task adds exactly that and nothing else: no UI changes, no push,
no blob/file changes.

All four auth callers were checked and need no edit: `webapp/src/views/LoginView.vue:44, 58, 72`
(`await api.authLink/authTelegram/authPassword`, result discarded), `webapp/src/views/MyView.vue:143`
and `webapp/src/views/ParentChildrenView.vue:41` (`await api.changePassword`, result discarded),
`webapp/src/stores/session.ts:65` (`await api.logout`).

## Approach

One new module `webapp/src/native.ts` owns the mode check, the base URL and the token key, and every
storage access goes through its three helpers. The helpers themselves are mode-guarded
(`isNative()` inside), so any call site is safe in a browser and `api.ts` never needs an explicit
`if (isNative())` around storage. `api.ts` gets a single `apiUrl(path)` applied at the four fetch
sites (identity function in browser/Telegram, so those paths stay byte-for-byte the same) and moves
the `tma`/Bearer choice into `authHeaders()`, which `request` now also uses, so the header logic
exists once for JSON, multipart and download requests. A tiny `authRequest()` wrapper calls
`request<TokenResponse>`, writes the token, and returns the body; `logout` clears the token in a
`finally`. This is the smallest fit: no new dependency, no second transport, and task 2 (and slice 7)
can rely on the same helpers instead of touching storage again.

## Global constraints

These bind every task and the final reviewer. Exact values:

- **API base (native only):** `https://site.vasiavoron.ru`. Constant `API_BASE` exported from
  `webapp/src/native.ts`; browser and Telegram modes keep relative `'/api'` unchanged.
- **Native detection:** `isNative()` = `'__TAURI_INTERNALS__' in window` (Tauri v2 injects
  `__TAURI_INTERNALS__`, not v1's `__TAURI__`). All native-only code lives behind this check and
  uses dynamic `import()` of `@tauri-apps/*` packages so the browser bundle stays unchanged.
- **App origin:** `https://tauri.localhost` — set `app.windows[0].useHttpsScheme: true` in the
  first scaffold commit and never flip it later (flipping moves WebView storage).
- **Auth header:** `Authorization: Bearer <raw 32-char session token>` (the same token the
  `session` cookie carries). Backend `authenticate` (`src/web/auth.rs:228`) checks it after the
  `tma ` prefix and before the cookie; invalid/expired Bearer → 401 with the existing
  `NO_SESSION` text. `tma` precedence over cookie is unchanged. `logout` also accepts Bearer and
  deletes that session.
- **Login responses:** `POST /api/auth/password`, `/api/auth/link`, `/api/auth/telegram`,
  `/api/auth/password/change` change from `204` to `200` with the SAME `Set-Cookie` header plus
  JSON body `{"token": "<raw session token>"}`. Browser behavior is unchanged (cookie still
  set); existing tests asserting 204 are updated in the same task.
- **Token persistence:** `localStorage` key `tutor_session_token`, read/written only through
  helpers in `webapp/src/native.ts`. The Bearer header is sent only in native mode. On logout
  the stored token is cleared; on `change_password` the new token replaces it.
- **CORS:** `tower-http` `CorsLayer` (add feature `cors`) on the `/api` router only:
  allowed origins exactly `https://tauri.localhost` and `http://tauri.localhost`; allowed
  headers `Authorization`, `Content-Type`; methods `GET, POST, PUT, DELETE, OPTIONS`;
  `max_age` 86400; NO `allow_credentials` (token auth, cookies never used cross-origin).
- **Device registration contract:** `POST /api/devices` body `{"token": "<FCM registration
  token>"}` → `204`, authenticated with the existing `Caller` extractor (any role), upsert keyed
  by token (a token moving to another user updates `user_id`). `DELETE /api/devices/{token}`
  → `204`, idempotent, deletes only rows owned by the caller. Table migration
  `migrations/20261204000000_create_devices.sql`:
  `devices(token TEXT PRIMARY KEY NOT NULL, user_id INTEGER NOT NULL REFERENCES users(id),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL)` plus index on `user_id`. Timestamps are
  UTC text without subseconds, like `sessions` (`Config::now` convention).
- **FCM server config:** env `FCM_SERVICE_ACCOUNT` = filesystem path to the Firebase service
  account JSON (contains `project_id`, `client_email`, `private_key`). Optional: unset/empty →
  push disabled, one info log at startup, everything else works. The file is a secret: never
  commit it, never print its contents; on the server it lives under `/data` (existing volume),
  e.g. `FCM_SERVICE_ACCOUNT=/data/fcm-service-account.json`.
- **FCM wire contract:** HTTP v1, `POST https://fcm.googleapis.com/v1/projects/{project_id}/messages:send`
  with `Authorization: Bearer <OAuth2 access token>`; OAuth2 via service-account JWT (RS256,
  `jsonwebtoken` crate), scope `https://www.googleapis.com/auth/firebase.messaging`, audience
  `https://oauth2.googleapis.com/token`, cached until shortly before expiry. Payload is
  DATA-ONLY (no `notification` field):
  `{"message": {"token": "<device token>", "data": {"title": "Приложение", "body": "<message text, truncated to 1000 chars>", "route": "/lesson/123"}, "android": {"priority": "high"}}}`.
  `route` always starts with `/`; default `/`. On FCM `404 UNREGISTERED` or
  `400 INVALID_ARGUMENT` the device row is deleted. All push errors are logged only.
- **Fan-out hook:** inside `notify::send`, `notify::send_with`, `notify::send_photo_with`
  (`send_all` is covered via `send`), BEFORE the negative-user-id early return — web-only
  (negative id) users are exactly the Android password-login users and must receive pushes.
  Fire-and-forget (`tokio::spawn`); the functions' `bool` return values keep meaning Telegram
  delivery only. Route derivation: first keyboard button whose `callback_data` starts with
  `ls:` → `/lesson/<id>`; otherwise `/`. `send_materials` is NOT hooked (confirmed scope).
  Push handle: `src/push.rs` owns a `OnceLock` initialized by `push::init` in `main.rs`;
  uninitialized (tests, push disabled) → no-op.
- **Tauri project:** `webapp/src-tauri`; identifier `ru.vasiavoron.tutor`; productName
  `Приложение` (the site's `<title>`); `frontendDist: "../dist"`, `devUrl: "http://localhost:5173"`,
  `beforeBuildCommand: "pnpm build"` (run from `webapp/`). CLI via `@tauri-apps/cli` devDependency
  (`pnpm tauri …`), no cargo install. `gen/android` is committed; build outputs,
  `local.properties`, keystores and `google-services.json` are gitignored.
- **google-services.json location:** `webapp/src-tauri/gen/android/app/google-services.json`
  (provided by the user later). Gradle applies `com.google.gms.google-services` only when the
  file exists; without it the APK builds and runs, and `get_token` fails gracefully.
- **Deep-link URL contract:** `https://site.vasiavoron.ru/#<route>` where `<route>` is a Vue
  hash route (`/login/<token>`, `/lesson/123`, `/`). Bot link format stays exactly
  `{SITE_URL}/#/login/<token>` (`src/web_login.rs:38` unchanged). Deep-link plugin config:
  `plugins.deep-link.mobile = [{"scheme": ["https"], "host": "site.vasiavoron.ru",
  "pathPrefix": ["/"], "appLink": true}]`. Notification taps use a `PendingIntent` with
  `ACTION_VIEW` and the same URL shape, package-set to our own app. JS handles
  `getCurrent()` (cold start) and `onOpenUrl` (warm) identically: take the fragment after `#`,
  `router.replace` it; empty fragment → home.
- **assetlinks.json:** `webapp/public/.well-known/assetlinks.json` (vite copies `public/` into
  `dist`; the backend already serves it at the site root). Content: relation
  `delegate_permission/common.handle_all_urls`, namespace `android_app`, package_name
  `ru.vasiavoron.tutor`, `sha256_cert_fingerprints: []` until the user supplies the signing
  cert fingerprint. Empty list = App Links unverified = links open in the browser; the app's
  password login still works. Document how to fill it (keytool SHA-256 of the release keystore).
- **Push plugin JS contract (custom local crate `tauri-plugin-push`):** commands
  `invoke('plugin:push|get_token')` → `{token: string}` (rejects when Firebase is not
  configured), `invoke('plugin:push|request_permission')` → `{status: 'granted' | 'denied'}`
  (Android 13+ `POST_NOTIFICATIONS`); event `listen('push://token-refresh')` payload
  `{token: string}`. Capability permission `push:default`. Kotlin: `FirebaseMessagingService`
  posts data-message notifications on channel `default` (created at plugin load, importance
  high), `autoCancel`, small icon = launcher icon; cold-start tokens buffered in
  SharedPreferences like the srod plugin does.
- **File open/save (native):** write the fetched blob to `BaseDirectory.Temp` via
  `@tauri-apps/plugin-fs`, then open with `@tauri-apps/plugin-opener` `openPath`; browser keeps
  `window.open`/anchor download. Uploads (multipart `FormData` fetch) are unchanged — verify on
  device, no code change planned.
- **Gates:** backend `cargo test` (repo gate, `make test`); frontend `cd webapp && pnpm build`
  (runs `vue-tsc --noEmit`); Android `cd webapp && pnpm tauri android build --apk` (debug) must
  succeed WITHOUT `google-services.json` present. Manual device checks are listed in slice 7.
- **Docs:** `PROGRESS.md`, `REPORT.md`, `deploy.md` (env table + Firebase/App Links manual setup
  section) updated in slice 7, following existing conventions. Never commit `.env`, service
  account JSON, or keystores.

### Task 1: native transport — API base, Bearer header, token storage

**Goal.** In the Tauri WebView every API call goes to `https://site.vasiavoron.ru/api/...` with
`Authorization: Bearer <stored token>`, the four login calls persist the returned token, and logout
clears it. In a browser and in Telegram nothing changes: same relative URLs, same `tma` header,
same cookie flow, same `204`-era call signatures from the callers' point of view. `pnpm build`
passes. Non-goals: no UI change (task 2), no `push.ts` (task 2), no changes to `openBlob`/`saveBlob`
or any blob/file behavior (slice 7), no `credentials: 'include'`, no new dependency, no backend
change, no `env.d.ts` change (`'…' in window` needs no typing).

**Files.**

- create `webapp/src/native.ts` — the only place that knows about Tauri mode, the base URL and the
  storage key.
- `webapp/src/types.ts` — add `TokenResponse` in the «Браузерный вход» block, after `TelegramLink`
  (line 645), before `WidgetUser` (line 647).
- `webapp/src/api.ts` — import the new helpers, use `authHeaders()` from `request`, add
  `authRequest`, convert the four auth methods, make `logout` clear the token, prefix `apiUrl(...)`
  at the four fetch sites.
- Reuse, do not re-create: `request`, `authHeaders`, `responseError`, `ApiError`, `initData()` from
  `webapp/src/telegram.ts:22`.

**Interfaces.**

Consumed from slice 1 (already live in the backend): the four auth routes answer `200` +
`{"token": string}`; `authenticate` accepts `Authorization: Bearer <raw token>` after `tma` and
before the cookie; `logout` accepts Bearer and deletes that session.

Produced for task 2 (and slice 7) — exact exports:

```
// webapp/src/native.ts
export const API_BASE: string            // 'https://site.vasiavoron.ru'
export function isNative(): boolean      // '__TAURI_INTERNALS__' in window
export function apiUrl(path: string): string          // native: API_BASE + path, else path
export function readSessionToken(): string | null     // null outside native mode
export function writeSessionToken(token: string): void   // no-op outside native mode
export function clearSessionToken(): void                // no-op outside native mode
```

```
// webapp/src/types.ts
export interface TokenResponse { token: string }
```

```
// webapp/src/api.ts
api.authPassword(login, password): Promise<TokenResponse>
api.authLink(token: string): Promise<TokenResponse>
api.authTelegram(body: WidgetUser): Promise<TokenResponse>
api.changePassword(current, newPassword): Promise<TokenResponse>
api.logout(): Promise<void>   // resolves after the storage clear
```

Storage key `tutor_session_token` stays private to `native.ts`; task 2 must not touch
`localStorage` directly and must not add another token helper.

**Steps.**

1. Create `webapp/src/native.ts` with exactly this content (Russian comments to match the repo):

```ts
// Режим Tauri (Android): абсолютный адрес API и Bearer-токен в localStorage.
// Всё нативное живёт за isNative(); браузер и Telegram этот модуль не активируют.

/** Адрес продакшен-бэкенда: в WebView относительный '/api' ушёл бы на tauri.localhost. */
export const API_BASE = 'https://site.vasiavoron.ru'

/** Ключ localStorage с raw-токеном сессии — той же строкой, что несёт cookie `session`. */
const TOKEN_KEY = 'tutor_session_token'

/** Tauri v2 кладёт в window __TAURI_INTERNALS__ (в v1 был __TAURI__). */
export function isNative(): boolean {
  return '__TAURI_INTERNALS__' in window
}

/** Путь '/api/...' → абсолютный адрес в приложении; в браузере путь не меняется. */
export function apiUrl(path: string): string {
  return isNative() ? API_BASE + path : path
}

/** Токен сессии для Bearer; вне приложения — null. */
export function readSessionToken(): string | null {
  return isNative() ? localStorage.getItem(TOKEN_KEY) : null
}

/** Сохраняет токен после входа или смены пароля; вне приложения — ничего. */
export function writeSessionToken(token: string): void {
  if (isNative()) localStorage.setItem(TOKEN_KEY, token)
}

/** Выход: токен больше не нужен; вне приложения — ничего. */
export function clearSessionToken(): void {
  if (isNative()) localStorage.removeItem(TOKEN_KEY)
}
```

   Proof: the file has no imports and no `@tauri-apps/*` import, so the browser bundle is untouched.

2. `webapp/src/types.ts`: insert after the `TelegramLink` line (645):

```ts
/** Ответ входа по паролю, по ссылке и через виджет: raw-токен сессии (та же строка, что в cookie). */
export interface TokenResponse { token: string }
```

3. `webapp/src/api.ts`, imports (lines 2–15): add after `import { initData } from './telegram'`
   (keep it on its own line, before `import type { … } from './types'`):

```ts
import { apiUrl, clearSessionToken, readSessionToken, writeSessionToken } from './native'
```

   and add `TokenResponse` to the type import list on line 14, between `TestResults` and
   `Uploaded` (alphabetical, matching the existing order).

4. `webapp/src/api.ts`, `request` (lines 43–49): replace

```ts
async function request<T>(method: string, path: string, body?: unknown, query?: Query): Promise<T> {
  const headers: Record<string, string> = {}
  const data = initData()
  // В браузере без initData работает cookie-сессия; заголовок нужен только в Telegram.
  if (data) headers.Authorization = `tma ${data}`
  if (body !== undefined) headers['Content-Type'] = 'application/json'
  let url = '/api' + path
```

   with

```ts
async function request<T>(method: string, path: string, body?: unknown, query?: Query): Promise<T> {
  const headers = authHeaders()
  if (body !== undefined) headers['Content-Type'] = 'application/json'
  let url = apiUrl('/api' + path)
```

   `authHeaders` is a hoisted function declaration defined further down the module, so calling it
   here is safe. Nothing else in `request` changes (query building, error mapping, 401/403 hook).

5. `webapp/src/api.ts`, insert the auth wrapper right after `request` (after its closing brace at
   line 84) and before `export const api` at line 86:

```ts
/** Вход и смена пароля: сервер отдаёт { token }; в приложении токен сразу сохраняется для Bearer. */
async function authRequest(path: string, body: unknown): Promise<TokenResponse> {
  const res = await request<TokenResponse>('POST', path, body)
  // 204 от старого сервера даёт undefined — тогда сохранять нечего.
  if (res?.token) writeSessionToken(res.token)
  return res
}
```

6. `webapp/src/api.ts`, the auth block (lines 90–100): replace the five methods
   `authTelegram`/`authLink`/`authPassword`/`changePassword`/`logout` (leave `authInfo:90` and
   `telegramLink:99` untouched) with:

```ts
  authTelegram: (body: WidgetUser) => authRequest('/auth/telegram', body),
  authLink: (token: string) => authRequest('/auth/link', { token }),
  authPassword: (login: string, password: string) =>
    authRequest('/auth/password', { login, password }),
  /** Самостоятельная смена пароля: сервер отзовёт старые сессии и выдаст новую. */
  changePassword: (current: string, newPassword: string) =>
    authRequest('/auth/password/change', { current, new: newPassword }),
  /** Привязка web-аккаунта к Telegram: одноразовая ссылка t.me для бота. */
  telegramLink: () => request<TelegramLink>('POST', '/auth/telegram/link'),
  /** Выход: сервер удаляет сессию (в приложении — по Bearer), затем стирается сохранённый токен. */
  logout: async () => {
    try {
      await request<void>('POST', '/auth/logout')
    } finally {
      clearSessionToken()
    }
  },
```

   The `try/finally` matters: if the request fails the local logout must still win, otherwise a
   reload would silently restore the session from the stored token. `clearSessionToken` is a no-op
   in browser mode, so unconditional is correct.

7. `webapp/src/api.ts`, `authHeaders` (lines 305–311): replace the whole function (comment
   included) with:

```ts
/** Заголовок авторизации: подпись tma в Telegram, Bearer-токен в приложении; в браузере пусто. */
function authHeaders(): Record<string, string> {
  const headers: Record<string, string> = {}
  const data = initData()
  if (data) headers.Authorization = `tma ${data}`
  else {
    // В приложении cookie с другого origin не приходит: сессию несёт сохранённый токен.
    const token = readSessionToken()
    if (token) headers.Authorization = `Bearer ${token}`
  }
  return headers
}
```

   `tma` keeps precedence (else-branch), matching the backend order `tma` > `Bearer` > cookie.

8. `webapp/src/api.ts`, the three upload/download fetch sites (anchor on the text, line numbers
   shift after step 4): wrap the URL in `apiUrl(...)`, leaving headers and bodies untouched.

   - `uploadTestFile` (~340): ``fetch(`/api/assignments/${assignmentId}/upload`, {`` →
     ``fetch(apiUrl(`/api/assignments/${assignmentId}/upload`), {``
   - `uploadLessonFile` (~360): ``fetch(`/api${path}`, {`` →
     ``fetch(apiUrl(`/api${path}`), {``
   - `downloadPath` (~401): ``fetch(`/api${path}`, { headers: authHeaders() })`` →
     ``fetch(apiUrl(`/api${path}`), { headers: authHeaders() })``

   Do not touch `openBlob` (410–414) or `saveBlob` (417–424) — slice 7.

9. Self-check the diff scope: `git diff --stat` (via the shell, read-only) must list exactly
   `webapp/src/api.ts`, `webapp/src/native.ts`, `webapp/src/types.ts`. No other file changes.

**Tests and gates.**

Type/logic probes (run from `webapp/`):

```
pnpm exec vue-tsc --noEmit                 # fast loop; must be clean
git diff --stat                            # exactly the three files above
grep -n "fetch(" src/api.ts                # four sites, each URL wrapped in apiUrl(...)
grep -n "Authorization" src/api.ts         # exactly two: authHeaders tma and Bearer; no third place
grep -rn "localStorage" src/ --include=*.ts --include=*.vue   # only src/native.ts
grep -rn "tutor_session_token" src/        # only src/native.ts
```

Reasoning to record in the commit/hand-off (there are no JS unit tests in `webapp/`): in browser
mode `apiUrl` returns its argument, `readSessionToken()` returns `null` and writes are no-ops, so
the produced URLs, headers and storage effects are identical to today; the four callers discard the
new return value, so no caller needs editing.

Repo gate for this slice:

```
cd /home/ilia/ruststudy/bot/webapp && pnpm build     # vue-tsc --noEmit && vite build
```

No Rust changes in this task, so `cargo test` / `make test` is not run here. Do not run
`pnpm tauri dev` or `pnpm tauri android dev` to verify (see Risks).

## Risks

- **`tauri dev` cannot verify this.** With `devUrl: "http://localhost:5173"`, `isNative()` is true
  while the page origin is `http://localhost:5173`, so API calls go absolute and the backend CORS
  allowlist (exactly `https://tauri.localhost` / `http://tauri.localhost`) rejects them. Verify
  native transport on an APK built with `frontendDist` (`https://tauri.localhost`) or on a device;
  keep UI work in the plain browser (`pnpm dev`). Do not work around it by allowing localhost
  origins (slice 1 contract is fixed) or by skipping `apiUrl` on localhost.
- **Deploy order:** the backend with slice 1 must be deployed before the native app receives these
  requests. Against an older backend the login call answers `204`; `res?.token` inside
  `authRequest` prevents a crash but no token is stored, so native requests go out unauthorized and
  land on the login screen. This is a deployment note, not a code fix.
- **Logout clears the token even when the network call fails** (`finally`). Deliberate: the local
  logout must stick; the server-side row then simply expires like an un-cleared browser cookie.
- **Stale token after a 401 is not cleared.** The user sees the login screen (`session.ts:20-27`
  treats native as "browser") and the next successful login overwrites the key. Clearing on 401
  would couple `api.ts` to the session store for no benefit here.
- **Storage read on every request** (`localStorage.getItem` in `authHeaders`). Cheap and keeps the
  token correct after `changePassword`; do not memoize it in a module variable.
- **Security, plain English:** the session token sits in `localStorage` of the WebView and is
  readable by any script running in the app; this is the exposure the outline already accepts, and
  the token is revocable server-side and lives 30 days. Do not log the token or the `Authorization`
  header anywhere.
- **Rejected alternative:** storing/clearing the token in the callers (`LoginView.vue`,
  `MyView.vue`, `ParentChildrenView.vue`) — four duplicated sites, and task 2 would have to redo it
  for the deep-link login path.
- **Rejected alternative:** `tauri-plugin-store` — one string does not justify a plugin; the three
  helpers are the single swap point if WebView storage ever misbehaves on device.

## Open questions

- Helper names (`apiUrl`, `readSessionToken`, `writeSessionToken`, `clearSessionToken`) are not
  prescribed by the outline. Assumption: these names are final; task 2 and slice 7 import them as
  written and must not add alternatives.
- `TokenResponse` placement: grouped with the other auth DTOs (after `TelegramLink`) rather than at
  the end of `types.ts`. Assumption: fine — the file's sections are thematic, not append-only.
- Whether `apiUrl` belongs in `native.ts` rather than `api.ts`. Assumption: yes — it keeps
  `API_BASE` and the mode check in one module and gives slices 6/7 a reusable helper.