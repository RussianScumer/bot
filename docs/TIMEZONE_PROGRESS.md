# Local time for Telegram reminders and the web app

**Status: paused at S4 (Task 6), before implementation.** S1–S3 are complete and reviewed. All agents were stopped at the user's request. The S4 designer was interrupted before writing `task6.md`. The working tree in `/home/ilia/ruststudy/bot` was clean at `deca3b2`; no push or deployment was reported.

## Completed

| Slice | Delivered | Commits |
|---|---|---|
| S1–S2 | Telegram lesson reminders for students and homework reminders for students and parents use `<tg-time>` with Unix timestamps. Tutor messages and the plain push fallback retain tutor time. Payment deadlines remain calendar dates; reminder schedules are unchanged. | `d705b24`, `4b9f7dc`, `a42b954`, `deca3b2` |
| S3 | Nullable `users.timezone` and carryover when linking to Telegram. `/api/me` reports the effective zone and local date; timezone initialization is atomic. Session identity and role come from one database snapshot, while tutor-only authentication preserves its original behavior. Review approved the fixes. | `3d4247f`, `009f829`, `ae3fe44`, `f340cd2`, `06b5a69` |

## Resume from S4

1. **S4 / Task 6 — lessons and payments.** Write `task6.md` from [the outline](outline.md) before implementation. Convert viewer-facing lesson, homework and payment timestamps, including the parent lesson card. Use the parent's effective timezone for history `from` defaults, validation, and filtering in both lessons and homework; cover a near-midnight regression. Keep student upcoming selection in UTC, payment deadlines as calendar dates, and tutor responses unchanged.
2. **S5 / Task 7 — tests and notes.** Convert viewer-facing assignment, submission, lesson-test, and comment timestamps. Preserve tutor output.
3. **S6 / Task 8 — browser detection.** Initialize the timezone once per page load for students and parents with no valid saved zone. Merge both `tz` and `today` into session state before views load. Keep the fallback on a failed save.

Use the `scout`, `designer`, `implementer`, and `reviewer` roles as requested. All four have been used so far. Run the focused checks for each slice, then finish with `cargo test` and `pnpm build` in `webapp/`.

## Contracts that supersede the outline

- Load the viewer timezone by stable `db::ViewerId::{Student, Parent}` role record ID, never by the recyclable synthetic user ID. See [the review fix brief](s3-fixes.md).
- The first valid stored timezone wins. `PUT /api/me/timezone` returns exactly `{"tz":"…","today":"YYYY-MM-DD"}`. Tutors always use the global zone. See [the timezone API plan](task5.md).
- Parent history date boundaries must agree with the viewer-local dates shown in the UI.

## Last verification

- Full Rust suite: **632/632 passed** at `06b5a69`. The formatting-only follow-up `deca3b2` passed targeted `rustfmt` and all **4** rich-message tests. Four existing model dead-code warnings remain.
- Baseline `pnpm build` passed before the S6 changes. Vite emitted a bundle-size warning for the `survey` chunk.
- Rendering in a real Telegram client has not been verified.
