# Future plans: product gaps and go-to-market

Status: discussion snapshot (2026-12-02), not an agreed implementation plan.
Streaming and interactive whiteboards are deliberately out of scope: separate
plans exist for them, Yandex Telemost covers live lessons for now, and there
are plenty of standalone whiteboards. Competitor pricing below is illustrative
and was not verified against current sources.

## Where the project stands

A finished **personal tool for a single tutor**: schedule, weekly series,
reschedules/swaps, materials, homework, tests, manual payment tracking, parent
accounts, attendance. Engineering is solid (382 tests, transactions,
idempotency). Architecturally it is single-tenant: one `ADMIN_ID`, one bot,
configuration in `.env`. Between "my tool" and "a product on the market" there
are three layers: multi-tenancy, gaps in user-facing scenarios, and
packaging/sales.

## Feature gaps

### P0 — sale blockers (nothing to sell without these)

1. **Multi-tenancy and onboarding.** Today the tutor is "configured" via
   environment variables. For the market: sign-up through the bot or the site,
   a workspace, settings in the UI (`TIMEZONE`, `WORK_START/END`,
   `STEP_MINUTES`, `LESSON_MINUTES` move to the database, per-tutor). One
   shared platform bot with deep links like `?start=t_<tutor>_<invite>` keeps
   the existing viral invite mechanics; a custom bot token and branding become
   a premium feature. Pragmatic technical path given the current code:
   **SQLite per tenant** (tenant routing, same migrations, per-tenant backups)
   rather than an immediate move to Postgres.
2. **Non-Telegram users receive nothing at all.** `notify` silently skips
   `user_id < 0` — no reminders, no homework, no invoices. Critical for the
   market: a grandparent-aged parent or a child without Telegram is a normal
   case. Minimum: email notifications; later web push / SMS via a provider.
   Otherwise password login is a dead end.
3. **Security debt, accepted as "v1 risks" in PROGRESS.md, becomes mandatory
   for the market:** rate limiting on password login (brute force is open
   today), self-service password change, session revocation on student
   deletion, linking a web account to Telegram later. Cheap, but required
   before public launch. **Update 2026-12-03: done** — login rate limiting,
   self-service password change, session revocation on deletion and Telegram
   linking are implemented; see PROGRESS.md, section "Вход без Telegram".

### P1 — retention and competitiveness

4. **Student self-booking.** Today only the tutor books. Market standard
   (Calendly, YClients): the student sees free slots and books within
   tutor-defined rules (who may self-book, how far ahead, cancellation
   deadline). Separately: a **public trial-lesson booking page** — turns the
   tool into a client-acquisition channel, the strongest argument against
   Excel.
5. **Homework deadlines.** (in progress) `homework` has no due date and no "not submitted"
   reminders. That is half of homework's value for a tutor. Deadline +
   automatic reminder to the student + a "who owes" digest for the tutor —
   cheap and very visible.
6. **Infinite series** (already in the ideas list). Tutors teach students for
   years; the 26-week cap (`MAX_SERIES_WEEKS`) means manual re-booking twice a
   year. Weekly auto-extension is a retention feature.
7. **Cancellation policy and prepaid packages.** Invoices are not recalculated
   on cancellations, there is no per-lesson deduction, no "cancellation later
   than 24h burns the lesson" rule. This is tutors' #1 money pain. At minimum:
   auto-invoice on series creation, a "N lessons left" counter, a configurable
   cancellation rule.
8. **The parent is the payer.** The parent API is read-only and has no
   payments. For children's tutors (EGE/OGE, music) the client is the parent:
   show them the invoice and the payment banner, let them pay. Natural to
   combine with item 7.
9. **Calendar.** (in progress) Busy intervals come only from lessons — the tutor's personal
   life is invisible, double bookings are inevitable. Minimum: manual busy
   blocks + iCal export of the schedule; later two-way sync with Google/Yandex
   Calendar.
10. **Per-student lesson duration.** (in progress) `LESSON_MINUTES` is global, while
    45/60/90 minutes for different students is normal. Price is already
    per-student (`students.price`), duration is not. Plus showing times in the
    student's timezone (online tutors work across the whole country).

### P2 — differentiators (after launch)

11. **Reusable materials library and lesson templates.** Materials are bound
    to a single lesson; a reusable library ("the Present Perfect deck") saves
    tutors hours. Templates for a typical lesson structure.
12. **Analytics:** income forecast, load by day, "student hasn't booked for 3
    weeks" (churn signal), test-score dynamics, attendance. `payment_stats`
    and attendance already collect the data — what is missing is the screen.
13. **AI test generation from materials.** Upload a PDF → the builder suggests
    questions. In 2026 this is an expected feature and a real differentiator
    against YClients; the server-side auto-grading and assignment snapshots
    are already ready to accept such tests.
14. **Typed-answer questions with auto-grading.** A fourth question type
    beside single/multiple choice and text+file: the tutor enters the
    expected answer, the student types their answer, and the server grades
    it by comparison instead of manual review. SurveyJS `text` input; the
    expected answer lives in the assignment's answer-key snapshot and counts
    toward `auto_total`. Matching is strict, character-for-character: no
    trim, case and spaces count — exactly what was typed is what gets
    compared. This trains students for the OGE/EGE answer format, where the
    exact answer string matters. Explanations reuse the existing
    `explanation` field.
15. **Audio/video uploads from the browser.** The `storage::allowed_mime`
    whitelist excludes them, while language and music tutors need audio
    homework submissions precisely from the browser (the Telegram path
    exists). Plus question types with audio answers.
16. **Broadcasts** to students/groups ("not working tomorrow", "group
    enrollment open") — a generalization of the existing `releases` mechanism.

### P3 — polish

17. From PROGRESS.md: `/delgroup`, group rename, membership history; a waitlist
    for freed slots (lesson swaps already exist — a waitlist complements
    them); a "student already notified" flag against `CantCome` spam. Excel
    import deserves a revisit: explicitly not a requirement for personal use,
    but for market onboarding it lowers switching cost. Export for accounting.

### What not to build

Own video/whiteboards (covered by Telemost), a tutor marketplace (a different
business, chicken-and-egg problem), a full course LMS (GetCourse territory).
Focus: the solo tutor and their workflow.

## Go-to-market (Russia-first)

### Segment and positioning

- **Beachhead:** solo tutors (EGE/OGE, languages, music), 5–40 students. Next
  segment: mini-schools/studios with 2–10 teachers (requires admin/teacher
  roles inside a tenant — a separate architectural step, not earlier).
- **The real competitor is Excel + Telegram + Telemost**, as REPORT.md says.
  Against it the product wins on automation (reminders, homework, tests,
  parents) with zero friction for the student.
- **YClients/Dikidi** — generic booking, more expensive and heavier, no
  education specifics (homework, tests, attendance, parents).
  **GetCourse/Moodle** — for courses, overkill. **Profi.ru / Yandex Services**
  — lead marketplaces, not competitors but complementary: clients from there
  are managed here.
- One-line positioning: **"A tutor's workspace in Telegram: schedule,
  homework, tests and payments — the student installs nothing."**
  Telegram-native is the main difference; the student is already there.

### Pricing and monetization

Freemium: free up to ~5 students (the "try it on one class" threshold), a paid
tier around 500–1000 RUB/month — noticeably below generic booking services,
annual discount. Schools: per teacher. Numbers are illustrative, to be
validated in beta. Student↔tutor money **does not flow through the platform**
at first (manual tracking as today) — this avoids the payment-agent scheme
and 54-FZ; the platform only sells the subscription to the tutor
(YooKassa/SBP, receipts). Accepting lesson payments comes later, as a separate
product.

### Channels

1. **Built-in virality:** every invite, reminder and parent account exposes
   the bot to dozens of people. "Powered by …" + a referral program (a free
   month for a referred tutor).
2. Telegram tutor communities (subject chats, channels about the tutoring
   business) — direct posts and beta recruitment.
3. Content/SEO: a landing page ("software for tutors"), articles ("how to
   track students instead of Excel"), migration templates.
4. Mini App catalogs / tgstat.
5. **A beta cohort of 10–20 tutors** with a lifetime discount for feedback →
   case studies with numbers ("minus 2 hours a week, fewer no-shows").

### Legal (RF)

152-FZ: personal data, including minors' → hosting in RF, Roskomnadzor
notification, parental consent (the parent account helps here), offer +
privacy policy. Student data: export/deletion on request. Not scary, but
before public launch, not after.

## Strategic fork: where to start

Two paths, and the recommendation is a hybrid:

- **(a) Validate demand fast:** the current single-tenant Docker already
  deploys per tutor. 5–10 beta instances set up manually (concierge), a
  landing page, pricing conversations. Weeks, not months. Downside: ops
  burden, does not scale.
- **(b) The real product:** multi-tenancy + onboarding + billing. Months of
  work, but without it there is no SaaS to sell.

Hybrid: run the beta on (a) **in parallel** with designing (b), and do not
automate per-instance operations deeply — that work would be thrown away.
First money and case studies appear before the platform is ready, and beta
feedback decides which of items 4–10 to build first.

## Recommended order

Multi-tenancy → non-Telegram notifications → self-booking + homework deadlines
→ packages/cancellations + parent-as-payer → calendar → analytics/AI.
Security debt and 152-FZ run in parallel, before public launch.
