# Islands + top-nav conversion: FINAL snapshot (program complete)

Status: COMPLETE (2026-12-04). All slices implemented, reviewed and approved;
final visual check passed. Commits are local on `dev` — push is left to the user.
This file replaces the 2026-12-03 pause/resume snapshot.

Program: converted the tutor webapp (`webapp/`, Vue 3 + Bootstrap SCSS Telegram
mini-app) to opaque monochrome "islands" and moved role navigation into top
panels (sticky 8-button rail for the tutor, non-sticky panels for student/parent).

## Landed commits (all gates `cd webapp && pnpm build` passed)

Slice 1 — reviewer APPROVED:
- `88fb12c` foundation: main.scss island port, ThemeToggle, WeekView scoped cleanup.
- `b60d64f` WeekView 7-button top panel (inline — later replaced by Task 10).
- `260373b` student MyView/MyTestsView panel.
- `d238d48` parent ParentChildView tabs + rhythm.
- `1acc114` scoped fix: form fields hairline contour (both schemes).

Slice 2 — reviewer APPROVED, zero findings:
- `491cf90` Task 5: FilesBlock/ReceiptUpload insets, SlotPicker island.
- `8a7b08a` Task 6: Students/Groups/Group/Parents/PaymentSettings islands.
- `b115f84` Task 7: Lesson/Book/Move/TestAssign island sections.
- `aa78b45` Task 8: TestBuilder title/retakes + LoginView form islands.

Slice 3A — reviewer APPROVED (1 nit, fixed, re-review APPROVED):
- `bd1da28` Task 9: main.scss §4.15 `.island-nav--sticky` (sticky top
  `env(safe-area-inset-top)`, z 20, 22% bottom contour, 56px right reserve,
  `html scroll-padding-block-start`), §4.10 comment, ThemeToggle offsets 14/28.
- `991e534` Task 10: `RoleNav.vue` (prop-less, internal route.name mapping,
  8 buttons, focusin rail handler without `behavior` key) + WeekView panel as
  first child of `<main>` outside `v-if="week"`.
- `3f8b16d` review nit fix: §4.15 comment cites the historical design artifact
  instead of a dangling `design-system/index.html` path.

Slice 3B — reviewer APPROVED, zero findings:
- `0d1fa36` Task 11: Groups/Group/Parents/PaymentSettings/StudentPayments —
  `<RoleNav />` first child, BackLink nav + import removed.
- `6466e3c` Task 12: Tests/TestBuilder/TestAssign/TestResults/Homework — same
  pattern (TestResults diff exactly the import + nav row; SurveyJS §6 intact).
- `5717f17` Task 13: Lesson/LessonTests/Move — `<RoleNav v-if="session.isTutor" />`
  with `v-else` BackLink branch (MoveView adds the store import); Book unconditional.
- `6fc5f5c` Task 14: StudentsView — panel + two query-param tabs
  «Ученики»/«Приглашение» (ParentChildView pattern, `v-show` wrappers).

Merge context: `f848b31` merged `origin/dev` (payments, homework «ДЗ», security)
into the paused branch before slice 3B; it touched no slice-3A file.

## Reviews and final visual check

Records live in `~/.config/opencode/runs/bot/2026-12-03-islands-nav/`:
`RESUME-NOTE.md`, `slice3-constraints.md` (reconstructed binding constraints),
`slice-a-review.md` / `slice-a-rereview.md`, `slice-b-review.md`,
`visual-check.md`, task plans/reports 11–14, designer/review briefs.

- Slice A: APPROVED; one nit (dangling artifact pointer) fixed in `3f8b16d`;
  scoped re-review APPROVED.
- Slice B: APPROVED, zero findings; per-task conformance + cross-task counts
  (16 RoleNav importers / 6 BackLink importers) verified.
- Final visual check (own dev instances, stub Bot API, no real Telegram
  traffic): tutor smoke 18/18, scheme×width matrix + role screens 12/12.
  Sticky panel top=0 on long week/students in both schemes at 320/430; 22%
  contour; snow only outside islands; ThemeToggle clickable over the panel;
  Book/Move bottom buttons uncovered; keyboard rail scroll; reduced-motion
  instant; student/parent screens visually unchanged (non-sticky panels,
  BackLinks intact). Screenshots: `/tmp/opencode/islands-smoke/`.

## Notes for future work

- The original runs dir (`~/.claude/runs/bot/2026-12-03-islands-nav/`) and the
  OpenDesign artifact (`/home/ilia/open-design/.od/projects/webapp-islands-nav/`)
  no longer exist on this machine. `webapp/src/styles/main.scss` is the single
  design source in the repo (it was the byte-identical artifact port); §4.15
  comments carry the sticky spec. Do not look for the artifact.
- Task 14's tab split is a documented RECONSTRUCTION (original outline lost):
  «Ученики» = payment stats + student list + «Добавить ученика»; «Приглашение» =
  invite form/link + «Ученик без Telegram»; issued-creds block rendered once
  outside both `v-show` wrappers (always below the active tab, so a reset
  password can never be hidden); `v-show` keeps drafts/feeds across switches.
  Rationale in `task-14-plan.md`.
- Binding invariants: student/parent screens (MyView, MyTestsView,
  ParentChildrenView, ParentChildView) and TestTakeView keep non-sticky panels
  and BackLinks; SurveyJS §6 spacing tokens off-limits, surveys get islands only
  via named wrappers; monochrome, radius 4px, no shadows/blur/gradients; tg
  bridge only in main.scss §3; «Записать» un-fills on `book` by design; rail
  `scrollBy` has no `behavior` key (§5 motion owns smoothness).
- Dev data: 16 future dev lessons (Dec 4–6) were booked through the tutor API
  during the visual check and left in `bot.db` for inspection.
- Dev stack for hands-on checks: `make dev-backend` (stub 8081 + backend 8080
  with the dev token from `webapp/.dev-auth.local`, mode 0600) + `pnpm dev:auth`
  then `pnpm dev --port <free>`; student/parent instances via
  `BOT_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print <id> <name>)`.
  Browser dev auth needs the dev-token backend, not `make backend` (production
  Telegram). Never kill the user's 5173–5175 instances.