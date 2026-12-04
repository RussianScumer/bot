# Plan — Slice 4 / Task 1: Tauri v2 Android shell

Repo root: `/home/ilia/ruststudy/bot`. Outline: `/home/ilia/.claude/runs/bot/2026-12-04-tauri-android/outline.md`
(§ Slice 4). This is the only task of the slice (W5).

## Context

Backend slices 1–3 are committed at `be41020` (Bearer auth, `devices`, FCM fan-out); they are not
touched here. The repo has a Vue 3 + vite frontend in `webapp/` (pnpm 10.28.1, `pnpm build` =
`vue-tsc --noEmit && vite build` → `webapp/dist`), no `webapp/public/` directory yet, and a root
`.gitignore` that already ignores `/webapp/node_modules/`, `/webapp/dist/`, `/target`, `.env`.

This task creates the Tauri v2 project that will later host the native webapp: `webapp/src-tauri`
with `identifier = ru.vasiavoron.tutor`, `productName = Приложение`, `frontendDist = ../dist`,
`devUrl = http://localhost:5173`, `useHttpsScheme = true`, the deep-link plugin configured for App
Links on `site.vasiavoron.ru`, a committed `gen/android` Android Studio project, a placeholder
launcher icon, and a placeholder `/.well-known/assetlinks.json` that the production Docker image
must actually ship (the webapp Docker stage copies only named paths, so it needs one added `COPY`).

Verified environment facts this plan relies on:

- `tauri-cli 2.13.0` is installed globally, but the slice decision stands: use the npm CLI
  `@tauri-apps/cli@2.13.0` via a `pnpm tauri` script. crates `tauri 2.13.0`, `tauri-build 2.8.0`,
  `tauri-plugin-deep-link 2.6.3`; npm `@tauri-apps/api 2.13.0`,
  `@tauri-apps/plugin-deep-link 2.6.3`.
- In the 2.13.0 config schema `useHttpsScheme` is a field of **`WindowConfig`**, i.e.
  `app.windows[0].useHttpsScheme` — that is the correct location (JSON path
  `/definitions/WindowConfig/properties/useHttpsScheme` in the CLI's `config.schema.json`). Do not
  move it to `app` and do not use `androidTauriProtocolHostname`.
- The deep-link iOS/Android intent filters are **written by the plugin's build script at Rust
  build time** (`tauri-plugin::mobile::update_android_manifest` → rewrites
  `gen/android/app/src/main/AndroidManifest.xml`), so the filter appears only after the first
  `pnpm tauri android build`, and the modified manifest must be committed.
- `tauri-cli 2.13` expects NDK `29.0.13846066` (`src/mobile/android/mod.rs:53` constant) but picks
  the highest NDK under `$ANDROID_HOME/ndk`, which on this host is 30.0.16248370. NDK 30 is newer
  than the CLI expects; there is a documented fallback below.
- `tauri icon` writes Android mipmaps into `gen/android/app/src/main/res/` **only if that directory
  already exists**; otherwise it writes `icons/android/`. Therefore `android init` must run
  **before** `tauri icon`.
- `ANDROID_HOME=/home/ilia/Android/Sdk`, `NDK_HOME=/home/ilia/Android/Sdk/ndk/30.0.16248370`,
  `JAVA_HOME=/usr/lib/jvm/java-21-openjdk`, Java 21, all four Android Rust targets installed,
  SDK platforms through `android-37.0`, Gradle wrapper 9.6.1 from the generated project.
- ImageMagick and node exist, but the placeholder icon is produced from a **checked-in SVG** with
  `pnpm tauri icon` — no extra tooling, no new dependency.

## Approach

Hand-write the five Tauri project files plus a `.gitignore` and an `app-icon.svg` under
`webapp/src-tauri` (deterministic content, no interactive `tauri init`), install the npm CLI and
API packages, run `pnpm tauri android init --ci` once to generate `gen/android`, then let
`pnpm tauri icon` stamp the placeholder icon into both `icons/` and the generated mipmaps. Register
`tauri_plugin_deep_link` in `lib.rs` and put the App Links entry in `plugins.deep-link.mobile` so
the plugin's build script injects the intent filter during the first APK build. Ship the
placeholder `assetlinks.json` through vite's `public/` and teach the Docker webapp stage to copy
`public/`. Add `android-dev` / `android-build` Make targets and gitignore only build outputs,
local config, keystores and `google-services.json` so that `gen/android` itself is committed.

This is the smallest fit: it uses the CLI's own generator for the ~70 generated Android files
instead of inventing them, and every later slice only edits files this task creates.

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

## Task 1: Scaffold `src-tauri`, generate and commit `gen/android`, deep-link config, assetlinks

### Goal

After this task a fresh checkout can build an Android debug APK with one command, the generated
`AndroidManifest.xml` contains the verified App Link intent filter for
`https://site.vasiavoron.ru`, `webapp/dist/.well-known/assetlinks.json` exists after
`pnpm build`, and the committed `gen/android` project is complete except for generated build
outputs and local secrets.

Acceptance:

1. `cd webapp && pnpm tauri --version` prints `tauri-cli 2.13.0` from the local devDependency.
2. `cd webapp && pnpm tauri android build --debug --apk --target aarch64` exits 0 and leaves an
   APK under `webapp/src-tauri/gen/android/app/build/outputs/apk/`.
3. `webapp/src-tauri/gen/android/app/src/main/AndroidManifest.xml` contains the auto-generated
   block `<!-- DEEP LINK PLUGIN. AUTO-GENERATED. DO NOT REMOVE. -->` with
   `android:autoVerify="true"`, `android:scheme="https"`, `android:host="site.vasiavoron.ru"`,
   `android:pathPrefix="/"`.
4. `webapp/src-tauri/gen/android/app/google-services.json` does not exist and is ignored by git.
5. Everything under `webapp/src-tauri` except the ignored paths listed below is committed in one
   commit, including `Cargo.lock`, `icons/**` and `gen/android/gradle/wrapper/gradle-wrapper.jar`.

Non-goals: no `webapp/src/**` changes, no backend changes, no push plugin (slice 5), no JS deep-link
handler or `native.ts` (slice 6), no docs update (slice 7), no release signing, no
`assetlinks.json` fingerprints (the user supplies them later).

### Files

Edit:

- `webapp/package.json` — add `@tauri-apps/api` 2.13.0 and `@tauri-apps/plugin-deep-link` 2.6.3 to
  `dependencies`, `@tauri-apps/cli` 2.13.0 to `devDependencies`, and the script `"tauri": "tauri"`.
- `webapp/pnpm-lock.yaml` — regenerated by `pnpm install` (commit it).
- `.gitignore` (root) — Tauri/Android ignore block (exact lines below).
- `Dockerfile` — add `COPY webapp/public ./public` to the `webapp` stage so `assetlinks.json`
  reaches the production `dist`.
- `Makefile` — add `android-dev` and `android-build` targets and extend `.PHONY`.

Create:

- `webapp/src-tauri/Cargo.toml`
- `webapp/src-tauri/Cargo.lock` (generated by `cargo metadata` during `android init`, committed)
- `webapp/src-tauri/build.rs`
- `webapp/src-tauri/tauri.conf.json`
- `webapp/src-tauri/capabilities/default.json`
- `webapp/src-tauri/src/lib.rs`
- `webapp/src-tauri/src/main.rs`
- `webapp/src-tauri/.gitignore`
- `webapp/src-tauri/app-icon.svg`
- `webapp/src-tauri/icons/**` (generated by `pnpm tauri icon`, committed)
- `webapp/src-tauri/gen/**` (generated by `pnpm tauri android init` + first build; commit the
  non-ignored subset, including the rewritten `AndroidManifest.xml`)
- `webapp/public/.well-known/assetlinks.json`

Reuse, do not reinvent: the CLI generator itself (`pnpm tauri android init`), `pnpm tauri icon`,
`pnpm tauri android build`; existing Makefile variable/target style; root `.gitignore` style
(`/webapp/…` paths).

### Interfaces

Consumes nothing from earlier tasks (first slice in `webapp/`). Produces, for later slices:

- `webapp/src-tauri/tauri.conf.json` — `identifier`, `productName`, `build.*`, `app.windows[0]`
  (`useHttpsScheme: true`), `bundle.icon`, `plugins.deep-link.mobile`. Slice 5 appends
  `plugins.push` if needed and edits capabilities; slice 7 adds fs/opener deps. Never re-run
  `android init`.
- `webapp/src-tauri/capabilities/default.json` — `permissions: ["core:default", "deep-link:default"]`;
  slice 5 adds `"push:default"`, slice 7 adds fs/opener permissions.
- `webapp/src-tauri/src/lib.rs` — plugin registration point; slice 5 adds
  `.plugin(tauri_plugin_push::init())`.
- `webapp/src-tauri/Cargo.toml` — `tauri 2.13.0`, `tauri-build 2.8.0`,
  `tauri-plugin-deep-link 2.6.3`; slice 5 adds the path dependency.
- npm packages already installed for slice 6: `@tauri-apps/api@2.13.0`,
  `@tauri-apps/plugin-deep-link@2.6.3`. Slice 6 imports `getCurrent`/`onOpenUrl` from the latter.
- Makefile targets `android-dev` (device debug run) and `android-build` (debug APK, all ABIs);
  `pnpm tauri …` is the only CLI entry point used by later tasks.
- `gen/android` committed with `app/build.gradle.kts`, `build.gradle.kts`, `settings.gradle`,
  `buildSrc/**`, `app/src/main/**` — slice 5 edits the two `build.gradle.kts` files and the
  capability file, and adds `plugins/tauri-plugin-push`.

### Steps

All commands run from the repo root `/home/ilia/ruststudy/bot` unless the command itself starts
with `cd webapp && …`. Every proof path is repo-root-relative (`webapp/src-tauri/…`).

1. **Preflight.** From `/home/ilia/ruststudy/bot` run `git status --short` (must be empty) and
   `echo $ANDROID_HOME $NDK_HOME $JAVA_HOME` (must print the SDK, NDK 30 and Java 21 paths
   listed in Context). Proof: no uncommitted files; env non-empty.

2. **`webapp/package.json`.** Set the file to exactly (order as shown; keep the existing
   `packageManager` and `engines`):
   ```json
   {
     "name": "tutor-webapp",
     "private": true,
     "version": "0.0.0",
     "type": "module",
     "engines": {
       "node": ">=22.12.0"
     },
     "packageManager": "pnpm@10.28.1",
     "scripts": {
       "dev": "vite",
       "dev:auth": "node scripts/dev-init-data.mjs",
       "build": "vue-tsc --noEmit && vite build",
       "preview": "vite preview",
       "tauri": "tauri"
     },
     "dependencies": {
       "@tauri-apps/api": "2.13.0",
       "@tauri-apps/plugin-deep-link": "2.6.3",
       "bootstrap": "^5.3.8",
       "bootstrap-icons": "^1.13.1",
       "pinia": "^3.0.4",
       "survey-core": "^3.2.6",
       "survey-vue3-ui": "^3.2.6",
       "vue": "^3.5.44",
       "vue-router": "^4.6.4"
     },
     "devDependencies": {
       "@tauri-apps/cli": "2.13.0",
       "@types/telegram-web-app": "^10.1.0",
       "@vitejs/plugin-vue": "^6.0.10",
       "@vue/tsconfig": "^0.9.1",
       "sass-embedded": "^1.108.2",
       "typescript": "~5.9.3",
       "vite": "^8.3.5",
       "vue-tsc": "^3.3.14"
     }
   }
   ```
   Then `cd webapp && pnpm install`. Proof: `pnpm tauri --version` prints `tauri-cli 2.13.0`;
   `git diff --stat webapp/pnpm-lock.yaml` is non-empty; `pnpm tauri --version` must come from
   `node_modules/.bin` (the script guarantees this — do not use `cargo tauri`).

3. **Create `webapp/src-tauri/Cargo.toml`** with exactly:
   ```toml
   [package]
   name = "tutor"
   version = "0.1.0"
   description = "Tutor Android app"
   edition = "2024"
   rust-version = "1.92"

   [lib]
   name = "tutor_lib"
   crate-type = ["staticlib", "cdylib", "rlib"]

   [build-dependencies]
   tauri-build = { version = "2.8.0", features = [] }

   [dependencies]
   tauri = { version = "2.13.0", features = [] }
   tauri-plugin-deep-link = "2.6.3"
   ```
   The Cargo package name is `tutor`, so the generated Android theme is `Theme.tutor`; the
   product/branding name stays in `tauri.conf.json` as `Приложение`.

4. **Create `webapp/src-tauri/build.rs`**:
   ```rust
   fn main() {
       tauri_build::build()
   }
   ```

5. **Create `webapp/src-tauri/src/lib.rs`**:
   ```rust
   #[cfg_attr(mobile, tauri::mobile_entry_point)]
   pub fn run() {
       tauri::Builder::default()
           .plugin(tauri_plugin_deep_link::init())
           .run(tauri::generate_context!())
           .expect("error while running tauri application");
   }
   ```

6. **Create `webapp/src-tauri/src/main.rs`**:
   ```rust
   // Prevents an additional console window on Windows in release, DO NOT REMOVE!!
   #![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

   fn main() {
       tutor_lib::run();
   }
   ```

7. **Create `webapp/src-tauri/tauri.conf.json`** with exactly:
   ```json
   {
     "$schema": "https://schema.tauri.app/config/2",
     "productName": "Приложение",
     "version": "0.1.0",
     "identifier": "ru.vasiavoron.tutor",
     "build": {
       "beforeDevCommand": "pnpm dev",
       "devUrl": "http://localhost:5173",
       "beforeBuildCommand": "pnpm build",
       "frontendDist": "../dist"
     },
     "app": {
       "windows": [
         {
           "title": "Приложение",
           "useHttpsScheme": true
         }
       ],
       "security": {
         "csp": null
       }
     },
     "bundle": {
       "active": true,
       "targets": "all",
       "icon": [
         "icons/32x32.png",
         "icons/128x128.png",
         "icons/128x128@2x.png",
         "icons/icon.icns",
         "icons/icon.ico"
       ]
     },
     "plugins": {
       "deep-link": {
         "mobile": [
           {
             "scheme": ["https"],
             "host": "site.vasiavoron.ru",
             "pathPrefix": ["/"],
             "appLink": true
           }
         ]
       }
     }
   }
   ```
   Do not add a `desktop` deep-link section, do not set `app.androidTauriProtocolHostname`, and
   keep `useHttpsScheme` on the window object (verified schema location).

8. **Create `webapp/src-tauri/capabilities/default.json`**:
   ```json
   {
     "$schema": "../gen/schemas/desktop-schema.json",
     "identifier": "default",
     "description": "Default capability: core APIs and deep links.",
     "windows": ["main"],
     "permissions": ["core:default", "deep-link:default"]
   }
   ```
   `deep-link:default` is `allow-get-current` only; `onOpenUrl` rides on `core:default` (event
   listen). Do not add `deep-link:allow-register` (unsupported on Android).

9. **Create `webapp/src-tauri/.gitignore`** (same content the Tauri template writes):
   ```
   # Generated by Cargo
   /target/
   # Generated by Tauri: capability schemas
   /gen/schemas
   ```

10. **Create `webapp/src-tauri/app-icon.svg`** — placeholder art, a flat `#85ced1` square with a
    white six-arm snowflake, 1024×1024. The exact curve is not important; use:
    ```svg
    <svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
      <rect width="1024" height="1024" fill="#85ced1"/>
      <g fill="none" stroke="#ffffff" stroke-width="52" stroke-linecap="round" stroke-linejoin="round">
        <path d="M512 252V772"/>
        <path d="M252 512H772"/>
        <path d="M382 287L642 737"/>
        <path d="M642 287L382 737"/>
        <path d="M467 322L512 262L557 322"/>
        <path d="M467 702L512 762L557 702"/>
        <path d="M332 467L272 512L332 557"/>
        <path d="M692 467L752 512L692 557"/>
        <path d="M573 317L622 292L651 355"/>
        <path d="M451 707L402 732L373 669"/>
        <path d="M451 317L402 292L373 355"/>
        <path d="M573 707L622 732L651 669"/>
      </g>
    </svg>
    ```
    Commit this SVG: it is how the icon is regenerated later.

11. **Generate the Android project**: `cd webapp && pnpm tauri android init --ci`.
    Expect 1–3 minutes; it resolves cargo metadata (creates `src-tauri/Cargo.lock`) and writes
    `src-tauri/gen/android/**`. Proof:
    `ls webapp/src-tauri/gen/android` lists `app`, `buildSrc`, `gradle`, `gradlew`,
    `settings.gradle`; `grep -n 'namespace\|applicationId\|compileSdk' webapp/src-tauri/gen/android/app/build.gradle.kts`
    shows `ru.vasiavoron.tutor`; `grep -n app_name webapp/src-tauri/gen/android/app/src/main/res/values/strings.xml`
    shows `Приложение`. Do not run `tauri init` and do not edit generated files in this step.

12. **Generate icons** (after step 11, so the mipmaps land inside `gen/android`):
    `cd webapp && pnpm tauri icon src-tauri/app-icon.svg --ios-color '#85ced1'`.
    Proof: `webapp/src-tauri/icons/icon.png` exists; `webapp/src-tauri/icons/32x32.png`,
    `icon.icns`, `icon.ico` exist; `webapp/src-tauri/gen/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png`
    is 192×192 (check with `identify` or `file`); no `webapp/src-tauri/icons/android/` directory
    is created.

13. **Create `webapp/public/.well-known/assetlinks.json`** exactly:
    ```json
    [
      {
        "relation": ["delegate_permission/common.handle_all_urls"],
        "target": {
          "namespace": "android_app",
          "package_name": "ru.vasiavoron.tutor",
          "sha256_cert_fingerprints": []
        }
      }
    ]
    ```
    The empty fingerprint list is deliberate: App Links stay unverified until the user supplies
    the release-keystore SHA-256. The command that fills it (for slice 7's docs, not executed
    here) is `keytool -list -v -keystore <release.jks> -alias <alias>` → `SHA256:` line, pasted
    into the array as `"AA:BB:…"`.

14. **`Dockerfile`**: in the `webapp` stage, after `COPY webapp/src ./src`, add the line
    `COPY webapp/public ./public` so `pnpm build` copies `.well-known/assetlinks.json` into the
    image's `dist`. This is required for the production site to serve App Links; the stage copies
    named paths only.

15. **Root `.gitignore`**: append exactly:
    ```
    # Tauri / Android: gen/android коммитится, игнорируются только выходные файлы и секреты
    /webapp/src-tauri/target/
    /webapp/src-tauri/gen/schemas/
    /webapp/src-tauri/gen/android/.gradle/
    /webapp/src-tauri/gen/android/.kotlin/
    /webapp/src-tauri/gen/android/**/build/
    /webapp/src-tauri/gen/android/local.properties
    /webapp/src-tauri/gen/android/**/key.properties
    /webapp/src-tauri/gen/android/**/keystore.properties
    /webapp/src-tauri/gen/android/app/google-services.json
    *.jks
    *.keystore
    ```
    Proof after the build: `git check-ignore -v webapp/src-tauri/gen/android/app/build webapp/src-tauri/gen/android/app/tauri.properties` prints matching rules, and
    `git check-ignore webapp/src-tauri/gen/android/app/src/main/AndroidManifest.xml` exits 1
    (not ignored).

16. **`Makefile`**: extend the `.PHONY` line with `android-dev android-build`, and add before the
    `dev:` target (same style: Russian comment, tab-indented recipe):
    ```make
    # Android: Tauri-приложение из webapp/src-tauri (нужны ANDROID_HOME/NDK_HOME/JAVA_HOME).
    #   make android-dev   — debug-сборка на подключённом устройстве или эмуляторе.
    #   make android-build — debug APK (все ABI), google-services.json не требуется.
    android-dev:
    	cd webapp && pnpm tauri android dev

    android-build:
    	cd webapp && pnpm tauri android build --debug --apk
    ```
    Proof: `make -n android-build` prints the `cd webapp && pnpm tauri android build --debug --apk`
    recipe.

17. **Frontend check**: `cd webapp && pnpm build`. Proof: exits 0 and
    `cat webapp/dist/.well-known/assetlinks.json` prints the JSON from step 13.

18. **Gate — Android debug build** (the long step):
    ```sh
    cd webapp && pnpm tauri android build --debug --apk --target aarch64
    ```
    Run it with a generous timeout (at least 60 minutes; first run downloads Gradle 9.6.1, AGP,
    Kotlin and compiles ~600 crates). If the harness caps the timeout, run it in the background
    and poll the log; do not interrupt it, a killed Gradle run can leave a locking daemon.
    Proof: exit 0, `tauri android build` prints its success line, and
    `find webapp/src-tauri/gen/android/app/build/outputs/apk -name '*.apk'` lists an APK.

    If it fails with an NDK/toolchain error from rustc/cc/lld, do NOT patch `wry` or any crate and
    do not edit Gradle. Install the NDK the CLI expects and retry for that build only:
    ```sh
    $ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager --install "ndk;29.0.13846066"
    cd webapp && NDK_HOME=$ANDROID_HOME/ndk/29.0.13846066 pnpm tauri android build --debug --apk --target aarch64
    ```
    If 29 is unavailable, use `ndk;27.0.12077973` the same way. Record the fallback (version,
    exact error, command) in the task report; do not add it to any repo file.

19. **Verify the commit contents.** Run:
    `grep -n 'DEEP LINK PLUGIN' -A 12 webapp/src-tauri/gen/android/app/src/main/AndroidManifest.xml`
    → shows `android:autoVerify="true"`, `https`, `site.vasiavoron.ru`, `pathPrefix="/"`, and the
    closing `<!-- DEEP LINK PLUGIN. AUTO-GENERATED. DO NOT REMOVE. -->`;
    `test ! -e webapp/src-tauri/gen/android/app/google-services.json` → true;
    `git status --short --ignored webapp/src-tauri | grep '^!!'` → only build outputs,
    `app/tauri.properties`, `app/src/main/assets/tauri.conf.json`, `app/src/main/jniLibs`,
    `.gradle`, `.kotlin`, `local.properties`, `gen/schemas`, `target`, `.tauri`,
    `tauri.settings.gradle`;
    `git ls-files --others --exclude-standard webapp/src-tauri | wc -l` → nonzero (the project
    files to be added).
    Commit exactly:
    ```sh
    git add Makefile .gitignore Dockerfile webapp/package.json webapp/pnpm-lock.yaml webapp/public webapp/src-tauri
    git commit -m "android: Tauri-проект, gen/android, deep-link, assetlinks"
    ```
    Then `git show --stat --oneline HEAD` and confirm the commit contains
    `webapp/src-tauri/gen/android/gradle/wrapper/gradle-wrapper.jar`,
    `webapp/src-tauri/Cargo.lock`, `webapp/src-tauri/icons/icon.png`,
    `webapp/src-tauri/gen/android/app/src/main/AndroidManifest.xml`, and does not contain
    `google-services.json`, `app/build/`, `local.properties`, `tauri.properties`.

### Tests and gates

Focused checks, in this order (the first three run inside `webapp/`):

```sh
cd webapp && pnpm tauri --version                      # tauri-cli 2.13.0 (local devDependency)
cd webapp && pnpm build                                # vue-tsc + vite; writes dist/ incl. .well-known
cat webapp/dist/.well-known/assetlinks.json            # from repo root; must match step 13
grep -n 'android:autoVerify\|site.vasiavoron.ru\|pathPrefix' webapp/src-tauri/gen/android/app/src/main/AndroidManifest.xml
```

Gate (debug APK, no Firebase credentials):

```sh
cd webapp && pnpm tauri android build --debug --apk --target aarch64
```

(`--target aarch64` keeps the gate within a sane build time; `make android-build` builds every
ABI and is the command later slices use for device installs. `--debug` is required because
`pnpm tauri android build --apk` alone builds a **release** APK.)

Repo gate (must stay green; this slice changes no Rust or `webapp/src` file):

```sh
make test            # cargo test
cd webapp && pnpm build
```

## Risks

- **`gen/android` is a generated, committed tree.** Slice 5 and 7 edit its Gradle files and
  `AndroidManifest.xml`. Re-running `tauri android init` would regenerate and drop those edits:
  never do it again; edit the generated files instead.
- **The deep-link intent filter is injected by the plugin's build script, not by `android init`.**
  If the APK build is skipped, the manifest has no filter and the gate fails. If the manifest is
  edited by hand, the next build rewrites the block between the AUTO-GENERATED comments anyway.
- **NDK 30 vs the CLI's expected NDK 29.** The CLI picks the highest installed NDK without a
  version check. The fallback (install 29, export `NDK_HOME` for one command) is in step 18. Do
  not patch `wry`/`tauri` and do not change `compileSdk`/`minSdk`.
- **Gradle/SDK downloads on the first build.** `compileSdk = 37` and AGP 9.3.1 may fetch
  build-tools/platform packages; the SDK licenses directory exists, so auto-download works. A
  network failure is a retry, not a code change. Treat a >60 min first build as normal, not a hang.
- **Docker image build cost.** The webapp stage now runs `pnpm install --frozen-lockfile` with
  `@tauri-apps/cli`, which pulls the platform CLI binary. Intended: the `COPY webapp/public`
  line is the only way `assetlinks.json` reaches production. Do not instead copy the JSON into
  the runtime image by hand.
- **`useHttpsScheme` placement.** It is a window field in 2.13.0 (`app.windows[0]`). Moving it to
  `app` would fail schema/config parsing; flipping it later changes the WebView origin and loses
  `localStorage` (outline Global constraints).
- **Rejected alternative: `pnpm tauri init` / `cargo tauri init`.** Interactive, writes a template
  config we would fully replace, and the global cargo CLI is explicitly not the chosen entry
  point. Hand-written files are deterministic and reviewable.
- **Rejected alternative: a PNG placeholder generated by a node script or ImageMagick.**
  `tauri icon` reads SVG directly, so one checked-in text file produces every icon size and the
  Android mipmaps with no extra tooling.
- **App Links stay unverified** until `sha256_cert_fingerprints` is filled (slice 7 documents the
  `keytool` command); until then bot links open in the browser and the in-app password login is
  the working path. Empty `relation`/`target` in the placeholder is intentional, not a bug.

## Open questions

- **Which NDK version is used if 30 fails?** Assumption: `29.0.13846066`, the exact version
  `tauri-cli 2.13.0` pins in `src/mobile/android/mod.rs:53`; `27.0.12077973` is the second try.
  The outline's "27.x" remains the fallback of last resort; the version used is recorded in the
  report and nothing in the repo changes.
- **Does the release APK need signing now?** Assumption: no. The gate is a debug build signed with
  the auto-generated debug keystore; `assetlinks.json` fingerprints stay empty until the user
  provides the release keystore. Debug-build App Link verification can be tested later with the
  debug keystore's SHA-256.
- **Where is the keytool instruction documented?** Assumption: slice 7's `deploy.md` Firebase/App
  Links section. This task only ships the placeholder file; the command is stated in step 13 so
  the reviewer sees it was designed, not forgotten.
- **Should the generated Windows/iOS icon files be committed?** Assumption: yes. `tauri icon`
  always writes them, they are a few KB, and they keep future desktop/iOS targets working; the
  Android mipmaps are the ones this slice needs.
- **Should `webapp/src-tauri` be a cargo workspace member?** Assumption: no. The root
  `Cargo.toml` has no `[workspace]`, so `make test` is unaffected; a nested package is only
  reached through `pnpm tauri`.