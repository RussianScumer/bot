# Plan: payment flow — payment details banner, receipts, lesson consumption

Task: extend the manual payment ledger into a full payment flow without a
payment gateway. The tutor publishes payment details (QR image + phone), the
student or parent pays externally and uploads a receipt, the tutor confirms
payment, and conducted lessons are consumed from paid packages. Covers
`future_plans.md` items 7 (cancellation policy / prepaid packages) and 8
(parent as payer), in the agreed manual-accounting scope.

Status: implemented (2026-12-03). All slices 1–11 of the implementation
outline are committed and reviewed (554 tests passing). See «Implementation
progress» below.

## Implementation progress (2026-12-03)

Run records (outline, per-task plans/reports/reviews):
`~/.claude/runs/bot/2026-12-03-payments/`. The previously cited
`~/.config/opencode/runs/bot/2026-12-02-payments/` never existed on this
machine; nothing was reused from it.

Done — Db → service → web:

- Slice 1 — student payment modes/reminder recipient, `payment_settings`,
  `lesson_warnings`, `payment_consumptions` ledger (`30b10b5`, `73031d7`, `19b58b5`).
- Slice 2 — `payment_receipts`, `payments.lesson_id` (`feb2f49`).
- Slice 3 — settings/banner service, per_lesson create + paid-transition
  consumption, persistent `cant_come` (`50a5098`, `46667c5`, `c0af798`).
- Slice 4 — manual ±1, resolve pending, history/queue, receipt upload +
  disk-file cleanup on invoice delete (`01727aa`, `665b8b2`).
- Slice 5 — lesson badge: coverage for future lessons, ledger state for past
  (`consumed`/`pending`) (`3b13b1e`).
- Slice 6 — payment-settings API, extended tutor reads, student banner
  (`7c376fb`, `2a22aff`).
- Slice 7 — per_lesson writes, receipts API, parent payments banner (the
  first parent write operation) (`67af2a1`, `2373733`, `2180473`).

Done — bot → webapp → docs:

- Slice 8 — bot: payment reminders with QR photo, phone, webapp button and
  per-student recipient (parent-with-no-link falls back to the student)
  (`869830a`); the 15-minute consumption/soft-burn job `src/consumption.rs`
  (attended −1 FIFO, unexcused absence → pending queue + one tutor
  notification, warned absence untouched) (`b13b7d7`, `ce39d06`).
- Slice 9 — webapp tutor: client mirror of all payment endpoints, badges
  `consumed`/`pending` (`d239353`); payment-details settings screen
  (`3990773`, `6a3cbf4`); StudentPaymentsView — modes/recipient, per_lesson
  form, receipts list/download/confirm, consumption history, pending queue,
  manual ±1 (`732fd47`, `fc6a1b7`).
- Slice 10 — webapp student/parent: shared `ReceiptUpload.vue` (`bdf6e56`);
  full MyView banner — details, QR, receipt upload, 24h hint (`f1400ba`);
  parent «Оплаты» tab with the same banner and upload (`3f4302f`).
- Slice 11 — docs: PROGRESS.md payments section and test count, RELEASES.md
  entry `## 2026-12-03`, this status update (this commit).

Note: the implemented balance formula is `payments.lessons + SUM(delta)`
(delta is signed: consumption −1, restore +1, decisions 0); the «Schema
additions» section below keeps the original agreed wording.

## Baseline (what exists today)

- `students.price` (whole rubles, nullable) and `payments` invoices:
  `lessons`, `amount`, `due` (tutor local date), `paid`/`paid_at`, optional
  `series_id` label. Amount and lesson count are entered as-is; `price × N`
  is not computed.
- Tutor: invoice CRUD, mark paid/unpaid, monthly stats (`StudentPaymentsView`).
- Student: banner with the last unpaid invoice (`MyView`); Telegram reminders
  on `PAYMENT_REMINDER_DAYS` windows before `due` (default `3,1`), once per
  window, overdue fires the smallest window once.
- Lesson payment badge is derived from the student's *current invoice*
  (last unpaid, else last); groups aggregate active members. No per-lesson
  payment flag exists.
- Parent API is read-only; parents see the lesson badge but no invoices,
  no banner, no reminders.
- `cant_come` ("can't come") only sends the tutor a message — nothing is
  persisted (known PROGRESS debt: no "student already notified" flag).
- `attendance` (`attended`/`absent`/NULL) is set by the tutor on past active
  lessons; first `absent` notifies parents.

## Agreed decisions

1. **No payment gateway, no receipt parsing.** Money moves outside the
   platform; the system stores evidence and tracks consumption. The tutor
   marks payment manually (directly or via the receipt confirm button).
2. **Payment details (реквизиты).** Tutor enters a phone number and uploads
   a QR image (e.g. an SBP QR from their bank app). Stored in the database,
   not `.env`; a settings screen in the webapp. Upload uses the existing
   `storage` mechanism (`image/*` already whitelisted). The bot sends the QR
   via `send_photo` (pattern: `notify::send_materials`).
3. **Payment banner for both student and parent.** Contents: invoice amount,
   due date, lesson count, QR image, phone, receipt upload form, and a hint
   "pay no later than 24h before the lesson". The 24h rule is **hint text
   only** — no enforcement, no automatic penalties.
   - Student: extend the existing `MyView` banner.
   - Parent: new read-only route `/api/parent/children/{id}/payments` plus a
     banner in the parent UI. Receipt upload is the **first write operation
     of the parent role**; access check: only invoices of own children.
4. **Receipts.** New `payment_receipts` table (invoice, stored file, uploader,
   timestamp). Images and PDF are already allowed by `storage::allowed_mime`.
   The tutor sees and downloads receipts in `StudentPaymentsView`; uploading
   notifies the tutor ("receipt received"). A **"confirm payment" button on
   the receipt** sets `paid`/`paid_at` (same atomic transition as today).
   The banner shows "receipt sent, awaiting confirmation" after upload.
   Multiple receipts per invoice are allowed; no parsing, no auto-`paid`.
5. **Payment mode per lesson type.** Each student has two independent modes —
   one for individual lessons, one for group lessons: `package` (pay for a
   series) or `per_lesson` (pay per lesson). Default `package`, compatible
   with existing manual invoices.
   - `package`: an invoice for N lessons; once paid it is an active balance.
   - `per_lesson`: an invoice with `lessons = 1` tied to a **specific lesson**
     (new nullable `payments.lesson_id`); `due` is suggested as the lesson
     date (payment happens right before the lesson). Confirming payment is
     itself the consumption. For a group lesson, each member gets their own
     one-seat invoice.
6. **Consumption in `package` mode.** FIFO: consume from the oldest paid
   invoice with remaining balance. Trigger is the **attendance mark on a
   past active lesson**, not merely elapsed time:

   | Situation | Consumption | Money |
   |---|---|---|
   | `attended` | −1 automatically | spent on the lesson |
   | `absent` + warned (`cant_come` before the lesson) | none | stays on the package balance |
   | `absent` + no warning | **soft burn**: pending tutor decision | see below |
   | lesson cancelled | none | balance intact |
   | attendance not marked | waits | — |

   **Soft burn:** an unexcused absence enters a "pending consumption" queue
   (payments screen) and notifies the tutor: "absence without warning —
   consume a lesson or forgive?". "Consume" → −1 with reason `absence_burn`;
   "forgive" → balance intact, decision recorded so the lesson leaves the
   queue. Nothing is consumed automatically; until resolved, the tutor's
   lesson card shows "absence, awaiting decision".
7. **Manual adjustment.** The tutor can consume or restore a lesson (±1)
   outside the automation at any time. Every movement is a ledger row with a
   reason (`attended`, `absence_burn`, `paid`, `manual`, `forgiven`), visible
   to the tutor as consumption history.
8. **Group lessons.** `attended` consumes one lesson per active member from
   each member's own package. `absent` queues only members without a warning.
   Warnings are per (lesson, student) — a specific member warns, not the group.
9. **`per_lesson` mode accounting.** Payment confirmation = consumption;
   attendance does not affect accounting. A warned absence is resolved
   manually (restore/reschedule). An unpaid lesson simply shows "unpaid".
10. **Lesson badge semantics.** Future lesson with paid coverage (a paid
    package with balance, or a paid per-lesson invoice for it) shows "paid"
    as *coverage*. Past lessons show the **actual ledger state** (consumed or
    not). "Paid → lesson goes ahead" is informational; nothing is blocked.
11. **Persistent `cant_come`.** New `lesson_warnings` (lesson, student,
    warned_at): the warning becomes a stored flag, idempotent per student.
    Closes the PROGRESS debt about repeat "can't come" spam.
12. **Reminders.** Mechanism and `due`-based windows stay **as today**
    (`PAYMENT_REMINDER_DAYS`); the message gains the QR photo, phone, and a
    webapp link to the receipt form. Recipient is a per-student setting:
    `student` (default) | `both` | `parent`. Parents are reached through the
    existing `parents_of_student` pattern (as `homework_reminders` does).
    If `parent`/`both` is chosen but no parent is linked: UI warning
    "parent not added", fallback send to the student.
13. **Prices and invoice creation stay manual** as today: no `price × N`
    computation, no auto-invoice on series creation.

## Schema additions

- `students`: two payment-mode columns (individual / group,
  `package`|`per_lesson`, default `package`) and a reminder-recipient column
  (`student`|`both`|`parent`, default `student`).
- `payments.lesson_id` — nullable, for `per_lesson` invoices.
- `payment_consumptions` — ledger: invoice, lesson (nullable for manual
  rows), student, signed delta (±1; `forgiven` records a 0-delta decision),
  reason, timestamp. UNIQUE (lesson_id, student_id) for automatic rows →
  idempotent consumption. Balance = `payments.lessons` − sum of deltas.
- `payment_receipts` — invoice, stored file name, uploader (role + id),
  timestamp.
- `lesson_warnings` — (lesson_id, student_id) primary key, warned_at.
- Payment details storage — QR file + phone (single-row settings table).

## Background job

Extend the 15-minute loop pattern (`payment_reminders`): scan past active
lessons with an attendance mark and no ledger row → consume `attended`,
queue unexcused `absent` and notify the tutor once. Idempotency via the
UNIQUE constraint; cancelled lessons are never consumed.

## Out of scope

- Payment gateway / acquiring, receipt parsing or OCR.
- Strict 24h cancellation enforcement (hint text only).
- Auto-invoice on series creation.
- Moving `.env` settings into the UI (planned separately, later).
- Notifications for non-Telegram accounts (`user_id < 0`) — separate P0 item.

## Implementation notes

- Follow the existing layering: Db → `service::payments` (checks/refusals) →
  web routes → webapp; bot notifications via `notify`.
- Parent receipt upload needs the same ownership checks as other parent
  routes (`children_of_parent`), plus invoice-belongs-to-child checks.
- Exact badge labels, notification texts, and the pending-queue UI layout
  are settled per task during implementation.