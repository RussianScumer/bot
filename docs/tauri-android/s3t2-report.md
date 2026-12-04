# Slice 3, Task 2 report: notify.rs fan-out hook

- Brief: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/s3t2-plan.md` (`### Task 2` + Global constraints)
- Repo: `/home/ilia/ruststudy/bot`, base HEAD `deca91f`, working tree clean before the task (pre-task `git diff --stat` empty).
- Commit: `be41020` — `notify: push-рассылка из send/send_with/send_photo_with, маршрут из кнопок ls:`
- Status: DONE

## What was implemented

All plan steps, in order, anchored on the quoted code:

1. **Imports** (`src/notify.rs`): `use crate::push;` inserted alphabetically between `models` and
   `storage`; `InlineKeyboardButtonKind` added to the teloxide `types` import.
2. **`push_route` helper** (private, between `send_photo_with` and the `send_materials` doc
   comment): first `CallbackData` button whose data starts with `ls:` → `/lesson/<id>`
   (remainder used verbatim, no numeric parse — per plan Open questions), rows in order,
   buttons left-to-right, other kinds skipped, fallback `"/"`. Code exactly as the plan gives it.
3. **Hook `send`**: `let text = text.into();` + `push::fanout(user_id, &text, "/");` immediately
   after the signature, BEFORE the negative-id comment/early return. `send_message` now receives
   the materialized `String`; Telegram payload identical (existing tests are the regression proof).
4. **Hook `send_with`**: same materialization + `push::fanout(user_id, &text, &push_route(Some(&keyboard)));`
   before the early return; route derived before `.reply_markup(keyboard)` moves the keyboard.
5. **Hook `send_photo_with`**: `push::fanout(user_id, &caption, &push_route(keyboard.as_ref()));`
   before the early return; borrows end before `.caption(caption)` and the `if let Some(keyboard)`
   move. Push body is the caption; the photo is not pushed.
6. **Tests** (appended to the existing `#[cfg(test)] mod tests`, zero edits to existing tests):
   `wait_send` polling helper (500 × 10 ms = 5 s budget, filters `token_claims` entries),
   pure `push_route_from_keyboard` unit test, and exactly ONE `#[tokio::test]`
   `push_fanout_for_web_only_recipients` calling `init_for_tests` — protocol: no-op assertion
   first (empty FCM log), then user/device rows for id −777, then init, then negative-id delivery
   through all three hooked functions with `wait_send` assertions on token/title/body/route,
   final count exactly 3 sends. Test code verbatim from the plan.
7. **`src/push.rs`**: deleted ONLY line 53, the `#[allow(dead_code)]` attribute with its comment.
   `#[cfg(test)]` and the function untouched. No other edit to the file (frozen interface honored;
   no truncation/route-normalization duplicated in notify.rs).

`send_all` and `send_materials` untouched (no hook — `send_all` fans out via `send`;
`send_materials` out of scope). No call sites, `main.rs`, `config.rs`, `web/testing.rs`,
`Cargo.toml`, docs, or secret files touched.

## Tests and gates (command → result)

Run from `/home/ilia/ruststudy/bot`:

1. `cargo build` (forced fresh compile via `touch src/notify.rs` so warnings are re-emitted,
   output captured to `/tmp/opencode/s3t2-build.log`) — **pass**, exit 0.
   Warning gate: `grep "src/push.rs" /tmp/opencode/s3t2-build.log` — **prints nothing** (grep exit 1).
   All push.rs dead-code warnings from Task 1 are gone; `devices_of_user` also dropped out of the
   db.rs never-used list, as the plan predicted. Remaining 18 warnings are pre-existing, in
   `src/callback.rs`, `src/db.rs`, `src/models.rs`, `src/schedule.rs`, `src/service/payments.rs` only.
   Note: my first gate attempt used a wrong redirect (`2>&1 > file` sends stderr to the terminal);
   I redid it with `> file 2>&1` and a forced recompile — the recorded gate above is the correct one.
2. `cargo test notify::` — **pass**: `5 passed; 0 failed; 596 filtered out`
   (`sends_local_file_and_text`, `send_photo_with_uploads_file_and_caption`,
   `web_only_recipients_skip_silently` unchanged; new `push_route_from_keyboard`,
   `push_fanout_for_web_only_recipients`).
3. `cargo test push::` — **pass**: `7 passed; 0 failed; 594 filtered out`, including
   `fanout_without_init_is_noop` (order-independent thanks to the runtime guard).
4. `cargo test --no-run` (fresh, `/tmp/opencode/s3t2-testbuild.log`) — **pass**, exit 0;
   only 4 pre-existing `src/models.rs` dead-code warnings; no push.rs warning, so
   `init_for_tests` is now genuinely used (plan step 7 proof).
5. `cargo test` (full repo gate, `/tmp/opencode/s3t2-fulltest.log`) — **pass**, exit 0:
   `test result: ok. 601 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 14.76s`.

No frontend/Android gates apply (backend-only task). No real network calls in the new tests
(FCM/OAuth stub on localhost; the app bot points at the closed port `http://127.0.0.1:9/`,
so `true` from negative-id calls also proves Telegram was never attempted).

## Files changed

- `src/notify.rs` — +138/−1 (imports, three hooks, `push_route`, test-module imports, `wait_send`,
  two new tests). Existing functions' Telegram logic and existing tests: byte-identical.
- `src/push.rs` — −1 (the `#[allow(dead_code)]` line only).

`git show --stat HEAD` lists exactly these two files. Post-commit `git diff --stat` is empty,
matching the pre-task stat exactly; `git status --porcelain` clean.

## Self-review findings

- Read the full diff before committing: hooks are before the early returns and before the
  keyboard/caption moves; route derivation matches the Global constraint; no double fan-out
  (`send_all` unhooked, final count assertion = 3); comments in Russian, repo style.
- One necessary addition beyond the plan's literal code: two module-level imports in the tests
  module — `use serde_json::Value;` and `use std::sync::{Arc, Mutex};` — because the plan's
  `wait_send` signature references these types but the plan listed only `use super::*;` and
  `use crate::web::testing;` as existing imports. Without them the helper does not compile.
  The combined test keeps its inner `use` statements verbatim (inner scopes shadow the module
  imports; compiles with no warnings).
- The plan's `let text = text.into();` compiled without a type annotation, as predicted; no
  deviation needed.
- Test output pristine: no new warnings in either build profile; no flakiness observed
  (`wait_send` polls, never asserts immediately).

## Concerns / added surface

- None blocking. Added surface: private `push_route` in notify.rs and the test-only `wait_send`
  helper — both required by the brief, no new public interface, no new dependencies, no config.
- Standing risk (documented in the plan, unchanged): the process-wide `OnceLock` means exactly
  one test may call `init_for_tests`; isolation rests on the distinctive id −777. Future tests
  must not register devices for ids 42/−1…−4/−5 in the handle's db, and must not add a second
  init test.
- Pre-existing dead-code warnings in models.rs/db.rs/callback.rs/schedule.rs/payments.rs remain,
  per the brief (not mine to fix).