# Plan: Slice 2, Task 1 — devices migration, db helpers, register/unregister endpoints

Repo root: `/home/ilia/ruststudy/bot`. Outline: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/outline.md` (Slice 2, Task 1, W5).

## Context

Slice 1 is committed at `471ab74` (verified by review): `authenticate` (`src/web/auth.rs:239`)
now checks `Authorization: tma <initData>` first, then `Bearer <raw session token>`
(`bearer_session`, `src/web/auth.rs:209`), then the `session` cookie — an invalid Bearer does
NOT fall back to the cookie. Login routes return `200` + `{"token"}` + the same `Set-Cookie`.
A `CorsLayer` is already applied to the whole `/api` nest (`src/web/mod.rs:39`), so any route
added to `routes::api()` inherits CORS automatically — this task adds no CORS code.

The `Caller` extractor (`src/web/auth.rs:275–295`) is unchanged in shape:
`pub struct Caller { pub user: InitUser, pub role: Role }`, rejection `ApiError`; it accepts
any of the three credentials and rejects `Role::Stranger` with `403 STRANGER`. It works
identically for negative (web-account) user ids — those are exactly the Android password-login
users who will register devices.

Existing patterns this task must fit:

- Sessions table: `migrations/20261118000000_create_sessions.sql` (TEXT timestamps, FK
  `REFERENCES users (id)`). Migrations are applied by `sqlx::migrate!("./migrations")` inside
  `Db::connect` (`src/db.rs:172`) — a new file is picked up automatically on next build; the
  version `20261204000000` sorts after the current latest `20261203000001`.
- Session db helpers: `create_session`/`session_user`/`delete_session` at
  `src/db.rs:367/387/399` — plain `sqlx::query(...).bind(...).execute(&self.pool)`,
  `Result<()>`, idempotent delete, Russian doc comments. Upsert pattern: `upsert_user`
  (`src/db.rs:181`) uses `ON CONFLICT(id) DO UPDATE SET … = excluded.…`.
- Timestamps: bind `DateTime<Utc>` truncated to whole seconds — routes use
  `service::now_utc(&state.config)` (`src/service/mod.rs:49`, wraps `Config::now`,
  `src/config.rs:140`, which does `trunc_subsecs(0)`). The DB stores time as text and compares
  it lexicographically; subseconds would break that.
- Routes: one file per area in `src/web/routes/`, wired in `routes::api()`
  (`src/web/routes/mod.rs:27`). Body extraction via `ApiJson<T>` and path params via
  `ApiPath<T>` (`src/web/extract.rs:51/15`) — both reject with JSON `400` `BAD_REQUEST`
  (`src/web/extract.rs:12`). String path param precedent: `ApiPath<(String, i64)>` in
  `files::download` (`src/web/routes/files.rs:412`). `204` responses return
  `StatusCode::NO_CONTENT` (see `logout`, `src/web/routes/auth.rs:22`). axum 0.8 path syntax
  is `{name}` (used throughout `mod.rs`). `delete` and `post` are already imported in
  `src/web/routes/mod.rs:7`.
- Tests: `src/web/testing.rs` — `app(name)` (`:65`, fresh temp DB + full router),
  `call(router, method, uri, user_id, body)` (`:134`, signs `tma` initData; empty response
  body parses to `Value::Null`), `call_cookie` (`:182`), `student(db, id, name)` (`:249`),
  `parent(db, id, name)` (`:261`), constants `TUTOR_ID = 1`, `NO_AUTH`/`STRANGER` in
  `src/web/auth.rs:14/17`. Foreign keys are ON (sqlx default; confirmed by the comment and
  the FK assertion in `sessions_expire_and_delete`, `src/db.rs:5334–5335`), so a `users` row
  must exist before inserting a device — the tutor needs an explicit `upsert_user` (pattern:
  `src/web/auth.rs:633–640` and `src/web/routes/auth.rs:304–321`).
- db-level test pattern: `sessions_expire_and_delete` (`src/db.rs:5309–5360`) — temp file
  `bot-test-<name>-<pid>.db`, `Db::connect`, helper `user(id, username, name)`
  (`src/db.rs:3513`), raw queries via `db.pool` (private field, accessible from the child
  `tests` module), `drop(db)` + `remove_file` at the end.

## Approach

One migration creating `devices` exactly per the Global-constraints schema, three `Db`
helpers copied structurally from the session helpers (upsert keyed by token via
`ON CONFLICT(token)`, owner-scoped idempotent delete, token list per user), and one new route
file `src/web/routes/devices.rs` with two `Caller`-guarded handlers returning `204`. No new
dependencies, no config changes, no CORS changes, no frontend. This is the smallest fit: the
token is the natural primary key (the contract fixes it), and the endpoint pair mirrors
`logout`/session handling already in the repo.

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

### Task 1: devices migration, db helpers, register/unregister endpoints

**Goal.** `POST /api/devices` with body `{"token": "<FCM token>"}` returns `204` for any
authenticated non-stranger role (tutor, student, parent, including negative-id web accounts)
and upserts a `devices` row keyed by token; re-registering a token under a different user
moves ownership. `DELETE /api/devices/{token}` returns `204` always for an authenticated
caller (idempotent) and deletes the row only if the caller owns it. Unauthenticated requests
get `401`, strangers `403`, malformed bodies `400` — all via the existing extractors.
Non-goals: no push sending (slice 3), no frontend calls (slice 6), no GET/list endpoint, no
config or `Cargo.toml` changes, no CORS changes (already on the `/api` nest), no docs updates
(slice 7).

**Files.**

- `migrations/20261204000000_create_devices.sql` — create: `devices` table + `user_id` index,
  exact schema below.
- `src/db.rs` — add `Db::upsert_device`, `Db::devices_of_user`, `Db::delete_device` immediately
  after `delete_session` (ends at line 405) and before the `create_web_login` doc comment
  (line 407); add one db-level test in the existing `tests` module after
  `sessions_expire_and_delete` (ends at line 5360). Reuse: `upsert_user` (`src/db.rs:181`)
  upsert pattern, `create_session`/`delete_session` (`src/db.rs:367/399`) helper pattern,
  test helper `user` (`src/db.rs:3513`), raw `db.pool` access as in `src/db.rs:5285–5299`.
- `src/web/routes/devices.rs` — create: `register` and `unregister` handlers + `#[cfg(test)]`
  endpoint tests. Reuse: `Caller` (`src/web/auth.rs:275`), `ApiJson`/`ApiPath`/`BAD_REQUEST`
  (`src/web/extract.rs:51/15/12`), `service::now_utc` (`src/service/mod.rs:49`),
  `testing::{app, call, call_cookie, student, parent, TUTOR_ID}` (`src/web/testing.rs`),
  `auth::{issue_session, NO_AUTH, STRANGER}` (`src/web/auth.rs`).
- `src/web/routes/mod.rs` — add `pub mod devices;` to the module list (lines 10–22,
  alphabetical: after `bookings`, before `files`) and two `.route(...)` lines inside `api()`.
  `post` and `delete` are already imported (line 7).

**Interfaces.**

Consumes from slice 1 (committed `471ab74`): `Caller` accepts `tma`, `Bearer` and cookie
credentials; invalid Bearer → `401 NO_SESSION` without cookie fallback; CORS already covers
any new `/api` route.

Produces for slice 3 (fan-out), exact signatures in `impl Db` (`src/db.rs`):

```rust
pub async fn upsert_device(&self, token: &str, user_id: i64, now: DateTime<Utc>) -> Result<()>
pub async fn devices_of_user(&self, user_id: i64) -> Result<Vec<String>>   // ORDER BY token
pub async fn delete_device(&self, token: &str, user_id: i64) -> Result<()> // owner-scoped, idempotent
```

`devices_of_user` returns the raw FCM tokens (not hashes — FCM needs the raw token to send).
`delete_device` is the invalid-token cleanup slice 3 calls; it is owner-scoped, and slice 3
always knows the `user_id` from the fan-out loop.

Produces for slice 6 (webapp registration): `POST /api/devices` body `{"token": string}` →
`204` empty body; `DELETE /api/devices/{token}` → `204` empty body, where `{token}` is one
URL path segment (the client should `encodeURIComponent` the token; `:`, `-`, `_` are legal
unencoded in a segment and axum percent-decodes captures). Errors: `401` `NO_AUTH` (no
credential) / `NO_SESSION` (bad credential), `403` `STRANGER`, `400` `BAD_REQUEST` (malformed
JSON body, missing `token` field, or empty-string token).

**Steps.**

1. Create `migrations/20261204000000_create_devices.sql` with exactly this content (column
   alignment and `REFERENCES users (id)` spacing follow
   `migrations/20261118000000_create_sessions.sql`; index naming follows
   `payments_student_id` in `migrations/20261130000001_create_payments.sql`):

   ```sql
   -- Push-устройства: FCM-токен регистрируется на пользователя; при переезде токена
   -- на другой аккаунт строка обновляется (upsert по token).
   CREATE TABLE devices (
       token      TEXT PRIMARY KEY NOT NULL,
       user_id    INTEGER NOT NULL REFERENCES users (id),
       created_at TEXT NOT NULL,
       updated_at TEXT NOT NULL
   );

   CREATE INDEX devices_user_id ON devices (user_id);
   ```

   Proof: `cargo test sessions_expire_and_delete` — `Db::connect` runs
   `sqlx::migrate!("./migrations")` (`src/db.rs:172`), so the existing test passing proves the
   new migration applies cleanly on a fresh DB. (The macro embeds migrations at compile time;
   the rebuild picks the new file up automatically.)

2. In `src/db.rs`, insert these three helpers between `delete_session` (ends line 405) and the
   `create_web_login` doc comment (line 407). They mirror the session helpers exactly: plain
   `sqlx::query`, binds in column order, `execute(&self.pool)`, `Result<()>`, Russian doc
   comments. `now` arrives already truncated (`service::now_utc`); bind it directly like
   `create_session` binds its timestamps — do NOT format it manually.

   ```rust
   /// Сохраняет FCM-токен устройства: повторная регистрация обновляет владельца
   /// и updated_at; created_at остаётся от первой регистрации.
   pub async fn upsert_device(&self, token: &str, user_id: i64, now: DateTime<Utc>) -> Result<()> {
       sqlx::query(
           "INSERT INTO devices (token, user_id, created_at, updated_at) VALUES (?, ?, ?, ?)
            ON CONFLICT(token) DO UPDATE SET user_id = excluded.user_id, updated_at = excluded.updated_at",
       )
       .bind(token)
       .bind(user_id)
       .bind(now)
       .bind(now)
       .execute(&self.pool)
       .await?;
       Ok(())
   }

   /// FCM-токены устройств пользователя, в стабильном порядке.
   pub async fn devices_of_user(&self, user_id: i64) -> Result<Vec<String>> {
       let tokens = sqlx::query_scalar("SELECT token FROM devices WHERE user_id = ? ORDER BY token")
           .bind(user_id)
           .fetch_all(&self.pool)
           .await?;
       Ok(tokens)
   }

   /// Удаляет устройство владельца; чужой или отсутствующий токен — не ошибка.
   pub async fn delete_device(&self, token: &str, user_id: i64) -> Result<()> {
       sqlx::query("DELETE FROM devices WHERE token = ? AND user_id = ?")
           .bind(token)
           .bind(user_id)
           .execute(&self.pool)
           .await?;
       Ok(())
   }
   ```

   Proof: `cargo check` compiles; behaviour proven by the tests in steps 5–6.

3. Create `src/web/routes/devices.rs` with the two handlers (no tests yet — step 6).
   Extractor order matters: `Caller` and `ApiPath` are `FromRequestParts`, `ApiJson` consumes
   the body and must come last (same order as `change_password`, `src/web/routes/auth.rs:188`).
   `204` is returned as a bare `StatusCode` (axum emits an empty body), like `logout`.

   ```rust
   //! Push-устройства: регистрация и удаление FCM-токена вызывающего.
   use crate::{
       service,
       web::{
           AppState,
           auth::Caller,
           error::ApiError,
           extract::{ApiJson, ApiPath, BAD_REQUEST},
       },
   };
   use axum::{extract::State, http::StatusCode};

   /// Тело `POST /api/devices`: FCM registration token устройства.
   #[derive(Debug, Clone, serde::Deserialize)]
   pub struct DeviceBody {
       token: String,
   }

   /// Регистрирует устройство вызывающего (любая роль); повторная регистрация
   /// тем же токеном обновляет владельца, а не создаёт вторую строку.
   pub async fn register(
       State(state): State<AppState>,
       caller: Caller,
       ApiJson(body): ApiJson<DeviceBody>,
   ) -> Result<StatusCode, ApiError> {
       if body.token.is_empty() {
           return Err(ApiError::BadRequest(BAD_REQUEST.to_string()));
       }
       state
           .db
           .upsert_device(&body.token, caller.user.id, service::now_utc(&state.config))
           .await?;
       Ok(StatusCode::NO_CONTENT)
   }

   /// Удаляет устройство вызывающего; чужой или уже удалённый токен — тоже 204.
   pub async fn unregister(
       State(state): State<AppState>,
       caller: Caller,
       ApiPath(token): ApiPath<String>,
   ) -> Result<StatusCode, ApiError> {
       state.db.delete_device(&token, caller.user.id).await?;
       Ok(StatusCode::NO_CONTENT)
   }
   ```

   Proof: `cargo check` (after step 4 wires the module; an unreferenced file is not compiled).

4. Wire the routes in `src/web/routes/mod.rs`:
   - add `pub mod devices;` between `pub mod bookings;` (line 11) and `pub mod files;` (line 12);
   - inside `api()`, after `.route("/auth/info", get(auth::info))` (line 35) and before
     `.route("/me", get(me::me))` (line 36), add:

     ```rust
     .route("/devices", post(devices::register))
     .route("/devices/{token}", delete(devices::unregister))
     ```

   The `/api` prefix comes from the nest in `src/web/mod.rs:39`; CORS is already layered there.
   Proof: `cargo check` compiles; `cargo test unknown_api_path_is_json_404` still passes
   (the fallback is untouched).

5. Add the db-level test in `src/db.rs`'s `tests` module, immediately after
   `sessions_expire_and_delete` (ends line 5360), following its exact temp-DB pattern
   (`src/db.rs:5309–5360`). Name: `devices_upsert_move_and_delete`. Content:
   - temp path `bot-test-devices-{pid}.db`, `remove_file` first, `Db::connect`;
   - `db.upsert_user(&user(1, None, "Иван"))` and `db.upsert_user(&user(2, None, "Пётр"))`
     (helper `user` at `src/db.rs:3513`; FK is ON, rows are required);
   - `let t1 = Utc::now().trunc_subsecs(0); let t2 = t1 + TimeDelta::seconds(10);`
   - `db.upsert_device("tok", 1, t1)` → `devices_of_user(1) == ["tok"]`,
     `devices_of_user(2)` empty;
   - `db.upsert_device("tok", 2, t2)` (token moves) → `devices_of_user(1)` empty,
     `devices_of_user(2) == ["tok"]`; then read the raw row through the private pool (child
     module access, precedent `src/db.rs:5285`):

     ```rust
     let (owner, created, updated) = sqlx::query_as::<_, (i64, DateTime<Utc>, DateTime<Utc>)>(
         "SELECT user_id, created_at, updated_at FROM devices WHERE token = ?",
     )
     .bind("tok")
     .fetch_one(&db.pool)
     .await
     .unwrap();
     assert_eq!((owner, created, updated), (2, t1, t2));
     ```

     (sqlx round-trips its own TEXT timestamp encoding; `created_at` must survive the move,
     `updated_at` must advance.)
   - FK: `db.upsert_device("x", 999, t1).await.is_err()` (no user 999);
   - owner-scoped delete: `db.delete_device("tok", 1)` is `Ok` but changes nothing
     (`devices_of_user(2) == ["tok"]`); `db.delete_device("tok", 2)` removes it;
     repeating both deletes is `Ok` (idempotent);
   - `drop(db); let _ = std::fs::remove_file(&path);`.

   Proof: `cargo test devices_upsert_move_and_delete` passes.

6. Add `#[cfg(test)] mod tests` to `src/web/routes/devices.rs` following the helpers in
   `src/web/testing.rs` and the test style of `src/web/routes/me.rs` /
   `src/web/routes/auth.rs`. Shared fixture code:

   ```rust
   use super::*;
   use crate::web::{
       auth::{self, NO_AUTH, STRANGER},
       extract::BAD_REQUEST,
       testing::{self, TUTOR_ID},
   };
   use axum::{body::Body, http::{Method, Request, StatusCode}};
   use serde_json::{Value, json};
   use tower::ServiceExt;

   // Реалистичный FCM-токен: 160+ символов, содержит ':' и '-'.
   const FCM_TOKEN: &str = "dGVzdC1kZXZpY2UtdG9rZW4:APA91bF8k2xQ9mZpL4vR7nW3jY6hT0sD5cB1aE8fG2-xQ9mZpL4vR7nW3jY6hT0sD5cB1aE8fG2iK4oM6qS9uV3wX5yZ7bC0dE2fG4hJ6kL8mN0pQ2rS4tU6vW8xY0zA1bC3dE5fG7hJ9kL2mN4pQ";
   const FCM_TOKEN_2: &str = "c2Vjb25kLWRldmljZQ:APA91bSecondTokenWithDash-andMoreChars-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
   ```

   Plus a local helper for Bearer requests with a JSON body (model it on `call_bearer`,
   `src/web/routes/auth.rs:901–915`, adding the body; `testing::call` only signs `tma` and
   `testing::call_cookie` only sets cookie):

   ```rust
   async fn call_bearer_json(
       router: &axum::Router,
       method: Method,
       uri: &str,
       token: Option<&str>,
       body: Option<Value>,
   ) -> (StatusCode, Value) {
       let mut request = Request::builder().method(method).uri(uri);
       if let Some(token) = token {
           request = request.header("authorization", format!("Bearer {token}"));
       }
       let bytes = match body {
           Some(v) => {
               request = request.header("content-type", "application/json");
               v.to_string().into_bytes()
           }
           None => Vec::new(),
       };
       let response = router.clone().oneshot(request.body(Body::from(bytes)).unwrap()).await.unwrap();
       let status = response.status();
       let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
       let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
       (status, value)
   }
   ```

   Tests (each gets its own `testing::app("<unique-name>")`; remember FK: create user rows
   before registering; the tutor row via `upsert_user(&crate::models::User { id: TUTOR_ID,
   username: None, name: "Анна Петрова".into() })` as in `src/web/routes/auth.rs:304–321`):

   1. `register_upsert_any_role` — app `"devices-register"`. `testing::student(&db, 42, "Маша")`.
      POST `/api/devices` via `testing::call(..., Some(42), Some(json!({"token": FCM_TOKEN})))`
      → `(StatusCode::NO_CONTENT, Value::Null)`. Assert
      `app.state.db.devices_of_user(42).await.unwrap() == [FCM_TOKEN]`. POST the same token
      again → still `204` and still exactly one row. POST `FCM_TOKEN_2` →
      `devices_of_user(42)` equals both tokens in `ORDER BY token` order (compute the expected
      order by sorting the two constants, do not hardcode). Then any-role coverage: tutor
      (after `upsert_user`) POSTs its own token → `204` and `devices_of_user(TUTOR_ID)` has it;
      `testing::parent(&db, 55, "Ольга")` POSTs → `204`; a web student
      (`db.create_web_student("Маша", None, "89991234567")`, id `-1`, pattern
      `src/web/routes/me.rs:110–119`) POSTs via `testing::call(..., Some(-1), ...)` → `204`
      and `devices_of_user(-1)` has the token (negative ids are the Android users).
   2. `token_moves_between_users` — app `"devices-move"`. Students 42 and 43. 42 registers
      `FCM_TOKEN`; then 43 registers the SAME `FCM_TOKEN` → `204`;
      `devices_of_user(42)` empty, `devices_of_user(43) == [FCM_TOKEN]` (one row total,
      ownership moved — the upsert contract).
   3. `delete_owner_scoped_idempotent` — app `"devices-delete"`. Students 42 and 43; 42
      registers `FCM_TOKEN`, 43 registers `FCM_TOKEN_2`.
      - DELETE `/api/devices/{FCM_TOKEN}` as 43 (`testing::call(..., Method::DELETE,
        &format!("/api/devices/{FCM_TOKEN}"), Some(43), None)`) → `204` but
        `devices_of_user(42) == [FCM_TOKEN]` (чужой токен не удаляется).
      - Same DELETE as 42 → `204`, `devices_of_user(42)` empty.
      - Repeat the DELETE as 42 → `204` (idempotent); DELETE an unknown token → `204`.
      - Path-param proof with a long URL-safe token: 42 re-registers `FCM_TOKEN`, then DELETE
        with the colon percent-encoded:
        `testing::call(..., &format!("/api/devices/{}", FCM_TOKEN.replace(':', "%3A")), Some(42), None)`
        → `204` and the row is gone (axum decodes the capture back to `:`).
   4. `auth_required` — app `"devices-auth"`. Student 42 exists.
      - POST and DELETE with `None` user → `(StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))`.
      - Stranger 777 (no rows created) POST and DELETE →
        `(StatusCode::FORBIDDEN, json!({"error": STRANGER}))`.
      - Bearer works: `auth::issue_session(&db, 42, crate::service::now_utc(&config))`, then
        `call_bearer_json(..., Method::POST, "/api/devices", Some(&token),
        Some(json!({"token": FCM_TOKEN})))` → `204` and the row exists; DELETE via
        `call_bearer_json(..., Method::DELETE, &format!("/api/devices/{FCM_TOKEN}"),
        Some(&token), None)` → `204` and the row is gone.
      - Cookie works: `testing::call_cookie(..., Method::POST, "/api/devices",
        Some(&format!("session={token}")), Some("application/json"),
        json!({"token": FCM_TOKEN}).to_string().into_bytes())` → `204`.
      - Bad Bearer (`"Bearer unknown-token"`) → `401` with `auth::NO_SESSION`.
   5. `bad_body_is_400` — app `"devices-badbody"`. Student 42. Via `testing::call` as 42:
      body `json!({})` (missing field), `json!({"token": ""})` (empty token), and via
      `testing::call_raw` (`src/web/testing.rs:159`) a malformed JSON body `b"{"` with
      `Some("application/json")`, and the good body with `None` content-type — all →
      `(StatusCode::BAD_REQUEST, json!({"error": BAD_REQUEST}))` and no rows created
      (`devices_of_user(42)` empty).

   Proof: `cargo test devices` runs all five endpoint tests plus the db test from step 5.

7. Run the full repo gate. Proof: `cargo test` — everything passes, including all pre-existing
   tests unchanged (this task must not modify any existing test).

**Tests and gates.**

- Focused, in order: `cargo test sessions_expire_and_delete` (migration applies, step 1),
  `cargo test devices_upsert_move_and_delete` (db helpers, step 5), `cargo test devices`
  (all new tests, step 6).
- Repo gate: `cargo test` (equivalently `make test`). No frontend or Android gate applies to
  this task (backend-only slice).

## Risks

- **Foreign keys are ON.** `devices.user_id REFERENCES users(id)` means every test must create
  the `users` row first (`testing::student`/`testing::parent` do; the tutor needs an explicit
  `upsert_user`). A registration for a user id without a `users` row fails with a DB error
  (`500`), not a clean refusal — in production `Caller` already guarantees the row exists
  (`authenticate` loads it via `user_by_id`), so no handler-level check is needed.
- **DELETE path param.** axum 0.8 `{token}` captures exactly one path segment and
  percent-decodes it. FCM tokens contain `:`, `-`, `_` and alphanumerics — all legal in a
  segment; they never contain `/`, so a single segment is sufficient and no wildcard route is
  needed. The percent-encoded test in step 6.3 pins this. Slice 6's client should still
  `encodeURIComponent` the token when building the URL.
- **Timestamp text convention.** Binding a `DateTime<Utc>` with subseconds would store a
  different text shape and break lexicographic comparisons elsewhere; both handlers therefore
  take `now` only from `service::now_utc(&state.config)` (already `trunc_subsecs(0)`), and the
  db test passes explicitly truncated values. Never call `Utc::now()` untruncated in these
  paths.
- **`created_at` on move.** The `ON CONFLICT` clause deliberately updates only `user_id` and
  `updated_at`; the db test asserts `created_at` survives. If a future edit adds `created_at`
  to the update list, that test fails — keep it.
- **Rejected alternative: surrogate `id` primary key + UNIQUE(token).** The contract fixes
  token as the key; a surrogate id adds nothing for two endpoints and a fan-out query.
- **Rejected alternative: unscoped `delete_device(token)` for FCM invalid-token cleanup.**
  The outline fixes owner-scoped delete; slice 3's fan-out always knows the `user_id`, so one
  helper serves both logout and invalidation without letting any caller delete чужие rows.

## Open questions

- **Empty-string token in POST body.** The contract does not say; FCM never issues empty
  tokens. Assumption: reject with `400 BAD_REQUEST` (step 3) so no junk primary-key row can be
  created; pinned by test `bad_body_is_400`.
- **`devices_of_user` ordering.** Not fixed by the outline. Assumption: `ORDER BY token` —
  deterministic for tests, irrelevant for fan-out (every token gets the push).
- **Raw timestamp assertion in the db test.** Assumes sqlx decodes the TEXT format it wrote
  back into `DateTime<Utc>` (symmetric codec). If that ever fails to compile/decode, fall back
  to comparing the raw `created_at`/`updated_at` TEXT against the values stored by
  `create_session` for the same `t1`/`t2` instants (identical binding path) — do not hand-format
  timestamps.