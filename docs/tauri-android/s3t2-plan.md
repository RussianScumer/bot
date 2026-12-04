# Slice 3, Task 2: notify.rs fan-out hook

Repo root: `/home/ilia/ruststudy/bot`. Outline: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/outline.md`.
W = 2. Consumes Task 1 of this slice (committed `deca91f`, read and verified against the actual
source). Earlier plan: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/s3t1-plan.md`.

## Context

- `src/notify.rs` (268 lines) is the single notification funnel used by ~40 call sites in 15+
  files. Public functions: `send:14`, `send_all:28` (loops `send`), `send_with:37`,
  `send_photo_with:60`, `send_materials:88`. `send`, `send_with`, `send_photo_with` and
  `send_materials` each early-return `true` for negative user ids (web-only accounts) at
  lines **16**, **44**, **69**, **95** respectively, each preceded by the same Russian comment
  at lines 15/43/68/94. `send_all` has no early return of its own.
- Task 1 committed `src/push.rs` (363 lines). The implemented interface is BINDING (it differs
  from the outline sketch only in that truncation and empty-route normalization already live
  inside `Push::send_to_user`, `src/push.rs:66–69`):
  - `pub fn fanout(user_id: i64, text: &str, route: &str)` — `src/push.rs:42`. SYNCHRONOUS,
    fire-and-forget: returns immediately if the `OnceLock` handle is unset (`:43`) or no tokio
    runtime is current (`Handle::try_current()`, `:44`); otherwise clones the handle and
    `handle.spawn`s `send_to_user`. Negative ids are fully supported. Truncation to 1000 chars
    and empty-route → `"/"` happen inside `send_to_user` — callers do neither.
  - `#[cfg(test)] pub(crate) fn init_for_tests(json: &str, oauth_url: &str, fcm_base: &str, db: Db)`
    — `src/push.rs:54`, currently carrying `#[allow(dead_code)]` at **line 53** with the comment
    `// используется тестами notify (задача 2), здесь только объявлен`. This task's test uses it,
    so the allow attribute is removed. That is the ONLY permitted change to `src/push.rs`.
  - `push::init` is already wired in `main.rs`; nothing to do there.
- Verified current build state: `cargo build` (non-test) emits dead-code warnings pointing at
  `src/push.rs` (`SCOPE:12`, `TITLE:13`, `fanout:42`, `Push` fields, `send_to_user:66`,
  `CachedToken:94`, `SendOutcome:98`, `FcmClient` fields, `access_token`/`send`) because nothing
  calls `fanout` yet. The first `push::fanout` call site makes all of them disappear. The repo
  has OTHER pre-existing dead-code warnings (`src/callback.rs:19`, `src/db.rs`, `src/models.rs`,
  …) — those are out of scope and stay. Side effect: `devices_of_user` drops out of the
  `src/db.rs:424` never-used warning list as well.
- Test infrastructure (committed, `src/web/testing.rs`): `app(name):67` (fresh temp db +
  `AppState { config, db, bot }`; the bot's API URL is the closed port `http://127.0.0.1:9/`;
  `TestApp` Drop deletes the db file), `fcm_stub(log, public_key_pem):515` (one local server for
  OAuth `/token` + FCM `/v1/projects/…/messages:send`; log entries are either
  `{"token_claims": …}` or `{"send": <body>, "authorization": …, "status": <u16>, "path": …}`;
  any non-marker device token → 200), `service_account_json():500`,
  `TEST_RSA_PUBLIC_KEY:497`. `telegram_stub():322` and `send_stub(log):399` exist for Telegram
  bodies but are not needed by the new tests (negative ids never reach Telegram).
- Keyboard shape (teloxide 0.13, repo pattern `src/bot/groups.rs:131–137`):
  `InlineKeyboardMarkup.inline_keyboard: Vec<Vec<InlineKeyboardButton>>`, iterate
  `.inline_keyboard.iter().flatten()`, match `button.kind` against
  `InlineKeyboardButtonKind::CallbackData(data)`. Lesson buttons are created as `ls:<id>` by
  `Action::OpenLesson` (`src/callback.rs:243`: `write!(f, "ls:{lesson_id}")`).
- tokio has the `time` feature (`Cargo.toml:9`); `tokio::time::sleep` precedent at
  `src/releases.rs:93`. Logging/comments in this repo are Russian; follow that style.
- Existing notify tests (`src/notify.rs:146–268`): `sends_local_file_and_text`,
  `send_photo_with_uploads_file_and_caption`, `web_only_recipients_skip_silently`. They use
  user ids 42 and −1…−4 only. They must pass UNCHANGED.

## Approach

Add three one-line fire-and-forget `push::fanout` calls — in `send`, `send_with`,
`send_photo_with` — each placed immediately after the function signature and BEFORE the
negative-id early return, so web-only (negative id) Android users receive pushes while the
Telegram `bool` semantics stay byte-for-byte identical. A private helper
`push_route(Option<&InlineKeyboardMarkup>) -> String` derives `/lesson/<id>` from the first
keyboard button whose `callback_data` starts with `ls:`, else `"/"`. `send` has no keyboard and
passes `"/"` literally. `send_all` needs no hook (it loops `send`); `send_materials` is NOT
hooked (confirmed scope). No call site outside `notify.rs` changes. Tests: one pure unit test
for the route helper, plus EXACTLY ONE combined `#[tokio::test]` that calls `init_for_tests`
(no-op assertion first, then init, then negative-id delivery through all three hooked
functions), per the protocol agreed with the Task 1 designer. The only `src/push.rs` edit is
removing the now-obsolete `#[allow(dead_code)]` on `init_for_tests`.

Rejected alternative (do not revisit): hooking `send_all` separately — it would double every
push, since `send_all` delegates to `send`.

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

### Task 2: notify.rs fan-out hook

#### Goal

Observable acceptance:
- `notify::send`, `notify::send_with`, `notify::send_photo_with` each call
  `push::fanout(user_id, <text>, <route>)` synchronously, BEFORE their negative-id early
  return. `send_all` fans out via `send`; `send_materials` does not fan out at all.
- Route: `send` → `"/"`; `send_with`/`send_photo_with` → first keyboard button whose
  `callback_data` starts with `ls:` gives `/lesson/<id>`, otherwise `"/"`.
- The `bool` returns keep their Telegram-only meaning: negative id → `true` without any
  Telegram call; positive id → unchanged success/failure behavior. All three existing notify
  tests pass with ZERO edits.
- `cargo build` (non-test) prints no warning pointing at `src/push.rs` (the dead-code warnings
  listed in Context disappear once the call sites land).
- New tests: a pure `push_route` unit test, and exactly ONE test calling `push::init_for_tests`,
  structured no-op-first → init → negative-id delivery (protocol below). Full `cargo test` green.

Non-goals: no changes to the ~40 call sites, `send_all`, `send_materials`, `main.rs`,
`src/config.rs`, `src/web/testing.rs`, `Cargo.toml`; no truncation or route-normalization code
in `notify.rs` (already inside `Push::send_to_user`); no docs updates (slice 7); no real
network calls in tests; do not touch `.env` or any secret file.

#### Files

- `src/notify.rs` — the whole feature: two import additions, three hook insertions, one private
  helper `push_route`, and additions to the existing `#[cfg(test)] mod tests` (one helper
  `wait_send`, two new tests). Existing functions' Telegram logic and existing tests: unchanged.
- `src/push.rs` — **ONLY permitted change:** delete line 53,
  `#[allow(dead_code)] // используется тестами notify (задача 2), здесь только объявлен`,
  because the new notify test now uses `init_for_tests`. NO other edit to this file is allowed;
  its interface is frozen by Task 1 (commit `deca91f`).
- Reuse, do not reinvent: `push::fanout` (`src/push.rs:42`), `push::init_for_tests`
  (`src/push.rs:54`), `testing::app` (`src/web/testing.rs:67`), `testing::fcm_stub` (`:515`),
  `testing::service_account_json` (`:500`), `testing::TEST_RSA_PUBLIC_KEY` (`:497`),
  `Db::upsert_user` / `Db::upsert_device` (user-row + device pattern: `src/push.rs:217–226`),
  keyboard iteration pattern `src/bot/groups.rs:131–137`.

#### Interfaces

Consumes (committed at `deca91f`, verified against source — binding):
- `pub fn push::fanout(user_id: i64, text: &str, route: &str)` — sync, no `.await` at call
  sites, no return value. No-op when the handle is unset or no tokio runtime is current.
  Internally truncates `text` to 1000 chars, maps empty route to `"/"`, title fixed
  `"Приложение"`. Callers pass a route already starting with `/`. Negative ids supported.
- `#[cfg(test)] pub(crate) fn push::init_for_tests(json: &str, oauth_url: &str, fcm_base: &str, db: Db)`
  — sets the process-wide `OnceLock`; can succeed only ONCE per test process. Call it in
  EXACTLY ONE test (below). `oauth_url` = `format!("{base}token")`, `fcm_base` = the stub base
  URL string (`base.as_str()`), `json` = `testing::service_account_json()`.
- `testing::fcm_stub(log: Arc<Mutex<Vec<serde_json::Value>>>, public_key_pem: &str) -> url::Url`
  — send log entries: `{"send": <payload>, "authorization": "<header>", "status": <u16>,
  "path": "<uri>"}`; token-fetch entries: `{"token_claims": …}`. Non-marker device tokens get
  200. `testing::app(name)` gives `app.state.db` and `app.state.bot` (bot API URL = closed port
  `http://127.0.0.1:9/`, so any real Telegram attempt fails — perfect for negative-id proofs).

Produces for later slices: no new public interface. `push_route` is private to `notify.rs`.
Slices 6–7 consume the now-working end-to-end fan-out (every hooked notification reaches
registered devices with the Global-constraints payload).

#### Steps

All line numbers refer to the CURRENT committed `src/notify.rs` (268 lines) before any edit.
Apply steps in order; each insertion shifts later lines, so anchor on the quoted code, not on
recomputed numbers.

1. **Imports (`src/notify.rs`).**
   - Insert `use crate::push;` between line 1 (`use crate::models::{Material, MaterialKind};`)
     and line 2 (`use crate::storage;`) — alphabetical order.
   - Change line 6 from `    types::{InlineKeyboardMarkup, InputFile},` to
     `    types::{InlineKeyboardButtonKind, InlineKeyboardMarkup, InputFile},`.
   Proof: `cargo build` still compiles (unused-import warnings appear only until steps 2–4
   land; finish all steps before judging warnings).

2. **Route helper (`src/notify.rs`).** Insert after line 83 (the closing `}` of
   `send_photo_with`) and before line 85 (the `/// Присылает материалы урока…` doc comment),
   separated by blank lines:
   ```rust
   /// Маршрут push-уведомления: первая кнопка с callback_data `ls:<id>` → `/lesson/<id>`,
   /// иначе `/`. Кнопки создаёт наш же код (`Action::OpenLesson`, src/callback.rs).
   fn push_route(keyboard: Option<&InlineKeyboardMarkup>) -> String {
       keyboard
           .into_iter()
           .flat_map(|k| k.inline_keyboard.iter().flatten())
           .find_map(|button| match &button.kind {
               InlineKeyboardButtonKind::CallbackData(data) => {
                   data.strip_prefix("ls:").map(|id| format!("/lesson/{id}"))
               }
               _ => None,
           })
           .unwrap_or_else(|| "/".to_string())
   }
   ```
   Rows are scanned in order, buttons left-to-right within a row; only `CallbackData` buttons
   count (url/other kinds are skipped). No numeric validation of `<id>` — see Open questions.
   Proof: compiles; exercised by the unit test in step 6.

3. **Hook `send` (`src/notify.rs:14–24`).** The early return is line 16
   (`if user_id < 0 { return true; }`), preceded by the comment at line 15. Insert immediately
   after the signature (line 14) and BEFORE the line-15 comment:
   ```rust
       let text = text.into();
       // Push всем устройствам ученика, включая web (отрицательный id): до раннего возврата.
       push::fanout(user_id, &text, "/");
   ```
   The existing `bot.send_message(ChatId(user_id), text)` at line 17 now receives a `String`
   instead of `impl Into<String>` — teloxide accepts both; the Telegram payload is identical.
   Do not touch the early return or the match arms. Proof: `cargo build` compiles; from this
   step on, `cargo build 2>&1 | grep "src/push.rs"` prints nothing (fanout is now reachable).

4. **Hook `send_with` (`src/notify.rs:37–56`).** The early return is line 44, comment line 43.
   Insert immediately after the signature's closing `) -> bool {` (line 42) and BEFORE the
   line-43 comment:
   ```rust
       let text = text.into();
       // Push до раннего возврата; маршрут — из первой кнопки ls:.
       push::fanout(user_id, &text, &push_route(Some(&keyboard)));
   ```
   The route is derived BEFORE `.reply_markup(keyboard)` (line 47) consumes the keyboard.
   Proof: `cargo build` compiles.

5. **Hook `send_photo_with` (`src/notify.rs:60–83`).** The early return is line 69, comment
   line 68. Insert immediately after the signature's closing `) -> bool {` (line 67) and
   BEFORE the line-68 comment:
   ```rust
       // Push до раннего возврата; текст уведомления — подпись, маршрут — из кнопок.
       push::fanout(user_id, &caption, &push_route(keyboard.as_ref()));
   ```
   `caption` is already `String`; the borrow ends before `.caption(caption)` (line 72) moves
   it. `keyboard: Option<InlineKeyboardMarkup>` is still owned at this point (consumed later
   at lines 73–74). The push body is the caption; the photo itself is not pushed.
   `send_materials` (early return line 95) and `send_all` get NO hook.
   Proof: `cargo build` compiles; `cargo build 2>&1 | grep "src/push.rs"` prints nothing.

6. **Tests (`src/notify.rs`, inside the existing `#[cfg(test)] mod tests`).** Append after the
   closing `}` of `web_only_recipients_skip_silently` (line 267), before the module's closing
   `}` (line 268). Do not edit any existing test. The module already has `use super::*;`
   (brings `send`, `send_with`, `send_photo_with`, `push_route`, `InlineKeyboardMarkup`,
   `InlineKeyboardButtonKind`, `Path`) and `use crate::web::testing;`.

   a. Polling helper (fan-out is fire-and-forget; the spawned task completes after `send`
      returns, so assertions must wait — never assert on the log immediately):
   ```rust
   /// Ждёт n-ю запись отправки FCM (1-based) в журнале заглушки; fanout — fire-and-forget.
   async fn wait_send(log: &Arc<Mutex<Vec<Value>>>, n: usize) -> Value {
       for _ in 0..500 {
           let entry = log
               .lock()
               .unwrap()
               .iter()
               .filter(|v| v.get("send").is_some())
               .nth(n - 1)
               .cloned();
           if let Some(entry) = entry {
               return entry;
           }
           tokio::time::sleep(std::time::Duration::from_millis(10)).await;
       }
       panic!("запись FCM #{n} не появилась за 5 секунд");
   }
   ```

   b. Pure route-helper test (no runtime, no push handle):
   ```rust
   #[test]
   fn push_route_from_keyboard() {
       use teloxide::types::InlineKeyboardButton;
       assert_eq!(push_route(None), "/");
       assert_eq!(push_route(Some(&InlineKeyboardMarkup::new([vec![]]))), "/");
       // Не-callback и не-ls кнопки маршрута не дают.
       let other = InlineKeyboardMarkup::new([vec![
           InlineKeyboardButton::url("Сайт", "https://example.ru".parse().unwrap()),
           InlineKeyboardButton::callback("Кнопка", "x"),
       ]]);
       assert_eq!(push_route(Some(&other)), "/");
       // Первая ls:-кнопка выигрывает: порядок строк, затем слева направо.
       let lesson = InlineKeyboardMarkup::new([
           vec![
               InlineKeyboardButton::callback("Другое", "x"),
               InlineKeyboardButton::callback("Урок", "ls:7"),
           ],
           vec![InlineKeyboardButton::callback("Ещё урок", "ls:9")],
       ]);
       assert_eq!(push_route(Some(&lesson)), "/lesson/7");
   }
   ```

   c. The ONE combined init test. Protocol (agreed with Task 1 designer, binding): no-op
      assertion FIRST (handle unset), then register a device for the distinctive id `-777`
      and call `init_for_tests`, then negative-id delivery. `-777` is used by no other test,
      so concurrent tests' fan-outs (ids 42, −1…−4, −5) find no devices in this db and add
      nothing to this log. The app's bot points at a closed port, so `true` from a negative-id
      call also proves Telegram was never attempted.
   ```rust
   #[tokio::test]
   async fn push_fanout_for_web_only_recipients() {
       use crate::models::User;
       use chrono::SubsecRound;
       use serde_json::{Value, json};
       use std::sync::{Arc, Mutex};
       use teloxide::types::InlineKeyboardButton;

       let app = testing::app("notify-push").await;
       let db = &app.state.db;
       let bot = &app.state.bot;
       let log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
       let base = testing::fcm_stub(log.clone(), testing::TEST_RSA_PUBLIC_KEY).await;

       // 1. Ручка не инициализирована: fanout — no-op, журнал FCM полностью пуст.
       assert!(send(bot, -777, "до инициализации").await);
       assert!(log.lock().unwrap().is_empty());

       // 2. Web-ученик -777 (строка users обязательна: FK) и его устройство.
       db.upsert_user(&User { id: -777, username: None, name: "Веб".into() })
           .await
           .unwrap();
       db.upsert_device("device-777", -777, chrono::Utc::now().trunc_subsecs(0))
           .await
           .unwrap();
       // Единственный тест процесса, ставящий ручку: OnceLock устанавливается один раз.
       crate::push::init_for_tests(
           &testing::service_account_json(),
           &format!("{base}token"),
           base.as_str(),
           db.clone(),
       );

       // 3. send: Telegram пропущен (true), push ушёл на устройство с маршрутом "/".
       assert!(send(bot, -777, "текст push").await);
       let entry = wait_send(&log, 1).await;
       assert_eq!(entry["status"], json!(200));
       assert_eq!(entry["send"]["message"]["token"], json!("device-777"));
       assert_eq!(entry["send"]["message"]["data"]["title"], json!("Приложение"));
       assert_eq!(entry["send"]["message"]["data"]["body"], json!("текст push"));
       assert_eq!(entry["send"]["message"]["data"]["route"], json!("/"));

       // send_with: маршрут из первой ls:-кнопки, текст — тело сообщения.
       let keyboard = InlineKeyboardMarkup::new([vec![
           InlineKeyboardButton::callback("Другое", "x"),
           InlineKeyboardButton::callback("Урок", "ls:42"),
       ]]);
       assert!(send_with(bot, -777, "с кнопкой", keyboard).await);
       let entry = wait_send(&log, 2).await;
       assert_eq!(entry["send"]["message"]["data"]["body"], json!("с кнопкой"));
       assert_eq!(entry["send"]["message"]["data"]["route"], json!("/lesson/42"));

       // send_photo_with: подпись и маршрут; файла нет — до загрузки дела нет (ранний возврат).
       let keyboard = InlineKeyboardMarkup::new([vec![
           InlineKeyboardButton::callback("Урок", "ls:7"),
       ]]);
       assert!(
           send_photo_with(bot, Path::new("/nonexistent-notify-push"), -777,
               "нет-такого-файла.png", "фото push".to_string(), Some(keyboard)).await
       );
       let entry = wait_send(&log, 3).await;
       assert_eq!(entry["send"]["message"]["data"]["body"], json!("фото push"));
       assert_eq!(entry["send"]["message"]["data"]["route"], json!("/lesson/7"));

       // Ровно три отправки: ни одна функция не фанитит дважды, send_all не задваивает.
       assert_eq!(
           log.lock().unwrap().iter().filter(|v| v.get("send").is_some()).count(),
           3
       );
   }
   ```
   Notes: `wait_send` filters out `token_claims` entries, so the count is pure device sends.
   The final count assertion is safe because no other test can add entries to THIS log (their
   fan-outs target ids without devices in the `notify-push` db). Do NOT add a second test that
   calls `init_for_tests` — the second `OnceLock::set` would be silently ignored and the test
   would assert against the wrong db/stub.
   Proof: `cargo test notify::` green (step 8).

7. **Remove the allow attribute (`src/push.rs`).** Delete line 53 exactly:
   `#[allow(dead_code)] // используется тестами notify (задача 2), здесь только объявлен`.
   Keep `#[cfg(test)]` (line 52) and the function itself untouched. This is the only hunk in
   `src/push.rs`. Proof: `cargo test --no-run` compiles with no dead-code warning for
   `init_for_tests` (it is now used by the notify test).

8. **Gates and commit.** Run the gates below in order; all green, then commit BOTH files in
   one commit, repo message style (Russian), e.g.
   `notify: push-рассылка из send/send_with/send_photo_with, маршрут из кнопок ls:`.
   Proof: `git show --stat HEAD` lists exactly `src/notify.rs` and `src/push.rs`.

#### Tests and gates

Run from `/home/ilia/ruststudy/bot`, focused first, then the repo gate:
1. `cargo build` — succeeds, and `cargo build 2>&1 | grep "src/push.rs"` prints NOTHING
   (all push.rs dead-code warnings gone). Pre-existing warnings in other files
   (`src/callback.rs`, `src/db.rs`, `src/models.rs`, …) are out of scope and may remain.
2. `cargo test notify::` — the three existing tests pass unchanged plus
   `push_route_from_keyboard` and `push_fanout_for_web_only_recipients`.
3. `cargo test push::` — Task 1's tests still green. In particular
   `fanout_without_init_is_noop` (plain `#[test]`, no runtime) stays safe even when the notify
   test has already set the handle: the `Handle::try_current()` guard makes it a no-op.
4. `cargo test` — full repo gate (equivalently `make test`), exit 0.

No frontend/Android gates apply (backend-only task).

## Risks

- **One process, one `OnceLock`.** All tests of the binary share the process. Exactly one test
  may call `init_for_tests`; after it runs, EVERY notify call in every concurrently running
  test fans out against the `notify-push` db. Isolation rests on the distinctive id `-777`:
  other tests use 42/−1…−4/−5, which have no devices there, so their fan-outs are silent
  (a `devices_of_user` query returning empty). If a future test registers devices for those
  ids in the handle's db, cross-test sends appear — keep the one-init-test rule and the
  distinctive id. Task 1's `fanout_without_init_is_noop` is order-independent thanks to the
  runtime guard; do not convert it to `#[tokio::test]`.
- **Fire-and-forget timing.** `send` returns before the spawned push task finishes. Asserting
  on the stub log immediately would flake; always go through `wait_send` (5 s budget). If a
  slow machine times out, raise the loop count, not the assertions.
- **`text.into()` must not change Telegram delivery.** `send`/`send_with` now materialize the
  `String` before the Telegram call; teloxide serializes it identically. The existing tests
  (including `web_only_recipients_skip_silently`'s positive-id control asserting `false`)
  are the regression proof — they must pass with zero edits.
- **Keyboard consumption order.** In `send_with` the route must be derived before
  `.reply_markup(keyboard)` moves the keyboard; in `send_photo_with` before the
  `if let Some(keyboard) = keyboard` move. The hook placement in Steps 4–5 guarantees this;
  moving the hook below those lines breaks compilation (borrow of moved value).
- **Warning gate is push.rs-specific.** The repo tolerates other dead-code warnings in
  non-test builds; do not "fix" them in this commit.
- **Frozen `src/push.rs`.** Any change beyond deleting the allow attribute (renaming,
  re-signaturing, adding normalization) violates the Task 1 interface and the reviewer will
  flag it. Truncation and empty-route handling already live in `send_to_user` — do not
  duplicate them in `notify.rs`.
- Rejected alternative: a separate `send_all` hook — double pushes; `send_all` loops `send`.
- Rejected alternative (outline, do not revisit): passing a push handle through `notify`
  signatures — touches ~40 call sites in 15 files; the `OnceLock` exists to avoid that.

## Open questions

Each answered with a working assumption; none blocks implementation.
- **`ls:` id validation.** Assumption: `strip_prefix("ls:")` and use the remainder verbatim,
  per the literal Global constraint ("starts with `ls:`"). No numeric parse: these buttons are
  produced only by our own `Action::OpenLesson` (`src/callback.rs:243`) with an integer id, so
  malformed values cannot occur in practice.
- **`send_photo_with` push body.** Assumption: the caption is the notification text; the photo
  is not attached to the push (data-only FCM contract carries text only). Matches the wire
  contract's `body` field.
- **Test db/app name.** Assumption: `testing::app("notify-push")` — the name is unused by any
  existing test (verified against `src/push.rs` tests: push-invalid/push-errors/push-trunc/
  push-load), so temp-db files cannot collide.
- **`send_all` coverage proof.** Assumption: no dedicated assertion needed — `send_all`
  delegates to `send`, and the combined test's final count (exactly 3 sends for 3 direct
  calls) guards against accidental double-fan-out.
