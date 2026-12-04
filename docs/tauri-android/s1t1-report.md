# Slice 1, Task 1 — report

**Status:** DONE
**Commit:** `471ab74` `web: Bearer-сессии, токен в теле входа, CORS для tauri.localhost`
**Repo root:** `/home/ilia/ruststudy/bot` (started clean at `b88a8fb`; all hunks mine, one commit)
**Brief:** `s1t1-plan.md` `### Task 1` under its Global constraints.

## What I implemented

Backend-only, exactly the five files the plan names. No frontend, no new endpoints,
no config fields, no migrations, no new crates.

1. **`Cargo.toml`** — `tower-http` features `["fs"]` → `["fs", "cors"]`. `cors = []` in
   tower-http 0.6.11 adds no dependencies; **`Cargo.lock` unchanged** (verified).
2. **`src/web/auth.rs`** — new `pub(crate) fn bearer_session(headers) -> Option<String>`
   immediately after `cookie_session`, mirroring its style: exact case-sensitive prefix
   `"Bearer "`, first matching value, empty token ignored (`.filter(|t| !t.is_empty())`).
   In `authenticate`, the single line `let Some(token) = cookie_session(...)` became
   `bearer_session(&parts.headers).or_else(|| cookie_session(&parts.headers))` after the
   untouched `tma` block. The `NO_SESSION`/`NO_AUTH` text choice, hash lookup, expiry and
   `user_by_id` code below are verbatim. A non-empty invalid/expired Bearer is `Some`, so it
   reaches the existing `.ok_or(ApiError::Unauthorized(NO_SESSION))` → 401, no cookie fallback.
3. **`src/web/routes/auth.rs`** — `logout` selects `bearer_session(...).or_else(|| cookie_session(...))`;
   `delete_session`, error log and the 204 + clearing `Set-Cookie` response unchanged. The four
   login handlers (`telegram`, `link`, `password`, `change_password`) now return
   `(StatusCode::OK, [(SET_COOKIE, session_cookie(&token))], axum::Json(json!({"token": token})))`.
   Element order kept: `session_cookie(&token)` borrows before `json!` moves `token`. The
   `Set-Cookie` string is byte-identical to before. Five doc comments updated (logout + four routes)
   to mention the token in the JSON body. `session_cookie`/`clear_session_cookie` strings untouched.
4. **`src/web/mod.rs`** — one `CorsLayer` on `routes::api()` **before** `.nest("/api", ...)`, never
   the outer router. Origins exactly `https://tauri.localhost` + `http://tauri.localhost`; methods
   `GET, POST, PUT, DELETE, OPTIONS`; headers `Authorization, Content-Type`; `max_age` 86400;
   **no** `allow_credentials`, **no** `expose_headers`. Static files outside `/api` get no CORS.
   No OPTIONS route added (tower-http answers preflight itself).
5. **`src/web/routes/parent.rs`** — test-only: the single login-success assertion in
   `parent_login_password_and_tma` (204 → 200). No production change there.

### Test changes
- Updated all **23** login-success 204 assertions in `src/web/routes/auth.rs` per the plan's table
  (status → 200; where the body was checked empty, replaced with a `{"token": <raw cookie token>}`
  body assertion, using the nearby `token`/`new_token` binding where present). Plus the 1 in parent.rs.
- Left untouched: the logout handler 204, the three logout-test 204/empty assertions, and the
  `DELETE /api/students/{sid}` 204 assertion. `grep -n NO_CONTENT src/web/routes/auth.rs` now shows
  exactly 5 sites: handler :30, logout tests :349/:383/:413, DELETE-students :1621. None in parent.rs.
- Added **7 new tests**: `bearer_login_roles`, `bearer_rejections`, `bearer_precedence`
  (auth.rs, with local `call_auth` helper); `logout_bearer_deletes_session`, `logout_bearer_precedence`
  (routes/auth.rs, with local `call_bearer` helper); `cors_preflight`, `cors_actual_and_other_origins`
  (mod.rs). Unique `testing::app` names per the plan. `tma_precedence` passes untouched.

## Tests run (command → output)

Focused, while iterating (each after its code step):

| Step | Command | Result |
|---|---|---|
| 1 | `cargo check` | Finished; `git diff Cargo.lock` empty |
| 2 | `cargo test web::auth::tests` | **15 passed; 0 failed** (existing, unchanged) |
| 3 | `cargo check` | Finished |
| 3 (expected RED) | `cargo test web::routes::auth::tests::widget_login_tutor` | **FAILED** `left: 200, right: 204` — the intended 204→200 change, fixed in Step 5 |
| 4 | `cargo test web::tests` | **2 passed; 0 failed** (existing, unchanged) |
| 5 | `cargo test web::routes::auth` | **28 passed; 0 failed** |
| 5 | `cargo test web::routes::parent::tests::parent_login_password_and_tma` | **1 passed; 0 failed** |
| 6 | `cargo test web::auth::tests` | **18 passed; 0 failed** (15 + 3 new) |
| 7 | `cargo test web::routes::auth` | **30 passed; 0 failed** (28 + 2 new) |
| 8 | `cargo test web::tests` | **4 passed; 0 failed** (2 + 2 new) |

Repo gate (identical to `make test`), run once before commit:

```
cargo test
test result: ok. 586 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 15.43s
```

Output pristine: the only warnings are pre-existing dead-code field warnings
(`created_at`, `assignment_id`, `series_id`/`paid`/`paid_at`, etc.), unrelated to this change.
No new warnings; no unused-variable warnings in the added code. No frontend gate applies
(no `webapp/` changes); `pnpm build` / Android build belong to later slices.

## Files changed

```
Cargo.toml               |   2 +-
src/web/auth.rs          | 246 ++++++++++++++++++++++++++++++++-
src/web/mod.rs           |  95 +++++++++++++-
src/web/routes/auth.rs   | 218 +++++++++++++++++++++++---------
src/web/routes/parent.rs |   2 +-
5 files changed, 515 insertions(+), 48 deletions(-)
```
`Cargo.lock` unchanged. Post-commit `git diff --stat` empty, `git status --porcelain` clean —
matches the clean pre-task state exactly.

## Self-review findings (read own diff before reporting)

- Credential chain is one `bearer_session(...).or_else(|| cookie_session(...))` after the untouched
  `tma` block; invalid non-empty Bearer does not fall back to cookie (pinned by `bearer_precedence`
  and `bearer_rejections`). Empty `Bearer ` ignored like empty `session=` (pinned, not "fixed").
- Scheme match case-sensitive `"Bearer "`, same style as `"tma "`.
- Login tuples keep `Set-Cookie` byte-identical; borrow-before-move element order preserved.
- CorsLayer on `api()` before nest; no credentials/expose_headers; statics unaffected (pinned by
  `cors_actual_and_other_origins` checking `/assets/app.js` has no allow-origin).
- `bearer_precedence` tma cases send two `Authorization` header values (tma first, Bearer second)
  plus the student cookie, so tma-over-Bearer and bad-tma-no-Bearer-fallback are genuinely exercised
  (`headers.get` returns the first value). This is the only way to have tma + Bearer + cookie present
  at once, matching the plan's bullet; the common cases use the `call_auth` helper.
- No scope creep: no case-insensitive parsing, no OPTIONS route, no frontend edit, no docs.
- Everything in the brief implemented; nothing built that was not asked for.

## Concerns / added surface

- **Added surface:** one feature flag (`tower-http` `cors`), one `pub(crate)` helper
  (`auth::bearer_session`), one `CorsLayer`. Tradeoff: the raw session token now appears in login
  response bodies — the intended native-client contract; it is the same revocable 30-day credential
  the cookie carries, the DB still stores only its SHA-256 hash, and CORS deliberately allows no
  credentials and only the two `tauri.localhost` origins, so no cookie is exposed cross-origin.
- **Behavioral note (intended, pinned):** tower-http intercepts every `OPTIONS` under `/api` as
  preflight and answers 200 even for unknown `/api` paths (instead of the JSON 404). No existing
  route uses OPTIONS, so nothing regresses. Not "fixed" with an OPTIONS route, per the plan.
- No blockers, no unresolved ambiguities. The plan's open questions were answered by its working
  assumptions (logout deletes the Bearer-named session only; no expose-headers; lock unchanged) and
  are pinned by tests.
