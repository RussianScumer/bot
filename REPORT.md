# Tutor bot: project report

State as of 2026-11-30 (branch `dev`, everything committed). Detailed per-module notes
(in Russian) live in `PROGRESS.md`.

## Purpose

A Telegram bot plus a web app that replace a tutor's Excel schedule. The tutor keeps the list
of students, books one-off and weekly lessons (for a student or a group), reschedules, swaps
and cancels them, attaches materials, homework and tests, and tracks payments. Students get
reminders before each lesson together with the materials, submit homework and take tests in
the app. Parents will get read-only access to their children's progress (in development).

Automatic import from Excel is **not** a requirement: the tutor moves the schedule over by hand.

## Stack

| Area | Choice |
|---|---|
| Language | Rust, edition 2024 |
| Telegram | `teloxide` 0.13 (dispatcher, inline keyboards) |
| Web API | `axum` 0.8 (JSON API + static SPA + multipart uploads) |
| Webapp | Vue 3 + TypeScript, pinia, vue-router (hash), Bootstrap 5, SurveyJS (MIT parts), Vite |
| Runtime | `tokio` |
| Storage | SQLite via `sqlx` 0.9, migrations applied on start; uploaded files on disk (`UPLOADS_DIR`) |
| Time | `chrono` + `chrono-tz`; stored in UTC, shown in the tutor's timezone |
| Passwords | `argon2` 0.6 (web-only students) |
| Errors | `anyhow` |
| Tokens | `rand` 0.10 (invite links, login links, passwords, file names) |

Size: about 29,300 lines of Rust in 53 files, 315 tests (`cargo test`, all passing),
plus the Vue webapp in `webapp/` (`pnpm build` = vue-tsc + vite).

## Configuration (`.env`)

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `TELOXIDE_TOKEN` | yes | — | bot token |
| `ADMIN_ID` | yes | — | the tutor's Telegram id |
| `TIMEZONE` | no | `Europe/Moscow` | tutor's timezone |
| `WORK_START` / `WORK_END` | no | `09:00` / `21:00` | working day |
| `STEP_MINUTES` | no | `60` | slot step |
| `LESSON_MINUTES` | no | `60` | default lesson length; used when the student or group has no duration of its own; a per-lesson duration edit overrides it |
| `REMINDER_MINUTES` | no | `1440,30,5` | lesson reminder offsets |
| `PAYMENT_REMINDER_DAYS` | no | `3,1` | payment reminder offsets in days |
| `DIGEST_TIME` | no | — | daily digest time `HH:MM`; unset disables it |
| `DATABASE_URL` | no | `sqlite://bot.db` | database |
| `WEBAPP_URL` | no | — | Mini App address (`https://app.vasiavoron.ru`); enables the web server |
| `SITE_URL` | no | — | browser address (`https://site.vasiavoron.ru`); enables bot-link login |
| `HTTP_ADDR` | no | `0.0.0.0:8080` | web server bind address |
| `WEBAPP_DIR` | no | `/app/webapp` | built webapp files |
| `UPLOADS_DIR` | no | `uploads` (`/data/uploads` in image) | uploaded files |
| `TELOXIDE_API_URL` | no | — | custom Bot API (dev stub `webapp/scripts/dev-bot-api.mjs`) |

## Features

### Students
- `/addstudent`, `/students`, `/delstudent` (soft delete), `/users`.
- `/invite <name>[, note]`: one-time `t.me/<bot>?start=<token>` link, 7 days, transactional accept.
- `/invitephone <name>, <phone>[, note]`: a student **without Telegram**; login = phone,
  argon2-hashed password shown once; browser login by password, tutor can reset it.
  Such students get synthetic negative ids; Telegram notifications skip them silently.

### Booking and schedule
- `/add` button flow: student or group → day → time → repeat (once, 4, 8, 12 weeks) → confirm;
  conflicts shown per date, "book only free dates", re-check inside `BEGIN IMMEDIATE`.
- `/week` (tutor) and `/my` (student) with lesson cards; "I can't come" notifies the tutor.
- Groups (`/addgroup`): persistent name + members; lessons belong to a group, membership
  changes affect all future lessons; every notification goes through `Db::lesson_recipients`.
- Rescheduling: one lesson or "this and following", stale-button detection, 5-minute undo.
- **Swapping**: the move screen also shows busy slots as "12:00 ⇄ Пётр"; confirming swaps two
  lessons' times (each keeps its length); both leave their series; both students are notified.
- **Stream link**: one online-lesson link per student or group (not per lesson), set via
  "🔗 Ссылка на трансляцию", shown in reminders, `/my` and the lesson card.

### Reminders and digest
- Lesson reminders every minute to student and tutor; sent marks in `reminders_sent`,
  no duplicates after restart, missed ones collapse into one.
- Daily digest at `DIGEST_TIME` with material counts and a card button per lesson.
- **Payment reminders**: unpaid invoices of active students get "Пора оплатить: 4 занятия,
  6000 ₽, до 3.11" at the configured day offsets; marks in `payment_reminders_sent`;
  overdue invoices fire the smallest window once; paying stops reminders.

### Materials, homework, tests
- Materials attach to one lesson (Telegram `file_id` or disk upload from the browser);
  unsent ones go out with the next reminder; drafts expire after 30 minutes.
- Homework: tutor assigns to any non-cancelled lesson (incl. past), student submits works,
  tutor is notified and reviews; group lessons — each member submits their own work.
- Tests: reusable library, SurveyJS builder (single/multiple choice, text + file),
  per-student assignments with a snapshot, server-side auto-grading, tutor review with
  grade + comment, retakes flag, per-question explanations hidden from the student until
  submit. File answers uploaded to disk (20 MB limit, mime whitelist).

### Payments (backend complete, webapp UI in progress)
- Manual ledger: `students.price` (whole rubles, nullable) and `payments` invoices
  (lessons count, amount, due date, paid flag) optionally tied to a lesson series.
  No auto-creation, amounts never recompute.
- Tutor API: price set/clear, invoice CRUD, mark paid/unpaid, monthly stats
  (paid this month + all unpaid), series options for the create form.
- Student API: `GET /api/my/payments` — last unpaid invoice for a banner.
- Webapp: types and API client are committed; the payments screen, the students-list
  price/payment column with stats, and the student banner are being implemented now.

### Browser access
- One backend serves the Mini App (`app.vasiavoron.ru`, tma initData auth) and the plain
  browser site (`site.vasiavoron.ru`): Telegram Login Widget, one-time bot link
  (`/start weblogin`, 10 min), or phone + password. Cookie sessions: SHA-256 token hash,
  30 days, HttpOnly/Secure/SameSite=Lax.
- All existing endpoints work from the browser; files are uploaded via multipart and
  delivered by fetch+blob with server-side permission re-checks.

### Release notes
- `src/RELEASES.md`: the top entry is broadcast once to the tutor and active students on
  start (`releases_sent` marks); the heading is the dedup id and never changes after deploy.

## Architecture

```
src/
  main.rs          start-up: config, DB, menus, reminder jobs, web server, dispatcher
  config.rs        env parsing and validation
  db.rs            all SQL; transactions for booking, moving, invites, web accounts
  models.rs        row types
  callback.rs      Action <-> callback_data (<= 64 bytes), strict parser
  schedule.rs      pure scheduling logic: intervals, free slots, series, shifts
  reminders.rs     lesson reminder loop
  payment_reminders.rs  payment reminder loop
  digest.rs        daily digest
  releases.rs      release-notes broadcast
  notify.rs        sending helpers that log instead of failing
  invite.rs        invite tokens and errors
  web_login.rs     one-time browser login links
  web_account.rs   phone normalization, passwords, argon2
  storage.rs       shared disk storage (uploads, limits, streaming)
  text.rs          Russian formatting: dates, plurals, summaries
  service/         business rules, Result<Result<T, Refusal>>: booking, moving, swapping,
                   lessons, people, homework, tests, payments
  web/             axum: auth (tma/cookie/widget/link/password), extractors, DTOs,
                   routes/{auth,bookings,slots,lessons,people,my,me,files,tests,payments}
  bot/             dispatcher, commands, flow, lessons, reschedule, materials,
                   homework, groups, stream, role, keyboards
migrations/        18 migrations: users … web_accounts, students.price, payments
webapp/            Vue 3 SPA: week, lesson, book, move, students, groups, tests,
                   my, login; SurveyJS runner; FilesBlock uploads
```

### Key design decisions
- **Stateless buttons.** Dialog state lives in `callback_data`; only material/homework/link
  input drafts live in the DB (`material_drafts`, 30-minute expiry).
- **A button is a request, not an order.** Every press re-checks role, ownership, status, time.
- **Permissions in one place.** `match (role, action)` in `flow::on_callback`,
  `Command::is_tutor_only`, web extractors `Tutor`/`StudentCaller`/`Caller`.
- **Time.** UTC in the DB, local time for display and series (DST-safe, covered by tests).
- **Soft deletes.** Lessons cancelled, students deactivated; payments of deleted students
  stay in the ledger (the debt remains).
- **Mark, then send.** Reminders, digests, releases and materials are marked before sending.
- **Service layer.** Validation and refusals in `src/service/`, shared by bot and web;
  Russian error texts map to 404/409/422.

## Quality

- 315 unit and integration tests: callback encoding, scheduling/series/DST, reminders,
  invites, booking/moving/swapping transactions, materials, homework, tests, web auth
  (widget/link/password), file permissions, payments (Db/service/routes/reminder job).
- Pure logic (`schedule`, `callback`, `text`) isolated from Telegram and well tested.
- Webapp gate: `cd webapp && pnpm build` (vue-tsc strict + vite).

## Current work sessions (2026-11-30)

Two OpenCode sessions are running on the project right now:

1. **«Учет оплат занятий и уведомления»** — main repo `/home/ilia/ruststudy/bot`, branch `dev`.
   Payments slices 1–4 are committed (data layer, service, web API, reminder job,
   `a44182c..6e5d5e4`) plus webapp types/API client (`03d990f`). An implementer is now
   building the payments screen (`StudentPaymentsView.vue`); next: price/payment column and
   stats in `StudentsView.vue`, the payment banner in `MyView.vue`, then docs and the
   `RELEASES.md` entry.
2. **«Родительский аккаунт с несколькими учениками»** — separate worktree
   `~/.local/share/opencode/worktree/4a4e16/parent-accounts`, branch `parent-accounts`
   (based on `6e5d5e4`). The outline is agreed (8 slices: parents schema, `Role::Parent`,
   bot commands, read-only web API, attendance marks, comments, parent notifications,
   webapp). A designer is writing the first task plan (schema + Db). Nothing is merged
   into `dev` yet; the main repo is not touched by this session.

## Known issues and gaps

1. **Payments UI unfinished**: screens and the release note are still in work (session 1).
2. **Parent accounts** exist only as a plan in the worktree (session 2); not in `dev`.
3. **Not tested manually in Telegram yet:** materials with reminders, payment reminders.
4. **Materials limits:** items added after the last reminder go only by button; album items
   stored separately; "Clear" has no confirmation.
5. **Series are finite** (at most 26 weeks), no automatic extension.
6. **Single tutor** per bot instance (`ADMIN_ID`).
7. **Web-only accounts (v1 risks):** no login rate limiting, no self-service password change,
   no later Telegram binding; sessions survive student deletion (closed by role check).
8. **Groups:** no `/delgroup`, rename or membership history.
9. `bot.db` and `uploads/` hold personal data; both are gitignored.
10. Webapp build warns about the `survey-core` chunk > 500 KB (pre-existing).

## Suggested next steps

1. Finish the payments webapp screens, add the `RELEASES.md` entry, test payment reminders
   end to end (`PAYMENT_REMINDER_DAYS=1`).
2. Land the parent-accounts worktree slice by slice, then merge into `dev`.
3. Add a confirmation step for "Clear materials".
4. Extend infinite series automatically with a weekly background job.
5. Add `/invites` to list unused invites and revoke them.
6. Add a "student already reported" flag so "I can't come" cannot be spammed.