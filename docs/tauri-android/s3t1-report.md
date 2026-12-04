# Slice 3, Task 1 — report: FCM HTTP v1 client, config env, startup init

- Brief: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/s3t1-plan.md`
- Repo: `/home/ilia/ruststudy/bot`, branch `dev`
- Commit: `deca91f` `push: FCM HTTP v1 клиент, FCM_SERVICE_ACCOUNT, инициализация при старте` (parent `0acb1f9`)
- Status: DONE_WITH_CONCERNS (concerns are informational, see below; nothing unresolved)

## What was implemented

Everything in `### Task 1` under the plan's Global constraints, nothing else:

1. **Cargo.toml** — `reqwest = { version = "0.11", features = ["json"] }` (default features kept,
   native-tls) and `jsonwebtoken = "9"` after `hex`. Cargo.lock: reqwest stays a **single** entry
   `0.11.27` (unified with teloxide's tree); `jsonwebtoken 9.3.1`, `ring 0.17.14`, `pem 3.0.6`,
   `simple_asn1`, `time`, `num-bigint`, `getrandom 0.2.17`, `untrusted` etc. added. Verified the
   lock diff is purely additive — no existing package version changed or removed.
2. **src/config.rs** — `pub fcm_service_account: Option<PathBuf>` (Russian doc comment) after
   `uploads_dir`; `from_env` entry `read_optional("FCM_SERVICE_ACCOUNT")?.map(PathBuf::from)`
   (unset/empty → `None`).
3. **src/push.rs** (new, 363 lines) — exactly the plan sketch:
   - `pub fn init(path: Option<&Path>, db: Db)` — sync, infallible; no path → one info log;
     load error → one warn log with **only path + error text** (never file contents/private_key);
     success → info log with project_id (non-secret) and `PUSH.set`.
   - `pub fn fanout(user_id: i64, text: &str, route: &str)` — sync, fire-and-forget;
     no-op when `PUSH` unset or no current tokio runtime (`Handle::try_current()` guard);
     negative ids fully supported.
   - `#[cfg(test)] pub(crate) fn init_for_tests(json, oauth_url, fcm_base, db)` — frozen for Task 2.
   - Private `Push::send_to_user`: **char-based truncation to 1000** (`chars().take(1000)`),
     **empty route → "/"**, fixed title "Приложение", device lookup via `Db::devices_of_user`,
     sequential per-token send, owner-scoped `delete_device` only on
     `(404, UNREGISTERED)` / `(400, INVALID_ARGUMENT)` with exact `error.status` match;
     every other error logged only.
   - Private `FcmClient`: service-account JSON parse (`project_id`, `client_email`, `private_key`),
     RS256 JWT (`iss/scope/aud/iat/exp=iat+3600`, scope `…/auth/firebase.messaging`,
     aud = the OAuth endpoint actually posted to), OAuth2 token cached in
     `Arc<tokio::sync::Mutex<Option<CachedToken>>>` until 60 s before expiry (mutex held across
     fetch → one fetch, waiters hit cache), data-only HTTP v1 payload
     `{"message":{"token":…,"data":{"title","body","route"},"android":{"priority":"high"}}}`,
     30 s reqwest timeout, no retry logic.
4. **src/main.rs** — `mod push;` alphabetically between `payment_reminders` and `releases`;
   `push::init(config.fcm_service_account.as_deref(), db.clone());` immediately after
   `Db::connect`, before any spawn, with the non-critical-failure comment.
5. **src/web/testing.rs** — `TEST_RSA_PRIVATE_KEY` / `TEST_RSA_PUBLIC_KEY` (throwaway 2048-bit
   pair generated with the plan's openssl commands into `/tmp/opencode/`, embedded verbatim as
   escaped PEM consts; not a secret), `service_account_json()` (test-project /
   stub@test-project.iam.gserviceaccount.com), and `fcm_stub(log, public_key_pem) -> url::Url`
   mirroring `telegram_stub`'s bind/spawn shape: `/token` verifies the RS256 signature with the
   passed public key + `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`, logs
   `{"token_claims": …}`, returns `stub-access-token` (expires_in 3600);
   `/v1/projects/…/messages:send` logs `{"send", "authorization", "status", "path"}`;
   marker tokens `stub-unregistered`→404 UNREGISTERED, `stub-invalid`→400 INVALID_ARGUMENT,
   `stub-error`→500 INTERNAL, others→200; wrong/missing Bearer→401 UNAUTHENTICATED (logged).
   `fcm_service_account: None,` added to `testing::config()`.
6. **src/web/mod.rs** — `fcm_service_account: None,` in the tests `app()` Config literal.
   Nothing else changed there.
7. **Tests in src/push.rs** — all seven scenarios from plan step 7 (see below). Task 1 tests
   never set `PUSH`; each test has its own temp db (`testing::app("push-<name>")`) and stub server.

## Deviations from the plan (both forced, both mechanical)

1. **16 Config literals, not 2.** The plan claimed exactly two test literals
   (`src/web/testing.rs`, `src/web/mod.rs`). `cargo test --no-run` proved 14 more in
   `src/bot/{commands,duration,homework,lessons,reschedule}.rs` and
   `src/service/{booking,duration,homework,lessons,moving,payments,people,swapping,tests}.rs`.
   Each received only `fcm_service_account: None,` after `uploads_dir` — the same mechanical
   field addition the plan authorizes for the two web literals; **no test semantics changed**.
   (Literals using `..config()` spread, e.g. payments `uploads_config`, needed nothing.)
2. **`#[allow(dead_code)]` on `init_for_tests`** with comment «используется тестами notify
   (задача 2), здесь только объявлен». Task 1 tests must never set `PUSH`, so nothing calls it
   yet; without the allow, the test build gains a new dead-code warning. The attribute becomes
   redundant (harmless) once Task 2 calls it. This is the only added surface beyond the sketch.

## Tests run (command → output)

All from `/home/ilia/ruststudy/bot`. No TDD requirement in the brief; tests written with the
module per plan steps 5–7.

1. `cargo build` → **pass** (32.11 s). Proof of dependency unification: one `reqwest` entry
   `0.11.27` in Cargo.lock; `jsonwebtoken 9.3.1` + `ring 0.17.14` present.
2. `cargo test --no-run` → first run **fail**: 14 × E0063 «missing field `fcm_service_account`»
   (the uncounted literals above). After adding the field to all 14: **pass**, 4 warnings —
   all pre-existing `src/models.rs` dead-code (`created_at` ×2, `assignment_id`,
   `series_id/paid/paid_at/created_at`). Zero warnings from new code in test mode.
3. `cargo test push::` → **pass, 7/7**:
   ```
   test push::tests::fanout_without_init_is_noop ... ok
   test push::tests::send_payload_is_data_only ... ok
   test push::tests::jwt_claims_and_token_cache ... ok
   test push::tests::load_and_init_tolerate_errors ... ok
   test push::tests::truncation_and_default_route ... ok
   test push::tests::invalid_tokens_are_deleted ... ok
   test push::tests::errors_keep_devices ... ok
   test result: ok. 7 passed; 0 failed; 0 ignored; 592 filtered out
   ```
   Coverage per plan: JWT claims (iss/scope/aud/exp−iat=3600) + RS256 verified by the stub +
   one token fetch for two sends; exact data-only payload (no `notification`); invalid-token
   deletion with statuses `[200, 400, 404]` in `ORDER BY token` order and `["good-token"]`
   surviving; 500 keeps the row; closed-port OAuth (`http://127.0.0.1:9/token`) fails softly,
   row kept; `"я".repeat(1500)` → exactly `"я".repeat(1000)` on the wire and empty route → `/`;
   plain-`#[test]` fanout without runtime/init returns silently; `load` Err on missing file and
   on `"not json"`, Ok on valid JSON; `init(None)` / `init(Some(bad))` never panic and never set
   `PUSH` (init is never called with the valid file, per plan).
4. `cargo test notify::` → **pass, 3/3** — existing Telegram semantics untouched.
5. **Full gate** `cargo test` (= `make test`) → **pass**:
   ```
   test result: ok. 599 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 13.59s
   ```
   Output pristine except the 4 pre-existing `src/models.rs` dead-code warnings.

## Files changed (commit deca91f, 21 files, +636/−5)

- New: `src/push.rs`.
- `Cargo.toml`, `Cargo.lock` (additive only).
- `src/config.rs`, `src/main.rs`, `src/web/testing.rs`, `src/web/mod.rs`.
- Field-only additions to 14 test Config literals: `src/bot/commands.rs`, `src/bot/duration.rs`,
  `src/bot/homework.rs`, `src/bot/lessons.rs`, `src/bot/reschedule.rs`, `src/service/booking.rs`,
  `src/service/duration.rs`, `src/service/homework.rs`, `src/service/lessons.rs`,
  `src/service/moving.rs`, `src/service/payments.rs`, `src/service/people.rs`,
  `src/service/swapping.rs`, `src/service/tests.rs`.

## Self-review findings (read own diff before commit)

- Plan prose said statuses «200/404/400» but also «order follows ORDER BY token»; actual sorted
  order is good-token < stub-invalid < stub-unregistered → asserted `[200, 400, 404]`. Correct
  per the ordering rule.
- Verified no secret can reach logs: `load` contexts carry only the path and serde/key-parse
  error text; success log carries project_id only; FCM error bodies logged are server responses.
  `.env` never read or modified; no real service-account material anywhere; embedded RSA pair is
  throwaway test-only.
- `fanout` copies text/route to owned Strings before spawn; `Push: Clone + Send + Sync`
  (reqwest::Client, EncodingKey, Arc<tokio Mutex>, Db pool) so the `OnceLock` static is sound.
- No notify.rs changes, no `ls:` helper, no docs, no retry, no extra modes/config — YAGNI held.
- Pre-task `git diff --stat` was empty (tree clean at `0acb1f9`, verified); post-commit
  `git diff --stat` empty → baseline match. All hunks in the commit are this task's.

## Concerns / notes for Task 2 and the reviewer

1. **Transient `cargo build` warnings:** in the non-test binary, `fanout`/`send_to_user`/
   `FcmClient` internals are dead until Task 2 adds the notify call sites, so `cargo build`
   prints ~9 new dead-code warnings pointing at `src/push.rs`. They disappear when Task 2 lands.
   The repo gate (`cargo test`) is unaffected: test mode exercises everything.
2. **Binding interface delivered as specified:** `push::fanout(i64, &str, &str)` sync;
   `push::init(Option<&Path>, Db)`; `#[cfg(test)] push::init_for_tests(json, oauth_url, fcm_base, db)`;
   `testing::{fcm_stub, service_account_json, TEST_RSA_PRIVATE_KEY, TEST_RSA_PUBLIC_KEY}`.
   Truncation + empty-route normalization live in `Push::send_to_user`; Task 2 must not modify
   `src/push.rs` and must call `init_for_tests` in exactly one test (plan's −777 pattern).
3. The `#[allow(dead_code)]` on `init_for_tests` may be removed by nobody (Task 2 cannot touch
   push.rs); it is harmless once the function is used. Left in place deliberately.