# Report: Slice 2, Task 1 — devices migration, db helpers, register/unregister endpoints

- Brief: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/s2t1-plan.md` (`### Task 1` + Global constraints)
- Repo: `/home/ilia/ruststudy/bot`, branch `dev`, base `471ab74`
- Commit: `0acb1f9` — `web: push-устройства — таблица devices, регистрация и удаление FCM-токена`
- Status: DONE

## What was implemented

Exactly the brief's Task 1, nothing else:

1. **`migrations/20261204000000_create_devices.sql`** (new) — exact schema from the plan:
   `devices(token TEXT PRIMARY KEY NOT NULL, user_id INTEGER NOT NULL REFERENCES users (id),
   created_at TEXT NOT NULL, updated_at TEXT NOT NULL)` + `CREATE INDEX devices_user_id ON devices (user_id)`.
   Version sorts after `20261203000001`; picked up by `sqlx::migrate!` in `Db::connect`.
2. **`src/db.rs`** — three helpers inserted between `delete_session` and `create_web_login`,
   exact signatures the plan produces for slice 3:
   - `upsert_device(&self, token: &str, user_id: i64, now: DateTime<Utc>) -> Result<()>` —
     `ON CONFLICT(token) DO UPDATE SET user_id = excluded.user_id, updated_at = excluded.updated_at`
     (created_at deliberately NOT updated); binds `now` directly as `DateTime<Utc>`, no hand-formatting.
   - `devices_of_user(&self, user_id: i64) -> Result<Vec<String>>` — raw tokens, `ORDER BY token`.
   - `delete_device(&self, token: &str, user_id: i64) -> Result<()>` — owner-scoped, idempotent.
   Plus db-level test `devices_upsert_move_and_delete` after `sessions_expire_and_delete`.
3. **`src/web/routes/devices.rs`** (new) — `register` (Caller → ApiJson<DeviceBody>, empty-string
   token → `400 BAD_REQUEST`, `now` only from `service::now_utc(&state.config)`, returns bare
   `StatusCode::NO_CONTENT`) and `unregister` (Caller → ApiPath<String>, one `{token}` segment,
   always `204` for an authenticated caller). Extractor order: body last, as `change_password`.
   Five endpoint tests in `#[cfg(test)] mod tests`.
4. **`src/web/routes/mod.rs`** — `pub mod devices;` (alphabetical, after `bookings`) and
   `.route("/devices", post(devices::register))` + `.route("/devices/{token}", delete(devices::unregister))`
   between `/auth/info` and `/me`. CORS inherited from the existing `/api` nest layer — no CORS code added.

Non-goals honored: no push sending, no frontend, no GET/list endpoint, no config/Cargo.toml/CORS
changes, no docs updates, no existing test modified.

## Tests run (command → output)

Focused, in plan order:

1. `cargo test sessions_expire_and_delete` (migration proof; also compiles all new code):
   ```
   warning: `bot` (bin "bot" test) generated 4 warnings   [pre-existing dead-code fields]
   test db::tests::sessions_expire_and_delete ... ok
   test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 591 filtered out
   ```
2. `cargo test devices` (all six new tests):
   ```
   running 6 tests
   test db::tests::devices_upsert_move_and_delete ... ok
   test web::routes::devices::tests::token_moves_between_users ... ok
   test web::routes::devices::tests::bad_body_is_400 ... ok
   test web::routes::devices::tests::delete_owner_scoped_idempotent ... ok
   test web::routes::devices::tests::auth_required ... ok
   test web::routes::devices::tests::register_upsert_any_role ... ok
   test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 586 filtered out
   ```
3. Repo gate, once before commit — `cargo test`:
   ```
   test result: ok. 592 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 14.49s
   ```
   592 = 586 pre-existing (all pass untouched, incl. `unknown_api_path_is_json_404`) + 6 new.
   Output pristine-except-pre-existing: the only warnings are the 4 pre-existing dead-code
   field warnings (`PaymentReminder` etc.), present before this task; not touched.

Not TDD-dispatched (plan gives implementation + proofs, no RED requirement); all proofs green
on first run. No frontend/Android gate applies (backend-only task).

## What the tests pin

- DB: upsert creates one row per token; token move updates `user_id`/`updated_at` while
  `created_at` survives (raw-row assertion `(owner, created, updated) == (2, t1, t2)` via
  `query_as` round-trip — the plan's primary path worked, no fallback needed); FK refusal for
  a nonexistent user; owner-scoped delete leaves чужой row intact; repeated deletes `Ok`.
- Endpoints: any role registers (student 42, tutor via explicit `upsert_user`, parent 55,
  web student id −1 via `create_web_student`); re-register same token keeps one row; two
  tokens listed in sorted order (expected order computed by sorting, not hardcoded); token
  moves between users 42→43; DELETE чужой token → 204 without deleting; owner delete, repeat,
  unknown token → 204; `%3A`-encoded colon in the path decodes and deletes the row; no
  credential → 401 `NO_AUTH`; stranger 777 → 403 `STRANGER`; Bearer session works for POST and
  DELETE; cookie works; bad Bearer → 401 `NO_SESSION` (no cookie fallback); missing field,
  empty-string token, malformed JSON `b"{"`, missing content-type → 400 `BAD_REQUEST`, no rows.

## Files changed (commit 0acb1f9, 4 files, +468)

- `migrations/20261204000000_create_devices.sql` (new)
- `src/db.rs` (+35 helpers, +47 test)
- `src/web/routes/devices.rs` (new, handlers + tests)
- `src/web/routes/mod.rs` (+3 wiring)

## Commit hygiene

Pre-task `git diff --stat` was NOT empty as the dispatch stated: a not-mine, newline-only
change in `docs/ISLANDS_NAV_PROGRESS.md` (adds trailing newline) appeared in the working tree
(recorded to `/tmp/opencode/s2t1-pre-stat.txt` before any edit). It was left untouched and
unstaged; only my four files were `git add`-ed (no mixed hunks existed in them). Post-commit
`git diff --stat` matches the pre-task stat exactly: `docs/ISLANDS_NAV_PROGRESS.md | 2 +-`.

## Self-review findings

- Diff re-read against the plan: schemas, signatures, SQL, route paths, extractor order and
  error texts match exactly; nothing built beyond the brief (no extra modes/config/deps).
- One deliberate micro-addition: three extra test-fixture token constants (`TUTOR_TOKEN`,
  `PARENT_TOKEN`, `WEB_TOKEN`) besides the plan's two, so the tutor/parent/web-student
  registrations in `register_upsert_any_role` don't move each other's rows (the plan says the
  tutor posts "its own token"). Test-only surface; no production impact. Tradeoff: none.
- Verified axum 0.8.9 `Path<String>` single-capture support and percent-decoding in the
  vendored crate source before relying on `ApiPath<String>`; the `%3A` test pins it at runtime.
- No unused-import or dead-code warnings introduced (the explicit `BAD_REQUEST`/`StatusCode`
  test imports legally shadow the `use super::*` glob).

## Concerns / added surface

- None blocking. Added public surface is exactly what the plan produces for slices 3/6:
  three `Db` helpers, two routes, `DeviceBody` (private field). No new dependencies.
- The stray `docs/ISLANDS_NAV_PROGRESS.md` working-tree change predates my edits and remains
  uncommitted for whoever owns it.