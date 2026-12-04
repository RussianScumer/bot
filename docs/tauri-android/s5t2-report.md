# Slice 5, Task 2 — report: google-services conditional gating + build docs

Repo: `/home/ilia/ruststudy/bot`, branch `mobile-app-tauri`.
Base: `5f7381a`. Commit: `bbe3bd6 android: условное подключение google-services и заметки по сборке`.

## Implemented

1. `webapp/src-tauri/gen/android/build.gradle.kts` (tracked): added one line inside the existing
   `buildscript { dependencies { … } }`:
   `classpath("com.google.gms:google-services:4.6.0")` after the Kotlin plugin classpath.
   Nothing else changed.
2. `webapp/src-tauri/gen/android/app/build.gradle.kts` (tracked): appended at the very end,
   after `apply(from = file("tauri.build.gradle.kts"))`:

   ```kotlin
   if (file("google-services.json").exists()) {
       apply(plugin = "com.google.gms.google-services")
   }
   ```

   The `android { }` / debug `buildTypes` block is untouched, so the CLI's
   `sync_debug_application_id_suffix` rewrite is still a no-op.
3. `webapp/src-tauri/README.md` (new, Russian, 18 lines): drop-in path
   `webapp/src-tauri/gen/android/app/google-services.json`, gitignored, both build modes,
   `package_name = ru.vasiavoron.tutor`, plugin `4.6.0`, and the warning that a repeated
   `tauri android init` regenerates both Gradle files and the two edits must be re-applied.

No changes to the plugin crate, `tauri.conf.json`, `settings.gradle`, generated
`tauri.settings.gradle` / `app/tauri.build.gradle.kts`, manifest, Kotlin/Rust/JS/backend,
`.gitignore`. No `tauri android init` was run.

## Preflight (before edits)

```
$ git status --short            # empty
$ git ls-files webapp/src-tauri/gen/android/build.gradle.kts webapp/src-tauri/gen/android/app/build.gradle.kts
webapp/src-tauri/gen/android/app/build.gradle.kts
webapp/src-tauri/gen/android/build.gradle.kts
$ test ! -f webapp/src-tauri/gen/android/app/google-services.json && echo absent
absent
$ git check-ignore -v webapp/src-tauri/gen/android/app/google-services.json
.gitignore:19:/webapp/src-tauri/gen/android/app/google-services.json	webapp/src-tauri/gen/android/app/google-services.json
```

## Gates

All commands run with `ANDROID_HOME=/home/ilia/Android/Sdk`,
`NDK_HOME=/home/ilia/Android/Sdk/ndk/30.0.16248370`.

### 1. Frontend gate — PASS

```
$ cd webapp && pnpm build
> vue-tsc --noEmit && vite build
✓ 120 modules transformed.
✓ built in 1.74s
```

### 2. No-credentials Android build — PASS

```
$ test ! -f webapp/src-tauri/gen/android/app/google-services.json   # absent
$ cd webapp && pnpm tauri android build --debug --apk --target aarch64   # -> /tmp/opencode/gs-off.log
EXIT=0
    Finished 1 APK at:
        /home/ilia/ruststudy/bot/webapp/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
$ grep -c "GoogleServices" /tmp/opencode/gs-off.log
0
```

### 3. With-sample-credentials build — PASS

Sample `google-services.json` written to `gen/android/app/` with the plan's invented values
(`project_number` 123456789012, `project_id` tutor-build-check, `mobilesdk_app_id`
1:123456789012:android:0123456789abcdef, `api_key` AIzaSyDummyKeyForBuildVerificationOnly1,
`package_name` exactly `ru.vasiavoron.tutor`).

```
$ git check-ignore -v webapp/src-tauri/gen/android/app/google-services.json
.gitignore:19:/webapp/src-tauri/gen/android/app/google-services.json	...
$ git status --short      # google-services.json NOT listed
$ cd webapp && pnpm tauri android build --debug --apk --target aarch64   # -> /tmp/opencode/gs-on.log
EXIT=0
    Finished 1 APK at: .../app-universal-debug.apk
```

Proof the plugin ran and generated resources (the exact sample values appear only in the
generated output and in the APK built with the file):

```
$ find .../gen/android/app/build/generated -type f -name values.xml | xargs ls -l
-rw-r--r-- 1 ilia ilia 652 дек  4 19:46 .../build/generated/res/processUniversalDebugGoogleServices/values/values.xml
$ grep -rhoE '<string name="(google_app_id|gcm_defaultSenderId|project_id|google_api_key)"[^>]*>[^<]*' .../gen/android/app/build/generated
<string name="gcm_defaultSenderId" translatable="false">123456789012
<string name="google_api_key" translatable="false">AIzaSyDummyKeyForBuildVerificationOnly1
<string name="google_app_id" translatable="false">1:123456789012:android:0123456789abcdef
<string name="project_id" translatable="false">tutor-build-check
```

All four expected values match the sample exactly. The dummy API key was also present inside the
APK produced by this build. No configuration-cache reset was needed: Gradle reported
`Configuration cache entry stored` (entry recomputed, not reused), i.e. the `File.exists()` check
was re-evaluated as expected.

### 4. Sample deleted, no-credentials build again — PASS

```
$ rm webapp/src-tauri/gen/android/app/google-services.json
$ test ! -f ... && echo deleted-ok
deleted-ok
$ cd webapp && pnpm tauri android build --debug --apk --target aarch64   # -> /tmp/opencode/gs-off2.log
EXIT=0
    Finished 1 APK at: .../app-universal-debug.apk
$ grep -c "GoogleServices" /tmp/opencode/gs-off2.log
0
$ unzip -p .../app-universal-debug.apk resources.arsc | grep -ac AIzaSyDummyKeyForBuildVerificationOnly1
0
```

The APK was rewritten by this build (mtime 19:46:39, log end 19:46:39) and no longer contains the
sample Firebase resources, proving the conditional apply is off when the file is absent.

### 5. Repo gate — PASS

```
$ cd /home/ilia/ruststudy/bot && make test   # cargo test
test result: ok. 601 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 16.01s
```

Matches the task-1 baseline (601 passed).

## Tree hygiene

Before commit, `git status --short` listed only the three intended paths
(two modified `build.gradle.kts` + new `README.md`); `git diff --stat` was
`2 files changed, 5 insertions(+)` plus the untracked README. The sample JSON was deleted
(unignored but never staged; `git add -f` never used). After commit the worktree is clean
(`git status --short` empty, `git diff --stat` empty).

## Evidence caveat (concern)

The plan expected `BUILD SUCCESSFUL` and a `processUniversalDebugGoogleServices` line in the
build log. This Tauri CLI version runs Gradle with quiet output, so the log never contains
Gradle's `BUILD SUCCESSFUL` line nor per-task names (grep count is 0 even for the build that did
run the plugin). Exit code 0 plus `Finished 1 APK` from the CLI is the success signal; the
positive proof of the plugin run is the generated
`build/generated/res/processUniversalDebugGoogleServices/values/values.xml` containing exactly
the sample values (values that exist nowhere else in the tree), and the negative proof is the
absent dummy key in the final APK.

## Self-review

Read the full committed diff: one classpath line, one three-line conditional at the documented
spot, and the README with only the four required facts. Nothing outside the brief's files
changed; no extra modes/config/abstraction added; the pinned version is 4.6.0; no `.gitignore`
change; tree clean.