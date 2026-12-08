# Local time for Telegram reminders and the web app

**Status: S1–S6 complete.** The resumed changes are in the working tree. Telegram client rendering still needs a live check.

## Completed

| Slice | Delivered | Commits |
|---|---|---|
| S1–S2 | Telegram lesson reminders for students and homework reminders for students and parents use `<tg-time>` with Unix timestamps. Tutor messages and the plain push fallback retain tutor time. Payment deadlines remain calendar dates; reminder schedules are unchanged. | `d705b24`, `4b9f7dc`, `a42b954`, `deca3b2` |
| S3 | Nullable `users.timezone` and carryover when linking to Telegram. `/api/me` reports the effective zone and local date; timezone initialization is atomic. Session identity and role come from one database snapshot, while tutor-only authentication preserves its original behavior. Review approved the fixes. | `3d4247f`, `009f829`, `ae3fe44`, `f340cd2`, `06b5a69` |

## Resumed work

1. **S4 / Task 6 — lessons and payments.** Viewer-facing lesson, homework and payment timestamps use the viewer's effective timezone, including on the parent lesson card. Both parent history routes use that zone for the default start date, date validation, and filtering. Regression tests cover the near-midnight cutoff and a skipped midnight. Student upcoming selection uses UTC, and payment deadlines remain calendar dates.
2. **S5 / Task 7 — tests and notes.** Assignments, submissions and reviews, lesson tests, and notes display timestamps in the student's or parent's effective timezone. Tutors use the configured global timezone.
3. **S6 / Task 8 — browser detection.** The app tries to save the browser timezone once per page load for students and parents without a valid saved zone. It applies the server's `tz` and `today` together before views load. Failed or incomplete responses leave the session on the fallback timezone.

The outline, task plans, and implementation reports are in the local OpenCode run directory at `~/.config/opencode/runs/bot/2026-12-07-tz/`.

## Contracts that supersede the outline

- Load the viewer timezone by stable `db::ViewerId::{Student, Parent}` role record ID. Telegram linking can recycle a synthetic user ID.
- The first valid stored timezone wins. `PUT /api/me/timezone` returns exactly `{"tz":"…","today":"YYYY-MM-DD"}`. Tutors always use the global zone.
- Parent history date boundaries must agree with the viewer-local dates shown in the UI.

## Last verification

- `cargo test` passed **646/646**. The four existing model dead-code warnings remain.
- `cargo check --locked` passed with existing warnings.
- `pnpm build` in `webapp/` passed. Vite emitted its existing bundle-size warning for the `survey` chunk.
- Session checks covered concurrent loads, one save attempt per page load, tutor and stored-zone skips, both values applied before views load, and fallback on failed or incomplete saves.
