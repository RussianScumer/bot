# Slice 1, Task 1: Bearer session auth, token-in-body login responses, CORS for the WebView origin

Repo root: `/home/ilia/ruststudy/bot`. Outline: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/outline.md` (Slice 1, W = 4).
First task of the slice; no earlier task plans. All line numbers below refer to the current
working tree (commit `b88a8fb`); they shift as you edit — locate code by the quoted text.

## Context

The backend is a single Rust binary (axum 0.8, teloxide 0.13, sqlx 0.9 SQLite). The JSON API
is nested at `/api` in `src/web/mod.rs:23` (`router`), routes declared in
`src/web/routes/mod.rs:27` (`api()`). Today the auth extractor `authenticate`
(`src/web/auth.rs:228`) accepts exactly two credentials: `Authorization: tma <initData>`
(checked first, lines 229–237) and the `session` cookie (`cookie_session`,
`src/web/auth.rs:193`; DB lookup `session_user` by SHA-256 hash, lines 247–252). All role
extractors (`Caller`, `Tutor`, `StudentCaller`, `ParentCaller`, `ReceiptCaller`) funnel
through `authenticate`, so one change there covers every authenticated route.

The four login routes in `src/web/routes/auth.rs` — `telegram` (:34), `link` (:65),
`password` (:106), `change_password` (:181) — each end with the identical tuple
`(StatusCode::NO_CONTENT, [(header::SET_COOKIE, auth::session_cookie(&token))])`
(at lines 52–55, 86–89, 152–155, 228–231). The raw 32-char session token is never exposed
to JS. `logout` (:21) deletes the cookie's session and always answers 204 + clearing
`Set-Cookie`. Session helpers to reuse, unchanged: `auth::session_hash`
(`src/web/auth.rs:168`), `auth::issue_session` (:184), `Db::create_session`/`session_user`/
`delete_session` (`src/db.rs:367/387/399`). There is no CORS layer anywhere;
`tower-http 0.6.11` is a dependency with feature `fs` only (`Cargo.toml:20`).

The Tauri Android WebView (later slices) serves the frontend from `https://tauri.localhost`,
which is cross-origin to `https://site.vasiavoron.ru`: the `HttpOnly; Secure; SameSite=Lax`
cookie is neither readable by JS nor sent cross-origin. This task adds the backend half of
the fix: accept the same session token via `Authorization: Bearer`, return it in login JSON
bodies, and allow the WebView origin through CORS on `/api`.

Verified facts that shape the work:

- The browser webapp tolerates the 204→200 change with no frontend edit:
  `webapp/src/api.ts:68–70` — `request` returns `undefined` only for 204, otherwise parses
  JSON; the four auth calls are `request<void>` (`api.ts:91–97`) and callers ignore the
  result. The parsed `{"token"}` body is simply discarded in browser/Telegram mode.
- `tower-http 0.6.11` (source checked in `~/.cargo/registry/src/*/tower-http-0.6.11`):
  the `cors` feature is `cors = []` (no new dependencies, `Cargo.lock` should not change);
  `From<[HeaderValue; N]> for AllowOrigin`, `From<[Method; N]> for AllowMethods`,
  `From<[HeaderName; N]> for AllowHeaders` all exist, so array literals work;
  `CorsLayer` intercepts **every** `OPTIONS` request under the layer as a preflight and
  answers `200` with an empty body itself (never reaches the router); a listed
  `allow_origin` echoes the matching origin exactly and emits no header for other origins;
  `allow_headers`/`allow_methods` lists are emitted as one joined header value.
- Tests asserting 204 for successful logins live in exactly two files:
  `src/web/routes/auth.rs` (its `tests` module) and `src/web/routes/parent.rs:240`
  (`parent_login_password_and_tma`). No other file calls the login routes.
- Test infrastructure to reuse: `src/web/testing.rs` — `testing::app(name)` (fresh temp DB,
  unique `name` per test), `testing::call` (tma header), `testing::call_cookie`,
  `testing::call_raw`, `testing::student`, `testing::init_data`, `testing::sign`,
  `TUTOR_ID`, `TOKEN`. `src/web/mod.rs` has its own local `app(name)` test helper returning
  `(Router, db_path, dir)` with temp static files (`index.html`, `assets/app.js`); tests
  there clean up both paths at the end.

## Approach

One shared token-selection chain instead of a parallel auth path: add a `bearer_session`
header helper next to `cookie_session`, and in `authenticate` select
`bearer_session(...).or_else(|| cookie_session(...))` after the existing `tma` check, so the
existing hash-lookup/expiry/role code below is reused verbatim for both credentials.
`logout` uses the same chain. The four login routes keep their exact `Set-Cookie` tuple and
gain `StatusCode::OK` plus an `axum::Json({"token": ...})` third element. CORS is one
`CorsLayer` applied to `routes::api()` before the `/api` nest, so static files stay
unaffected. This is the smallest fit: no new modules, no new dependencies beyond a feature
flag, no change to any existing credential's behavior, and every existing test keeps its
meaning (only the 204 assertions on login success move to 200 + body).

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

### Task 1: Bearer session auth, token-in-body login responses, CORS for the WebView origin

#### Goal

Observable acceptance:

1. Any authenticated API route accepts `Authorization: Bearer <raw session token>` (the same
   token the `session` cookie carries) and resolves the same user/role as the cookie would.
   Precedence: `tma` first (unchanged), then non-empty `Bearer`, then cookie. A non-empty
   invalid or expired Bearer token yields `401` with body `{"error": "Нужен вход в приложение"}`
   (`auth::NO_SESSION`) and does NOT fall back to a valid cookie.
2. `POST /api/auth/logout` with a Bearer header deletes that session (204 + clearing
   `Set-Cookie`, unchanged shape); with both Bearer and cookie, the Bearer session is the one
   deleted.
3. The four login routes (`/api/auth/telegram`, `/api/auth/link`, `/api/auth/password`,
   `/api/auth/password/change`) answer `200` with the byte-identical `Set-Cookie` header they
   send today plus JSON body exactly `{"token": "<raw session token>"}` (same token as in the
   cookie).
4. `/api` responses carry CORS headers for origins `https://tauri.localhost` and
   `http://tauri.localhost` only; preflight `OPTIONS` under `/api` answers 200 with
   allow-methods `GET, POST, PUT, DELETE, OPTIONS`, allow-headers `Authorization, Content-Type`,
   `Access-Control-Max-Age: 86400`, and never `Access-Control-Allow-Credentials`. Static files
   outside `/api` get no CORS headers.
5. All existing tests pass with only the login-success 204 assertions updated (list below);
   `tma` behavior, cookie behavior, logout status/headers, and all error paths are unchanged.

Non-goals: no frontend/webapp changes (slice 6), no new endpoints, no config fields, no
migrations, no changes to `session_cookie`/`clear_session_cookie` strings, no case-insensitive
auth-scheme parsing, no `allow_credentials`/`expose_headers`, no docs updates (slice 7).

#### Files

- `Cargo.toml` — line 20: add `"cors"` to `tower-http` features.
- `src/web/auth.rs` — new `pub(crate) fn bearer_session` after `cookie_session` (ends line 205);
  one-line change in `authenticate` (line 238); new tests in the existing `tests` module.
- `src/web/routes/auth.rs` — `logout` (lines 21–31) credential selection; the four response
  tuples (lines 52–55, 86–89, 152–155, 228–231); route doc comments; updated 204 assertions
  and new logout-Bearer tests in the `tests` module.
- `src/web/mod.rs` — `router` (lines 23–31): `CorsLayer` on the `/api` nest; new imports; new
  CORS tests in the existing `tests` module.
- `src/web/routes/parent.rs` — test-only: one status assertion at line 240
  (`parent_login_password_and_tma`). This fifth file is required by the "update existing 204
  tests in the same task" constraint; no production code there changes.
- `Cargo.lock` — expected UNCHANGED (`tower-http` `cors = []` adds no dependencies). If cargo
  rewrites it anyway, commit the result; never edit it by hand.

Reuse (do not reinvent): `auth::session_hash` / `auth::issue_session` / `auth::session_cookie` /
`auth::clear_session_cookie` / `auth::NO_SESSION` / `auth::NO_AUTH` (`src/web/auth.rs`),
`Db::session_user` / `Db::delete_session` / `Db::create_session` (`src/db.rs:387/399/367`),
`testing::app` / `call_cookie` / `student` / `init_data` / `sign` / `TUTOR_ID`
(`src/web/testing.rs`), the `session_token(&headers)` test helper
(`src/web/routes/auth.rs:436`), the `tutor_session(&app)` test helper
(`src/web/routes/auth.rs:296`), and the local `app(name)` helper in `src/web/mod.rs` tests
(line 66).

#### Interfaces

Consumes from earlier tasks: nothing (first task). Consumes from existing code: the session
helpers and test infrastructure listed above.

Produces for later slices (exact contract, matches Global constraints):

- Credential: `Authorization: Bearer <raw 32-char session token>`, accepted by every extractor
  built on `authenticate` and by `logout`. Precedence `tma` > Bearer > cookie. Invalid/expired
  Bearer → `401 {"error": NO_SESSION}`. Scheme match is the exact case-sensitive prefix
  `"Bearer "` (same style as the existing `"tma "`); an empty token after the prefix is
  ignored (falls through to the cookie path, exactly like an empty `session=` cookie).
- Login bodies: the four login routes → `200`, unchanged `Set-Cookie`, body
  `{"token": "<raw session token>"}`. Slice 6 stores this token in `localStorage`.
- CORS on `/api` only: origins `https://tauri.localhost`, `http://tauri.localhost`; headers
  `Authorization`, `Content-Type`; methods `GET, POST, PUT, DELETE, OPTIONS`; max-age 86400;
  no credentials. Slice 6's absolute-base fetches and slice 7's device checks rely on this.
- New helper `auth::bearer_session(headers: &axum::http::HeaderMap) -> Option<String>`
  (`pub(crate)`), used by `authenticate` and `logout`.

#### Steps

Each step names its file and its proof. Do them in order; run the focused tests after each
code step before moving on.

**Step 1 — `Cargo.toml`: enable the CORS feature.**
Change line 20 from
`tower-http = { version = "0.6.11", features = ["fs"] }` to
`tower-http = { version = "0.6.11", features = ["fs", "cors"] }`.
Proof: `cargo check` succeeds; `git diff Cargo.lock` is empty (the `cors` feature pulls no new
crates). If `Cargo.lock` did change, keep the change for the commit.

**Step 2 — `src/web/auth.rs`: Bearer credential in the extractor.**
Add this helper immediately after `cookie_session` (after line 205), mirroring its style
(first matching value, empty ignored):

```rust
/// Токен сессии из заголовка `Authorization: Bearer …`; пустой токен игнорируется,
/// как пустая cookie `session=`.
pub(crate) fn bearer_session(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}
```

In `authenticate`, replace line 238
```rust
    let Some(token) = cookie_session(&parts.headers) else {
```
with
```rust
    // Непустой Bearer важнее cookie, но уступает tma; к cookie не откатывается.
    let Some(token) = bearer_session(&parts.headers).or_else(|| cookie_session(&parts.headers))
    else {
```
Nothing else in `authenticate` changes: the `tma` block above (lines 229–237), the
`NO_SESSION`/`NO_AUTH` text choice inside the `else` block, and the hash lookup / expiry /
`user_by_id` code below all stay verbatim. Because a non-empty Bearer token is `Some`, an
invalid or expired one reaches the existing `.ok_or(ApiError::Unauthorized(NO_SESSION))`
(lines 252/257) — that is the required 401, with no cookie fallback.
Proof: `cargo test web::auth::tests` — all existing tests (including `cookie_login_roles`,
`cookie_rejections`, `tma_precedence`) pass unchanged.

**Step 3 — `src/web/routes/auth.rs`: logout via Bearer; login bodies.**
In `logout` (lines 21–31), replace the credential line 22
```rust
    if let Some(token) = auth::cookie_session(&headers) {
```
with
```rust
    let token = auth::bearer_session(&headers).or_else(|| auth::cookie_session(&headers));
    if let Some(token) = token {
```
The `delete_session` call, the error log, and the `(StatusCode::NO_CONTENT, [(header::SET_COOKIE,
auth::clear_session_cookie())])` response stay exactly as they are. Update the doc comment
(line 20) to mention Bearer, e.g. `/// Без проверки входа: выход доступен всегда, cookie
стирается в любом случае; сессия удаляется по Bearer или cookie.`

In each of the four handlers `telegram`, `link`, `password`, `change_password`, replace the
final tuple (currently identical in all four, at lines 52–55, 86–89, 152–155, 228–231)
```rust
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::session_cookie(&token))],
    ))
```
with
```rust
    Ok((
        StatusCode::OK,
        [(header::SET_COOKIE, auth::session_cookie(&token))],
        axum::Json(serde_json::json!({ "token": token })),
    ))
```
No new imports needed: `axum::Json` and `serde_json::json!` are already used fully-qualified
in this file (`telegram_link` line 258, `info` line 278). The tuple
`(StatusCode, [(HeaderName, String); 1], Json<Value>)` is a valid axum 0.8 `IntoResponse`.
`session_cookie(&token)` borrows before `json!` moves `token` — element order matters, keep it.
Also update the four route doc comments (lines 33, 64, 105, and the `change_password` doc
block at 176–180) to say the token is returned in the JSON body as well as the cookie
(one short clause each, Russian, matching the file's style).
Proof: `cargo check` succeeds. Existing login tests now FAIL on the 204 assertions — that is
expected and fixed in Step 5; do not "fix" the handlers back to 204.

**Step 4 — `src/web/mod.rs`: CorsLayer on the `/api` nest.**
Extend the imports (top of file): `use axum::Router;` becomes
`use axum::{Router, http::{HeaderValue, Method, header}};` and add
`use tower_http::cors::CorsLayer;` next to the existing `tower_http::services` import.
Rewrite `router` (lines 23–31) to:

```rust
pub fn router(state: AppState) -> Router {
    let dir = &state.config.webapp_dir;
    // Пути приложения (#/week и т. п.) и любые неизвестные файлы отдают index.html.
    let app = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
    // CORS только для /api: WebView приложения (tauri.localhost) ходит с Bearer-токеном,
    // cookie cross-origin не используются (allow_credentials не включаем).
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("https://tauri.localhost"),
            HeaderValue::from_static("http://tauri.localhost"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .max_age(std::time::Duration::from_secs(86400));
    Router::new()
        .nest("/api", routes::api().layer(cors))
        .fallback_service(app)
        .with_state(state)
}
```

The layer goes on `routes::api()` BEFORE `.nest`, never on the outer router — static files
must not get CORS headers. Do not call `allow_credentials` or `expose_headers`. The array
`From` impls used here exist in tower-http 0.6.11 (verified in the registry source).
Proof: `cargo test web::tests` — the two existing tests (`unknown_api_path_is_json_404`,
`spa_serves_files_and_falls_back_to_index`) pass unchanged (they send no `Origin`, so the
layer adds nothing observable to them).

**Step 5 — update every existing test that asserts 204 on login success.**
Two files. The `Set-Cookie` assertions and the `session_token(&headers)` helper stay as they
are — the cookie contract is unchanged.

Canonical replacements:
- `assert_eq!(status, StatusCode::NO_CONTENT);` after a SUCCESSFUL call to one of the four
  login routes → `assert_eq!(status, StatusCode::OK);`.
- Where such a success assertion is followed by `assert!(bytes.is_empty());`, replace the
  emptiness assertion with a body assertion against the raw cookie token:
  ```rust
  assert_eq!(
      serde_json::from_slice::<Value>(&bytes).unwrap(),
      json!({ "token": session_token(&headers) })
  );
  ```
  If the test already binds `let token = session_token(&headers);` nearby, use
  `json!({ "token": token })` instead (place the assertion after that binding). If the test
  currently discards the body (`let (status, headers, _) = ...`), bind `bytes` in the
  destructure. `Value` and `json!` are already imported in both test modules.

`src/web/routes/auth.rs` — exact sites (original line numbers; locate by test name):

| Test | Line(s) | Call whose assertion changes |
|---|---|---|
| `widget_login_tutor` | 464–465 | first widget login (also add body assertion; `token` bound at 466) |
| `widget_login_tutor` | 534–535 | second, minimal-fields widget login (body assertion; keep the `set-cookie` presence check at 536) |
| `widget_login_student` | 562–563 | widget login (body assertion; `token` bound at 564) |
| `password_success_clears_failures` | 894 | successful password login (status only) |
| `password_ip_limit_and_header` | 934 | successful password login from other IP (status only; keep set-cookie check at 935) |
| `password_change_success` | 984 | password login (status only) |
| `password_change_success` | 991–992 | successful change (body assertion vs `new_token` bound at 993) |
| `password_change_success` | 1033 | login with the new password (status only) |
| `password_change_rejections` | 1078 | password login (status only) |
| `password_change_rejections` | 1144 | final successful change (status only) |
| `password_change_throttle` | 1158 | password login (status only) |
| `telegram_link_route` | 1197 | password login (status only) |
| `telegram_link_rejections` | 1288 | password login (status only) |
| `password_login_student` | 1321–1322 | first password login (body assertion; `token` bound at 1323) |
| `password_login_student` | 1374–1375 | second login with `8`-prefix phone (body assertion; keep `assert_ne!` at 1376) |
| `password_login_parent` | 1489–1490 | password login (body assertion; `token` bound at 1491) |
| `deletion_revokes_browser_session` | 1573 | password login (status only) |
| `password_reset_revokes_browser_session` | 1623 | password login (status only) |
| `password_reset_revokes_browser_session` | 1661 | login with reset password (status only) |
| `password_login_without_site_url` | 1686–1687 | password login (body assertion) |
| `link_login_student` | 1710–1711 | link login (body assertion; `token` bound at 1712) |
| `link_login_tutor` | 1770–1771 | link login (body assertion) |
| `link_and_info_disabled` | 1893 | successful link login on the enabled router (status only) |

Do NOT change these `NO_CONTENT`/`is_empty` assertions — they are not login responses:
- lines 341–342, 375–376 (`logout_deletes_session_and_clears_cookie`) and 405
  (`logout_keeps_other_sessions`): logout stays 204 with empty body;
- line 1592 (`deletion_revokes_browser_session`): that is `DELETE /api/students/{sid}`,
  which stays 204;
- the `logout` handler itself (line 28).

`src/web/routes/parent.rs` — line 240 in `parent_login_password_and_tma`:
`assert_eq!(status, StatusCode::NO_CONTENT);` → `assert_eq!(status, StatusCode::OK);`.
The body is discarded there (`_`) and the cookie extraction below is unchanged; no other
edit in this file.

Proof: `cargo test web::routes::auth` and
`cargo test web::routes::parent::tests::parent_login_password_and_tma` pass. Then
`grep -n "NO_CONTENT" src/web/routes/auth.rs` shows only the logout handler and the three
logout-test assertions plus the DELETE-students assertion listed above.

**Step 6 — new Bearer extractor tests in `src/web/auth.rs` (`tests` module).**
Add one local helper (the module already imports `Request`, `Body`, `Method`, `StatusCode`,
`Router`, `Value`, `json!`, `ServiceExt`, `testing`):

```rust
/// GET с произвольным Authorization и/или cookie; тело — JSON или Null.
async fn call_auth(
    router: &Router,
    uri: &str,
    auth: Option<&str>,
    cookie: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().uri(uri);
    if let Some(auth) = auth {
        request = request.header("authorization", auth);
    }
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}
```

Add three `#[tokio::test]`s (unique `testing::app` names; follow `cookie_login_roles` /
`cookie_rejections` / `tma_precedence` for setup style — `upsert_user` for `TUTOR_ID` is
required before `issue_session` because of the sessions foreign key; use
`crate::service::now_utc(&state.config)` for `now`):

1. `bearer_login_roles` (app name `"auth-bearer-roles"`): tutor (`TUTOR_ID`, name
   "Анна Петрова") and student 42 ("Маша") sessions via `issue_session`. With
   `auth = Some(&format!("Bearer {token}"))`, no cookie:
   - `GET /api/me` tutor token → 200, `body["role"] == "tutor"`, `body["name"] == "Анна Петрова"`;
   - `GET /api/me` student token → 200, role `"student"`, name `"Маша"`;
   - `GET /api/students` student token → 403 `{"error": TUTOR_ONLY}`; tutor token → 200;
   - `GET /api/my` tutor token → 403 `{"error": STUDENT_ONLY}`; student token → 200;
   - stranger 777 (`upsert_user` + `issue_session`) → `GET /api/me` 403 `{"error": STRANGER}`;
   - deactivated student 43 (`testing::student`, `issue_session`, then
     `db.deactivate_student(43)`) → `GET /api/me` 401 `{"error": NO_SESSION}`.
2. `bearer_rejections` (app name `"auth-bearer-bad"`; `upsert_user` `TUTOR_ID`):
   - `Bearer unknown-token` → 401 `{"error": NO_SESSION}`;
   - expired session: `db.create_session(TUTOR_ID, &session_hash(&token), now, now)` →
     `Bearer <token>` → 401 `{"error": NO_SESSION}` (same strict boundary as the cookie test);
   - `Basic abc`, no cookie → 401 `{"error": NO_AUTH}` (unknown scheme falls through);
   - `Bearer ` (empty token), no cookie → 401 `{"error": NO_AUTH}` (empty ignored, like an
     empty `session=` cookie);
   - valid tutor cookie + `Basic abc` → 200 (cookie still works when the scheme is neither
     `tma` nor `Bearer`).
3. `bearer_precedence` (app name `"auth-bearer-precedence"`; tutor user + student 42, both
   sessions issued):
   - `Bearer <student_token>` + cookie `session=<tutor_token>` → 200, role `"student"`
     (Bearer beats cookie);
   - `Bearer unknown-token` + valid tutor cookie → 401 `{"error": NO_SESSION}` (no fallback);
   - `tma {testing::init_data(TUTOR_ID)}` + `Bearer <student_token>` + student cookie → 200,
     role `"tutor"` (tma beats Bearer);
   - bad tma (build exactly as `tma_precedence` lines 878–880: `testing::sign` of
     `user`/`auth_date` with key `"0:other"`) + valid `Bearer <student_token>` → 401
     `{"error": BAD_AUTH}` (tma failure does not fall back to Bearer).

The existing `tma_precedence` test must pass untouched — it pins tma-over-cookie.
Proof: `cargo test web::auth::tests` green.

**Step 7 — new logout-Bearer tests in `src/web/routes/auth.rs` (`tests` module).**
Add a local helper next to `post_password` (module already imports `Body`, `Method`,
`ServiceExt`; use `axum::http::Request` fully qualified):

```rust
/// Запрос с `Authorization: Bearer …` вместо cookie.
async fn call_bearer(
    router: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
    let mut request = axum::http::Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes)
}
```

Add two `#[tokio::test]`s (reuse `tutor_session(&app)`):

1. `logout_bearer_deletes_session` (app name `"auth-logout-bearer"`):
   - `GET /api/me` with Bearer token → 200;
   - `POST /api/auth/logout` with Bearer token, no cookie → 204, empty body,
     `headers["set-cookie"] == auth::clear_session_cookie()`;
   - `GET /api/me` with the same Bearer → 401 `{"error": NO_SESSION}`;
   - `POST /api/auth/logout` with `Bearer unknown` → still 204 + clearing cookie (idempotent,
     mirrors the existing unknown-cookie case).
2. `logout_bearer_precedence` (app name `"auth-logout-bearer-prec"`): two tutor sessions
   `a` (`tutor_session`) and `b` (`auth::issue_session` again). Build one logout request with
   BOTH headers inline (`Request::builder().method(Method::POST).uri("/api/auth/logout")
   .header("authorization", format!("Bearer {a}")).header("cookie", format!("session={b}"))`,
   oneshot like `post_password_from` does) → 204. Then `GET /api/me` with Bearer `a` → 401
   `NO_SESSION`, and `GET /api/me` with cookie `session={b}` (via `testing::call_cookie`) →
   200: only the Bearer-named session died.

Proof: `cargo test web::routes::auth` green.

**Step 8 — new CORS tests in `src/web/mod.rs` (`tests` module).**
Use the local `app(name)` helper (returns `(Router, PathBuf, PathBuf)`); end each test with
the same cleanup as the existing tests: `let _ = std::fs::remove_file(db_path); let _ =
std::fs::remove_dir_all(dir);`. Build requests with `Request::builder()` (imported there)
adding headers, oneshot via `app.clone().oneshot(request)` — copy the shape of the local
`get` helper but keep the headers. Add two `#[tokio::test]`s:

1. `cors_preflight` (app name `"cors-preflight"`): for each origin in
   `["https://tauri.localhost", "http://tauri.localhost"]`, send
   `OPTIONS /api/me` with headers `Origin: <origin>`, `Access-Control-Request-Method: GET`,
   `Access-Control-Request-Headers: authorization`. Assert:
   - status 200 and empty body (the layer answers preflight itself, before auth/routing);
   - `access-control-allow-origin` equals the origin exactly;
   - `access-control-allow-methods` value contains each of `GET`, `POST`, `PUT`, `DELETE`,
     `OPTIONS` (use `.contains(...)` — the list is one joined header value);
   - `access-control-allow-headers` lowercased contains `authorization` and `content-type`;
   - `access-control-max-age` equals `"86400"`;
   - `headers.get("access-control-allow-credentials")` is `None`.
2. `cors_actual_and_other_origins` (app name `"cors-origins"`):
   - `GET /api/auth/info` with `Origin: https://tauri.localhost` → 200 and
     `access-control-allow-origin: https://tauri.localhost` (the route works without auth;
     the unreachable Bot API at 127.0.0.1:9 only makes `bot_username` null, as in the
     existing `info_get_me_failure` test in `routes/auth.rs`);
   - `GET /api/auth/info` with `Origin: https://evil.example` → 200 but
     `headers.get("access-control-allow-origin")` is `None`;
   - `GET /assets/app.js` with `Origin: https://tauri.localhost` → 200, body
     `"console.log(1)"`, and NO `access-control-allow-origin` header (CORS is `/api`-only).

Proof: `cargo test web::tests` green (new tests plus the two existing ones).

**Step 9 — full gate and commit.**
Run the commands in "Tests and gates" below in order. Commit all changed files
(`Cargo.toml`, `src/web/auth.rs`, `src/web/routes/auth.rs`, `src/web/mod.rs`,
`src/web/routes/parent.rs`, and `Cargo.lock` only if cargo changed it) as one commit,
message style matching `git log` (e.g. `web: Bearer-сессии, токен в теле входа, CORS для tauri.localhost`).

#### Tests and gates

Focused first (from repo root `/home/ilia/ruststudy/bot`):

```
cargo test web::auth                                   # extractor + login-route tests (Steps 2,3,5,6,7)
cargo test web::routes::parent::tests::parent_login_password_and_tma   # Step 5 cross-file update
cargo test web::tests                                  # CORS + statics + JSON 404 (Steps 4,8)
```

Then the repo gate (identical to `make test`):

```
cargo test
```

All must pass with zero failures. No frontend gate applies to this task (no `webapp/`
changes); `pnpm build` and the Android build belong to later slices.

## Risks

- **Case-sensitive scheme.** `"Bearer "` is matched exactly, like the existing `"tma "`;
  `bearer <token>` (lowercase) is not recognized and falls through to the cookie path.
  Rejected alternative: case-insensitive scheme parsing per RFC 7235 — more code for a client
  we control (slice 6 sends exactly `Bearer`). Watch: if a future client sends lowercase,
  this is the place to relax.
- **Empty Bearer falls through.** `Authorization: Bearer ` (empty token) is ignored like an
  empty `session=` cookie: with a valid cookie the cookie is used; with no cookie the answer
  is `NO_AUTH`, not `NO_SESSION`. This is pinned in `bearer_rejections`; do not "fix" it to
  commit to the Bearer path — the helper mirrors `cookie_session` deliberately.
- **tower-http intercepts every OPTIONS under `/api`** as preflight, even without
  `Access-Control-Request-Method`, and answers 200 even for unknown `/api` paths (instead of
  the JSON 404). No existing route uses OPTIONS, so nothing regresses; browsers only preflight
  real calls. Do not add an OPTIONS route to "fix" this.
- **204→200 is safe for the current webapp** because `request<void>` parses and discards the
  JSON body (`webapp/src/api.ts:68–70,91–97`) — verified by reading the code, no frontend
  change needed or allowed in this task. The `Set-Cookie` on cross-origin login responses is
  simply ignored by the WebView (no credentials mode); browsers keep working.
- **Line-number drift.** Step 5's table uses pre-edit line numbers; after Steps 2–4 the
  numbers shift. Locate every site by test name and the quoted assertion, and use the
  `grep -n "NO_CONTENT"` check to prove only the intended assertions remain.
- **Test DB names must be unique** per test (`testing::app` convention, temp file per name);
  the new names are listed in Steps 6–8 — do not reuse an existing name.
- **Security, plain English:** the raw session token now appears in login response bodies.
  That is the intended contract for the native client; the token is the same revocable
  30-day credential the cookie already carries, and the database still stores only its
  SHA-256 hash. CORS deliberately does not allow credentials, so no cookie is ever exposed
  cross-origin, and only the two `tauri.localhost` origins are allowed — do not widen the
  origin list or add `allow_credentials` in any later task without revisiting the outline.

## Open questions

Each is answered with a working assumption; none blocks the task.

- **Logout with both Bearer and cookie: delete one session or both?** Assumption: one — the
  Bearer-named session wins the selection chain, matching the constraint wording "deletes
  that session"; the cookie session survives. Pinned by `logout_bearer_precedence`.
- **Should `Access-Control-Expose-Headers` include `Set-Cookie`?** Assumption: no — the token
  travels in the body, and cross-origin cookie use is explicitly out of the contract.
- **Does enabling `cors` change `Cargo.lock`?** Assumption: no (`cors = []` in tower-http
  0.6.11 adds no dependencies). If cargo still rewrites the lock file, commit it unchanged
  otherwise; never hand-edit.
