# Islands + top-nav conversion: progress snapshot and resume guide

Status: paused by user request (2026-12-03); Task 10 was then finished (gate + commit)
and everything pushed to `origin/dev`. Slice 3A (Tasks 9–10) is committed; the slice A
review and slice B (Tasks 11–14) remain. This file is the handoff for continuing later.

Program: convert the tutor webapp (`webapp/`, Vue 3 + Bootstrap SCSS Telegram mini-app)
to opaque monochrome "islands" and move role navigation into top panels. Design source
of truth is the OpenDesign artifact; implementation runs as designer → implementer →
reviewer slices with plans/reports outside the repo.

## Where everything lives

- Plans, outlines, reports, review records, partial-work backups:
  `~/.claude/runs/bot/2026-12-03-islands-nav/`
  (program `outline.md` for slices 1–2, `outline-slice3.md` for slice 3,
  `task-N-plan.md` / `task-N-report.md`, `slice-2-review.md`, `evolution-brief.md`).
- Binding design artifact (evolved, includes sticky-nav spec):
  `/home/ilia/open-design/.od/projects/webapp-islands-nav/index.html`
  and `assets/islands.scss` (full `main.scss` port source).
  Preview: `http://127.0.0.1:7456/api/projects/webapp-islands-nav/raw/index.html`
  (OD daemon needs node v24: `/home/ilia/.nvm/versions/node/v24.19.0/bin/node`;
  system node v22 fails better-sqlite3).
- Single design source in repo: `webapp/src/styles/main.scss` — after Task 9 it is
  byte-identical to the artifact `islands.scss` (empty-diff invariant; keep it).

## Landed commits (all gates `cd webapp && pnpm build` passed)

Slice 1 — reviewer APPROVED:
- `88fb12c` foundation: main.scss island port, ThemeToggle, WeekView scoped cleanup.
- `b60d64f` WeekView 7-button top panel (inline, under h1 — replaced by Task 10).
- `260373b` student MyView/MyTestsView panel.
- `d238d48` parent ParentChildView tabs + rhythm.

Scoped fix:
- `1acc114` form fields hairline contour (`border-color: var(--island-edge)`) —
  user-reported invisible borders in dark theme; fixed in both schemes.

Slice 2 — reviewer APPROVED, zero findings (`slice-2-review.md`):
- `491cf90` Task 5: FilesBlock/ReceiptUpload roots `island island--inset mt-3`,
  SlotPicker root `slots island` (component roots own classes; consumers pass NO class).
- `8a7b08a` Task 6: Students/Groups/Group/Parents/PaymentSettings islands,
  incl. payment-stats island and issued-creds block (dispatcher amendment).
- `b115f84` Task 7: Lesson/Book/Move/TestAssign island sections.
- `aa78b45` Task 8: TestBuilder title/retakes island + LoginView form island
  (TestResults/TestTake zero-edit by design, SurveyJS §6 contract untouched).

Slice 3 (sticky tutor nav + StudentsView tabs), outline `outline-slice3.md`,
tasks 9–14, slice A = 9–10, slice B = 11–14:
- `bd1da28` Task 9: main.scss §4.15 `.island-nav--sticky` (sticky top
  `env(safe-area-inset-top)`, z 20, 22% bottom contour, 56px right reserve,
  `html scroll-padding-block-start`), §4.10 comment, ThemeToggle offsets
  +12→+14 top / +12→+28 right. Diff vs artifact EMPTY.
- `991e534` Task 10: `RoleNav.vue` (prop-less, internal route.name mapping,
  8 buttons, focusin rail handler without `behavior` key) + WeekView panel as
  first child of `<main>` outside `v-if="week"`. **HEAD at pause; pushed to origin/dev.**

## Exact state at pause

- Working tree CLEAN at `991e534` (docs file committed alongside).
- Task 10: Steps 0–3 were completed by the implementer before the user-requested
  stop (files byte-identical to `task-10-plan.md` targets, all structural grep
  proofs passed); the dispatcher then ran Step 4 gate (PASS, only pre-existing
  SurveyJS chunk warning) and Step 6 commit. Step 5 visual smoke SKIPPED (optional).
  See `task-10-report.md` in the runs dir.
- Backups of the pre-commit partial state (historical, no longer needed):
  `~/.claude/runs/bot/2026-12-03-islands-nav/task-10-partial.patch` and
  `task-10-partial-RoleNav.vue`.
- No subagents or automations are running. The OD evolve run finished (succeeded);
  its watcher automation completed and is done.

## How to resume

1. Read `outline-slice3.md` (Global constraints bind every task). Slice A is
   implemented; start with its review.
2. One reviewer over slice A range `aa78b45..991e534` (Tasks 9–10) with the
   sanctioned allowances listed in `outline-slice3.md` (stale artifact rows,
   «Записать» un-fill on book, panel outside v-if, triple 56px reserve,
   no `behavior` key, Task 10 smoke skipped). Record the verdict in the runs dir
   (reviewer is read-only — dispatcher writes the record). Fix wave + scoped
   re-review if findings.
3. Slice B: designers for Tasks 11 → 12 → 13 → 14 IN ORDER, all plans before
   any implementer (plans do NOT exist yet). Then implementers one at a time,
   one reviewer over the slice B range, fix wave, scoped re-review.
   - Task 11: Groups/Group/Parents/PaymentSettings/StudentPayments — `<RoleNav />`
     first child, BackLink nav + import removed.
   - Task 12: Tests/TestBuilder/TestAssign/TestResults/Homework — same pattern.
   - Task 13: Lesson/LessonTests/Move — `<RoleNav v-if="session.isTutor" />` with
     `v-else` BackLink branch (MoveView adds the store import); Book — unconditional.
   - Task 14: StudentsView — panel + two query-param tabs «Ученики»/«Приглашение»
     (ParentChildView pattern; contract in outline Global constraints 7).
4. Final visual check (outline Global constraints 10): long week + students list
   scrolled — panel stuck, 22% contour, snow only in side gaps; ThemeToggle
   clickable over the panel; MainButton on Book/Move uncovered; keyboard rail
   scroll; reduced-motion; both schemes at 320/430; parent/student screens
   visually unchanged.

## Binding traps (do not re-litigate)

- Artifact STALE rows: RoleNav spec «Безопасные зоны» (~index.html 1606) says
  `position: static` — superseded by §4.15, sticky wins. Per-view navigation cells
  (1612–1722) are stale where they conflict with the delta table 1561–1580.
- «Записать» loses its primary fill on `book` (active rule = surface + underline) —
  designed, not a bug.
- RoleNav comments must not contain literals that structural proofs count
  (`island-nav`, `behavior`, `RouterLink`, …) — target texts are pre-cleaned.
- Student/parent screens (MyView, MyTestsView, ParentChildrenView, ParentChildView)
  are UNTOUCHED by slice 3; their panels stay non-sticky, BackLinks stay.
- SurveyJS §6 contract: seven spacing tokens off-limits, utility body/surface
  tokens stay transparent; surveys get islands only via named wrappers.
- No new dependencies; no test infra; Russian comments/UI copy; monochrome,
  radius 4px, no shadows/blur/gradients; tg bridge only in main.scss §3.

## Environment rules

- Dev server `localhost:5173` is the USER's — never kill or restart it.
  `5174`/`5175` are other instances of the same repo — do not kill them either.
  Smoke read-only or start your own instance on a free port and stop only that one.
- Bot API on 8081. Playwright MCP screenshots only under `/tmp/opencode/playwright-mcp`;
  `browser_take_screenshot` requires `scale`; `browser_click` uses `target`.
- Gate per task: `cd webapp && pnpm build` (vue-tsc + vite). One commit per task,
  house message style `webapp: …`.

## User-visible state at pause

- Islands are live on all slice-1/2 screens (week, student, parent, people/finance,
  lesson/booking/assign, test builder, login); form fields have visible hairline
  contours in both themes.
- ThemeToggle sits at its new offsets (14/28) — `bd1da28`.
- WeekView now shows the sticky 8-button panel with «Неделя» first and current
  (`991e534`); it stays visible on scroll and during loading/error.
- Other tutor screens still show BackLink and have no panel yet (slice B);
  StudentsView tabs not yet implemented (Task 14).
