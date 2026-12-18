# Plan: Test suite (SurveyJS) for tutor and students

Task: add tests/quizzes to the tutor platform. The tutor builds tests in a web
builder, assigns them to students or groups (optionally linked to a lesson),
students take them in the webapp powered by SurveyJS, choice questions are
auto-graded and long answers are reviewed by the tutor.

Status: plan agreed with the user, implementation not started.

## Agreed decisions

1. **Test library + lesson link.** Tests are reusable entities in a library,
   not rows attached to a single lesson. An assignment may optionally reference
   a lesson; standalone assignments (no lesson) are allowed.
2. **Three question types**, freely mixed inside one test:
   - single choice — SurveyJS `radiogroup`;
   - multiple choice — SurveyJS `checkbox`;
   - long answer — SurveyJS `comment` plus `file` attachment for big answers.
3. **Custom builder form** (Bootstrap) for the tutor: question text, type
   selector, answer options, mark correct ones. It generates the SurveyJS JSON
   stored in the DB. SurveyJS Survey Creator is NOT used (commercial license);
   only `survey-core` + `survey-vue3-ui` (MIT) are added to the webapp.
4. **Auto + manual grading.** Correct options are marked in the builder;
   choice questions are scored server-side on submit. Text/file answers are
   reviewed by the tutor with a grade and an optional comment.
5. **Attempts: tutor decides per test.** A per-test `allow_retakes` flag:
   single attempt, or unlimited retakes until reviewed. Re-assigning a test
   also grants a fresh attempt.
6. **Group assignment is per student.** Assigning to a group expands into one
   assignment row per selected member (all active members by default, or an
   explicit subset). Every student gets an independent attempt and result.
7. **Bot scope: notifications only.** Students are notified via Telegram on
   assignment (with a webapp deep link) and on review. No new bot commands in
   this iteration. Delivery failures are logged, never block (existing
   `notify` pattern).

## Current architecture (context for the implementer)

- Rust bot (teloxide 0.13) + axum JSON API under `/api` (`src/web/`), Vue 3 +
  Bootstrap 5 mini app (`webapp/`), SQLite (sqlx 0.9, migrations in
  `migrations/` applied on `Db::connect`).
- Auth: Telegram initData signature (`src/web/auth.rs`), extractors `Tutor`,
  `StudentCaller`, `Caller`. Roles: `Role::Tutor` (admin, `config.id`),
  `Role::Student(Student)` (active student), `Role::Stranger`
  (`src/bot/role.rs`).
- Closest existing feature to mirror: **homework**
  (`migrations/20261116000000_create_homework.sql`, `src/service/homework.rs`,
  `src/web/routes/{lessons,my}.rs`): tutor attaches to a lesson, each group
  member submits their own work, DTO counters on `LessonDto`, webapp blocks in
  `LessonView.vue` / `MyView.vue`.
- Groups: `groups`, `group_members`; a lesson belongs to exactly one of
  `student_id` / `group_id` (`Who` in `src/models.rs`). Group recipients come
  from `Db::lesson_recipients`; notifications go through `notify::send_all` /
  `notify::send` (undelivered messages only logged).
- Service refusals: `Refusal::{NotFound, Locked, Invalid, Changed}` map to
  HTTP 404/409/422/409 (`src/service/`, `src/web/error.rs`).
- Webapp conventions: `webapp/src/api.ts` is the only place that talks to the
  server; `types.ts` mirrors the Rust DTOs; hash router with a role guard
  (`router.ts`: student may only visit `my` — must be extended for the new
  student routes); UI texts in Russian; dev auth via
  `webapp/scripts/dev-init-data.mjs` (signs initData with the bot token,
  valid 24 h) and vite proxy `/api` → `http://localhost:8080`.
- Repository conventions: `PROGRESS.md` (state of the project),
  `src/RELEASES.md` (new top entry when a feature ships), tests next to the
  code, Russian comments and UI texts.

## Data model (one new migration)

```sql
-- Reusable test library.
CREATE TABLE tests (
    id            INTEGER PRIMARY KEY NOT NULL,
    title         TEXT NOT NULL,
    -- SurveyJS JSON produced by the builder.
    json          TEXT NOT NULL,
    -- Correct answers for auto-grading: {"q1": "value", "q2": ["a", "b"]}.
    answers       TEXT NOT NULL,
    allow_retakes INTEGER NOT NULL DEFAULT 0 CHECK (allow_retakes IN (0, 1)),
    created_at    TEXT NOT NULL
);

-- One row per student per assignment. Group assignment expands into rows.
-- Snapshot of json+answers at assign time: later edits of the library test
-- never break existing attempts or grading.
CREATE TABLE test_assignments (
    id         INTEGER PRIMARY KEY NOT NULL,
    test_id    INTEGER NOT NULL REFERENCES tests (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    lesson_id  INTEGER REFERENCES lessons (id),   -- NULL = standalone
    json       TEXT NOT NULL,
    answers    TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX test_assignments_student ON test_assignments (student_id);
CREATE INDEX test_assignments_test ON test_assignments (test_id);
CREATE INDEX test_assignments_lesson ON test_assignments (lesson_id);

-- Attempts. With allow_retakes = 0 there is at most one submission per
-- assignment; with 1 the latest submission counts.
CREATE TABLE test_submissions (
    id            INTEGER PRIMARY KEY NOT NULL,
    assignment_id INTEGER NOT NULL REFERENCES test_assignments (id),
    -- SurveyJS data JSON.
    answers       TEXT NOT NULL,
    auto_score    INTEGER,          -- correct choice answers
    auto_total    INTEGER,          -- number of auto-gradable questions
    grade         TEXT,             -- tutor grade, NULL until reviewed
    comment       TEXT,             -- tutor comment
    status        TEXT NOT NULL CHECK (status IN ('submitted', 'reviewed')),
    submitted_at  TEXT NOT NULL,
    reviewed_at   TEXT
);
CREATE INDEX test_submissions_assignment ON test_submissions (assignment_id);

-- Files uploaded while answering (before submit), owned by the student.
CREATE TABLE test_uploads (
    id            INTEGER PRIMARY KEY NOT NULL,
    assignment_id INTEGER NOT NULL REFERENCES test_assignments (id),
    question      TEXT NOT NULL,    -- SurveyJS question name
    filename      TEXT NOT NULL,    -- original name
    mime          TEXT NOT NULL,
    size          INTEGER NOT NULL,
    path          TEXT NOT NULL,    -- random name on disk
    created_at    TEXT NOT NULL
);
CREATE INDEX test_uploads_assignment ON test_uploads (assignment_id);
```

File storage: files are saved to disk under `UPLOADS_DIR` — the SAME config
variable as in `WEB_BROWSER_PLAN.md` (task 5), default `uploads/` locally and
`/data/uploads` in the Docker image (the persistent `/data` volume). Random
stored names; served only to the tutor or the owning student. Limit ~20 MB
per file; allowed types: images, pdf, doc/docx, xls/xlsx, ppt/pptx, zip, txt,
rtf. The SurveyJS `file` question value stores the returned upload id/URL;
the submission keeps it in `answers`.

Disk storage (random names, size cap, streaming delivery with permission
checks) must be ONE shared helper module used by both test uploads and the
browser-plan materials/homework uploads — whichever plan is implemented
first builds it, the other reuses it.

## Backend API

Tutor (`Tutor` extractor):

| Method & path | Purpose |
|---|---|
| `GET /api/tests` | Library list: id, title, question count, assignment count |
| `POST /api/tests` | Create `{title, json, answers, allow_retakes}` |
| `GET /api/tests/{id}` | Full test for editing |
| `PUT /api/tests/{id}` | Update (assignments keep their snapshots) |
| `DELETE /api/tests/{id}` | Refuse (`Refusal::Locked`) if assignments exist |
| `POST /api/tests/{id}/assign` | `{who: {kind, id}, lesson_id?, student_ids?}`; group → selected members (default: all active); creates snapshot rows; notifies students |
| `GET /api/tests/{id}/results` | Assignments + latest submissions per student |
| `GET /api/assignments/{id}` | Assignment detail: answers, files, auto-score, review state |
| `POST /api/assignments/{id}/review` | `{grade, comment}` → status `reviewed`, notify student |
| `DELETE /api/assignments/{id}` | Unassign (refuse if a submission exists) |

Student (`StudentCaller` extractor, ownership checked on every call):

| Method & path | Purpose |
|---|---|
| `GET /api/my/tests` | Own assignments: title, lesson info, status, score |
| `GET /api/assignments/{id}` | Snapshot survey JSON **without correct answers** + own latest submission |
| `POST /api/assignments/{id}/submit` | `{answers}`; server validates required questions, computes auto-score (single = equality, multiple = set equality), enforces the attempt rule |
| `POST /api/assignments/{id}/upload` | Multipart file → `{id, url}` for the SurveyJS `file` question |
| `GET /api/uploads/{id}` | Download; tutor or owning student only |

Lesson integration:

- `LessonDto.tests` counter (tutor: assignments linked to the lesson; student:
  own ones), shown in the lesson card like homework.
- `GET /api/lessons/{id}/tests` — tests assigned to this lesson (tutor: all
  with per-student status; student: own).

Auto-grading is always computed server-side from the assignment snapshot;
client scores are never trusted. Text/file questions are excluded from
`auto_total`.

Bot notifications (no new commands):

- On assign: each student gets "🧪 Назначен тест «title»" with a webapp button
  deep-linking `#/test/{assignmentId}` (pattern: homework `assign_notice`).
- On review: student gets the grade/comment notification.
- Undelivered messages only logged (`notify` pattern).

Tests: Db/service/route tests in the existing style (`cargo test`,
`src/web/testing.rs` helpers: signed initData, temp SQLite, `call`).

## Webapp (Vue 3 + Bootstrap)

New dependencies: `survey-core`, `survey-vue3-ui`. New methods in `api.ts`,
mirrored types in `types.ts`, new routes; the student router guard must allow
the new student routes (`my-tests`, `test-take`) in addition to `my`.

Tutor screens:

- `/tests` — library list: create, edit, assign, results, delete.
- `/tests/new`, `/tests/:id/edit` — **builder**: title, retakes toggle;
  question cards with text input, type selector (single / multiple /
  text+file), options editor with correct-answer marking (radio for single,
  checkboxes for multiple), add/remove/move questions; optional live SurveyJS
  preview. Save → POST/PUT.
- `/tests/:id/assign` — target picker (student or group); for a group, member
  checkboxes (all active preselected); optional lesson link (lessons of that
  student/group); assign button.
- `/tests/:id/results` — per-student rows: status, auto-score, submitted time;
  open a submission → answers with correct/wrong highlights, text answers,
  file links, grade + comment form → review.

Student screens:

- "My lessons" (`MyView.vue`) gets a 🧪 tests section → `/my/tests`: list of
  assignments with status badges (assigned / submitted / reviewed).
- `/test/:assignmentId` — SurveyJS runner with the snapshot JSON; `file`
  questions upload via `onUploadFiles` to the assignment upload endpoint;
  complete → submit → instant choice score + "text answers await review".
  After submit: read-only result; "Retake" button when `allow_retakes`.

Lesson card (`LessonView.vue`): "🧪 Тесты: N" block and a link to the lesson's
tests; tutor can jump to the assign flow with the lesson preselected.

UI texts in Russian, consistent with the rest of the app; Bootstrap components
and Telegram theme variables as in existing views.

## Dev mode in the browser (tutor + student + parent side by side)

Browser dev auth uses a **separate random development bot token** stored in
`webapp/.dev-auth.local` (mode `0600`, git-ignored) together with the tutor
`BOT_DEV_INIT_DATA`. It is never read from the production `../.env` token and
never exposed to client code: Vite's `/api` proxy injects
`Authorization: tma <initData>` only for loopback `Host` values and same-origin
browser requests. In dev-credential mode the proxy strips any incoming
`Authorization` header before injecting; without a dev credential it leaves
incoming auth headers untouched so genuine Telegram `tma` auth still works.
The dev server binds to `127.0.0.1` with a strict port and denies
`.dev-auth.local` along with its `.dev-auth.local.*` and legacy
`..dev-auth.local.*` temporary files (all git-ignored). Vite does not load
`.env*` files (`envDir: false`), so the stale
legacy `webapp/.env.development.local` cannot expose its legacy `VITE_` dev
auth to the client; remove it with `rm webapp/.env.development.local` (it is no
longer read). Browser dev targets require the dev-token backend (`make dev` or
`make dev-backend` with the Bot API stub on `127.0.0.1:8081`); `make backend`
runs production Telegram from `.env` and will not accept dev-signed initData.

1. `make dev` — starts the whole offline stack: Bot API stub, backend on
   **:8080** with the dev token, seed, and the three Vite instances. To run
   pieces separately use `make dev-backend` (starts the stub if needed) plus
   `make tutor` / `make student` / `make parent`; migrations auto-apply and
   `ADMIN_ID` still comes from `.env` as non-secret configuration.
2. Seed script `webapp/scripts/dev-seed.mjs` (`make seed`) — creates 2 dev
   students, a dev group with both, and a dev parent (fake Telegram id 900003,
   «Ольга Dev», linked to both students) plus rich sample data: past lessons
   with attendance marks (incl. a group lesson), homework with submitted works
   and a tutor comment on a work, a test submitted by each child and reviewed
   (grade + comment), feed comments. Past lessons and parent rows are inserted
   directly into SQLite (the booking API refuses past times); everything else
   goes through the API. Re-runnable against a live backend without duplicates.
3. Tutor: `make tutor`, or `pnpm dev:auth` (updates `webapp/.dev-auth.local`
   for `ADMIN_ID`) + `pnpm dev` → **http://localhost:5173**.
4. Student: `make student`, or a second Vite instance with the student's
   server-only signed initData:
   `BOT_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print 900001 Иван) pnpm dev --port 5174 --strictPort`
   → **http://localhost:5174**.
5. Parent: `make parent`, or a third Vite instance with the parent's signed
   initData:
   `BOT_DEV_INIT_DATA=$(node scripts/dev-init-data.mjs --print 900003 Ольга) pnpm dev --port 5175 --strictPort`
   → **http://localhost:5175**.
6. initData lives 24 h — re-run `dev:auth` (or the make target) when the
   session expires.
7. Dev students and the dev parent have fake Telegram ids, so bot notifications
   to them fail silently (logged) — the whole webapp flow remains fully
   testable.

## Relation to WEB_BROWSER_PLAN.md

The two plans are complementary and must stay consistent:

- Browser login (cookie sessions) is handled inside `authenticate()`; the
  `Tutor`/`StudentCaller` extractors stay unchanged, so all test endpoints
  work from a plain browser with no extra work. The `tma` header keeps
  precedence, so the dev-mode initData flow is unaffected.
- Test notification deep links (`#/test/{id}`) survive the browser plan's
  `app.*` → `site.*` redirect because the hash path is preserved.
- Shared infrastructure: `UPLOADS_DIR` config and the disk-storage helper
  (see above). Delivery endpoints stay separate (`/api/uploads/{id}` for
  test files, `/api/files/{id}` for materials/homework) but follow the same
  permission-check pattern.
- Both plans touch `router.ts` (role guard), `stores/session.ts`, `App.vue`,
  `api.ts`, `types.ts`. If the browser plan lands first, the student guard
  allowlist (`my`, `my-tests`, `test-take`) must also keep the `login` route
  reachable without a session; if tests land first, the browser plan extends
  the same guard. No design conflict, only implementation ordering.

## Tasks (implementation order)

1. Migration + Db layer + models (`tests`, `test_assignments`,
   `test_submissions`, `test_uploads`) + Rust unit tests.
2. Service layer: test CRUD, assign (group expansion, snapshots), submit +
   auto-grade, review, upload storage + tests.
3. Web API routes + DTOs + auth guards + API tests.
4. Bot notifications on assign/review.
5. Webapp tutor: builder, assign, results screens.
6. Webapp student: SurveyJS runner, my tests, router guard, lesson card
   integration.
7. Dev tooling (seed script, `--print` flag), launch backend + both vite
   servers for hands-on testing as tutor and student.
8. `PROGRESS.md` update + `src/RELEASES.md` entry per repository convention.