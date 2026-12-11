# Deploy

The bot runs on a VPS as a Docker container. Every push to `master` triggers GitHub Actions, which runs the tests, builds the image, pushes it to GHCR and restarts the container on the server over SSH.

## Files

- `Dockerfile` — multi-stage build; the runtime image is `debian:bookworm-slim`, runs as a non-root user (uid 10001) and stores the database in `/data/bot.db`.
- `.dockerignore` — keeps `.env`, `bot.db*`, `target` and `.git` out of the build context.
- `docker-compose.yml` — runs `ghcr.io/russianscumer/bot:latest` with `env_file: .env`, the `./data:/data` volume, `restart: unless-stopped` and log rotation.
- `.github/workflows/deploy.yml` — `test` → `build` (push to GHCR) → `deploy` (SSH: `docker compose pull && docker compose up -d`).

## Configuration

Remaining settings come from environment variables (see `src/config.rs`); the nine
schedule settings live in the database and are edited in the web app, see below.

| Variable | Required | Default |
|---|---|---|
| `TELOXIDE_TOKEN` | yes | — |
| `ADMIN_ID` | yes | — |
| `DATABASE_URL` | no | `sqlite://bot.db` (the image sets `sqlite:///data/bot.db`) |
| `RUST_LOG` | no | `info` in the image |
| `WEBAPP_URL` | no | — (web app off; must start with `https://`) |
| `SITE_URL` | no | — (browser link login off; must start with `https://`) |
| `HTTP_ADDR` | no | `0.0.0.0:8080` |
| `WEBAPP_DIR` | no | `/app/webapp` |
| `UPLOADS_DIR` | no | `uploads` (the image sets `/data/uploads`) |
| `LESSON_FILE_MAX_MB` | no | `50` MiB per browser upload for lesson materials, homework, and student work |
| `PUBLIC_REGISTRATION` | no | `false` (closed): tutor self-registration in the bot and Mini App; production stays closed in this rollout |

Attachments above Telegram’s 20 MB download limit need to be uploaded through the
site. The sender can upload the original in place from the lesson page. Students
can download available attachments individually or as a ZIP from each section.

The nine schedule settings — `TIMEZONE`, `WORK_START`, `WORK_END`, `STEP_MINUTES`,
`LESSON_MINUTES`, `REMINDER_MINUTES`, `PAYMENT_REMINDER_DAYS`,
`HOMEWORK_REMINDER_HOURS` and `DIGEST_TIME` — are stored in the `app_settings` table
(one row) and are edited by the tutor on the «Настройки» screen (`/settings`) in the
web app. Environment values for these nine variables are only a seed for the first
start on an empty database; after that the row is the source of truth and editing
`.env` changes nothing. The migration is applied automatically on startup, and saved
edits apply without a restart: `/api/me` and the week view see the new hours and
timezone at once, background jobs on their next tick. Changing the timezone
re-interprets already stored lesson times for display; no data is migrated. If the row
is edited by hand and fails validation, the bot stops at startup with the validation
error — restore the database from the backup.

Defaults used for the seed when a variable is unset: `Europe/Moscow`, 09:00–21:00,
60/60 minutes, lesson reminders `5,30,1440`, payment offsets `1,3`, homework offsets
`3,24`, no digest.

The default lesson length (set on the «Настройки» screen) applies when the student or group
has no lesson duration of its own (set in the web app); a per-lesson duration edit overrides
it for the edited lessons.

### Public registration (`PUBLIC_REGISTRATION`)

`PUBLIC_REGISTRATION` controls tutor self-registration in both the bot and the Mini App. It is
optional; unset means closed, and production stays **closed** in this rollout. See
`docs/MULTITENANCY.md` for the model and compatibility rules.

- Unset, empty, `0` and `false` leave registration closed. `1` and `true` open it
  (case-insensitive, surrounding whitespace ignored). Any other value stops the bot at startup
  with `PUBLIC_REGISTRATION должен быть 1 или 0 (true или false), а получено «<value>»`.
- `src/config.rs` reads the variable once at startup, and `src/main.rs` passes the same value to
  the bot context and to the web `AppState`. The Mini App has no separate build flag; it learns
  the state from `GET /api/me` (`can_register`) and `POST /api/workspaces`.
- There is no website signup. Only signed Telegram `initData` can create a workspace
  (`POST /api/workspaces`); a browser session without a tutor stays refused even with the flag
  on. The bot welcome wizard is the only chat surface.
- To opt in on a local or dev/test server, add `PUBLIC_REGISTRATION=1` to that machine's `.env`
  and restart the bot; in Docker recreate the container with `cd ~/bot && docker compose up -d` so
  compose reloads `.env`. `docker-compose.yml` already passes the whole `.env`
  (`env_file: .env`), so **no compose change is needed**. If a future deployment lists variables
  explicitly under `environment:`, add `PUBLIC_REGISTRATION: "false"` there and change it only
  for a deliberate enablement.
- Never commit `.env`. Leave the variable unset on the production server during this rollout;
  opening registration there is a separate change with its own release note.

## Web app

The image builds the Vue app in `webapp/` in a Node stage (`pnpm build`) and puts the result in
`/app/webapp`. The bot serves it from `WEBAPP_DIR` next to the JSON API under `/api`, on
`HTTP_ADDR`. The web server starts only when `WEBAPP_URL` is set, and the tutor's chat menu button
(«Приложение») then opens the Mini App at that URL.

`docker-compose.yml` publishes the port on the loopback interface only
(`127.0.0.1:8080:8080`), so the app answers on the VPS itself and is not reachable from the
internet directly.

Production TLS: a Cloudflare proxied (orange-cloud) A record `app` points `app.vasiavoron.ru` at
the VPS, and Caddy on the VPS terminates HTTPS with an automatic Let's Encrypt certificate:

```
app.vasiavoron.ru {
    reverse_proxy 127.0.0.1:8080
}
```

- Cloudflare SSL/TLS encryption mode: **Full (strict)**.
- The VPS must accept inbound 80 and 443; the HTTP-01 challenge works through the Cloudflare proxy.
- `~/bot/.env` on the server gets `WEBAPP_URL=https://app.vasiavoron.ru`. A non-`https` value stops
  the bot at startup.
- Once, after this change, the server needs the updated compose file:
  `scp docker-compose.yml user@host:~/bot/`, then on the server `cd ~/bot && docker compose up -d`.

Browser login lives on `site.vasiavoron.ru`; `app.vasiavoron.ru` remains the Mini App URL. Both
domains point at the same backend `127.0.0.1:8080` and the same image; the frontend tells Telegram
from a browser by `initData`, not by domain — inside Telegram nothing changes. Opening
`app.vasiavoron.ru` in a plain browser redirects to `https://site.vasiavoron.ru/` preserving the
hash path (hard-coded in `webapp/src/main.ts`), because the Telegram Login Widget is bound to a
single domain.

- `SITE_URL` enables the one-time bot-link login (`/start weblogin`); the web server itself still
  starts only when `WEBAPP_URL` is set. The widget endpoint does not check `SITE_URL` — the
  widget's domain binding is configured in BotFather.
- Uploaded files (test answers, materials, homework, student works) are stored under `UPLOADS_DIR`
  — `/data/uploads` in the image, inside the persistent `/data` volume. No `docker-compose.yml` or
  `Dockerfile` change was needed for the browser feature.

## Browser login setup (manual)

These steps happen outside the repo — in the Cloudflare dashboard, on the VPS and in BotFather.
They are MANUAL: CI and agents cannot perform them. Do them once, by hand, when shipping the
browser feature. No repo config change is required: `UPLOADS_DIR=/data/uploads`, the `/data`
volume and the loopback-only port are already correct.

1. Cloudflare DNS: add a proxied (orange-cloud) A record `site` pointing at the same VPS IP as the
   existing `app` record. SSL/TLS encryption mode stays **Full (strict)**.
2. Caddy on the VPS: add a second block next to the `app` one and reload Caddy:

   ```
   site.vasiavoron.ru {
       reverse_proxy 127.0.0.1:8080
   }
   ```

   Automatic Let's Encrypt TLS; the HTTP-01 challenge works through the Cloudflare proxy exactly
   as for `app` (inbound 80/443 already required).
3. Server environment: add `SITE_URL=https://site.vasiavoron.ru` to the existing `~/bot/.env`
   (keep `WEBAPP_URL=https://app.vasiavoron.ru`). A non-`https` value stops the bot at startup.
   Restart the container to pick it up: `cd ~/bot && docker compose up -d`. Never commit `.env`.
4. BotFather (one-time): `/setdomain` → choose the bot → send `site.vasiavoron.ru`. This binds the
   Telegram Login Widget to the domain; without it the widget will not authenticate on `site.*`.
5. Verify in a plain browser: `https://site.vasiavoron.ru` shows the login screen; log in via the
   widget; log in via «Войти через бота» (the bot answers `/start weblogin` with a one-time link
   valid 10 minutes); as the tutor, upload a material and a homework file; as a student,
   view/download files and upload a work.

The widget script (`https://telegram.org/js/telegram-widget.js?22`) is embedded by the frontend
with the bot username from `GET /api/auth/info` — there is nothing else to configure for the widget.

## Local build

Without Docker:

```sh
cargo test
cargo build --release
./target/release/bot   # reads .env from the current directory
```

With Docker:

```sh
docker build -t bot:local .
mkdir -p data && sudo chown 10001:10001 data
docker run --rm --env-file .env -v "$PWD/data:/data" bot:local
```

## One-time server setup

1. Install Docker and the compose plugin on the VPS. Add the deploy user to the `docker` group.
2. Create the bot directory and copy the compose file:
   ```sh
   ssh user@host 'mkdir -p ~/bot/data && sudo chown 10001:10001 ~/bot/data'
   scp docker-compose.yml user@host:~/bot/
   ```
3. Create `~/bot/.env` on the server with `TELOXIDE_TOKEN`, `ADMIN_ID` and any optional settings. Do not set `DATABASE_URL`; the image already points it at `/data`. Never commit this file.
4. Optional: move the existing database so no data is lost:
   ```sh
   scp bot.db user@host:~/bot/data/bot.db
   ssh user@host 'sudo chown 10001:10001 ~/bot/data/bot.db'
   ```
5. Create a deploy key and authorize it on the server:
   ```sh
   ssh-keygen -t ed25519 -f deploy_key -N ""
   ssh-copy-id -i deploy_key.pub user@host
   ```
6. In GitHub → Settings → Secrets and variables → Actions, add:
   - `SSH_HOST` — server IP or hostname
   - `SSH_USER` — the deploy user
   - `SSH_KEY` — the contents of `deploy_key` (private key)
7. GHCR packages are private by default. After the first successful build, either make the package public (GitHub → Packages → bot → Package settings) or log in on the server with a personal access token that has `read:packages`:
   ```sh
   echo <PAT> | docker login ghcr.io -u <github-user> --password-stdin
   ```

## Deploying

Push to `master` (or run the workflow manually via `workflow_dispatch`):

```sh
git push origin master
gh run watch
```

On the server:

```sh
cd ~/bot
docker compose logs -f bot     # follow logs
docker compose ps              # status
docker compose restart         # restart; data in ./data persists
```

## Multi-tutor rollout

This release makes one deployment safe for several tutor workspaces in one database. Registration
stays closed in production: the release changes isolation, `/users` and the background jobs, not
signup availability. See `docs/MULTITENANCY.md` for the model and compatibility rules.

Preconditions:

- The isolation work is in the deployed commit: the two-tutor matrix and the unscoped-query audit
  pass, and `cargo test` and `cargo check --all-targets` are green on that commit.
- The deployed image contains the `Db::people()` read for `/users`, per-tutor job scopes, and the
  bootstrap/role regressions (`bootstrap_adopts_nothing_after_a_second_tutor_is_registered`,
  `bootstrap_refuses_a_foreign_admin_id`, `register_refuses_a_legacy_role_after_upgrade`).

Before the first start on the new schema, back up the database and uploads. Replace `<new-sha>`
with the deployed commit:

```sh
cd ~/bot
sqlite3 data/bot.db ".backup data/bot.db.before-<new-sha>"
tar -C data -czf data/uploads.before-<new-sha>.tgz uploads
```

Deploy the image normally (see Deploying). On start the embedded migrations run and
`Db::bootstrap_owner(ADMIN_ID)` recognizes the existing admin: the same `ADMIN_ID` owns the
bootstrap workspace, `Config::is_admin`/`Role::of` keep recognizing it in the bot and Mini App,
and the tutor does **not** register again. Existing sessions, password logins, Telegram links and
invites keep working; legacy sessions resolve until they expire.

Do not change `ADMIN_ID` on an existing database. `bootstrap_owner` refuses an id that does not
match the stored tutors, and a legacy student or parent role cannot register as a tutor.

Verify after deploy:

- The logs show the `owner bootstrap` lines and no failed migration.
- `GET /api/me` for the tutor is unchanged (same role, workspace and settings).
- A stranger still gets the closed registration hint.
- On a dev/test server with `PUBLIC_REGISTRATION=1`: a second signed Telegram identity reaches
  `role: "unregistered"`, creates a workspace, and the two-tutor matrix stays clean
  (`PRAGMA foreign_key_check`, two-tutor tests).

Registration policy: production remains closed in this rollout. Opening it later is a separate
change with its own release note.

## Release notes

To announce a release, add a new entry at the top of `src/RELEASES.md` before merging to `master`. On start the bot sends it once to the tutor and the active students.

- Ids are dates (`## YYYY-MM-DD`, `.2` for a second release on the same day). Never rename a deployed id: it would be sent again.
- A deploy without a new entry sends nothing.
- Running the bot locally with the production token and a copy of the production DB that lacks the mark would send the announcement for real.

## Rollback

If the problem is only public registration, remove `PUBLIC_REGISTRATION` from `~/bot/.env` (or set
it to `0`) and recreate the container with `cd ~/bot && docker compose up -d` so compose reloads the
file. New signups stop, existing tutors keep working, and no data restore is needed. This is the
first rollback to try.

Every build is also tagged with the commit SHA. To roll back to a build whose database schema is compatible, set the image tag in `~/bot/docker-compose.yml` to a previous SHA and run `docker compose up -d`. This image-only rollback is not valid across a release that changed keys: the old binary may refuse to start or read the migrated rows under the wrong owner, so restore the pre-upgrade database and uploads first as described below.

Migrations are forward-only and run automatically on startup. The multi-tutor releases rebuild tables and change per-tutor keys (`students`, `parents`, `groups`, `material_drafts`, `payment_settings`), and an older image cannot read the migrated database reliably. Take a database and uploads backup before every upgrade across such a release. Replace `<new-sha>` with the new commit:

```sh
cd ~/bot
docker compose ps
sqlite3 data/bot.db ".backup data/bot.db.before-<new-sha>"
tar -C data -czf data/uploads.before-<new-sha>.tgz uploads
```

To roll back across a release that changed keys, stop the container and restore that pre-upgrade database **and** the uploads snapshot:

```sh
# stop on a failed restore; do not start any image over a half-restored database
set -e
cd ~/bot
docker compose stop bot
cp "data/bot.db.before-<new-sha>" data/bot.db
# stale WAL files of the upgraded database must not be replayed
rm -f data/bot.db-wal data/bot.db-shm
rm -rf data/uploads
tar -C data -xzf data/uploads.before-<new-sha>.tgz
```

Restoring the uploads snapshot makes the files match the restored database exactly. Uploads are
additive, so keeping the current `uploads/` folder is also safe, but files uploaded after the
snapshot would then have no rows pointing at them; restoring the snapshot drops them together with
those rows.

The container is still stopped: the restored database has the old schema, so the current image must not start against it. Set `image:` in `~/bot/docker-compose.yml` to the previous build's commit SHA (`<previous-sha>`), then verify the resolved image with:

```sh
docker compose config | grep 'image:'
# must print ...:<previous-sha>; stop if it names <new-sha> or latest
```

Start the previous image only after that check, as a separate step:

```sh
docker compose up -d
```

Without restoring the pre-upgrade database and uploads, rolling back past a key-changing migration is unsupported: the old binary may refuse to start or read the rows under the wrong owner. An old image must never start against the migrated database without that restore.

## Notes

- Only one instance may poll Telegram per token. Stop the local bot once the server is running, otherwise you get `TerminatedByOtherGetUpdates`.
- Migrations in `migrations/` are embedded in the binary and applied automatically on startup.
- Back up `~/bot/data` regularly — both `bot.db` and the `uploads/` folder. For the database, e.g. a cron job that runs `sqlite3 bot.db ".backup backup.db"`.
