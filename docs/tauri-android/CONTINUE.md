# Tauri v2 Android app — continuation guide

Date paused: 2026-12-04. Repo: `/home/ilia/ruststudy/bot`.
**Work branch: `mobile-app-tauri`** (checked out, clean, HEAD `bbe3bd6`).
`dev` keeps the backend commits (already pushed to origin/dev); do NOT commit Tauri work to dev.

All plans/reports now live in THIS directory (`docs/tauri-android/`); historical run
records also copied to `~/.config/opencode/runs/bot/2026-12-04-tauri-android/`.
Older plan/report files reference `~/.claude/runs/...` paths — that folder was deleted;
read the equivalents here or under `~/.config/opencode/runs/`.

## What this run is

Android version of the Vue webapp (`webapp/`) via Tauri v2, talking to
`https://site.vasiavoron.ru`, taking over all bot notifications via FCM push.
User-confirmed decisions: FCM + server fan-out from `notify.rs`; phone+password auth
(Telegram widget hidden on Android) + bot one-time link via App Links; package
`ru.vasiavoron.tutor`. Full design: `outline.md` in this directory (7 slices, 10 tasks).

## Progress

| Slice | Status | Commits | Review |
|---|---|---|---|
| 1 Backend Bearer auth + token bodies + CORS | ✅ done | `471ab74` (on dev too) | Approved, 2 minor report-only notes |
| 2 Device registry (`devices` table, /api/devices) | ✅ done | `0acb1f9` (on dev too) | Approved, no issues |
| 3 FCM client + notify fan-out | ✅ done | `deca91f`, `be41020` (on dev too) | Approved, no issues |
| 4 Tauri shell + gen/android + deep-link + assetlinks | ✅ done | `dd42cc9` | Approved, no issues |
| 5 tauri-plugin-push crate + google-services gating | ✅ done | `5f7381a`, `bbe3bd6` | Approved, no issues |
| 6 Webapp native adaptation | ⏸ task 1 PLANNED, not implemented; task 2 not planned | — | — |
| 7 Native file open/save + docs + device verification | ⏸ not started | — | — |

All plans/reports live in this directory: `s<K>t<N>-plan.md` / `s<K>t<N>-report.md`.
Backend gate: 601/601 (`make test`). APK gate green without google-services.json.

## Resume here — exact next steps

Workflow per CLAUDE.md: one designer per task → one implementer per task → one reviewer
per slice (range SLICE_BASE..HEAD) → fix wave if needed → next slice.
Agents: designer/implementer/reviewer all on `alibaba-token-plan/deepseek-v4.1-flash-1017`
(config `~/.config/opencode/agents/*.md`). Scout: qwen3.8-flash.

1. **Slice 6 task 1 — implement.** Plan READY: `s6t1-plan.md` (W3, native transport:
   `native.ts`, API_BASE, Bearer from localStorage `tutor_session_token`, four auth calls
   store token). Dispatch implementer with brief = that plan, report = `s6t1-report.md`,
   branch mobile-app-tauri, HEAD bbe3bd6. Designer gotchas:
   - only 4 fetch sites, all api.ts; `request` reuses `authHeaders()` (tma precedence via else)
   - native.ts helpers self-guard with isNative() — no mode branches at call sites
   - logout clears token in `finally` AFTER request settles; token written before auth
     promise resolves
   - no caller edits needed; don't touch openBlob/saveBlob (slice 7) or create push.ts (task 2)
   - `pnpm tauri dev` can't verify native transport (devUrl origin outside CORS allowlist);
     gate is `cd webapp && pnpm build`
2. **Slice 6 task 2 — design then implement.** "native UI + push/deep-link lifecycle"
   (outline Slice 6): new `webapp/src/push.ts`, hide widget in LoginView native mode,
   deep-link getCurrent/onOpenUrl → router.replace(fragment), after session load:
   request_permission → get_token → POST /api/devices, token-refresh re-register,
   logout deletes device BEFORE api.logout. Designer must read s6t1-plan.md Interfaces
   and the ACTUAL committed native.ts/api.ts. Plugin JS contract in outline Global
   constraints: `plugin:push|get_token` → {token}, `plugin:push|request_permission` →
   {status}, event `push://token-refresh` {token}.
3. **Review slice 6**: range `bbe3bd6..HEAD`, plans s6t1/s6t2, outline for constraints.
4. **Slice 7 task 1** (design→implement): native blob open/save via @tauri-apps/plugin-fs
   (BaseDirectory.Temp) + plugin-opener openPath; capabilities temp scope; browser branch
   untouched. W2.
5. **Slice 7 task 2** (design→implement): docs PROGRESS.md/REPORT.md/deploy.md
   (FCM_SERVICE_ACCOUNT env row, Firebase setup, App Links steps) + manual device
   checklist (outline Slice 7 lists the checks). W1.
6. **Review slice 7**, then final report to user.

## Environment (verified working)

- ANDROID_HOME=/home/ilia/Android/Sdk, NDK_HOME=/home/ilia/Android/Sdk/ndk/30.0.16248370
  (NDK 30 WORKS — no fallback needed; fallback order if ever required: 29.0.13846066, 27.0.12077973)
- Java 21, rustc 1.99, all 4 android rust targets, node 22, pnpm 10.28.1
- tauri-cli: `pnpm tauri` (@tauri-apps/cli 2.13.0 in webapp devDeps); cargo-tauri 2.13.0 also global
- APK gate: `cd webapp && pnpm tauri android build --debug --apk --target aarch64`
  (--apk alone = release!). Long builds: run in background, ≥30–60 min first time.
- Backend gate: `make test` (601 tests; 4 pre-existing dead-code warnings in models.rs — not ours)
- Frontend gate: `cd webapp && pnpm build` (vue-tsc + vite)

## Waiting on user (not blocking slices 6–7 code)

- **Firebase project**: `google-services.json` → drop at
  `webapp/src-tauri/gen/android/app/google-services.json` (gitignored; Gradle applies
  google-services plugin only when present). Service-account JSON → server `/data`,
  env `FCM_SERVICE_ACCOUNT=/data/fcm-service-account.json` (unset = push disabled, bot fine).
- **Release keystore SHA-256** → fill `sha256_cert_fingerprints` in
  `webapp/public/.well-known/assetlinks.json` (currently `[]` = App Links unverified,
  bot links open in browser; password login in-app works regardless). Debug keystore
  fingerprint can verify debug builds.
- **App icon**: placeholder flat #85ced1 motif; user may want real branding (OpenDesign run).
- Device for manual end-to-end checks (slice 7 checklist).

## Key contracts (bind remaining tasks — full text in outline.md Global constraints)

- API base native: `https://site.vasiavoron.ru`; browser/Telegram keep relative `/api`.
- isNative() = `'__TAURI_INTERNALS__' in window`; native-only code behind dynamic import().
- Auth: `Authorization: Bearer <raw session token>`; login routes return 200 {"token"};
  localStorage key `tutor_session_token` via native.ts helpers only.
- Devices: POST /api/devices {"token"} → 204; DELETE /api/devices/{token} → 204 owner-scoped.
- FCM payload data-only: {title:"Приложение", body:≤1000 chars, route:"/lesson/<id>"|"/"};
  fan-out already live in notify.rs send/send_with/send_photo_with (before negative-id return).
- Deep links: `https://site.vasiavoron.ru/#<route>`; fragment → router.replace; empty → home.
- Never commit: .env, service-account JSON, google-services.json, keystores.
- gen/android committed; tauri android init would wipe google-services gating edits (README warns).

## Gotchas learned this run

- Quota errors on alibaba-token-plan can kill subagents mid-dispatch — check output file
  exists before assuming a plan was written; re-dispatch is safe (repo untouched).
- Tauri CLI Gradle output is quiet: prove plugin activation via generated values.xml/APK
  contents, not log grep.
- App Links intent filter appears in AndroidManifest only AFTER first android build.
- `pnpm tauri icon` needs gen/android res dirs to exist (run after android init).
- Notification small icon must be ic_launcher_foreground, not adaptive mipmap (crash risk).
- Kotlin @Command names (getToken/requestPermission/setEventHandler) differ from JS
  command names (get_token/request_permission).