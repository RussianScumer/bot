# Slice 3, Task 1: FCM HTTP v1 client, config env, startup init

Repo root: `/home/ilia/ruststudy/bot`. Outline: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/outline.md`.
W = 5. Consumes slice 2 (commit `0acb1f9`): `devices` table + db helpers. Produces the
`push::fanout` entry point that Task 2 of this slice hooks into `src/notify.rs`.

## Context

- Single binary crate (no `src/lib.rs`); modules are declared in `src/main.rs:13–33`.
  `src/notify.rs` tests already use `crate::web::testing`, so a new `mod push;` in `main.rs`
  is reachable as `crate::push` from every module, including `notify.rs` (Task 2).
- `Db` is `Clone` (pool wrapper, `src/db.rs:155–158`). Device helpers committed in slice 2:
  - `Db::upsert_device(&self, token: &str, user_id: i64, now: DateTime<Utc>) -> Result<()>` — `src/db.rs:409`
  - `Db::devices_of_user(&self, user_id: i64) -> Result<Vec<String>>` — `src/db.rs:424`
    (`SELECT token FROM devices WHERE user_id = ? ORDER BY token`, raw tokens)
  - `Db::delete_device(&self, token: &str, user_id: i64) -> Result<()>` — `src/db.rs:433`
    (owner-scoped; missing/foreign row is not an error)
  `devices.user_id` has a foreign key to `users(id)`: tests must create the user row first
  (`db.upsert_user(&User { id, username: None, name })`, pattern at `src/web/routes/devices.rs:117–124`).
  Negative user ids (web-only Android accounts) are ordinary `users` rows.
- `Config` (`src/config.rs:7–33`) is built from env in `Config::from_env` (`:36`); optional
  values go through `read_optional` (`src/config.rs:162`, unset/empty → `None`). `PathBuf`
  fields already use the pattern `read_optional("…")?.map(PathBuf::from)` (`src/config.rs:123–128`).
  `Config` is also built as a struct literal in exactly two test places:
  `src/web/testing.rs:43–62` (`testing::config()`) and `src/web/mod.rs:89–106` (tests `app()`).
  A new field must be added to both or nothing compiles in test mode.
- `main.rs`: config at `:42`, db at `:43`, background spawns at `:60–74`. The push init call
  belongs right after `:43`, before any spawn. Existing precedent for non-critical startup
  failures: `set_command_menus` error is only logged (`src/main.rs:54–58`).
- `Cargo.toml` has no direct `reqwest`; teloxide 0.13 pulls `reqwest 0.11.27` with
  `native-tls` and `serde_json` already enabled (`Cargo.lock:1660–1699`). Adding
  `reqwest = { version = "0.11", features = ["json"] }` with default features reuses that
  exact tree — no second TLS stack. `jsonwebtoken` is not in the lock yet.
- Test HTTP stubs live in `src/web/testing.rs` (`#[cfg(test)] pub mod testing`,
  `src/web/mod.rs:7–8`): `telegram_stub()` at `:320` (bind `127.0.0.1:0`, axum
  `Router::new().fallback(handler)`, `tokio::spawn(axum::serve(...))`, return `url::Url`)
  and `send_stub(log: Arc<Mutex<Vec<Value>>>)` at `:397` (records request bodies into a
  shared log). The new FCM/OAuth stub mirrors these and lives in the same file so Task 2
  can reuse it.
- Logging: `log` crate + `pretty_env_logger`, Russian log messages throughout
  (e.g. `src/notify.rs:20`, `src/web/mod.rs:49`). Comments/doc comments in this repo are
  Russian; follow that style.
- openssl 3.6.3 is installed (verified) — used once to generate a throwaway test RSA key.

## Approach

New module `src/push.rs` owns everything push-related behind a tiny public surface:
`push::init(path, db)` (called once from `main.rs`, sync, infallible — every error is logged
and push stays disabled) and `push::fanout(user_id, text, route)` (sync, fire-and-forget,
no-op when uninitialized). Internals: a private `FcmClient` (service-account JWT RS256 via
`jsonwebtoken 9` → OAuth2 access token cached in `Arc<tokio::sync::Mutex<Option<…>>>` until
60 s before expiry → HTTP v1 data-only send via `reqwest 0.11`) and a private `Push`
(`FcmClient` + `Db`) whose `send_to_user` does device lookup, per-token send, truncation to
1000 chars, route normalization, and owner-scoped deletion of invalid tokens. A
process-wide `static PUSH: OnceLock<Push>` is the handle; it is never set in Task 1 tests.
A combined OAuth/FCM stub plus a throwaway RSA keypair and a `service_account_json()` helper
go into `src/web/testing.rs`, mirroring `telegram_stub`/`send_stub`.

Boundary decision (binds Task 2): the outline lists "body truncation to 1000 chars" under
Task 2, but the cleanest single enforcement point of the wire contract is inside
`Push::send_to_user` (Task 1). Task 2 therefore only adds the `notify.rs` call sites, the
`ls:<id>` route helper, and tests (including observing truncation through the stub). Task 2
does not need to modify `src/push.rs` at all.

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

### Task 1: FCM HTTP v1 client, config env, startup init

#### Goal

Observable acceptance:
- `FCM_SERVICE_ACCOUNT` env → `Config.fcm_service_account: Option<PathBuf>`; unset/empty → `None`.
- `main.rs` calls `push::init` once after db connect; with a valid service-account file push
  is enabled (info log); with no file, unreadable file, or malformed JSON the bot starts
  normally and push is disabled (one info/warn log). `push::init` never returns an error and
  never panics.
- `push::fanout(user_id, text, route)` exists with the exact signature below; when the handle
  is unset it is a no-op; when set it spawns a task that looks up the user's devices, sends
  the exact data-only payload per Global constraints, deletes device rows on
  `404 UNREGISTERED` / `400 INVALID_ARGUMENT`, and logs every other error without propagating.
- Stub-server tests in `src/push.rs` pass, covering: JWT claims + RS256 signature, OAuth token
  fetch caching (one fetch for two sends), exact send payload shape, invalid-token deletion,
  server-error keeps device, truncation to 1000 chars, empty route → `/`, fanout no-op without
  init, and `load`/`init` error tolerance.
- Full `cargo test` green; no existing test modified except the two `Config` literals gaining
  the new field.

Non-goals: no changes to `src/notify.rs` (Task 2); no `ls:` route helper (Task 2); no docs
updates (slice 7); no real network calls in tests; no retry logic; no changes to Telegram
delivery semantics; do not touch `.env`, `deploy.md`, or any secret file.

#### Files

- `Cargo.toml` — add two dependencies (after `hex = "0.4.3"`, line 26):
  `reqwest = { version = "0.11", features = ["json"] }` and `jsonwebtoken = "9"`.
  Keep reqwest default features (native-tls) so it unifies with teloxide's `reqwest 0.11.27`
  (`Cargo.lock:1660`). Do NOT add `default-features = false` or any rustls feature.
  `Cargo.lock` updates are expected and committed (it is tracked).
- `src/config.rs` — new struct field + `from_env` entry (details in Steps).
- `src/push.rs` — CREATE: the whole push module (sketch below).
- `src/main.rs` — `mod push;` (alphabetical: between `mod payment_reminders;` line 24 and
  `mod releases;` line 25) + one `push::init(...)` call after line 43.
- `src/web/testing.rs` — add `fcm_stub`, `TEST_RSA_PRIVATE_KEY`, `TEST_RSA_PUBLIC_KEY`,
  `service_account_json()`; add `fcm_service_account: None,` to `config()` (literal at
  lines 44–61, after `uploads_dir` line 60). Reuse existing imports (`Arc`, `Mutex`,
  `Value`, `json`, `Router`, `Response`, `StatusCode`, `header`); add
  `jsonwebtoken::{Algorithm, DecodingKey, Validation}`.
- `src/web/mod.rs` — add `fcm_service_account: None,` to the test `Config` literal
  (lines 89–106, after `uploads_dir` line 105). Nothing else changes here.
- Reuse, do not reinvent: `Db` helpers `src/db.rs:409/424/433`; `read_optional`
  `src/config.rs:162`; stub pattern `src/web/testing.rs:320` (`telegram_stub`) and `:397`
  (`send_stub`); temp-db/test-app pattern `testing::app(name)` (`src/web/testing.rs:65`,
  `TestApp` Drop removes the db file); user-row pattern `src/web/routes/devices.rs:117–124`.

#### Interfaces

Consumes (already committed, verified signatures):
- `Db::devices_of_user(user_id: i64) -> anyhow::Result<Vec<String>>` — raw FCM tokens, `ORDER BY token`.
- `Db::delete_device(token: &str, user_id: i64) -> anyhow::Result<()>` — owner-scoped, idempotent.
- `Db::upsert_device(token: &str, user_id: i64, now: DateTime<Utc>)` and `Db::upsert_user(&User)` (tests only).
- `Db: Clone` (`src/db.rs:155`).

Produces for Task 2 (exact, frozen — Task 2 must not change `src/push.rs`):
- `pub fn push::fanout(user_id: i64, text: &str, route: &str)` — SYNCHRONOUS (no `.await` at
  call sites), fire-and-forget. No-op when the handle is unset or no tokio runtime is current.
  Internally: truncates `text` to 1000 **chars** (not bytes), maps empty `route` to `"/"`,
  uses fixed title `"Приложение"`. Callers pass a route that already starts with `/`
  (Task 2's `ls:<id>` helper produces `/lesson/<id>` or `/`). Negative user ids are fully
  supported — do not filter them.
- `pub fn push::init(path: Option<&std::path::Path>, db: Db)` — called only from `main.rs`.
- `#[cfg(test)] pub(crate) fn push::init_for_tests(json: &str, oauth_url: &str, fcm_base: &str, db: Db)`
  — builds an `FcmClient` against stub endpoints and sets the process-wide `OnceLock`.
  Because `OnceLock` can be set only once per test process, Task 2 must call this in EXACTLY
  ONE test, structured as: (1) with handle unset, call `notify::send(&bot, -777, "текст")`
  against a stub and assert no FCM send was logged (no-op proof); (2) register a device for
  user `-777` in a fresh db, call `init_for_tests`; (3) call `notify::send` again and assert
  the stub logged the send (negative-id fan-out proof). Use a distinctive id (`-777`) so
  concurrent tests' fan-outs find no devices in that db.
- `testing::fcm_stub(log: Arc<Mutex<Vec<Value>>>, public_key_pem: &str) -> url::Url` — one
  local server for both endpoints; oauth URL is `format!("{base}token")`, `base` itself is
  the FCM base. Log entries (JSON objects):
  - token fetch: `{"token_claims": <decoded JWT claims>}` (signature verified with the
    passed public key; `grant_type` must be `urn:ietf:params:oauth:grant-type:jwt-bearer`).
  - send: `{"send": <request body>, "authorization": "<header>", "status": <u16 response code>, "path": "<uri path>"}`.
  Marker device tokens: `"stub-unregistered"` → 404 `error.status = "UNREGISTERED"`;
  `"stub-invalid"` → 400 `error.status = "INVALID_ARGUMENT"`; `"stub-error"` → 500
  `error.status = "INTERNAL"`; any other token → 200 `{"name": "projects/test-project/messages/stub"}`.
  Wrong/missing `Authorization: Bearer stub-access-token` → 401 `UNAUTHENTICATED` (still logged).
- `testing::service_account_json() -> String` — `{"project_id": "test-project",
  "client_email": "stub@test-project.iam.gserviceaccount.com", "private_key": TEST_RSA_PRIVATE_KEY}`.
- `testing::TEST_RSA_PRIVATE_KEY` / `testing::TEST_RSA_PUBLIC_KEY` — throwaway test-only RSA
  2048 keypair (PEM consts). Not a secret; never use real service-account material in tests.

Everything else in `src/push.rs` (`FcmClient`, `Push`, `SendOutcome`, `PUSH`, `load`) is
private to the module; its `#[cfg(test)] mod tests` child accesses private items directly.

#### Steps

1. **Cargo.toml.** Add the two dependency lines described in Files. Proof: `cargo build`
   resolves `reqwest` to the existing `0.11.27` (check `Cargo.lock` — no second `reqwest`
   package entry) and adds `jsonwebtoken` 9.x (+ its `ring`/`pem` deps).

2. **Test RSA keypair.** Generate a throwaway key (scratch files outside the repo are fine
   for the implementer):
   ```
   openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out /tmp/opencode/fcm-test-private.pem
   openssl pkey -in /tmp/opencode/fcm-test-private.pem -pubout -out /tmp/opencode/fcm-test-public.pem
   ```
   Embed both file contents verbatim into `src/web/testing.rs` as
   `pub const TEST_RSA_PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----\n…\n-----END PRIVATE KEY-----\n";`
   and `pub const TEST_RSA_PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\n…\n-----END PUBLIC KEY-----\n";`
   (real newlines escaped as `\n` in the literals). Doc comment: тестовая RSA-пара, не секрет,
   только для заглушек. Proof: consts compile; `EncodingKey::from_rsa_pem` /
   `DecodingKey::from_rsa_pem` accept them in step 5's tests.

3. **Config field.** In `src/config.rs`:
   - struct (after `uploads_dir`, line 32):
     ```rust
     /// Путь к JSON сервисного аккаунта Firebase для push; `None` — push выключен.
     pub fcm_service_account: Option<PathBuf>,
     ```
   - `from_env` literal (after the `uploads_dir` entry, lines 126–128):
     ```rust
     fcm_service_account: read_optional("FCM_SERVICE_ACCOUNT")?.map(PathBuf::from),
     ```
   - Add `fcm_service_account: None,` to BOTH test literals: `src/web/testing.rs` `config()`
     (after line 60) and `src/web/mod.rs` tests `app()` (after line 105).
   Proof: `cargo build && cargo test --no-run` compiles (a missed literal fails here).

4. **FCM/OAuth stub in `src/web/testing.rs`.** Add `service_account_json()` and `fcm_stub`
   after `send_stub`/`sent` (end of file), mirroring `telegram_stub`'s bind/spawn/return
   shape. Handler sketch (adapt freely, keep log entry shapes and marker tokens EXACTLY as
   specified in Interfaces):
   ```rust
   pub async fn fcm_stub(log: Arc<Mutex<Vec<Value>>>, public_key_pem: &str) -> url::Url {
       let key = DecodingKey::from_rsa_pem(public_key_pem.as_bytes()).unwrap();
       let app = Router::new().fallback(move |request: axum::extract::Request| {
           let log = log.clone();
           let key = key.clone();
           async move {
               let path = request.uri().path().to_string();
               let headers = request.headers().clone();
               let bytes = axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap();
               if path == "/token" {
                   let form: std::collections::HashMap<String, String> =
                       url::form_urlencoded::parse(&bytes).into_owned().collect();
                   let mut validation = Validation::new(Algorithm::RS256);
                   validation.validate_aud = false; // aud проверяет тест по журналу
                   let assertion = form.get("assertion").cloned().unwrap_or_default();
                   match jsonwebtoken::decode::<Value>(&assertion, &key, &validation) {
                       Ok(data) if form.get("grant_type").map(String::as_str)
                           == Some("urn:ietf:params:oauth:grant-type:jwt-bearer") =>
                       {
                           log.lock().unwrap().push(json!({"token_claims": data.claims}));
                           axum::Json(json!({"access_token": "stub-access-token",
                               "token_type": "Bearer", "expires_in": 3600})).into_response()
                       }
                       _ => (StatusCode::BAD_REQUEST,
                           axum::Json(json!({"error": "invalid_grant"}))).into_response(),
                   }
               } else if path.starts_with("/v1/projects/") && path.ends_with("/messages:send") {
                   let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                   let authorization = headers.get(header::AUTHORIZATION)
                       .and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                   let token = body["message"]["token"].as_str().unwrap_or("");
                   let (status, response) = if authorization != "Bearer stub-access-token" {
                       (StatusCode::UNAUTHORIZED,
                        json!({"error": {"code": 401, "status": "UNAUTHENTICATED"}}))
                   } else { match token {
                       "stub-unregistered" => (StatusCode::NOT_FOUND,
                           json!({"error": {"code": 404, "message": "Requested entity was not found.", "status": "UNREGISTERED"}})),
                       "stub-invalid" => (StatusCode::BAD_REQUEST,
                           json!({"error": {"code": 400, "message": "Invalid value at 'message.token'.", "status": "INVALID_ARGUMENT"}})),
                       "stub-error" => (StatusCode::INTERNAL_SERVER_ERROR,
                           json!({"error": {"code": 500, "status": "INTERNAL"}})),
                       _ => (StatusCode::OK, json!({"name": "projects/test-project/messages/stub"})),
                   }};
                   log.lock().unwrap().push(json!({"send": body, "authorization": authorization,
                       "status": status.as_u16(), "path": path}));
                   (status, axum::Json(response)).into_response()
               } else {
                   (StatusCode::NOT_FOUND,
                    axum::Json(json!({"error": {"code": 404, "status": "NOT_FOUND"}}))).into_response()
               }
           }
       });
       let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
       let addr = listener.local_addr().unwrap();
       tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
       url::Url::parse(&format!("http://{addr}/")).unwrap()
   }
   ```
   Notes: `DecodingKey` is `Clone`; `jsonwebtoken::decode` verifies the RS256 signature and
   requires `exp` by default (our JWT has it); `url::form_urlencoded` is already a direct
   dependency. Proof: compiles under `cargo test --no-run`; exercised by step 6 tests.

5. **Create `src/push.rs`.** Full module sketch (Russian doc comments in repo style; keep
   names, signatures and the payload EXACT):
   ```rust
   //! Push-уведомления в Android-приложение через FCM HTTP v1.
   //! Ошибки только логируются: push не влияет на доставку Telegram и не останавливает бота.
   use crate::db::Db;
   use anyhow::{Context, Result, bail};
   use jsonwebtoken::{Algorithm, EncodingKey, Header};
   use std::path::Path;
   use std::sync::{Arc, OnceLock};
   use std::time::{Duration, Instant};

   const OAUTH_URL: &str = "https://oauth2.googleapis.com/token";
   const FCM_BASE: &str = "https://fcm.googleapis.com";
   const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
   const TITLE: &str = "Приложение";

   static PUSH: OnceLock<Push> = OnceLock::new();

   /// Включает push по файлу сервисного аккаунта; любая ошибка — только лог, бот работает дальше.
   pub fn init(path: Option<&Path>, db: Db) {
       let Some(path) = path else {
           log::info!("FCM_SERVICE_ACCOUNT не задан, push-уведомления выключены");
           return;
       };
       match load(path, db) {
           Ok(push) => {
               log::info!("Push-уведомления включены (проект {})", push.client.project_id);
               let _ = PUSH.set(push);
           }
           // Содержимое файла и private_key в лог не попадают: только путь и текст ошибки.
           Err(err) => log::warn!("Push-уведомления выключены: {err}"),
       }
   }

   fn load(path: &Path, db: Db) -> Result<Push> {
       let json = std::fs::read_to_string(path)
           .with_context(|| format!("не удалось прочитать {}", path.display()))?;
       let client = FcmClient::from_json(&json, OAUTH_URL, FCM_BASE)?;
       Ok(Push { client, db })
   }

   /// Рассылка push всем устройствам пользователя; fire-and-forget, без runtime — no-op.
   /// Вызывается из notify до проверки отрицательного id: web-ученикам push тоже нужен.
   pub fn fanout(user_id: i64, text: &str, route: &str) {
       let Some(push) = PUSH.get() else { return };
       let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
       let push = push.clone();
       let text = text.to_string();
       let route = route.to_string();
       handle.spawn(async move { push.send_to_user(user_id, &text, &route).await });
   }

   /// Тестовый вход: Task 2 инициализирует ручку заглушкой ровно в одном тесте.
   #[cfg(test)]
   pub(crate) fn init_for_tests(json: &str, oauth_url: &str, fcm_base: &str, db: Db) {
       let client = FcmClient::from_json(json, oauth_url, fcm_base).unwrap();
       let _ = PUSH.set(Push { client, db });
   }

   #[derive(Clone)]
   struct Push { client: FcmClient, db: Db }

   impl Push {
       async fn send_to_user(&self, user_id: i64, text: &str, route: &str) {
           // Обрезка по символам (не байтам): текст русский.
           let body: String = text.chars().take(1000).collect();
           let route = if route.is_empty() { "/" } else { route };
           let tokens = match self.db.devices_of_user(user_id).await {
               Ok(tokens) => tokens,
               Err(err) => {
                   log::warn!("Push: не удалось получить устройства пользователя {user_id}: {err}");
                   return;
               }
           };
           for token in tokens {
               match self.client.send(&token, TITLE, &body, route).await {
                   Ok(SendOutcome::Sent) => {}
                   Ok(SendOutcome::InvalidToken) => {
                       if let Err(err) = self.db.delete_device(&token, user_id).await {
                           log::warn!("Push: не удалось удалить недействительное устройство пользователя {user_id}: {err}");
                       } else {
                           log::info!("Push: удалено недействительное устройство пользователя {user_id}");
                       }
                   }
                   Err(err) => log::warn!("Push пользователю {user_id} не отправлен: {err}"),
               }
           }
       }
   }

   struct CachedToken { access_token: String, expires_at: Instant }

   enum SendOutcome { Sent, InvalidToken }

   #[derive(Clone)]
   struct FcmClient {
       http: reqwest::Client,
       project_id: String,
       client_email: String,
       key: EncodingKey,
       oauth_url: String,
       fcm_base: String,
       cache: Arc<tokio::sync::Mutex<Option<CachedToken>>,
   }

   impl FcmClient {
       fn from_json(json: &str, oauth_url: &str, fcm_base: &str) -> Result<FcmClient> {
           #[derive(serde::Deserialize)]
           struct ServiceAccount { project_id: String, client_email: String, private_key: String }
           let sa: ServiceAccount = serde_json::from_str(json)
               .context("не удалось разобрать JSON сервисного аккаунта")?;
           let key = EncodingKey::from_rsa_pem(sa.private_key.as_bytes())
               .context("не удалось разобрать private_key сервисного аккаунта")?;
           let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
           Ok(FcmClient {
               http, project_id: sa.project_id, client_email: sa.client_email, key,
               oauth_url: oauth_url.to_string(),
               fcm_base: fcm_base.trim_end_matches('/').to_string(),
               cache: Arc::new(tokio::sync::Mutex::new(None)),
           })
       }

       /// OAuth2-токен сервисного аккаунта; кэш до 60 секунд до истечения.
       async fn access_token(&self) -> Result<String> {
           let mut cache = self.cache.lock().await;
           if let Some(cached) = cache.as_ref() {
               if Instant::now() < cached.expires_at {
                   return Ok(cached.access_token.clone());
               }
           }
           let iat = chrono::Utc::now().timestamp();
           let claims = serde_json::json!({
               "iss": self.client_email, "scope": SCOPE, "aud": self.oauth_url,
               "iat": iat, "exp": iat + 3600,
           });
           let assertion = jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &self.key)?;
           let response = self.http.post(&self.oauth_url)
               .form(&[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                       ("assertion", assertion.as_str())])
               .send().await.context("не удалось получить OAuth2-токен FCM")?
               .error_for_status().context("OAuth2-токен FCM не выдан")?;
           #[derive(serde::Deserialize)]
           struct TokenResponse { access_token: String, expires_in: u64 }
           let token: TokenResponse = response.json().await.context("не удалось разобрать ответ OAuth2")?;
           let expires_at = Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(60));
           *cache = Some(CachedToken { access_token: token.access_token.clone(), expires_at });
           Ok(token.access_token)
       }

       async fn send(&self, token: &str, title: &str, body: &str, route: &str) -> Result<SendOutcome> {
           let access = self.access_token().await?;
           let url = format!("{}/v1/projects/{}/messages:send", self.fcm_base, self.project_id);
           let payload = serde_json::json!({
               "message": {
                   "token": token,
                   "data": {"title": title, "body": body, "route": route},
                   "android": {"priority": "high"},
               }
           });
           let response = self.http.post(&url).bearer_auth(access).json(&payload)
               .send().await.context("не удалось отправить push в FCM")?;
           let status = response.status();
           if status.is_success() { return Ok(SendOutcome::Sent); }
           let text = response.text().await.unwrap_or_default();
           let error_status = serde_json::from_str::<serde_json::Value>(&text).ok()
               .and_then(|v| v["error"]["status"].as_str().map(str::to_string));
           if (status == reqwest::StatusCode::NOT_FOUND && error_status.as_deref() == Some("UNREGISTERED"))
               || (status == reqwest::StatusCode::BAD_REQUEST && error_status.as_deref() == Some("INVALID_ARGUMENT"))
           {
               return Ok(SendOutcome::InvalidToken);
           }
           bail!("FCM вернул {status}: {text}")
       }
   }
   ```
   Notes: `EncodingKey` and `reqwest::Client` are `Clone`/`Sync`, so `Push: Clone + Sync` and
   the `OnceLock` works. Holding the cache mutex across the token fetch serializes concurrent
   fetches — intended (one fetch, waiters hit the cache). `aud` equals the OAuth endpoint
   actually posted to; in production that is exactly `https://oauth2.googleapis.com/token`
   per Global constraints. Proof: `cargo build` compiles the module (add `mod push;` first,
   step 6).

6. **Wire `main.rs`.** Add `mod push;` between `mod payment_reminders;` (line 24) and
   `mod releases;` (line 25). Immediately after `let db = Db::connect(&config.database_url).await?;`
   (line 43) insert:
   ```rust
   // Push не критичен для работы: любая ошибка только логируется, бот продолжает без него.
   push::init(config.fcm_service_account.as_deref(), db.clone());
   ```
   Proof: `cargo build` succeeds; `cargo run` is NOT required (needs Telegram token) — the
   init error-tolerance is covered by unit tests in step 7.

7. **Tests in `src/push.rs` (`#[cfg(test)] mod tests`).** Use `crate::web::testing`
   (`app`, `fcm_stub`, `service_account_json`, `TEST_RSA_PUBLIC_KEY`) and
   `crate::models::User`. Db per test: `let app = testing::app("push-<name>").await;`
   then `let db = &app.state.db;` (unique name per test; `TestApp` Drop cleans the file).
   Client construction helper inside tests:
   ```rust
   async fn stub_client(log: Arc<Mutex<Vec<Value>>>) -> (FcmClient, url::Url) {
       let base = testing::fcm_stub(log, testing::TEST_RSA_PUBLIC_KEY).await;
       let client = FcmClient::from_json(&testing::service_account_json(),
           &format!("{base}token"), base.as_str()).unwrap();
       (client, base)
   }
   ```
   Register devices with `db.upsert_user(&User { id: -5, username: None, name: "Веб".into() })`
   then `db.upsert_device(token, -5, chrono::Utc::now().trunc_subsecs(0))` (FK requires the
   user row; negative id proves web-only users work). Tests (all `#[tokio::test]` except the
   last two):
   - `jwt_claims_and_token_cache`: two `client.send("tok-a", …)` / `send("tok-b", …)`;
     assert exactly ONE log entry contains `token_claims`; its claims: `iss ==
     "stub@test-project.iam.gserviceaccount.com"`, `scope ==
     "https://www.googleapis.com/auth/firebase.messaging"`, `aud == format!("{base}token")`,
     `exp - iat == 3600`; both `send` entries have `authorization == "Bearer stub-access-token"`,
     `status == 200`, `path == "/v1/projects/test-project/messages:send"`.
   - `send_payload_is_data_only`: one send with `("device-token", "Приложение", "текст", "/lesson/123")`;
     assert the logged `send` body equals EXACTLY
     `json!({"message": {"token": "device-token", "data": {"title": "Приложение", "body": "текст", "route": "/lesson/123"}, "android": {"priority": "high"}}})`
     and `body["message"].get("notification").is_none()`.
   - `invalid_tokens_are_deleted`: user `-5` with devices `"good-token"`, `"stub-unregistered"`,
     `"stub-invalid"`; construct `Push { client, db: db.clone() }` and
     `.send_to_user(-5, "текст", "/").await`; assert `devices_of_user(-5) == ["good-token"]`
     and three send entries with statuses 200/404/400 (order follows `ORDER BY token`).
   - `errors_keep_devices`: device `"stub-error"` → after `send_to_user` the row remains and
     the log shows status 500; second scenario: a client whose `oauth_url` is
     `"http://127.0.0.1:9/token"` (closed port) → `send_to_user` returns without panic and
     the device row remains.
   - `truncation_and_default_route`: `send_to_user(-5, &"я".repeat(1500), "")` → logged
     `send` body `data.body` is exactly 1000 chars (`"я".repeat(1000)`) and `data.route == "/"`.
   - `fanout_without_init_is_noop`: plain `#[test]` (NO tokio runtime): call
     `super::fanout(-1, "текст", "/")` — must return without panic. Task 1 tests never set
     `PUSH`; the `Handle::try_current` guard keeps this safe even after Task 2 adds its one
     init test to the same test binary.
   - `load_and_init_tolerate_errors`: `load(Path::new("/nonexistent/fcm.json"), db.clone())`
     is `Err`; write `"not json"` to a temp file (`std::env::temp_dir().join(format!("bot-test-push-{}.json", std::process::id()))`)
     → `load` is `Err`; write `testing::service_account_json()` there → `load` is `Ok`;
     `init(None, db.clone())` and `init(Some(&bad_path), db.clone())` do not panic. Do NOT
     assert on `PUSH` state and do NOT call `init` with the valid file (it would set the
     process-wide handle with production endpoints). Remove the temp file at the end.
   Proof: `cargo test push::` green.

8. **Full gate.** `cargo test` (equivalently `make test`) — everything green, including all
   pre-existing notify/web/db tests unchanged. Proof: exit 0. Commit all hunks of this task
   (Cargo.toml, Cargo.lock, src/config.rs, src/push.rs, src/main.rs, src/web/testing.rs,
   src/web/mod.rs) in one commit, repo message style (Russian, e.g.
   `push: FCM HTTP v1 клиент, FCM_SERVICE_ACCOUNT, инициализация при старте`).

#### Tests and gates

Focused first, then the repo gate (run from `/home/ilia/ruststudy/bot`):
1. `cargo build` — non-test code compiles (catches a missed `Config` literal only in test
   mode, so also run `cargo test --no-run` here).
2. `cargo test push::` — all new module tests.
3. `cargo test notify::` — existing Telegram semantics untouched (must pass unchanged).
4. `cargo test` — full repo gate (`make test`).

No frontend/Android gates apply to this task (backend-only slice).

## Risks

- **Process-wide `OnceLock` in a threaded test binary.** All tests of the binary share one
  process. Task 1 tests therefore never set `PUSH` (they construct `Push` locally); only
  Task 2's single combined test calls `init_for_tests`, and `fanout`'s
  `Handle::try_current()` guard makes the plain-`#[test]` no-op test order-independent.
  If a future test sets `PUSH` twice, the second `set` is silently ignored — keep the
  one-init-test rule.
- **reqwest feature unification.** Adding `default-features = false` or a rustls feature
  would fork the TLS tree away from teloxide's native-tls `reqwest 0.11.27`. Keep defaults.
- **`jsonwebtoken 9` introduces `ring`** (C/asm build). Verified environment is linux x86_64
  with a working cc toolchain (repo already builds native-tls/argon2); if `ring` fails to
  build, fix the toolchain, do not switch crates.
- **Truncation must count chars, not bytes** — Russian text; `text.chars().take(1000)` is
  specified. A byte slice would panic mid-character or corrupt UTF-8.
- **Strict invalid-token matching:** only `(404, UNREGISTERED)` and `(400, INVALID_ARGUMENT)`
  delete the row, per Global constraints. A 404/400 with a different or unparseable
  `error.status` is logged and the device is kept — deliberate, avoids deleting rows on
  transient proxy errors.
- **Secrets, plain English:** the Firebase service account JSON is a secret. Never commit
  it, never print its contents, and never include file contents or `private_key` in log or
  error messages — log only the path and the error text. The RSA key embedded in
  `src/web/testing.rs` is a throwaway test key generated by the implementer, not a secret.
  Do not read or modify `.env`.
- **No OAuth retry on 401:** a cached token rejected by FCM is logged and dropped for that
  send; the 60 s expiry margin makes this rare. Rejected alternative: invalidate-and-retry
  adds state and is not required by the contract.
- Rejected alternative (from outline, do not revisit): passing a push handle through
  `notify` signatures — touches ~40 call sites in 15 files; the `OnceLock` handle exists
  precisely to avoid that.

## Open questions

Each answered with a working assumption; none blocks implementation.
- **Cache margin and JWT lifetime.** Assumption: refresh 60 s before `expires_in`; JWT
  `exp = iat + 3600` (Google's maximum). Both are internal, changeable without contract impact.
- **HTTP timeout.** Assumption: one `reqwest` client timeout of 30 s; fire-and-forget tasks
  must not hang forever. No connect/read split needed.
- **Per-device send concurrency.** Assumption: sequential loop — a user has at most a few
  devices; ordering matches `ORDER BY token` and keeps tests deterministic.
- **Test key generation.** Assumption: implementer generates the throwaway RSA pair with
  the openssl commands in Step 2 (openssl 3.6.3 verified present) and embeds both PEMs in
  `src/web/testing.rs`. Any fresh 2048-bit RSA key works; nothing depends on its value.
- **`fanout` route normalization.** Assumption: only empty → `"/"` is normalized inside
  `send_to_user`; callers (Task 2's helper) guarantee the leading `/`. No path validation
  beyond that — routes are our own Vue hash routes.
