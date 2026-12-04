# Report — Slice 4 / Task 1: Tauri v2 Android shell

Branch: `mobile-app-tauri`
Commit: `dd42cc9 android: Tauri-проект, gen/android, deep-link, assetlinks`
Pre-task `git diff --stat`: empty (tree clean at `8f343ce`); post-commit: empty.

## What was implemented

All steps of `s4t1-plan.md` § Task 1, in plan order:

1. `webapp/package.json` — added `@tauri-apps/api@2.13.0`, `@tauri-apps/plugin-deep-link@2.6.3`,
   `@tauri-apps/cli@2.13.0` (devDependency) and the `"tauri": "tauri"` script; `pnpm install`
   regenerated `webapp/pnpm-lock.yaml`.
2. Hand-written `webapp/src-tauri`: `Cargo.toml`, `build.rs`, `src/lib.rs` (deep-link plugin
   registered), `src/main.rs`, `tauri.conf.json` (`identifier ru.vasiavoron.tutor`,
   `productName Приложение`, `frontendDist ../dist`, `devUrl http://localhost:5173`,
   `app.windows[0].useHttpsScheme: true`, `plugins.deep-link.mobile` App Links entry for
   `https://site.vasiavoron.ru`), `capabilities/default.json`
   (`core:default`, `deep-link:default`), `.gitignore`, `app-icon.svg`.
3. `pnpm tauri android init --ci` generated `webapp/src-tauri/gen/android` (committed).
4. `pnpm tauri icon src-tauri/app-icon.svg --ios-color '#85ced1'` after init → `icons/**`
   (desktop/iOS set) and Android mipmaps inside `gen/android/app/src/main/res/` (192×192 for
   xxxhdpi). No `icons/android/` directory.
5. `webapp/public/.well-known/assetlinks.json` placeholder (empty fingerprint list, deliberate).
6. `Dockerfile` webapp stage: `COPY webapp/public ./public` after `COPY webapp/src ./src`.
7. Root `.gitignore`: the exact Tauri/Android block from the plan.
8. `Makefile`: `.PHONY` extended with `android-dev android-build`; both targets added.

The App Link intent filter (`<!-- DEEP LINK PLUGIN. AUTO-GENERATED. DO NOT REMOVE. -->` with
`autoVerify="true"`, `scheme https`, `host site.vasiavoron.ru`, `pathPrefix /`) was injected by the
plugin build script during the Rust build and is committed in
`gen/android/app/src/main/AndroidManifest.xml`.

## Deviations from the plan (one)

`webapp/src-tauri/Cargo.toml` additionally declares `serde_json = "1"`. The plan's exact content
does not compile: `tauri::generate_context!()` expands to code that refers to `::serde_json`, and
the first gate run failed with `error[E0433]: cannot find serde_json in the list of imported
crates` (twice, both from `src/lib.rs:5`). Adding the one line is the narrowest fix; `serde` was
not needed and was not added. This is the only content change relative to the plan's literal file
contents.

Also: `python`-free note — `Cargo.lock` was not produced by `android init` as the plan predicted
(it appeared during the first `cargo build` of the gate), which is harmless; it is committed.

## NDK

No fallback was needed. Both gate runs reported
`Info Using installed NDK: /home/ilia/Android/Sdk/ndk/30.0.16248370` and succeeded; NDK
29.0.13846066 was not installed. No crate, Gradle or wry files were patched.

## Checks run (all at HEAD)

| Check | Command | Result |
| --- | --- | --- |
| CLI version | `cd webapp && pnpm tauri --version` | `tauri-cli 2.13.0` (local devDependency; script from `node_modules/.bin`) — PASS |
| Frontend build | `cd webapp && pnpm build` | exits 0; `dist/.well-known/assetlinks.json` printed, matches the source JSON — PASS |
| Android gate (first) | `cd webapp && pnpm tauri android build --debug --apk --target aarch64` | first attempt FAILED: `E0433 cannot find serde_json` (Cargo.toml, see deviation). After the dependency fix: exit 0, `Finished 1 APK at: .../app/build/outputs/apk/universal/debug/app-universal-debug.apk` — PASS |
| Android gate (at HEAD) | same command after the final amend | exit 0, `Configuration cache entry reused.` / `Finished 1 APK at: .../app-universal-debug.apk` — PASS |
| Manifest filter | `grep -n 'android:autoVerify\|site.vasiavoron.ru\|pathPrefix' .../AndroidManifest.xml` | lines 26/33/36 show `autoVerify="true"`, `host="site.vasiavoron.ru"`, `pathPrefix="/"` between the AUTO-GENERATED markers — PASS |
| google-services | `test ! -e webapp/src-tauri/gen/android/app/google-services.json` | absent; root `.gitignore` ignores it — PASS |
| Ignore rules | `git check-ignore -v .../app/build .../app/tauri.properties .../local.properties .../gen/schemas`; `git check-ignore AndroidManifest.xml` | build/tauri.properties/local.properties/gen schemas matched by the generated + root `.gitignore`; manifest exits 1 (tracked) — PASS |
| Makefile | `make -n android-build` | prints `cd webapp && pnpm tauri android build --debug --apk` — PASS |
| Repo gate | `make test` | `test result: ok. 601 passed; 0 failed` — PASS |
| Tree after build | `git status --short` | empty — PASS |

Timing: the first (failing) run took ~4.5 minutes to reach the `serde_json` error; the successful
run after the fix took ~5.5 minutes (18:51–18:56), because most Rust crates were already compiled
and Gradle/AGP were downloaded in that run. The re-run at HEAD took seconds (Gradle configuration
cache reuse).

## Files changed

Modified: `.gitignore`, `Dockerfile`, `Makefile`, `webapp/package.json`, `webapp/pnpm-lock.yaml`.

Added (92 files in the commit): `webapp/public/.well-known/assetlinks.json`;
`webapp/src-tauri/{.gitignore,Cargo.toml,Cargo.lock,build.rs,tauri.conf.json,app-icon.svg}`,
`capabilities/default.json`, `src/{lib.rs,main.rs}`, `icons/**` (desktop + iOS + `icon.png`),
`gen/android/**` (project sources, `gradle/wrapper/gradle-wrapper.jar`, rewritten
`AndroidManifest.xml`).

Not committed (ignored): `target/`, `gen/schemas/`, `gen/android/.gradle/`, `.kotlin/`,
`**/build/`, `local.properties`, `tauri.properties`, `tauri.settings.gradle`,
`app/tauri.build.gradle.kts`, `app/src/main/assets/`, `app/src/main/jniLibs/`,
`app/proguard-tauri.pro`, `app/src/main/java/**/generated/`.

## Self-review findings

- Files I authored initially lacked a trailing newline (package.json lost its existing one);
  fixed before the single amended commit. No other issues found on re-reading the diff.
- `tauri.conf.json` keeps `useHttpsScheme` on `app.windows[0]` per the verified 2.13.0 schema.
- No `webapp/src/**`, backend, docs, or slice-5/6 files touched.

## Added surface and tradeoffs

- `serde_json = "1"` dependency (required by `tauri::generate_context!`; one crate already in the
  dependency tree of tauri, so no new download).
- `Makefile` targets `android-dev`, `android-build` and the Dockerfile `COPY webapp/public ./public`
  are exactly the plan's additions; nothing else was added.

## Concerns

None blocking. Note for slice 5/7: never re-run `tauri android init` — it would regenerate
`gen/android` and drop the committed manifest filter and future Gradle edits.