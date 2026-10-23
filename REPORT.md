# Tutor bot: project report

State as of 2026-10-23. Detailed per-module notes (in Russian) live in `PROGRESS.md`.

## Purpose

A Telegram bot that replaces a tutor's Excel schedule. The tutor keeps the list of students,
books one-off and weekly lessons, reschedules and cancels them, and attaches materials to a
lesson. Students and the tutor get reminders before each lesson, together with the materials,
so the organizational part is done in advance and not during the lesson.

Automatic import from Excel is **not** a requirement: the tutor moves the schedule over by hand
through the bot.

## Stack

| Area | Choice |
|---|---|
| Language | Rust, edition 2024 |
| Telegram | `teloxide` 0.13 (dispatcher, inline keyboards) |
| Runtime | `tokio` |
| Storage | SQLite via `sqlx` 0.9, migrations applied on start |
| Time | `chrono` + `chrono-tz`; stored in UTC, shown in the tutor's timezone |
| Errors | `anyhow` |
| Tokens | `rand` 0.10 (invite links) |

Size: about 6,100 lines of Rust in 18 files, 70 tests (`cargo test`, all passing).

## Configuration (`.env`)

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `TELOXIDE_TOKEN` | yes | — | bot token |
| `ADMIN_ID` | yes | — | the tutor's Telegram id |
| `TIMEZONE` | no | `Europe/Moscow` | tutor's timezone |
| `WORK_START` / `WORK_END` | no | `09:00` / `21:00` | working day |
| `STEP_MINUTES` | no | `60` | slot step |
| `LESSON_MINUTES` | no | `60` | lesson length |
| `REMINDER_MINUTES` | no | `1440,30,5` | reminder offsets before a lesson |
| `DIGEST_TIME` | no | — | daily digest time `HH:MM`; unset disables it |
| `DATABASE_URL` | no | `sqlite://bot.db` | database |

## Features

### Students
- `/addstudent @username|id [name]` adds or reactivates a student and messages them.
- `/invite <name>[, note]` creates a one-time `t.me/<bot>?start=<token>` link valid for 7 days.
  Opening it makes the user a student; reuse and expiry are rejected, acceptance is
  transactional.
- `/students` lists active students, `/delstudent` soft-deletes, `/users` lists everyone who
  wrote to the bot.

### Booking (`/add`)
- Button flow: student → day (next 14 days with free time) → time → repeat (once, 4, 8, 12
  weeks) → confirm.
- Conflicts are shown per date with a "book only free dates" option.
- Saving re-checks everything inside a `BEGIN IMMEDIATE` transaction.
- The student gets a one-line summary: "every Tuesday at 17:00, 8 lessons, 3.11–22.12, except …".

### Schedule view
- `/week` shows the tutor's week grouped by day, with week navigation and a card per lesson.
- The lesson card offers reschedule, cancel lesson, cancel series (from this lesson on), and
  materials.
- `/my` shows a student's next 10 lessons with "I can't come", which notifies the tutor, and a
  materials button where materials exist.

### Rescheduling
- One lesson or "this and following" for a series; lesson length is preserved.
- Moved lessons don't conflict with themselves. Series moves are checked lesson by lesson and
  partial moves are offered.
- Stale buttons are detected (`Moving::Stale`), and a 5-minute "undo move" button is offered.
- Reminder marks of moved lessons are reset, so reminders follow the new time.

### Reminders
- A background task runs every minute. For each upcoming lesson it sends the closest reminder
  not sent yet, to both the student and the tutor.
- Sent reminders are stored in `reminders_sent`: no duplicates after a restart, and reminders
  missed during downtime collapse into one.

### Daily digest
- At `DIGEST_TIME` the tutor gets the day's lessons with the material count per lesson
  ("📎 2" or "no materials") and a button per lesson card.
- Before `WORK_END` the digest covers today, otherwise tomorrow.
- Days without lessons send nothing. Sent days are stored in `digests_sent`, so a restart
  does not send the digest twice.

### Lesson materials
- "📎 Materials" appears on the lesson card and under "Lesson added". Everything the tutor
  sends next (text, document, photo, video, audio, voice, with caption) is attached to that
  lesson until "Done". The tutor can also show or clear the materials.
- Materials belong to one lesson, not a series. Only the Telegram `file_id` is stored; nothing
  is downloaded.
- The pending "attach to lesson N" state is kept in `material_drafts` and expires after
  30 minutes of inactivity.
- Unsent materials go out with the next reminder to both sides, once. Materials added later go
  with the following reminder.

## Architecture

```
src/
  main.rs        start-up: config, DB, command menus, reminder task, dispatcher
  config.rs      env parsing and validation
  db.rs          all SQL; transactions for booking, moving, invites
  models.rs      row types (User, Student, Lesson, Material, ...)
  callback.rs    Action <-> callback_data (<= 64 bytes), strict parser
  schedule.rs    pure scheduling logic: intervals, free slots, series, shifts
  reminders.rs   background reminder loop
  digest.rs      daily digest for the tutor
  notify.rs      sending helpers that log instead of failing (text, materials)
  invite.rs      invite tokens and errors
  text.rs        Russian formatting: dates, plurals, summaries
  bot/
    mod.rs         dispatcher schema: commands, plain messages, callbacks
    commands.rs    slash commands and tutor-only check
    flow.rs        callback entry point, role/action routing, booking screens
    lessons.rs     week, lesson card, cancel, /my, "can't come"
    reschedule.rs  move flow and undo
    materials.rs   attach / show / clear materials, plain-message handler
    role.rs        Tutor / Student / Stranger
    keyboards.rs   button and menu helpers
migrations/      users, students, lessons, reminders_sent, invites, materials, digests_sent
```

### Key design decisions
- **Stateless buttons.** All dialog state lives in `callback_data`, so buttons keep working
  after a restart. The only exception is materials input, which is stored in the DB.
- **A button is a request, not an order.** Every press re-checks role, ownership, lesson status
  and free time.
- **Permissions in one place.** `match (role, action)` in `flow::on_callback`, plus
  `Command::is_tutor_only`.
- **Time.** UTC in the DB, local time for display and series, so a weekly lesson stays at 17:00
  across DST changes (covered by a test).
- **Soft deletes.** Lessons are cancelled rather than deleted, and students are deactivated.
- **Mark, then send.** Reminders and materials are marked as sent before sending. A DB failure
  means a missed message rather than spam every minute.

## Quality

- 70 unit and integration tests: callback encoding and limits, scheduling, series and DST,
  reminders, invites, booking and moving transactions, materials and drafts.
- Pure logic (`schedule`, `callback`, `text`) is isolated from Telegram and well tested.
- Compiles with only `dead_code` warnings for unused items (see below).

## Known issues and gaps

1. **Nothing committed since "step 8".** All recent work, including new files and migrations, is
   uncommitted.
2. **Not tested manually in Telegram yet:** the materials flow and sending materials with
   reminders.
3. **Leftovers:** the placeholder `/start` text ("Help to see commands"), and the unused
   `lessons.reminded` column.
4. **Unused code:** `Db::update_student_note`, `Db::busy_intervals`, `schedule::day_slots`,
   `MAX_CALLBACK_BYTES` outside tests, and several unread struct fields.
5. **Materials limits:** materials added after the last reminder are not sent automatically,
   only by button. Each item of an album is stored separately. "Clear" has no confirmation.
6. **Series are finite** (at most 26 weeks). There is no automatic extension.
7. **Single tutor** per bot instance (`ADMIN_ID`).
8. `bot.db` holds personal data. It is now in `.gitignore`.

## Suggested next steps

1. Commit the current state, then test materials end to end in Telegram (`REMINDER_MINUTES=2,1`).
2. Remove the remaining leftovers.
3. Add a confirmation step for "Clear materials".
4. Extend infinite series automatically with a weekly background job.
5. Add `/invites` to list unused invites and revoke them.
6. Add a "student already reported" flag so "I can't come" cannot be spammed.
