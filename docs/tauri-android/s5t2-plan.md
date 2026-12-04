# Slice 5, Task 2 — google-services conditional gating + build docs

Repo: `/home/ilia/ruststudy/bot`, branch `mobile-app-tauri`, base `5f7381a` (task 1 of this
slice). Plan for one task, W = 2. This is the last task of slice 5.

## Context

Task 1 (`5f7381a`) added the local plugin crate
`webapp/src-tauri/plugins/tauri-plugin-push` and proved that
`cd webapp && pnpm tauri android build --debug --apk --target aarch64` succeeds **without**
`google-services.json`. The plugin's Gradle module already compiles Firebase unconditionally:

- `webapp/src-tauri/plugins/tauri-plugin-push/android/build.gradle.kts:34-35` —
  `implementation(platform("com.google.firebase:firebase-bom:35.2.0"))` and
  `implementation("com.google.firebase:firebase-messaging")` (BOM `35.2.0`, `firebase-messaging`
  `26.0.2`). **Task 2 must not edit this file.** Compiling does not need the Google Services
  plugin; only runtime `FirebaseApp` initialization does.
- `webapp/src-tauri/gen/android/app/src/main/AndroidManifest.xml` already has the deep-link
  filter; no manifest work here.

The tension named in the dispatch: the outline says `gen/android` is committed, while slice 4's
ignore rules exclude some generated Gradle files. Actual committed state (verified with
`git ls-files webapp/src-tauri/gen/android`):

- **Tracked** (edits land in git, survive builds):
  `webapp/src-tauri/gen/android/build.gradle.kts`,
  `webapp/src-tauri/gen/android/app/build.gradle.kts`,
  `webapp/src-tauri/gen/android/settings.gradle`.
- **Ignored / generated on every Android build** (`tauri-build-2.8.0/src/mobile.rs:147`
  `generate_gradle_files`): `webapp/src-tauri/gen/android/tauri.settings.gradle`
  (`gen/android/.gitignore:20`) and `webapp/src-tauri/gen/android/app/tauri.build.gradle.kts`
  (`gen/android/app/.gitignore:4`). These only wire plugin Gradle modules; the gating does not
  belong there and would be overwritten.
- **Ignored secret drop-in** (already, no .gitignore change needed):
  `webapp/src-tauri/gen/android/app/google-services.json`, matched by root `.gitignore:19`
  `/webapp/src-tauri/gen/android/app/google-services.json`. Confirmed absent right now.

`tauri android build` does **not** regenerate the two tracked files:

- `gen/android/build.gradle.kts` is only written by `tauri android init`.
- `gen/android/app/build.gradle.kts` is touched by
  `tauri-cli-2.13.0/src/mobile/android/mod.rs:239` `sync_debug_application_id_suffix` on every
  build, but the function rewrites only the `buildTypes { getByName("debug") { … } }` body and
  only when `bundle.android.debugApplicationIdSuffix` is configured
  (`mod.rs:344-352` returns the block unchanged when there is no suffix). `tauri.conf.json` sets
  no such suffix, so the file is not rewritten. An edit outside the debug block therefore
  persists across builds.

Plugin version choice: `com.google.gms:google-services` **4.6.0** is the current release (Google
Maven metadata `lastUpdated 2026-11-11`), was produced by Gradle `9.0.0`, and its
`GoogleServicesPlugin` uses the modern `com.android.build.api.variant.Variant` /
`androidComponents` API (verified by inspecting the published 4.6.0 jar), so it fits this
project's Gradle 9.9.2 / AGP 9.5.2. Its JSON validation requires
`project_info.project_number`, `project_info.project_id`, a `client` whose
`client_info.android_client_info.package_name` equals the variant applicationId, plus
`client_info.mobilesdk_app_id` and `api_key[].current_key`.

## Approach

Add the plugin classpath to the **tracked root** `gen/android/build.gradle.kts` and apply
`com.google.gms.google-services` conditionally in the **tracked** `gen/android/app/build.gradle.kts`
only when `app/google-services.json` exists. This is the standard Tauri/Gradle pattern (root
`buildscript` classpath is inherited by subprojects, exactly like the AGP/Kotlin classpath lines
already there), it keeps credential-less builds plugin-free, and both edited files are committed
so the gating survives every build. A short `webapp/src-tauri/README.md` records the drop-in path,
that the file is gitignored, that both build modes work, and that `tauri android init` would
regenerate the two Gradle files.

Rejected alternatives, recorded under `Risks`: (a) keeping the gating in the generated
`tauri.settings.gradle` / `app/tauri.build.gradle.kts` — overwritten each build; (b) always
applying the plugin and using `MissingGoogleServicesStrategy.WARN` — the outline pins the
conditional apply and still needs the classpath in credential-less builds.

## Global constraints

These bind every task and the final reviewer. Exact values:

- **API base (native only):** `https://site.vasiavoron.ru`. Constant `API_BASE` exported from
  `webapp/src/native.ts`; browser and Telegram modes keep relative `'/api'` unchanged.
- **Native detection:** `isNative()` = `'__TAURI_INTERNALS__' in window` (Tauri v2 injects
  `__TAURI_INTERNALS__`, not v1's `__TAURI__`). All native-only code lives behind this check and
  uses dynamic `import()` of `@tauri-apps/*` packages so the browser bundle stays unchanged.
- **App origin:** `https://tauri.localhost` — set `app.windows[0].useHttpsScheme: true` in the
  first scaffold commit and never flip it later (flipping moves WebView storage).
- **Auth header:** `Authorization: Bearer <raw 32-char session token>` (the same token the
  `session` cookie carries). Backend `authenticate` (`src/web/auth.rs:228`) checks it after the
  `tma ` prefix and before the cookie; invalid/expired Bearer → 401 with the existing
  `NO_SESSION` text. `tma` precedence over cookie is unchanged. `logout` also accepts Bearer and
  deletes that session.
- **Login responses:** `POST /api/auth/password`, `/api/auth/link`, `/api/auth/telegram`,
  `/api/auth/password/change` change from `204` to `200` with the SAME `Set-Cookie` header plus
  JSON body `{"token": "<raw session token>"}`. Browser behavior is unchanged (cookie still
  set); existing tests asserting 204 are updated in the same task.
- **Token persistence:** `localStorage` key `tutor_session_token`, read/written only through
  helpers in `webapp/src/native.ts`. The Bearer header is sent only in native mode. On logout
  the stored token is cleared; on `change_password` the new token replaces it.
- **CORS:** `tower-http` `CorsLayer` (add feature `cors`) on the `/api` router only:
  allowed origins exactly `https://tauri.localhost` and `http://tauri.localhost`; allowed
  headers `Authorization`, `Content-Type`; methods `GET, POST, PUT, DELETE, OPTIONS`;
  `max_age` 86400; NO `allow_credentials` (token auth, cookies never used cross-origin).
- **Device registration contract:** `POST /api/devices` body `{"token": "<FCM registration
  token>"}` → `204`, authenticated with the existing `Caller` extractor (any role), upsert keyed
  by token (a token moving to another user updates `user_id`). `DELETE /api/devices/{token}`
  → `204`, idempotent, deletes only rows owned by the caller. Table migration
  `migrations/20261204000000_create_devices.sql`:
  `devices(token TEXT PRIMARY KEY NOT NULL, user_id INTEGER NOT NULL REFERENCES users(id),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL)` plus index on `user_id`. Timestamps are
  UTC text without subseconds, like `sessions` (`Config::now` convention).
- **FCM server config:** env `FCM_SERVICE_ACCOUNT` = filesystem path to the Firebase service
  account JSON (contains `project_id`, `client_email`, `private_key`). Optional: unset/empty →
  push disabled, one info log at startup, everything else works. The file is a secret: never
  commit it, never print its contents; on the server it lives under `/data` (existing volume),
  e.g. `FCM_SERVICE_ACCOUNT=/data/fcm-service-account.json`.
- **FCM wire contract:** HTTP v1, `POST https://fcm.googleapis.com/v1/projects/{project_id}/messages:send`
  with `Authorization: Bearer <OAuth2 access token>`; OAuth2 via service-account JWT (RS256,
  `jsonwebtoken` crate), scope `https://www.googleapis.com/auth/firebase.messaging`, audience
  `https://oauth2.googleapis.com/token`, cached until shortly before expiry. Payload is
  DATA-ONLY (no `notification` field):
  `{"message": {"token": "<device token>", "data": {"title": "Приложение", "body": "<message text, truncated to 1000 chars>", "route": "/lesson/123"}, "android": {"priority": "high"}}}`.
  `route` always starts with `/`; default `/`. On FCM `404 UNREGISTERED` or
  `400 INVALID_ARGUMENT` the device row is deleted. All push errors are logged only.
- **Fan-out hook:** inside `notify::send`, `notify::send_with`, `notify::send_photo_with`
  (`send_all` is covered via `send`), BEFORE the negative-user-id early return — web-only
  (negative id) users are exactly the Android password-login users and must receive pushes.
  Fire-and-forget (`tokio::spawn`); the functions' `bool` return values keep meaning Telegram
  delivery only. Route derivation: first keyboard button whose `callback_data` starts with
  `ls:` → `/lesson/<id>`; otherwise `/`. `send_materials` is NOT hooked (confirmed scope).
  Push handle: `src/push.rs` owns a `OnceLock` initialized by `push::init` in `main.rs`;
  uninitialized (tests, push disabled) → no-op.
- **Tauri project:** `webapp/src-tauri`; identifier `ru.vasiavoron.tutor`; productName
  `Приложение` (the site's `<title>`); `frontendDist: "../dist"`, `devUrl: "http://localhost:5173"`,
  `beforeBuildCommand: "pnpm build"` (run from `webapp/`). CLI via `@tauri-apps/cli` devDependency
  (`pnpm tauri …`), no cargo install. `gen/android` is committed; build outputs,
  `local.properties`, keystores and `google-services.json` are gitignored.
- **google-services.json location:** `webapp/src-tauri/gen/android/app/google-services.json`
  (provided by the user later). Gradle applies `com.google.gms.google-services` only when the
  file exists; without it the APK builds and runs, and `get_token` fails gracefully.
- **Deep-link URL contract:** `https://site.vasiavoron.ru/#<route>` where `<route>` is a Vue
  hash route (`/login/<token>`, `/lesson/123`, `/`). Bot link format stays exactly
  `{SITE_URL}/#/login/<token>` (`src/web_login.rs:38` unchanged). Deep-link plugin config:
  `plugins.deep-link.mobile = [{"scheme": ["https"], "host": "site.vasiavoron.ru",
  "pathPrefix": ["/"], "appLink": true}]`. Notification taps use a `PendingIntent` with
  `ACTION_VIEW` and the same URL shape, package-set to our own app. JS handles
  `getCurrent()` (cold start) and `onOpenUrl` (warm) identically: take the fragment after `#`,
  `router.replace` it; empty fragment → home.
- **assetlinks.json:** `webapp/public/.well-known/assetlinks.json` (vite copies `public/` into
  `dist`; the backend already serves it at the site root). Content: relation
  `delegate_permission/common.handle_all_urls`, namespace `android_app`, package_name
  `ru.vasiavoron.tutor`, `sha256_cert_fingerprints: []` until the user supplies the signing
  cert fingerprint. Empty list = App Links unverified = links open in the browser; the app's
  password login still works. Document how to fill it (keytool SHA-256 of the release keystore).
- **Push plugin JS contract (custom local crate `tauri-plugin-push`):** commands
  `invoke('plugin:push|get_token')` → `{token: string}` (rejects when Firebase is not
  configured), `invoke('plugin:push|request_permission')` → `{status: 'granted' | 'denied'}`
  (Android 13+ `POST_NOTIFICATIONS`); event `listen('push://token-refresh')` payload
  `{token: string}`. Capability permission `push:default`. Kotlin: `FirebaseMessagingService`
  posts data-message notifications on channel `default` (created at plugin load, importance
  high), `autoCancel`, small icon = launcher icon; cold-start tokens buffered in
  SharedPreferences like the srod plugin does.
- **File open/save (native):** write the fetched blob to `BaseDirectory.Temp` via
  `@tauri-apps/plugin-fs`, then open with `@tauri-apps/plugin-opener` `openPath`; browser keeps
  `window.open`/anchor download. Uploads (multipart `FormData` fetch) are unchanged — verify on
  device, no code change planned.
- **Gates:** backend `cargo test` (repo gate, `make test`); frontend `cd webapp && pnpm build`
  (runs `vue-tsc --noEmit`); Android `cd webapp && pnpm tauri android build --apk` (debug) must
  succeed WITHOUT `google-services.json` present. Manual device checks are listed in slice 7.
- **Docs:** `PROGRESS.md`, `REPORT.md`, `deploy.md` (env table + Firebase/App Links manual setup
  section) updated in slice 7, following existing conventions. Never commit `.env`, service
  account JSON, or keystores.

### Pins fixed by this plan

- Gradle plugin coordinates: `com.google.gms:google-services:4.6.0` — the only version pinned.
  Add it as a `classpath(...)` line in the **tracked** root `gen/android/build.gradle.kts`.
- Conditional apply goes at the **end** of the **tracked** `gen/android/app/build.gradle.kts`.
- Docs file: **`webapp/src-tauri/README.md`** (new, Russian, matching the repo's
  `PROGRESS.md`/`Makefile` doc language), short: drop-in path, gitignored, both build modes.
- No `.gitignore` change: `webapp/src-tauri/gen/android/app/google-services.json` is already
  ignored by root `.gitignore:19`.
- No edits to: the plugin crate (including its `firebase-bom:35.2.0` build file),
  `tauri.conf.json`, `settings.gradle`, the generated `tauri.settings.gradle` /
  `app/tauri.build.gradle.kts`, app manifest, `MainActivity.kt`, JS or backend. No
  `pnpm tauri android init`.
- Sample credentials file used only for the gate (exact content in Task 1, step 5), never
  committed and deleted before the commit.

### Task 1: google-services conditional gating + build docs

#### Goal

Both build modes work from a clean checkout of the tracked files:

1. Without `webapp/src-tauri/gen/android/app/google-services.json`:
   `cd /home/ilia/ruststudy/bot/webapp && pnpm tauri android build --debug --apk --target aarch64`
   → `BUILD SUCCESSFUL`, APK at
   `webapp/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk`,
   and no Google Services Gradle task ran.
2. With a syntactically valid sample `google-services.json` at that path: the same command is
   green, Gradle runs `processUniversalDebugGoogleServices`, and the generated resources contain
   `google_app_id`, `gcm_defaultSenderId`, `project_id`, `google_api_key` from the sample file.
   The sample is then deleted, never committed.

`webapp/src-tauri/README.md` documents the drop-in path, that the file is gitignored, and that
both modes build.

Non-goals: no real Firebase credentials, no runtime/device check, no FCM token test, no release
signing, no `tauri android init`, no changes to the plugin's `firebase-bom` or to any Kotlin/Rust
source, no frontend/backend change, no `.gitignore` change.

#### Files

Edit (both are tracked in git — `git ls-files` proves it):

- `/home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/build.gradle.kts` — add one classpath
  line.
- `/home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/build.gradle.kts` — append the
  conditional `apply(plugin = …)`.

Create:

- `/home/ilia/ruststudy/bot/webapp/src-tauri/README.md` — short build/credentials note.

Temporary, created only during the gate and deleted before the commit (never staged):

- `/home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/google-services.json` — the sample
  from step 5.

Reuse (read, do not edit):
`/home/ilia/ruststudy/bot/webapp/src-tauri/plugins/tauri-plugin-push/android/build.gradle.kts`
(its `firebase-bom:35.2.0` is what makes `firebase-messaging` compile without the JSON).

#### Interfaces

Consumes from task 1 (`5f7381a`): the plugin module's unconditional `firebase-messaging`
dependency; the two tracked Gradle files unchanged since `dd42cc9`; the already-working
`pnpm tauri android build --debug --apk --target aarch64` command.

Produces for slice 6/7 and the reviewer:

- Applying `com.google.gms.google-services` is decided solely by the existence of
  `gen/android/app/google-services.json`; nothing else changed.
- The exact drop-in path `webapp/src-tauri/gen/android/app/google-services.json`, gitignored.
- The contract that a supplied JSON must contain a client with
  `client_info.android_client_info.package_name = "ru.vasiavoron.tutor"` (the debug
  applicationId has no suffix).
- `webapp/src-tauri/README.md` as the place a developer reads before adding Firebase
  credentials.

#### Steps

1. **Preflight.** From `/home/ilia/ruststudy/bot`:

   ```sh
   git status --short          # empty
   git ls-files webapp/src-tauri/gen/android/build.gradle.kts \
                webapp/src-tauri/gen/android/app/build.gradle.kts   # both listed
   test ! -f webapp/src-tauri/gen/android/app/google-services.json  # absent
   git check-ignore -v webapp/src-tauri/gen/android/app/google-services.json
   ```

   The last command must print `.gitignore:19:/webapp/src-tauri/gen/android/app/google-services.json`.

2. **Root classpath.** In
   `/home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/build.gradle.kts`, inside the existing
   `buildscript { dependencies { … } }`, add one line after the Kotlin plugin line so the block
   reads:

   ```kotlin
   buildscript {
       repositories {
           google()
           mavenCentral()
       }
       dependencies {
           classpath("com.android.tools.build:gradle:9.5.2")
           classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.2.10")
           classpath("com.google.gms:google-services:4.6.0")
       }
   }
   ```

   Change nothing else in the file. Proof: `git diff -- webapp/src-tauri/gen/android/build.gradle.kts`
   shows exactly one added line.

3. **Conditional apply.** In
   `/home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/build.gradle.kts`, append at the
   very end, after the existing `apply(from = file("tauri.build.gradle.kts"))` line:

   ```kotlin
   if (file("google-services.json").exists()) {
       apply(plugin = "com.google.gms.google-services")
   }
   ```

   `file("google-services.json")` resolves against the app project directory
   (`gen/android/app`), which is the documented drop-in folder. Do not move the block inside
   `android { }` or into the `plugins { }` block. Proof: `tail -5` shows the three new lines;
   the debug `buildTypes` block is untouched (so the CLI's rewrite check stays a no-op).

4. **No-credentials gate.** Run the build **without** the JSON and prove the plugin did not run.
   It is long (Rust/Gradle incremental; allow 10–30 minutes): run in the background, redirect
   output to `/tmp/opencode/gs-off.log`, poll rather than lowering the timeout.

   ```sh
   test ! -f /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/google-services.json
   cd /home/ilia/ruststudy/bot/webapp && pnpm tauri android build --debug --apk --target aarch64
   ```

   Expected: `Finished 1 APK at: …/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk`
   and `BUILD SUCCESSFUL`; `grep -c "GoogleServices" /tmp/opencode/gs-off.log` is `0`.

5. **Sample credential file.** Create
   `/home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/google-services.json` with exactly
   this content (invented values, valid structure, no real credentials):

   ```json
   {
     "project_info": {
       "project_number": "123456789012",
       "project_id": "tutor-build-check",
       "storage_bucket": "tutor-build-check.appspot.com"
     },
     "client": [
       {
         "client_info": {
           "mobilesdk_app_id": "1:123456789012:android:0123456789abcdef",
           "android_client_info": {
             "package_name": "ru.vasiavoron.tutor"
           }
         },
         "oauth_client": [],
         "api_key": [
           {
             "current_key": "AIzaSyDummyKeyForBuildVerificationOnly1"
           }
         ],
         "services": {
           "appinvite_service": {
             "other_platform_oauth_client": []
           }
         }
       }
     ],
     "configuration_version": "1"
   }
   ```

   `package_name` must stay exactly `ru.vasiavoron.tutor`; the debug build has no
   `applicationIdSuffix`. Proof of ignore status and that git does not see it:

   ```sh
   git check-ignore -v webapp/src-tauri/gen/android/app/google-services.json
   git status --short            # must NOT list google-services.json
   ```

6. **With-credentials gate.** Same command with the file present (background,
   `/tmp/opencode/gs-on.log`):

   ```sh
   cd /home/ilia/ruststudy/bot/webapp && pnpm tauri android build --debug --apk --target aarch64
   ```

   Expected: `BUILD SUCCESSFUL`, APK path as in step 4. Proof that the plugin actually ran and
   generated resources:

   ```sh
   grep -E "processUniversalDebugGoogleServices|GoogleServices" /tmp/opencode/gs-on.log
   find /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/build/generated \
        -type f -name values.xml | xargs grep -l "google_app_id"
   grep -rhoE '<string name="(google_app_id|gcm_defaultSenderId|project_id|google_api_key)"[^>]*>[^<]*' \
        /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/build/generated
   ```

   Expected values in the generated XML: `1:123456789012:android:0123456789abcdef`,
   `123456789012`, `tutor-build-check`, `AIzaSyDummyKeyForBuildVerificationOnly1`.

   If the task did not run even though the file exists, the Gradle **configuration cache** (on in
   `gen/android/gradle.properties`) kept a stale entry: delete
   `webapp/src-tauri/gen/android/.gradle/configuration-cache` (build output, gitignored), rerun
   once, and record it. Do not edit `gradle.properties`.

7. **Delete the sample and re-run.** Remove the file (never `git add` it, never `git add -f`) and
   build once more without it (background, `/tmp/opencode/gs-off2.log`):

   ```sh
   rm /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/google-services.json
   test ! -f /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/google-services.json
   cd /home/ilia/ruststudy/bot/webapp && pnpm tauri android build --debug --apk --target aarch64
   ```

   Expected: green again; `grep -c "GoogleServices" /tmp/opencode/gs-off2.log` is `0` (stale
   files under `build/generated` from step 6 are irrelevant — the plugin is not applied, so that
   source dir is not registered).

8. **README.** Create `/home/ilia/ruststudy/bot/webapp/src-tauri/README.md`, short (about
   15–20 lines), Russian, exact facts:

   ```markdown
   # Android-оболочка (`webapp/src-tauri`)

   Debug-APK собирается с Firebase-кредами и без них:

       cd webapp && pnpm tauri android build --debug --apk --target aarch64
   (то же — `make android-build` из корня репозитория).

   ## `google-services.json`

   - Положить сюда: `webapp/src-tauri/gen/android/app/google-services.json`.
     Файл в `.gitignore` — не коммитить.
   - Если файл есть, `gen/android/app/build.gradle.kts` подключает Gradle-плагин
     `com.google.gms.google-services` (`4.6.0`, classpath в `gen/android/build.gradle.kts`).
     Без файла плагин не применяется: APK собирается, `get_token` отклоняется с
     `Firebase not configured`.
   - `client_info.android_client_info.package_name` в файле — `ru.vasiavoron.tutor`.
   - Оба `build.gradle.kts` закоммичены; правки переживают обычные сборки. Повторный
     `tauri android init` перегенерирует их — после него эти две правки нужно внести заново.
   ```

9. **Tree hygiene and commit.** From `/home/ilia/ruststudy/bot`:

   ```sh
   git status --short
   git diff --stat
   ```

   Only these paths may appear: `webapp/src-tauri/gen/android/build.gradle.kts`,
   `webapp/src-tauri/gen/android/app/build.gradle.kts`, `webapp/src-tauri/README.md`. Nothing
   under `build/`, `target/` or the deleted `google-services.json`. Commit as one commit, e.g.
   `android: условное подключение google-services и заметки по сборке`.

#### Tests and gates

Run in this order (focused first):

1. `cd /home/ilia/ruststudy/bot/webapp && pnpm build` — frontend gate (`vue-tsc --noEmit`);
   must stay green, no frontend files changed.
2. `test ! -f /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/google-services.json`
   then
   `cd /home/ilia/ruststudy/bot/webapp && pnpm tauri android build --debug --apk --target aarch64`
   — the required no-credentials gate (step 4).
3. Sample-JSON build from step 6 with the `processUniversalDebugGoogleServices` + generated
   `values.xml` proofs; then delete the file and re-run the no-credentials gate (step 7).
4. `cd /home/ilia/ruststudy/bot && make test` — repo gate (`cargo test`); this task touches no
   Rust/backend file, so it must stay at the task-1 result (`601 passed; 0 failed; 0 ignored`).
5. `git check-ignore -v webapp/src-tauri/gen/android/app/google-services.json` and
   `git status --short` — the secret path is ignored and absent from the tree.

## Risks

- **google-services 4.6.0 vs AGP 9.5.2.** 4.6.0 was built with Gradle 9.0.0 and uses the modern
  `com.android.build.api.variant` API, so it is expected to configure cleanly. If Gradle fails at
  configuration time, capture the exact error and stop: 4.6.0 is the newest published version and
  generating `values.xml` by hand is not acceptable. Do not downgrade to 4.4.x (old AGP API,
  likely incompatible with AGP 9).
- **Gradle configuration cache.** `gen/android/gradle.properties` has
  `org.gradle.configuration-cache=true`. Gradle 9 records the `File.exists()` check as a
  configuration input, so creating/removing the JSON should invalidate; if step 6 shows no task,
  delete the gitignored `.gradle/configuration-cache` and retry. Never disable the cache in a
  tracked file for this.
- **`tauri android init` regenerates `build.gradle.kts`.** Both edited files are init output.
  Running init again would drop the classpath and the conditional apply; the README says so. Do
  not run init in this task.
- **`sync_debug_application_id_suffix`** rewrites `app/build.gradle.kts` on every build only when
  a debug applicationId suffix is configured; with none it returns the file unchanged. Do not add
  `bundle.android.debugApplicationIdSuffix` to `tauri.conf.json`: it changes the debug
  applicationId and would require a second client (`…tutor.debug`) in every
  `google-services.json`.
- **Large long build.** `pnpm tauri android build` rebuilds the frontend (`beforeBuildCommand`)
  and the Rust aarch64 target; use the background mode of the shell and poll the log. A failed
  Gradle daemon download is not a plan defect — rerun once.
- **Rejected:** putting the conditional in the generated `tauri.settings.gradle` /
  `app/tauri.build.gradle.kts` (overwritten by every build); always applying the plugin with
  `MissingGoogleServicesStrategy.WARN` (outline pins conditional apply, and credential-less
  builds should not load the plugin at all); adding
  `[package.metadata.android] project-dependencies` to `Cargo.toml` (would survive re-init for
  the classpath only, while the conditional apply would still be lost, and it is outside this
  task's files).

## Open questions

- **README language.** Assumption: Russian, matching `PROGRESS.md` and `Makefile` comments; the
  task only requires the four facts, not a specific language.
- **Sample JSON values.** Assumption: invented project number/id/key are fine because only
  Gradle-time structure validation matters; the file is deleted before the commit and the real
  values arrive from the user later.
- **Plugin version pin location.** Assumption: a direct `classpath(...)` line in the tracked root
  file is enough; no `pluginManagement`/`plugins {}` block is added because the project resolves
  AGP/Kotlin the same way and `settings.gradle` has no Plugin-Portal/gmaven plugin repository.