# Slice 5, Task 1 — local `tauri-plugin-push` crate (Rust commands + Kotlin service/plugin)

Repo: `/home/ilia/ruststudy/bot`, branch `mobile-app-tauri`, base `dd42cc9`.
Plan for one task, W = 5. Task 2 of this slice (google-services conditional gating + build
docs) is **not** in this plan; the boundary is written in `Interfaces`.

## Context

Slice 4 (committed, reviewed) created the Tauri v2 project at `webapp/src-tauri`:

- `webapp/src-tauri/Cargo.toml`: package `tutor`, lib `tutor_lib`, edition 2024,
  `tauri-build = "2.8.0"`, `tauri = "2.13.0"`, `tauri-plugin-deep-link = "2.6.3"`,
  `serde_json = "1"`. `Cargo.lock` resolves `tauri 2.13.0`, `tauri-build 2.8.0`,
  `tauri-plugin 2.8.0`, `tauri-plugin-deep-link 2.6.3`.
- `webapp/src-tauri/src/lib.rs` builds `tauri::Builder::default().plugin(tauri_plugin_deep_link::init())`.
- `webapp/src-tauri/capabilities/default.json`: `["core:default", "deep-link:default"]`.
- `webapp/src-tauri/gen/android` is committed: Gradle 9.9.2 wrapper, AGP `9.5.2`, Kotlin
  `2.2.10`, `compileSdk = 37`, `minSdk = 24`, applicationId `ru.vasiavoron.tutor`,
  `MainActivity : TauriActivity`, `android.builtInKotlin=false` in `gradle.properties`,
  `gen/android/settings.gradle` applies the generated `tauri.settings.gradle`.
- `gen/android/tauri.settings.gradle` and `gen/android/app/tauri.build.gradle.kts` are **generated**
  (the latter is not tracked, both are rewritten on every Android build). The generator lives in
  `tauri-build`'s `generate_gradle_files` (`tauri-build-2.8.0/src/mobile.rs:147`): it enumerates
  `DEP_*_ANDROID_LIBRARY_PATH` env vars and adds `include ':<name>'` + `implementation(project(":<name>"))`,
  where `<name>` is the `links` value of the dependency, lowercased with `_` → `-`.
  A crate with `links = "tauri-plugin-push"` that prints `cargo:android_library_path=…` therefore
  becomes Gradle project `:tauri-plugin-push` with **no hand edits**. `tauri android build` runs
  an initial Rust build before Gradle ("run an initial build to initialize plugins",
  `tauri-cli-2.13.0/src/mobile/android/build.rs:214`), so the generated files are up to date.
- `gen/android/app/src/main/AndroidManifest.xml` already carries the deep-link intent filter for
  `https://site.vasiavoron.ru` (`autoVerify`, `pathPrefix="/"`). Notification taps will resolve
  through that filter — no `MainActivity.kt` change.
- `.gitignore` already ignores `webapp/src-tauri/gen/android/app/google-services.json`.

The backend side already exists (`src/push.rs`): data-only FCM messages with
`data = {"title","body","route"}`, `route` starting with `/`, `android.priority: high`, and
`title` fixed to `Приложение`. The Android side must render exactly that and not depend on any
FCM `notification` block.

Reference implementation to follow literally: the vendored source of `tauri-plugin-deep-link 2.6.3`
at `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tauri-plugin-deep-link-2.6.3`
(`build.rs`, `src/lib.rs`, `android/build.gradle.kts`, `android/src/main/java/DeepLinkPlugin.kt`,
`permissions/default.toml`) and the Tauri 2.13 mobile API
(`tauri-2.13.0/src/plugin/mobile.rs`: `PluginApi::register_android_plugin`,
`PluginHandle::run_mobile_plugin`).

`google-services.json` does not exist. Firebase libraries compile without it; at runtime
`FirebaseApp` stays uninitialized, so `get_token` must reject with `Firebase not configured` and
the app must still build and run. Applying the Google Services Gradle plugin is task 2's work.

## Approach

One local plugin crate at `webapp/src-tauri/plugins/tauri-plugin-push`, modelled line for line on
the deep-link plugin's Android skeleton, minus its build-time manifest patching (our service lives
in the plugin's own library manifest and merges automatically).

- Rust side is a thin bridge: two `#[tauri::command]`s (`get_token`, `request_permission`) that
  forward to the Kotlin plugin with `PluginHandle::run_mobile_plugin`, and one Channel registered
  at setup (`setEventHandler`) that turns Kotlin token callbacks into the Tauri event
  `push://token-refresh`. A single managed state struct holds the handle on Android and is empty
  on other targets, so the crate also compiles for the desktop target.
- Kotlin side owns the platform work: `@TauriPlugin PushPlugin` (token cache in
  `SharedPreferences`, permission request on API 33+, notification channel `default` created at
  load, token-refresh pushed to the Rust channel) and a standalone `FirebaseMessagingService`
  that renders data messages and sets a package-scoped `ACTION_VIEW` `PendingIntent` to
  `https://site.vasiavoron.ru/#<route>`, which the already-installed deep-link plugin delivers.
- The service never depends on `PushPlugin.instance`, so notifications still work when the process
  is started by FCM while the UI is dead; tokens obtained in that state are buffered in
  `SharedPreferences` and replayed when the plugin loads.

Adding the crate as a path dependency plus `.plugin(tauri_plugin_push::init())` and
`push:default` in the capability is the whole wiring; Gradle inclusion is automatic via
`cargo:android_library_path`.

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

### Additional pins fixed by this plan (task 1 only)

- Plugin crate path `webapp/src-tauri/plugins/tauri-plugin-push`; Cargo package `tauri-plugin-push`,
  lib `tauri_plugin_push`, `links = "tauri-plugin-push"`, edition 2024, `rust-version = "1.92"`.
- Plugin build dependency `tauri-plugin = { version = "2.8.0", features = ["build"] }`; runtime
  deps `tauri = { version = "2.13.0", default-features = false }`, `serde = { version = "1",
  features = ["derive"] }`, `serde_json = "1"`.
- Plugin name/identifier strings: Rust plugin name `"push"`, Android plugin identifier
  `"ru.vasiavoron.tutor.push"`, Kotlin class `PushPlugin`, Kotlin service `PushMessagingService`,
  channel/prefs constants `"default"`, `"push"`, `"fcm_token"`.
- Kotlin notification channel id `default`, importance `IMPORTANCE_HIGH`, display name
  `Уведомления`; tap URL prefix `https://site.vasiavoron.ru/#`.
- Android module: `namespace = "ru.vasiavoron.tutor.push"`, `compileSdk = 37`, `minSdk = 24`,
  `com.google.firebase:firebase-bom:35.2.0` (resolves `firebase-messaging 26.0.2`),
  `androidx.core:core-ktx:1.13.1`, `androidx.appcompat:appcompat:1.7.1`,
  `implementation(project(":tauri-android"))`.
- Error string for an unconfigured Firebase: exactly `Firebase not configured`.
- No `gen/android` edit of any kind in this task; no `pnpm tauri android init` re-run.

### Task 1: local `tauri-plugin-push` crate (Rust commands + Kotlin service/plugin)

### Goal

`webapp/src-tauri` depends on a new local crate `tauri-plugin-push` whose Android library is
auto-included in the Gradle build, registers as the Tauri plugin `push`, and exposes
`plugin:push|get_token`, `plugin:push|request_permission` and the `push://token-refresh` event
exactly as written in the Global constraints. On Android it must obtain an FCM token through
`FirebaseMessaging`, request `POST_NOTIFICATIONS` on API 33+, create the `default` notification
channel at plugin load, render every data-only message as a notification, and route taps through
the committed deep-link intent filter. Without `google-services.json` the APK must still build and
`get_token` must reject with `Firebase not configured`.

Acceptance: `cd webapp && pnpm tauri android build --debug --apk --target aarch64` succeeds with
no `google-services.json`; the generated `gen/android/tauri.settings.gradle` and
`gen/android/app/tauri.build.gradle.kts` contain `tauri-plugin-push`; the merged debug manifest
contains `PushMessagingService` with the `com.google.firebase.MESSAGING_EVENT` filter; the Kotlin
sources compile into the APK.

Non-goals: no Google Services Gradle plugin, no `google-services.json` handling, no
`gen/android/build.gradle.kts` or `gen/android/app/build.gradle.kts` edits (task 2), no JS
(`webapp/src/**` untouched), no backend changes, no icon design, no release signing, no
`app/src/main/AndroidManifest.xml` edits, no `MainActivity.kt` edits, no re-running
`tauri android init`.

### Files

Create (all under `webapp/src-tauri/plugins/tauri-plugin-push/`):

- `Cargo.toml`
- `build.rs`
- `src/lib.rs`
- `src/commands.rs`
- `src/mobile.rs`
- `src/models.rs`
- `permissions/default.toml`
- `android/.gitignore`
- `android/build.gradle.kts`
- `android/settings.gradle`
- `android/consumer-rules.pro`
- `android/src/main/AndroidManifest.xml`
- `android/src/main/java/ru/vasiavoron/tutor/push/PushPlugin.kt`
- `android/src/main/java/ru/vasiavoron/tutor/push/PushMessagingService.kt`

Edit:

- `webapp/src-tauri/Cargo.toml` — add the path dependency.
- `webapp/src-tauri/src/lib.rs` — register the plugin.
- `webapp/src-tauri/capabilities/default.json` — add `"push:default"`.

Do not touch anything inside `webapp/src-tauri/gen/android` by hand; the build regenerates
`tauri.settings.gradle` and `app/tauri.build.gradle.kts`.

Reuse (read, do not invent): `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tauri-plugin-deep-link-2.6.3/{build.rs, src/lib.rs, android/build.gradle.kts, android/src/main/java/DeepLinkPlugin.kt, permissions/default.toml}`;
`tauri 2.13.0` mobile API in `tauri-2.13.0/src/plugin/mobile.rs`; Kotlin plugin API in
`tauri-2.13.0/mobile/android/src/main/java/app/tauri/**`.

Generated by the build (commit them, they are deterministic): `permissions/autogenerated/**` and
`permissions/schemas/schema.json`. Never commit `android/build/`, `android/.tauri/`,
`android/.gradle/`, `local.properties`.

### Interfaces

Consumes from slice 4 (all committed at `dd42cc9`):

- The `tutor` crate at `webapp/src-tauri` with `tauri 2.13.0`, `tauri-build 2.8.0`; its
  `build.rs` calls `tauri_build::build()`, which regenerates the Gradle include files from
  `DEP_*_ANDROID_LIBRARY_PATH`. This is the only Gradle integration mechanism used.
- `capabilities/default.json` with `core:default` and `deep-link:default`; adding `push:default`
  is the only capability change.
- The committed deep-link intent filter for `https://site.vasiavoron.ru` (`pathPrefix "/"`) —
  notification taps rely on it, not on any new manifest filter in the app module.
- The Gradle root with `google()`/`mavenCentral()` and AGP 9.5.2 / Kotlin 2.2.10 from
  `gen/android/build.gradle.kts`, and `:tauri-android` from `gen/android/tauri.settings.gradle`.
- The backend payload contract already implemented in `src/push.rs` (data keys `title`, `body`,
  `route`; `android.priority: high`).

Produces for task 2 of this slice:

- The plugin's own `android/build.gradle.kts` compiles `firebase-messaging` unconditionally via
  `platform("com.google.firebase:firebase-bom:35.2.0")`. **Task 2 must not edit this file.** Task 2
  owns exactly: `gen/android/build.gradle.kts` (add `classpath("com.google.gms:google-services:…")`)
  and `gen/android/app/build.gradle.kts` (apply the plugin only if
  `file("google-services.json").exists()`). Task 1 deliberately leaves both untouched so the debug
  APK builds without the JSON.
- The plugin needs no `google-services` resources to compile; only runtime FirebaseApp
  initialization depends on them.

Produces for slice 6 (webapp):

- `invoke('plugin:push|get_token')` → resolves `{"token": "<string>"}`; rejects with the message
  `Firebase not configured` when `FirebaseApp` is not initialized, and with
  `Failed to get FCM token: <reason>` on FCM errors.
- `invoke('plugin:push|request_permission')` → resolves `{"status": "granted"}` or
  `{"status": "denied"}`; on API < 33 always `granted`.
- Event `push://token-refresh` with payload `{"token": "<string>"}` (Tauri `emit`, so
  `listen('push://token-refresh')` receives it).
- Capability permission `push:default` = `allow-get-token` + `allow-request-permission`.

Produces for slice 7: every data message produces one notification (auto-cancel, channel
`default`), and tapping it starts/reuses `MainActivity` with `ACTION_VIEW
https://site.vasiavoron.ru/#<route>`, which `tauri-plugin-deep-link` converts into
`deep-link://new-url` / `getCurrent()`.

### Steps

1. **`webapp/src-tauri/plugins/tauri-plugin-push/Cargo.toml`** — exact content:

   ```toml
   [package]
   name = "tauri-plugin-push"
   version = "0.1.0"
   description = "FCM push notifications for the tutor Android app"
   edition = "2024"
   rust-version = "1.92"
   links = "tauri-plugin-push"
   publish = false

   [lib]
   name = "tauri_plugin_push"
   path = "src/lib.rs"

   [build-dependencies]
   tauri-plugin = { version = "2.8.0", features = ["build"] }

   [dependencies]
   tauri = { version = "2.13.0", default-features = false }
   serde = { version = "1", features = ["derive"] }
   serde_json = "1"
   ```

   `links` is mandatory: `tauri-plugin`'s build helper errors with `LinksMissing` without it, and
   the value is what names the Gradle project. Proof: `cargo metadata` resolves the crate (run
   from `webapp/src-tauri`, it is picked up as a path dependency after step 12).

2. **`…/build.rs`** — exact content:

   ```rust
   const COMMANDS: &[&str] = &["get_token", "request_permission"];

   fn main() {
       tauri_plugin::Builder::new(COMMANDS)
           .android_path("android")
           .build();
   }
   ```

   This autogenerates `permissions/autogenerated/commands/{get_token,request_permission}.toml`,
   defines the plugin's permission set, and (on Android targets) copies the Tauri Kotlin API into
   `android/.tauri/tauri-api`, printing `cargo:android_library_path=…`. Proof: after the build,
   `permissions/autogenerated/` exists and `gen/android/tauri.settings.gradle` mentions the crate.

3. **`…/src/models.rs`** — exact content:

   ```rust
   use serde::{Deserialize, Serialize};

   /// Reply of `plugin:push|get_token`.
   #[derive(Debug, Clone, Serialize, Deserialize)]
   pub struct TokenResponse {
       pub token: String,
   }

   #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
   #[serde(rename_all = "lowercase")]
   pub enum PermissionStatus {
       Granted,
       Denied,
   }

   /// Reply of `plugin:push|request_permission`.
   #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
   pub struct PermissionResponse {
       pub status: PermissionStatus,
   }

   /// Payload of `push://token-refresh`, also the shape Kotlin sends over the handler channel.
   #[derive(Debug, Clone, Serialize, Deserialize)]
   pub struct TokenRefreshPayload {
       pub token: String,
   }
   ```

4. **`…/src/mobile.rs`** — exact content (the `cfg` blocks are intentional; do not replace
   `target_os = "android"` with `mobile`, the crate must compile for the host too):

   ```rust
   //! Platform bridge: Android forwards to `PushPlugin.kt`; other targets report "not configured".

   use tauri::{AppHandle, Manager, Runtime};

   use crate::models::{PermissionResponse, TokenResponse};

   #[cfg(target_os = "android")]
   use crate::models::TokenRefreshPayload;
   #[cfg(target_os = "android")]
   use tauri::{
       Emitter,
       ipc::{Channel, InvokeResponseBody},
       plugin::PluginHandle,
   };

   #[cfg(target_os = "android")]
   const PLUGIN_IDENTIFIER: &str = "ru.vasiavoron.tutor.push";

   /// Managed state of the plugin: the Kotlin handle on Android, nothing elsewhere.
   pub(crate) struct Push<R: Runtime> {
       #[cfg(target_os = "android")]
       handle: PluginHandle<R>,
       #[cfg(not(target_os = "android"))]
       _marker: std::marker::PhantomData<fn() -> R>,
   }

   impl<R: Runtime> Push<R> {
       pub(crate) fn get_token(&self) -> Result<TokenResponse, String> {
           #[cfg(target_os = "android")]
           {
               self.handle
                   .run_mobile_plugin::<TokenResponse>("getToken", ())
                   .map_err(|e| e.to_string())
           }
           #[cfg(not(target_os = "android"))]
           {
               Err("push is only supported on Android".to_string())
           }
       }

       pub(crate) fn request_permission(&self) -> Result<PermissionResponse, String> {
           #[cfg(target_os = "android")]
           {
               self.handle
                   .run_mobile_plugin::<PermissionResponse>("requestPermission", ())
                   .map_err(|e| e.to_string())
           }
           #[cfg(not(target_os = "android"))]
           {
               Err("push is only supported on Android".to_string())
           }
       }
   }

   /// Registers the Kotlin plugin (Android only) and wires the token-refresh channel.
   pub(crate) fn init<R: Runtime>(
       app: &AppHandle<R>,
       #[allow(unused_variables)] api: tauri::plugin::PluginApi<R, ()>,
   ) -> Result<(), Box<dyn std::error::Error>> {
       #[cfg(target_os = "android")]
       {
           let handle = api.register_android_plugin(PLUGIN_IDENTIFIER, "PushPlugin")?;

           #[derive(serde::Serialize)]
           #[serde(rename_all = "camelCase")]
           struct SetEventHandler {
               handler: Channel,
           }

           let app_handle = app.clone();
           handle.run_mobile_plugin::<()>(
               "setEventHandler",
               SetEventHandler {
                   handler: Channel::new(move |event| {
                       if let InvokeResponseBody::Json(payload) = event {
                           if let Ok(token) =
                               serde_json::from_str::<TokenRefreshPayload>(&payload)
                           {
                               let _ = app_handle.emit("push://token-refresh", token);
                           }
                       }
                       Ok(())
                   }),
               },
           )?;

           app.manage(Push { handle });
       }

       #[cfg(not(target_os = "android"))]
       {
           app.manage(Push {
               _marker: std::marker::PhantomData,
           });
       }

       Ok(())
   }
   ```

   Notes: `PluginApi::register_android_plugin` resolves the Kotlin class as
   `ru/vasiavoron/tutor/push/PushPlugin` and instantiates it with the `(Activity)` constructor
   (`tauri-2.13.0/src/plugin/mobile.rs:148`). `setEventHandler` is a Kotlin-visible command that
   is not in `COMMANDS`; it is internal to the bridge, exactly like deep-link's `setEventHandler`.

5. **`…/src/commands.rs`** — exact content:

   ```rust
   use tauri::{Runtime, State};

   use crate::mobile::Push;
   use crate::models::{PermissionResponse, TokenResponse};

   #[tauri::command]
   pub(crate) async fn get_token<R: Runtime>(
       push: State<'_, Push<R>>,
   ) -> Result<TokenResponse, String> {
       push.get_token()
   }

   #[tauri::command]
   pub(crate) async fn request_permission<R: Runtime>(
       push: State<'_, Push<R>>,
   ) -> Result<PermissionResponse, String> {
       push.request_permission()
   }
   ```

   Async commands run off the main thread; the blocking `run_mobile_plugin` call is safe there
   (same pattern as `tauri-plugin-deep-link-2.6.3/src/commands.rs`).

6. **`…/src/lib.rs`** — exact content:

   ```rust
   //! FCM push notifications for the tutor Android app.

   use tauri::plugin::{Builder, TauriPlugin};
   use tauri::Runtime;

   mod commands;
   mod mobile;
   mod models;

   pub use models::{PermissionResponse, PermissionStatus, TokenRefreshPayload, TokenResponse};

   /// Registers the plugin. Command handlers are no-ops off Android.
   pub fn init<R: Runtime>() -> TauriPlugin<R> {
       Builder::new("push")
           .invoke_handler(tauri::generate_handler![
               commands::get_token,
               commands::request_permission
           ])
           .setup(|app, api| {
               mobile::init(app, api)?;
               Ok(())
           })
           .build()
   }
   ```

7. **`…/permissions/default.toml`** — exact content:

   ```toml
   "$schema" = "schemas/schema.json"

   [default]
   description = "Allows reading the FCM token and requesting the notification permission"
   permissions = ["allow-get-token", "allow-request-permission"]
   ```

   The command permissions are generated by `build.rs`; the default set is hand-written (Tauri
   never autogenerates it). `push:default` in the app capability resolves to this file.

8. **`…/android/.gitignore`** — exact content:

   ```
   /build
   /.tauri
   .gradle
   local.properties
   ```

9. **`…/android/build.gradle.kts`** — exact content:

   ```kotlin
   import org.jetbrains.kotlin.gradle.dsl.JvmTarget

   plugins {
       id("com.android.library")
       id("org.jetbrains.kotlin.android")
   }

   android {
       namespace = "ru.vasiavoron.tutor.push"
       compileSdk = 37

       defaultConfig {
           minSdk = 24
           consumerProguardFiles("consumer-rules.pro")
       }

       compileOptions {
           sourceCompatibility = JavaVersion.VERSION_1_8
           targetCompatibility = JavaVersion.VERSION_1_8
       }
   }

   kotlin {
       compilerOptions {
           jvmTarget = JvmTarget.JVM_1_8
       }
   }

   dependencies {
       implementation("androidx.core:core-ktx:1.13.1")
       implementation("androidx.appcompat:appcompat:1.7.1")
       implementation(platform("com.google.firebase:firebase-bom:35.2.0"))
       implementation("com.google.firebase:firebase-messaging")
       implementation(project(":tauri-android"))
   }
   ```

   `compileSdk = 37` matches the app module and the installed platform; the library inherits the
   root buildscript classpath (AGP 9.5.2, Kotlin 2.2.10) and the `google()` repository from the
   committed root `build.gradle.kts`.

10. **`…/android/settings.gradle`** — exact content (standalone Android Studio builds only; the
    app build uses the root settings and ignores this file):

    ```
    include ':tauri-android'
    project(':tauri-android').projectDir = new File('./.tauri/tauri-api')
    ```

11. **`…/android/consumer-rules.pro`** — exact content:

    ```
    -keep class ru.vasiavoron.tutor.push.** { *; }
    ```

    The Rust side loads `PushPlugin` reflectively by name; R8 would rename it in release builds.

12. **`…/android/src/main/AndroidManifest.xml`** — exact content:

    ```xml
    <?xml version="1.0" encoding="utf-8"?>
    <manifest xmlns:android="http://schemas.android.com/apk/res/android">
        <uses-permission android:name="android.permission.POST_NOTIFICATIONS" />

        <application>
            <service
                android:name="ru.vasiavoron.tutor.push.PushMessagingService"
                android:exported="false">
                <intent-filter>
                    <action android:name="com.google.firebase.MESSAGING_EVENT" />
                </intent-filter>
            </service>
        </application>
    </manifest>
    ```

    The app manifest stays untouched; the library manifest is merged by the Android build.

13. **`…/android/src/main/java/ru/vasiavoron/tutor/push/PushPlugin.kt`** — exact content:

    ```kotlin
    package ru.vasiavoron.tutor.push

    import android.app.Activity
    import android.app.NotificationChannel
    import android.app.NotificationManager
    import android.content.Context
    import android.content.pm.PackageManager
    import android.os.Build
    import android.webkit.WebView
    import androidx.core.app.ActivityCompat
    import app.tauri.PermissionState
    import app.tauri.annotation.Command
    import app.tauri.annotation.InvokeArg
    import app.tauri.annotation.Permission
    import app.tauri.annotation.PermissionCallback
    import app.tauri.annotation.TauriPlugin
    import app.tauri.plugin.Channel
    import app.tauri.plugin.Invoke
    import app.tauri.plugin.JSObject
    import app.tauri.plugin.Plugin
    import com.google.firebase.FirebaseApp
    import com.google.firebase.messaging.FirebaseMessaging

    @InvokeArg
    class SetEventHandlerArgs {
        lateinit var handler: Channel
    }

    @TauriPlugin(
        permissions = [
            Permission(
                alias = "notifications",
                strings = ["android.permission.POST_NOTIFICATIONS"]
            )
        ]
    )
    class PushPlugin(private val activity: Activity) : Plugin(activity) {
        companion object {
            var instance: PushPlugin? = null
            const val PREFS = "push"
            const val KEY_TOKEN = "fcm_token"
            const val CHANNEL_ID = "default"
        }

        private var channel: Channel? = null

        override fun load(webView: WebView) {
            instance = this
            super.load(webView)
            createNotificationChannel()
        }

        @Command
        fun setEventHandler(invoke: Invoke) {
            val args = invoke.parseArgs(SetEventHandlerArgs::class.java)
            channel = args.handler
            invoke.resolve()
            flushBufferedToken()
        }

        @Command
        fun getToken(invoke: Invoke) {
            val context = activity.applicationContext
            if (FirebaseApp.getApps(context).isEmpty()) {
                invoke.reject("Firebase not configured")
                return
            }
            val messaging = try {
                FirebaseMessaging.getInstance()
            } catch (e: IllegalStateException) {
                invoke.reject("Firebase not configured")
                return
            }
            messaging.token.addOnCompleteListener { task ->
                if (!task.isSuccessful) {
                    invoke.reject("Failed to get FCM token: ${task.exception?.message ?: "unknown error"}")
                    return@addOnCompleteListener
                }
                val token = task.result
                if (token.isNullOrEmpty()) {
                    invoke.reject("Firebase not configured")
                    return@addOnCompleteListener
                }
                storeToken(context, token)
                val result = JSObject()
                result.put("token", token)
                invoke.resolve(result)
            }
        }

        @Command
        fun requestPermission(invoke: Invoke) {
            val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ActivityCompat.checkSelfPermission(
                    activity,
                    android.Manifest.permission.POST_NOTIFICATIONS
                ) == PackageManager.PERMISSION_GRANTED
            if (granted) {
                resolvePermission(invoke, true)
                return
            }
            requestPermissionForAlias("notifications", invoke, "permissionResult")
        }

        @PermissionCallback
        fun permissionResult(invoke: Invoke) {
            resolvePermission(
                invoke,
                getPermissionStates()["notifications"] == PermissionState.GRANTED
            )
        }

        internal fun onTokenRefreshed(token: String) {
            storeToken(activity.applicationContext, token)
            sendTokenEvent(token)
        }

        private fun resolvePermission(invoke: Invoke, granted: Boolean) {
            val result = JSObject()
            result.put("status", if (granted) "granted" else "denied")
            invoke.resolve(result)
        }

        private fun storeToken(context: Context, token: String) {
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .edit()
                .putString(KEY_TOKEN, token)
                .apply()
        }

        private fun sendTokenEvent(token: String) {
            val handler = channel ?: return
            val payload = JSObject()
            payload.put("token", token)
            handler.send(payload)
        }

        private fun flushBufferedToken() {
            val token = activity.applicationContext
                .getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .getString(KEY_TOKEN, null)
                ?: return
            if (token.isNotEmpty()) {
                sendTokenEvent(token)
            }
        }

        private fun createNotificationChannel() {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
            val manager =
                activity.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            manager.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    "Уведомления",
                    NotificationManager.IMPORTANCE_HIGH
                )
            )
        }
    }
    ```

    Detail: the `@Command` names must be exactly `setEventHandler`, `getToken`,
    `requestPermission` — they are the strings used by `run_mobile_plugin` in step 4.

14. **`…/android/src/main/java/ru/vasiavoron/tutor/push/PushMessagingService.kt`** — exact content:

    ```kotlin
    package ru.vasiavoron.tutor.push

    import android.annotation.SuppressLint
    import android.app.PendingIntent
    import android.content.Context
    import android.content.Intent
    import android.net.Uri
    import androidx.core.app.NotificationCompat
    import androidx.core.app.NotificationManagerCompat
    import com.google.firebase.messaging.FirebaseMessagingService
    import com.google.firebase.messaging.RemoteMessage

    private const val SITE_BASE = "https://site.vasiavoron.ru"

    class PushMessagingService : FirebaseMessagingService() {
        override fun onNewToken(token: String) {
            val plugin = PushPlugin.instance
            if (plugin != null) {
                plugin.onTokenRefreshed(token)
            } else {
                getSharedPreferences(PushPlugin.PREFS, Context.MODE_PRIVATE)
                    .edit()
                    .putString(PushPlugin.KEY_TOKEN, token)
                    .apply()
            }
        }

        override fun onMessageReceived(message: RemoteMessage) {
            val data = message.data
            val body = data["body"] ?: return
            val title = data["title"] ?: "Приложение"
            val route = data["route"]?.takeIf { it.isNotEmpty() } ?: "/"
            show(title, body, if (route.startsWith("/")) route else "/$route")
        }

        @SuppressLint("MissingPermission")
        private fun show(title: String, body: String, route: String) {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse("$SITE_BASE/#$route")).apply {
                setPackage(packageName)
                addCategory(Intent.CATEGORY_DEFAULT)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            }
            val notificationId = (System.currentTimeMillis() % Int.MAX_VALUE).toInt()
            val pendingIntent = PendingIntent.getActivity(
                this,
                notificationId,
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            // `ic_launcher_foreground` is a plain drawable; the adaptive `ic_launcher`
            // mipmap is not safe as a notification small icon on all Android versions.
            val smallIcon = resources
                .getIdentifier("ic_launcher_foreground", "drawable", packageName)
                .takeIf { it != 0 } ?: applicationInfo.icon
            val notification = NotificationCompat.Builder(this, PushPlugin.CHANNEL_ID)
                .setSmallIcon(smallIcon)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setAutoCancel(true)
                .setContentIntent(pendingIntent)
                .build()
            NotificationManagerCompat.from(this).notify(notificationId, notification)
        }
    }
    ```

    Why this works: `setPackage(packageName)` restricts resolution to our app, where the
    committed deep-link filter matches `https` + `site.vasiavoron.ru` + `pathPrefix "/"`. The URI
    path is `/` and `#<route>` stays in the fragment, so `tauri-plugin-deep-link` receives the
    full URL string exactly like an App Link.

15. **`webapp/src-tauri/Cargo.toml`** — add one line to `[dependencies]`:

    ```toml
    tauri-plugin-push = { path = "plugins/tauri-plugin-push" }
    ```

    Keep `tauri-plugin-deep-link` and `serde_json` as they are. Proof: `cargo metadata --no-deps`
    in `webapp/src-tauri` lists the package.

16. **`webapp/src-tauri/src/lib.rs`** — add the plugin registration after deep-link:

    ```rust
    .plugin(tauri_plugin_deep_link::init())
    .plugin(tauri_plugin_push::init())
    ```

17. **`webapp/src-tauri/capabilities/default.json`** — final content:

    ```json
    {
      "$schema": "../gen/schemas/desktop-schema.json",
      "identifier": "default",
      "description": "Default capability: core APIs, deep links and push.",
      "windows": ["main"],
      "permissions": ["core:default", "deep-link:default", "push:default"]
    }
    ```

18. **Fast compile check** (catches Rust mistakes before the long Gradle build):
    `cd webapp && pnpm build`, then
    `cd webapp/src-tauri && cargo check --target aarch64-linux-android`.
    If `cargo check` fails on toolchain environment (missing `CC_aarch64-linux-android`/NDK
    flags), do not fight it: record the error and continue to the APK build, which sets the
    cross-compilation environment itself. The APK build is the gate. Do not run a host-only
    `cargo check` as the gate: it compiles the non-Android branch and would not catch Kotlin or
    JNI mistakes.

19. **Gate build** (long: first-time Firebase artifact download plus aarch64 Rust build, allow
    20–30 minutes; run it in the background and poll the log rather than shortening the timeout):

    ```sh
    test ! -f webapp/src-tauri/gen/android/app/google-services.json
    cd webapp && pnpm tauri android build --debug --apk --target aarch64
    ```

    Expected: `BUILD SUCCESSFUL`, Rust compiled for `aarch64-linux-android`, Kotlin compiled,
    APK written under `webapp/src-tauri/gen/android/app/build/outputs/apk/`.

20. **Artifact proofs** after the build:

    ```sh
    grep -n "tauri-plugin-push" webapp/src-tauri/gen/android/tauri.settings.gradle \
                                 webapp/src-tauri/gen/android/app/tauri.build.gradle.kts
    grep -rl "PushMessagingService" webapp/src-tauri/gen/android/app/build/intermediates/merged_manifests
    grep -rl "com.google.firebase.MESSAGING_EVENT" webapp/src-tauri/gen/android/app/build/intermediates/merged_manifests
    find webapp/src-tauri/gen/android/app/build/outputs/apk -name '*.apk'
    ```

    The first two prove the auto-inclusion worked and the library manifest merged; the last proves
    the APK exists. If `grep` for the plugin in the generated gradle files finds nothing, the
    `links`/`android_path` setup is wrong — fix that, do not hand-edit the generated files.

21. **Tree hygiene and commit**: `git status --short` must show only the new plugin directory
    (including generated `permissions/autogenerated/**` and `permissions/schemas/schema.json`),
    the three edited app files (`Cargo.toml`, `src/lib.rs`, `capabilities/default.json`) and the
    updated `webapp/src-tauri/Cargo.lock` (it gains the `tauri-plugin-push` package entry — commit
    it). Nothing under `gen/android` should be staged by this task. Commit as one commit.

### Tests and gates

Focused first:

- `cd /home/ilia/ruststudy/bot/webapp && pnpm build` — the frontend gate from the outline; must
  stay green (this task changes no frontend code).
- `cd /home/ilia/ruststudy/bot/webapp/src-tauri && cargo check --target aarch64-linux-android` —
  fast Rust gate for the Android branch (plugin crate + app). Optional fallback: if it trips on
  cross-compiler environment variables, proceed with the APK build.
- `test ! -f webapp/src-tauri/gen/android/app/google-services.json` — gate precondition.
- `cd /home/ilia/ruststudy/bot/webapp && pnpm tauri android build --debug --apk --target aarch64`
  — the acceptance gate. It must pass without `google-services.json` and without any
  `gen/android` edit.
- `grep -n "tauri-plugin-push" webapp/src-tauri/gen/android/tauri.settings.gradle webapp/src-tauri/gen/android/app/tauri.build.gradle.kts`
  and the merged-manifest greps from step 20.

Repo gate: `make test` (backend `cargo test`). This task touches no backend file, so it must stay
equal to the result at `dd42cc9`; run it once before the commit if the slice convention requires
the whole gate. No Rust unit tests are added here: the crate's code is Android-only and its
behaviour is exercised by the APK build plus the slice 6/7 device checks.

## Risks

- **Firebase BOM / AGP 9 compatibility.** `firebase-bom:35.2.0` (→ `firebase-messaging 26.0.2`)
  is the newest at plan time and is expected to work with `compileSdk 37` / Kotlin 2.2.10. If
  Gradle reports a Kotlin metadata or `minCompileSdk` conflict, pin `com.google.firebase:firebase-messaging:26.0.2`
  explicitly instead of the BOM, or move to the BOM version Gradle names — do not switch the plugin
  to a third-party FCM crate.
- **Java 8 desugaring.** If `firebase-messaging` fails to compile with `java.time`/API-level
  errors, enable `isCoreLibraryDesugaringEnabled = true` plus
  `coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.1.5")` in the plugin module only.
  Do not raise the app's `minSdk`.
- **Small icon.** The launcher icon is adaptive (`mipmap-anydpi-v26/ic_launcher.xml`), which is
  unsafe as a notification small icon; the service uses the `ic_launcher_foreground` drawable with
  `applicationInfo.icon` as fallback. Keep that fallback chain.
- **Duplicate token events.** The buffered token is replayed on every plugin load and after every
  `get_token`, so `push://token-refresh` may repeat. Harmless: `POST /api/devices` upserts by
  token. Do not add dedupe state.
- **Setup ordering.** `register_android_plugin` is synchronous and Kotlin's `setEventHandler`
  resolves immediately; keep `setEventHandler` free of blocking work so plugin setup cannot
  deadlock. Do not move `getToken` work into plugin setup.
- **Generated Gradle files.** `tauri.settings.gradle` and `app/tauri.build.gradle.kts` are build
  outputs; if they seem stale, run the build (or `cargo clean` in `webapp/src-tauri`) instead of
  editing them, and never run `pnpm tauri android init` again — it would regenerate the manifest,
  `MainActivity.kt` and the app Gradle files and could drop slice 4's deep-link configuration.
- **Capability resolution order.** `push:default` is validated against permissions generated by
  the plugin's build script; if the CLI reports an unknown permission after a partial build,
  `cargo clean` in `webapp/src-tauri` and rebuild before assuming the TOML is wrong.
- **Rejected alternative:** putting the service and notification code in
  `gen/android/app/src/main/java/**` (fewer files, no crate). Rejected because it breaks Tauri's
  local-plugin convention, needs hand edits of committed generated files, and gives slice 6 no
  `plugin:push|*` command contract.

## Open questions

- **Channel display name.** The plugin module has no app string resources, so the channel name is
  the literal `Уведомления`. Assumption recorded; a resource can replace it later without
  contract changes.
- **Notification grouping.** One notification per message, unique id from the clock, no summary
  or grouping. Assumed acceptable for the bot's notification volume; revisit only if slice 7's
  device checks show spam.
- **`request_permission` below API 33.** Assumed `granted` (the permission does not exist and
  notifications are enabled by default). If a device has notifications disabled in system
  settings, the notifier silently drops messages; the JS layer does not need to know.
- **Firebase BOM version.** Assumed `35.2.0`. If Gradle resolution fails at build time, the
  implementer may bump to the newest published BOM or pin `firebase-messaging` directly, and must
  record the chosen version in the commit message.