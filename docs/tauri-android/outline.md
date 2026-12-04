# Outline: Tauri v2 Android app for the tutor bot

Repo root: `/home/ilia/ruststudy/bot`. Date: 2026-12-04.
Request: Android version of the Vue 3 webapp (`webapp/`) reusing the same UI, talking to the
production backend `https://site.vasiavoron.ru`, taking over all bot functionality including
notifications. User-confirmed decisions (do not revisit): FCM push with backend fan-out from
`src/notify.rs`; phone+password auth on Android with the Telegram Login Widget hidden; one-time
bot link opens the app via App Links; package id `ru.vasiavoron.tutor`; reuse site branding.

## Context

- Backend: single Rust binary (`src/main.rs`), axum 0.8 + teloxide 0.13 + sqlx 0.9 SQLite.
  Web API nested at `/api` (`src/web/mod.rs:23`, routes in `src/web/routes/mod.rs:27`).
  Auth extractor `authenticate` (`src/web/auth.rs:228`) accepts exactly two credentials today:
  `Authorization: tma <initData>` (checked first) and the `session` cookie
  (`cookie_session`, `src/web/auth.rs:193`; lookup `db.session_user` by SHA-256 hash).
  Login routes `password` (`src/web/routes/auth.rs:106`), `link` (`:65`), `telegram` (`:34`),
  `change_password` (`:181`) all answer `204` + `Set-Cookie` only — the raw session token is
  never exposed to JS. `logout` (`:21`) deletes the cookie's session. Sessions table:
  `migrations/20261118000000_create_sessions.sql`; db helpers `create_session`/`session_user`/
  `delete_session` at `src/db.rs:367/387/399`. There is no CORS layer anywhere.
- Notifications: `src/notify.rs` — `send:14`, `send_all:28` (loops `send`), `send_with:37`,
  `send_photo_with:60`. All four early-return `true` for negative user ids (web-only accounts)
  at lines 16/44/69. ~40 call sites across 15 files (reminders, homework/payment reminders,
  digest, releases, consumption, `src/service/*`, bot commands) pass only `&Bot` (+ config/db
  from their own context). Keyboard callback data for a lesson card is `ls:<id>`
  (`Action::OpenLesson`, `src/callback.rs:243`).
- Config: `src/config.rs` (`Config` struct `:7`, `read_optional:162`); env documented in
  `deploy.md` and `PROGRESS.md`. `Config` is built as a struct literal in two test places:
  `src/web/testing.rs:44` and `src/web/mod.rs:78` — any new field must be added there too.
  `Cargo.toml` has no direct `reqwest`; teloxide pulls `reqwest 0.11.27` with `native-tls`
  (`Cargo.lock:1660`). `tower-http 0.6.11` is present with feature `fs` only.
- Frontend: `webapp/` Vue 3 + pinia + vue-router (hash history), vite 8, pnpm 10.28.1.
  `src/api.ts` is the only server transport: `request:43` (relative `'/api' + path`),
  `authHeaders:306`, `uploadTestFile:330`, `uploadLessonFile:353`, `downloadPath:398`,
  `openBlob:410` (`window.open`), `saveBlob:417` (anchor download). Browser mode relies on the
  cookie; Telegram mode sends `tma` header. `src/stores/session.ts:20` treats
  `initData() === '' && !launchedFromTelegram()` as "browser" (401 → login screen, not fatal).
  `src/views/LoginView.vue` mounts the domain-locked widget (`mountWidget:81`), shows the
  password form when `browser` (`:22`), exchanges `#/login/<token>` via `api.authLink`.
  `src/main.ts:16` redirects `app.vasiavoron.ru` → `site.vasiavoron.ru` in plain browsers.
  Bot link format: `{SITE_URL}/#/login/<token>` (`src/web_login.rs:38`), 10-minute one-time token.
- Deployment: both domains reverse-proxy to the same backend; static files served from
  `WEBAPP_DIR` (vite `dist`) with SPA fallback (`src/web/mod.rs:26`), so a file placed in
  `webapp/public/` is served at the site root. Docker runtime keeps secrets and data in `/data`
  (`deploy.md`). Docs conventions: `PROGRESS.md` / `REPORT.md` / `deploy.md` updated per feature;
  migrations are sqlx files in `migrations/` named `YYYYMMDDNNNNNN_<name>.sql`.
- Environment (verified): rustc 1.99, `ANDROID_HOME=/home/ilia/Android/Sdk`,
  `NDK_HOME=/home/ilia/Android/Sdk/ndk/30.0.16248370`, Java 21, all four Rust android targets
  installed, node 22, pnpm 10.28.1, tauri-cli NOT installed (use `@tauri-apps/cli` via pnpm).

Investigated facts that fix the design:

1. Tauri v2 Android serves the frontend from `http://tauri.localhost` by default; the window
   config `useHttpsScheme: true` switches it to `https://tauri.localhost`. Either way the origin
   is cross-origin to `site.vasiavoron.ru`: relative `/api` fetches hit the WebView's own origin,
   and the `HttpOnly; Secure; SameSite=Lax` session cookie is neither readable by JS nor sent on
   cross-origin fetches. Therefore: absolute API base + explicit `Authorization` header.
2. Android App Links intent filters match scheme/host/path only — the URL fragment is ignored
   for matching but IS carried in the intent data URI, and `tauri-plugin-deep-link` forwards the
   full URL string to JS. The existing `https://site.vasiavoron.ru/#/login/<token>` link format
   therefore works unchanged with `pathPrefix: "/"`; verification requires
   `/.well-known/assetlinks.json` on the site (package name + signing-cert SHA-256).
3. FCM plugins surveyed: `srod/tauri-plugin-fcm` (v0.2.x) is token-only — its
   `FcmMessagingService.onMessageReceived` literally logs and drops the message ("Token-only
   plugin — no display handling"), and it has no notification-tap routing.
   `thing-e/tauri-plugin-remote-push` needs manual manifest edits and also has no tap→route.
   Decision: one small custom local plugin crate (Rust + Kotlin) in the Tauri project. Backend
   sends DATA-ONLY FCM messages; the Kotlin service always builds the notification itself
   (uniform foreground/background behavior) and sets the tap `PendingIntent` to
   `ACTION_VIEW https://site.vasiavoron.ru/#<route>` aimed at our own activity — the deep-link
   plugin then delivers the tap to JS through the same path as App Links. No MainActivity edits.
4. `google-services.json` arrives later. The Google Services Gradle plugin can be applied
   conditionally (`if (file("google-services.json").exists())`); `firebase-messaging` compiles
   without it. At runtime, without the file `FirebaseApp` is uninitialized — the plugin's
   `get_token` must fail gracefully and the app must work without push.

## Approach

Keep one shared webapp build. Add a `webapp/src-tauri` Tauri v2 project (identifier
`ru.vasiavoron.tutor`, `frontendDist: "../dist"`, `useHttpsScheme: true`) whose Android shell is
generated by `pnpm tauri android init` and committed. The frontend detects native mode via
`window.__TAURI_INTERNALS__`, switches `api.ts` to the absolute base `https://site.vasiavoron.ru`
with `Authorization: Bearer <session token>` persisted in `localStorage`, and hides the Telegram
widget. The backend gains the smallest possible auth addition (accept the existing session token
via `Bearer`, return the raw token in login JSON bodies, CORS for the WebView origin), a `devices`
table with register/unregister endpoints, and an FCM HTTP v1 client (`reqwest 0.11` reusing
teloxide's dependency tree + `jsonwebtoken 9` for the service-account JWT) hooked into
`notify.rs` through a process-wide push handle initialized in `main.rs` — zero changes to the
~40 notification call sites. Push is fire-and-forget and never changes Telegram delivery
semantics. Deep links and notification taps share one URL contract handled by
`tauri-plugin-deep-link` plus a native-only JS module. File open/save gets a minimal native
branch (`tauri-plugin-fs` temp write + `tauri-plugin-opener`).

Rejected alternatives are recorded under `Risks`.

Sizing: ΣW = 38 over 7 slices, 10 tasks (per-task terms shown in the slice sections).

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

## Slice 1: Backend — native auth transport

Code boundary: `src/web/` (auth extractor, auth routes, router) + root `Cargo.toml`.
Consumes: nothing (first slice). Produces for later slices: the Bearer header acceptance,
`{"token"}` login bodies and CORS policy that slices 6–7 build against.

1. **Task 1: Bearer session auth, token-in-body login responses, CORS for the WebView origin.**
   W4 (files 4 → 2: `src/web/auth.rs`, `src/web/routes/auth.rs`, `src/web/mod.rs`, `Cargo.toml`;
   +2 new interface: Bearer credential + login JSON body).
   Scope: accept `Authorization: Bearer <session token>` in `authenticate` (after `tma`, before
   cookie) and in `logout`; return `200` + `{"token"}` + unchanged `Set-Cookie` from the four
   login routes; add the `CorsLayer` (feature `cors` on `tower-http`) to the `/api` nest.
   Consumes: existing `session_hash`/`session_user`/`delete_session`. Produces: the auth contract
   in Global constraints; updated tests (204→200 assertions, Bearer acceptance/rejection/
   precedence, preflight OPTIONS) in the same files.

ΣW = 4.

## Slice 2: Backend — device registry

Code boundary: `migrations/`, `src/db.rs`, `src/web/routes/` (new `devices.rs`).
Consumes: slice 1's `Caller`/Bearer auth (endpoints work with either credential).
Produces for later slices: the `devices` table, db helpers and the `/api/devices` contract used
by slice 3 fan-out and slice 6 registration.

1. **Task 1: devices migration, db helpers, register/unregister endpoints.**
   W5 (files 4 → 2: new `migrations/20261204000000_create_devices.sql`, `src/db.rs`, new
   `src/web/routes/devices.rs`, `src/web/routes/mod.rs`; +2 new interface: endpoint + table
   contract; +1 data migration).
   Scope: create the table/index per Global constraints; add `Db::upsert_device`,
   `Db::devices_of_user`, `Db::delete_device` (owner-scoped) next to the session helpers
   (`src/db.rs:367–405` pattern); wire `POST /api/devices` and `DELETE /api/devices/{token}`
   with `Caller`; tests for upsert/move-between-users/owner-scoped delete/401, following
   `src/web/testing.rs` helpers.

ΣW = 5.

## Slice 3: Backend — FCM push fan-out

Code boundary: new `src/push.rs`, `src/notify.rs`, `src/config.rs`, `src/main.rs`, root
`Cargo.toml`. Consumes: slice 2's `devices_of_user`/`delete_device`. Produces for later slices:
working pushes for every bot notification (slices 6–7 verify end-to-end); the payload contract
the Kotlin service renders.

1. **Task 1: FCM HTTP v1 client, config env, startup init.**
   W5 (files 6 → 2: new `src/push.rs`, `src/config.rs`, `src/main.rs`, `Cargo.toml`,
   `src/web/testing.rs`, `src/web/mod.rs` (Config literals); +2 new interface: FCM/OAuth wire
   contract + `FCM_SERVICE_ACCOUNT`; +1 new test infrastructure: local OAuth/FCM HTTP stub).
   Scope: add `reqwest = { version = "0.11", features = ["json"] }` (reuses teloxide's 0.11.27
   native-tls tree) and `jsonwebtoken = "9"`; `Config.fcm_service_account: Option<PathBuf>` via
   `read_optional`; `push::init` in `main.rs` (loads the JSON, logs and disables on any error —
   push must never stop the bot); `FcmClient` with cached OAuth token and
   `send(token, title, body, route)` implementing the Global-constraints payload and
   invalid-token deletion; stub-server tests mirroring the `testing::telegram_stub` pattern.
2. **Task 2: notify.rs fan-out hook.**
   W2 (files 2 → 1: `src/notify.rs`, `src/push.rs`; +1 shared contract: `notify` is used by 15+
   modules).
   Scope: fire-and-forget `push::fanout(user_id, text, route)` called from `send`, `send_with`,
   `send_photo_with` BEFORE the negative-id early return; `ls:<id>` keyboard route helper;
   body truncation to 1000 chars; tests that fan-out is a no-op when uninitialized, that
   negative ids still fan out, and that Telegram `bool` semantics are untouched (existing
   `notify` tests must pass unchanged).

ΣW = 7.

## Slice 4: Tauri Android shell

Code boundary: `webapp/src-tauri/` (new), `webapp/package.json`, `webapp/public/`, root
`.gitignore`, `Makefile`. Consumes: Global constraints only (builds against the existing
`webapp/dist`; no backend dependency). Produces for later slices: the committed Android project,
plugin registration point, deep-link intent filters, capability file and build commands.

1. **Task 1: scaffold src-tauri, generate and commit gen/android, deep-link config, assetlinks.**
   W5 (files 9+ → 3: `webapp/package.json`, `webapp/src-tauri/{Cargo.toml, build.rs,
   tauri.conf.json, capabilities/default.json, src/lib.rs, src/main.rs, icons/*}`,
   `webapp/public/.well-known/assetlinks.json`, `.gitignore`, `Makefile`, generated
   `gen/android/**`; +2 new interface: Tauri config/capability/deep-link contract).
   Scope: add `@tauri-apps/cli` (dev), `@tauri-apps/api`, `@tauri-apps/plugin-deep-link` deps;
   `pnpm tauri android init` with identifier `ru.vasiavoron.tutor`; config per Global
   constraints (`useHttpsScheme: true`, `frontendDist ../dist`, deep-link mobile entry);
   placeholder app icon (see Open questions) via `pnpm tauri icon`; register the deep-link
   plugin in `lib.rs`; assetlinks placeholder with empty fingerprints; gitignore gen build
   outputs/keystores/google-services.json; Makefile `android-dev`/`android-build` wrappers.
   Gate: `pnpm tauri android build --apk` succeeds without Firebase credentials; deep-link
   intent filter visible in the generated manifest.

ΣW = 5.

## Slice 5: FCM Kotlin plugin + credential gating

Code boundary: `webapp/src-tauri/plugins/tauri-plugin-push/` (new local crate),
`webapp/src-tauri/gen/android/` Gradle files. Consumes: slice 4's project and capability file.
Produces for later slices: the `plugin:push|*` commands and `push://token-refresh` event that
slice 6 calls; notification display and tap intents that route through the deep-link plugin.

1. **Task 1: local tauri-plugin-push crate (Rust commands + Kotlin service/plugin).**
   W5 (files 9+ → 3: crate `Cargo.toml`, `build.rs`, `src/{lib.rs, commands.rs, mobile.rs,
   models.rs}`, `permissions/**`, `android/{build.gradle.kts, src/main/AndroidManifest.xml,
   src/main/java/.../PushPlugin.kt, PushMessagingService.kt}`; +2 new interface: plugin command/
   event contract).
   Scope: path dependency named `tauri-plugin-push` (auto-linked by tauri-build); commands
   `get_token` / `request_permission` per Global constraints; Kotlin `@TauriPlugin` with static
   instance, token buffering, `token-refresh` trigger; `FirebaseMessagingService` rendering
   data-only messages (channel `default`, tap `PendingIntent` `ACTION_VIEW
   https://site.vasiavoron.ru/#<route>` package-set, `FLAG_IMMUTABLE`); graceful
   "Firebase not configured" rejection when `FirebaseApp` is uninitialized; `firebase-messaging`
   BOM dependency in the plugin's `build.gradle.kts`; `push:default` permission added to the
   app capability.
2. **Task 2: google-services conditional gating + build docs.**
   W2 (files 3 → 1: `gen/android/build.gradle.kts` (classpath),
   `gen/android/app/build.gradle.kts` (conditional apply), `webapp/src-tauri/README.md` or
   `gen/android` notes; +1 shared contract: the gating decides whether every future build
   works without credentials).
   Scope: apply `com.google.gms.google-services` only if `app/google-services.json` exists;
   document the exact drop-in path and that the file is gitignored; verify both build modes
   (with a sample file and without) — `pnpm tauri android build --apk`.

ΣW = 7.

## Slice 6: Webapp native adaptation

Code boundary: `webapp/src/` (new `native.ts`, `push.ts`; `api.ts`, `LoginView.vue`, `main.ts`,
`stores/session.ts`, `env.d.ts`, `types.ts`). Consumes: slice 1 auth contract, slice 2 device
endpoints, slice 5 plugin commands. Produces for later slices: a webapp that runs unchanged in
browser/Telegram and fully native on Android; slice 7 verifies and documents it.

1. **Task 1: native transport — API base, Bearer header, token storage.**
   W3 (files 3 → 1: new `webapp/src/native.ts`, `webapp/src/api.ts`, `webapp/src/types.ts`;
   +2 new interface: native module + token storage contract).
   Scope: `isNative()`, `API_BASE`, `localStorage` helpers (`tutor_session_token`); prefix the
   base in all five fetch sites (`request:43`, `uploadTestFile:340`, `uploadLessonFile:360`,
   `downloadPath:401`); Bearer header in `request`/`authHeaders` when native; the four auth
   calls return `{token}` and store it; `logout` clears storage. Browser/Telegram paths
   byte-for-byte unchanged in behavior; `pnpm build` (vue-tsc) green.
2. **Task 2: native UI + push/deep-link lifecycle.**
   W4 (files 5 → 2: new `webapp/src/push.ts`, `webapp/src/views/LoginView.vue`,
   `webapp/src/main.ts`, `webapp/src/stores/session.ts`, `webapp/src/env.d.ts`; +2 new
   interface: push/deep-link lifecycle module).
   Scope: hide the widget and its hint in native mode (password form and «Войти через бота»
   stay); `push.ts` (dynamic imports, native-only): deep-link `getCurrent`/`onOpenUrl` →
   `router.replace(fragment)`; after successful session load: `request_permission` →
   `get_token` → `POST /api/devices`; `push://token-refresh` → re-register; logout deletes the
   device row BEFORE `api.logout` (session still valid), then clears storage; `main.ts` wires
   the module; `window.__TAURI_INTERNALS__` typing. `pnpm build` green; browser mode unaffected.

ΣW = 7.

## Slice 7: Native files, end-to-end verification, docs

Code boundary: `webapp/src/api.ts` (blob branch), `webapp/src-tauri/capabilities/`, repo docs.
Consumes: everything above. Produces: the shipped, documented feature.

1. **Task 1: native file open/save.**
   W2 (files 2 → 1: `webapp/src/api.ts`, `webapp/src-tauri/capabilities/default.json`;
   +1 shared contract: `api.ts` transport used by every view).
   Scope: add `@tauri-apps/plugin-fs` + `@tauri-apps/plugin-opener` (JS + Rust + capabilities
   with temp-dir scope); native branch of `openBlob`/`saveBlob`: write blob to
   `BaseDirectory.Temp`, `openPath`; browser branch untouched. `pnpm build` green.
2. **Task 2: docs + manual end-to-end verification checklist.**
   W1 (files 3 → 1: `PROGRESS.md`, `REPORT.md`, `deploy.md`; no modifiers).
   Scope: env table row `FCM_SERVICE_ACCOUNT`; Firebase setup (project, service account under
   `/data`, google-services.json drop-in), App Links manual steps (keystore SHA-256 →
   assetlinks.json, Cloudflare must pass `/.well-known` through); record the executed device
   checks: password login, bot-link App Link cold/warm start, push receipt foreground/
   background/killed, tap → route, token refresh re-registration, logout stops pushes,
   multipart upload and file open on device, browser+Telegram regression via `make dev`.

ΣW = 3.

## Risks

- **Rejected: Tauri http-plugin proxy transport.** Routing every API call through Rust would
  avoid CORS but rewrites `api.ts` wholesale (multipart, blobs, error mapping). Absolute base +
  Bearer is ~30 lines of backend change and keeps one transport.
- **Rejected: `tauri-plugin-store` for the session token.** Wry's Android WebView persists
  `localStorage` across restarts; one string does not justify a plugin + capability. If storage
  persistence misbehaves on device, swap the helpers in `native.ts` only (they are the single
  access point).
- **Rejected: third-party FCM plugins** (srod token-only; thing-e manual-manifest, no tap
  routing) — see Context item 3. The custom plugin is ~200 lines of Kotlin and owns display+taps.
- **Data-only FCM messages** can be delayed by Doze; `android.priority: "high"` mitigates.
  Notification messages were rejected because foreground display and tap routing would then
  depend on system behavior we cannot hook uniformly.
- **Security, plain English:** the session token stored in `localStorage` can be read by any
  script that runs inside the WebView (an XSS would steal it). This is the same exposure the
  app already accepts for Telegram `initData`, and `HttpOnly` cookies are impossible for a
  cross-origin API; the token is revocable server-side and lives 30 days. The Firebase service
  account JSON is a secret and must never be committed or printed; it is referenced only by the
  `FCM_SERVICE_ACCOUNT` path. `google-services.json` and signing keystores are gitignored.
- **`window.open(blob:)` and anchor downloads do not work in Android WebView** — slice 7 fixes
  open/save; until then those buttons fail on device. Multipart uploads are expected to work
  (Wry implements the file chooser); slice 7 verifies, and any fix stays scoped to `api.ts`.
- **App Links stay unverified** until the user supplies the release-keystore SHA-256 for
  `assetlinks.json`; until then bot links open in the browser (login still possible in-app via
  password). Debug builds can verify with the debug keystore fingerprint.
- **NDK 30.0.16248370 is very new**; if `tauri android build` fails on it, install/pin an NDK
  version Tauri supports (27.x) via sdkmanager — do not patch wry.
- **`gen/android` is committed** (Tauri's recommendation): pin the Tauri version in
  `src-tauri/Cargo.toml` and `@tauri-apps/cli` to avoid churn; regenerate only deliberately.
- **Push fan-out uses a process-wide handle** (`OnceLock`), unlike the repo's explicit
  dependency-passing style; chosen because the alternative touches ~40 call sites in 15 files.
  The handle is unset in tests, so existing tests are unaffected; keep it read-only after init.
- **`send_materials` is not hooked** (confirmed scope): material-only sends produce no push.
  In reminders/materials flows a hooked `send_with` almost always accompanies them.

## Open questions

Each is answered with a working assumption; none blocks a task.

- **App display name and icon.** The repo has no brand asset; the site `<title>` is
  «Приложение». Assumption: productName `Приложение`, placeholder icon (flat `#85ced1`
  snowflake motif from the app's theme) generated for `pnpm tauri icon`; the user can replace
  it later. If real branding is wanted, commission an OpenDesign run (`collect_brief` →
  `start_run`) for the icon before slice 4 — otherwise proceed with the placeholder.
- **Notification title text.** Assumption: fixed `Приложение` (matches the site title); the
  message text is the body. Per-category titles can be added later without contract changes.
- **Which keystore signs release APKs.** Unknown until the user provides it. Assumption: debug
  keystore for development; assetlinks fingerprints stay `[]` until then (see Risks).
- **Long messages (digest).** Assumption: push body truncated to 1000 chars; the full text
  remains in Telegram and in the app.
- **iOS.** Out of scope; the plugin crate keeps the mobile-only `#[cfg(mobile)]` pattern so an
  iOS target can be added later without redesign.
