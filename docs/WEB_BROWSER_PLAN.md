# Plan: webapp from Telegram and from a plain browser

Goal: the web app opens two ways — as a Mini App from the bot (already works)
and from a plain browser on a separate domain. The browser needs login without
Telegram initData, sessions, and file upload (materials, homework, student
works), which today exist only as Telegram `file_id`s.

Status: plan agreed with the user, implementation not started.

## Agreed decisions

1. **Domains:** `app.vasiavoron.ru` stays the Mini App URL (`WEBAPP_URL`, chat
   menu button) — nothing changes for Telegram. Browser login lives on
   `site.vasiavoron.ru`. Both domains point at the same backend
   (`127.0.0.1:8080`), same build; the frontend tells Telegram from a browser
   by `initData`, not by domain.
2. **Browser login — both methods:**
   - Telegram Login Widget (official "Log in with Telegram" button);
   - one-time link via the bot (fallback, modeled on the existing invites).
   Both yield the same Telegram identity: no passwords, no new accounts.
3. **Browser file upload is in scope now:** uploading materials, homework
   assignments and student works via the web, disk storage, viewing in the
   browser.
4. **Sessions:** ~30 days, HttpOnly Secure cookie `SameSite=Lax`. Bot login
   link TTL ~10 minutes, one-time. Upload size cap ~20 MB (Bot API limit).

## Current state (context for the implementer)

- Rust bot (teloxide 0.13, axum) + Vue 3 (`webapp/`), SQLite (sqlx 0.9,
  migrations in `migrations/` applied on `Db::connect`).
- Web server (`src/web/mod.rs`) starts only when `WEBAPP_URL` is set (must be
  `https://`), serves the build from `WEBAPP_DIR` plus the JSON API under
  `/api`. docker-compose uses host networking with `HTTP_ADDR=127.0.0.1:8080`,
  so the app listens only on host loopback and Caddy's peer is `127.0.0.1`;
  TLS is terminated by Caddy on the VPS (Cloudflare proxied A records `app`
  and `site`, Full (strict) mode, HTTP-01 works through the proxy). Caddy 2.8+
  trusts Cloudflare's published ranges, reads `CF-Connecting-IP` only from
  them, and every `reverse_proxy` block sets `header_up X-Forwarded-For {client_ip}`
  so the app receives the resolved client address instead of the Cloudflare
  edge IP; the app trusts only loopback `TRUSTED_PROXIES` and picks the
  rightmost untrusted `X-Forwarded-For` hop.
- API auth (`src/web/auth.rs`): header `Authorization: tma <initData>`,
  HMAC-SHA256 signature with key `HMAC_SHA256("WebAppData", token)`,
  `auth_date` freshness ≤ 24 h (`MAX_AGE_SECS`). Extractors `Caller` (tutor or
  active student), `Tutor`, `StudentCaller`; role via `Role::of`
  (`src/bot/role.rs`). Strangers get 403 "Вы пока не записаны к репетитору".
- The frontend already lives outside Telegram: `webapp/src/telegram.ts`
  (`tg()` returns `undefined` without initData; MainButton/BackButton/theme
  only in Telegram), `api.ts` sends the `tma` header only when initData
  exists, 401/403 call `setAuthFailureHandler` → `stores/session.ts` → fatal
  `ErrorScreen` in `App.vue`. Router uses hash history (`#/week`, `#/my`…),
  the guard in `router.ts` routes by role.
- Invites (`src/invite.rs`) are the template for the login link: one-time
  20-char token (latin letters + digits, `rand::rng()`), 7-day TTL, bot name
  from `get_me`, deep link `t.me/<bot>?start=<token>`, transaction with
  `WHERE used_by IS NULL`.
- Materials/homework: tables `materials`, `homework`, `homework_works` store
  `kind` (`MaterialKind::{Text, Document, Photo, Video, Audio, Voice}`),
  `file_id`, `text`; a CHECK forbids a file without `file_id`. Drafts live in
  `material_drafts` (user_id PK, lesson_id, kind, expires_at), kinds
  `DraftKind::{Materials, Link, Homework, Submission}`, 30 minutes
  (`DRAFT_MINUTES`), extended by every attached message. Files are never
  downloaded: the bot forwards by `file_id` (`notify::send_materials`,
  `send_material` picks send_document/photo/video/audio/voice by kind).
- Homework web endpoints already exist: `POST /api/lessons/{id}/homework/
  {start,send,clear,submit,finish,works/send}` (`src/web/routes/lessons.rs`,
  `my.rs`); `LessonDto.homework`, `LessonDto.works`. No file upload in the web
  yet — the web only starts a draft, files are sent to the bot chat.
- Repo conventions: `PROGRESS.md` (description of what is done),
  `src/RELEASES.md` (new entry on top when shipping a feature), `deploy.md`,
  tests next to the code (196 passing today), code comments and UI texts in
  Russian.

## Tasks (implementation order)

### Task 1. Sessions and cookie auth

- Migration: `sessions` table (token hash PK, `user_id`, `created_at`,
  `expires_at`). Token is 20+ random chars; only its SHA-256 is stored.
- Session issuance: cookie `session=<token>; HttpOnly; Secure; SameSite=Lax;
  Path=/; Max-Age=30d`. Same-origin API — no CORS needed.
- `authenticate()` in `src/web/auth.rs`: try `Authorization: tma …` first (as
  today), otherwise the session cookie → user from the DB. Extractors
  `Caller`/`Tutor`/`StudentCaller` and all role checks stay unchanged.
- `POST /api/auth/logout`: deletes the session, clears the cookie.
- Tests: cookie login, expired/unknown session → 401, logout, tma header
  takes precedence, same roles via cookie.

### Task 2. Telegram Login Widget

- `POST /api/auth/telegram`: accepts widget fields (`id`, `first_name`,
  `last_name`, `username`, `photo_url`, `auth_date`, `hash`). Validation:
  data-check-string from all fields except `hash`, sorted by key, joined with
  `\n`; HMAC-SHA256 with key `SHA256(bot_token)` (different from initData's
  `"WebAppData"` key); `auth_date` freshness (like `MAX_AGE_SECS`). Success →
  session (task 1). Stranger gets the same STRANGER error.
- New validation function next to `validate` in `src/web/auth.rs`; tests with
  self-signed vectors (`web/testing.rs` can sign initData — add widget
  signing).
- One-time BotFather setup: `/setdomain site.vasiavoron.ru`. The widget is
  bound to a single domain, so browser login lives on `site.*`.

### Task 3. One-time login link via the bot

- Migration: `web_logins` table (`token_hash` PK — only the SHA-256 of the
  token is stored, `user_id`, `expires_at`, `used_at` or a used mark).
  20-char token like invites, ~10-minute TTL, one-time.
- Config: `SITE_URL` (optional, must be `https://`); browser login is enabled
  only when it is set. Bot name from `get_me`, as in `invite.rs`.
- The login screen shows a "Log in via the bot" button → deep link
  `t.me/<bot>?start=weblogin`. Handling `/start weblogin` in the bot: create
  a token for the sender, reply with the link
  `https://site.vasiavoron.ru/#/login/<token>`.
- `POST /api/auth/link` (or GET): exchange the token for a session; reuse and
  expiry give clear refusals (modeled on `InviteError`).
- Tests: create/exchange/reuse/expiry, transactionality like invites.

### Task 4. Frontend: login screen and sessions

- Login screen (widget + bot-link button) when outside Telegram without a
  session. 401 in the browser → login screen instead of the fatal
  `ErrorScreen` (`stores/session.ts`, `main.ts`, `App.vue`).
- `api.ts`: cookies ride along (same-origin); `tma` header only in Telegram.
  Route `#/login/:token` to exchange the link (task 3).
- Opening `app.*` in a plain browser → redirect to `site.*` preserving the
  hash path (the widget does not work on `app.*`).
- Logout button for browser sessions.
- Inside Telegram nothing changes.
- The router guard is also extended by `TESTS_PLAN.md` (student routes
  `my-tests`, `test-take`): keep those allowed for students, and keep the
  `login` route reachable without a session.

### Task 5. Files: upload, storage, delivery

- Migration: `path` column on `materials` and `homework_works`; relax the
  CHECK to "`file_id` OR `path`" (Telegram files keep `file_id`, browser
  uploads get `path`).
- Config: `UPLOADS_DIR` (`/data/uploads` in the image; the `/data` volume is
  already persistent). Random file names, ~20 MB cap, kind from MIME. This
  config and the disk-storage helper are SHARED with test answer uploads
  (`TESTS_PLAN.md`, `test_uploads`): one module, whichever plan lands first
  builds it.
- New endpoints (all reuse the `material_drafts` flow: start → add → done):
  - `POST /api/lessons/{id}/materials/upload` + text add (tutor, `Materials`
    draft);
  - `POST /api/lessons/{id}/homework/upload` + text (tutor, `Homework`);
  - `POST /api/lessons/{id}/homework/works/upload` + text (student,
    `Submission`).
  Checks like the existing start/finish: lesson exists, not locked, draft is
  yours and alive.
- `notify::send_material`: with `path` use `InputFile::file(path)` instead of
  `file_id`; reminders and "send to chat" keep working for uploaded files.
- Browser viewing: `GET /api/files/{id}` with permission checks (tutor,
  lesson recipient via `Db::lesson_recipients`, work owner). Disk files
  streamed; Telegram files proxied via Bot API `getFile` (20 MB limit; larger
  ones get a hint "open via the bot").
- "Clear" (materials/homework/works) also deletes disk files.
- Tests: upload into a draft / without a draft / someone else's draft, size
  cap, view permissions, clear removes files, sending a local file.

### Task 6. Frontend: files from the browser

- Outside Telegram: file picker + upload instead of "send files to the bot",
  a text-material form, lists of materials/assignments/works with view and
  download (`GET /api/files/{id}`).
- Inside Telegram everything stays as today (files go to the bot chat).
- Screens: `views/LessonView.vue` (tutor), `views/MyView.vue` (student),
  `api.ts`, `types.ts`.

### Task 7. Deployment and docs

- Cloudflare: proxied A record `site` → VPS. Caddy on the VPS: second block

  ```
  site.vasiavoron.ru {
      reverse_proxy 127.0.0.1:8080 {
          header_up X-Forwarded-For {client_ip}
      }
  }
  ```

  reusing the global `trusted_proxies` (Cloudflare ranges) and `client_ip_headers
  CF-Connecting-IP` config and setting `X-Forwarded-For` to the resolved `{client_ip}`
  in both `app` and `site` blocks so the app does not select the Cloudflare edge IP
  (auto TLS, Full strict).
- `~/bot/.env` on the server: `SITE_URL=https://site.vasiavoron.ru`.
- BotFather: `/setdomain site.vasiavoron.ru` (one-time).
- Update `deploy.md` (domains, variables, widget setup), `PROGRESS.md`, new
  entry on top of `src/RELEASES.md`.

## Risks and limits

- The widget requires opening Telegram's auth page — the bot link is the
  fallback (widget blocked / won't open).
- The `getFile` proxy cannot fetch files over 20 MB — those stay "open via
  the bot".
- Cookie CSRF is covered by `SameSite=Lax` + JSON-only API.
- The widget is bound to one domain (`site.*`); opening `app.*` in a browser
  redirects to `site.*`.
- Only one bot instance may poll Telegram per token (as today).