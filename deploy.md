# Deploy

The bot runs on a VPS as a Docker container. Every push to `master` triggers GitHub Actions, which runs the tests, builds the image, pushes it to GHCR and restarts the container on the server over SSH.

## Files

- `Dockerfile` — multi-stage build; the runtime image is `debian:bookworm-slim`, runs as a non-root user (uid 10001) and stores the database in `/data/bot.db`.
- `.dockerignore` — keeps `.env`, `bot.db*`, `target` and `.git` out of the build context.
- `docker-compose.yml` — runs `${BOT_IMAGE:-ghcr.io/russianscumer/bot:latest}` (override `BOT_IMAGE` with a digest-pinned image) with host networking (`network_mode: host`), `HTTP_ADDR=127.0.0.1:8080`, `env_file: .env`, the `./data:/data` volume, `restart: unless-stopped` and log rotation.
- `.github/workflows/deploy.yml` — `test` → `build` (push to GHCR, expose the image digest) → `deploy` (SSH: validate the digest, `docker pull` the digest reference, recreate the container with `BOT_IMAGE`, verify the running container's image ID). No mutable tag pull.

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
| `HTTP_ADDR` | no | `0.0.0.0:8080` (compose overrides to `127.0.0.1:8080`) |
| `TRUSTED_PROXIES` | no | `127.0.0.1,::1` (comma-separated IPs of immediate proxy peers whose `X-Forwarded-For` is trusted; invalid entries stop startup) |
| `WEBAPP_DIR` | no | `/app/webapp` |
| `UPLOADS_DIR` | no | `uploads` (the image sets `/data/uploads`) |
| `PUBLIC_REGISTRATION` | no | `false` (closed): tutor self-registration in the bot and Mini App; production stays closed in this rollout |
| `LESSON_FILE_MAX_MB` | no | `50` MiB per browser upload for lesson materials, homework, and student work |

`TRUSTED_PROXIES` is a comma-separated list of IP addresses (not CIDRs); unset or empty uses
`127.0.0.1,::1`. Forwarding headers are read only when the immediate socket peer is in this
list; otherwise the socket address is used. The app never trusts `CF-Connecting-IP`, and
Cloudflare's published ranges belong in Caddy, not in the app's `TRUSTED_PROXIES`. An invalid
entry stops startup with
`TRUSTED_PROXIES должен быть списком IP-адресов через запятую, например 127.0.0.1,::1, а получено «<value>»`.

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

`docker-compose.yml` uses host networking for the bot container and sets
`HTTP_ADDR=127.0.0.1:8080` (compose `environment` overrides `.env`), so the app listens only on
the VPS loopback interface, is not reachable from the internet directly, and Caddy's immediate
peer is really `127.0.0.1` rather than a Docker bridge gateway. The default `TRUSTED_PROXIES`
list keeps that loopback peer trusted.

Production TLS: Cloudflare proxied (orange-cloud) A records `app` and `site` point
`app.vasiavoron.ru` and `site.vasiavoron.ru` at the VPS, and Caddy 2.8+ on the VPS terminates
HTTPS with automatic Let's Encrypt certificates. Caddy is the sanitizing proxy: its global
config trusts Cloudflare's published IP ranges and reads `CF-Connecting-IP` only from those
peers, and each `reverse_proxy` block overwrites the upstream `X-Forwarded-For` header with the
resolved `{client_ip}` so the loopback-only app receives the real client address:

```
{
	servers {
		trusted_proxies static 173.245.48.0/20 103.21.244.0/22 103.22.200.0/22 103.31.4.0/22 141.101.64.0/18 108.162.192.0/18 190.93.240.0/20 188.114.96.0/20 197.234.240.0/22 198.41.128.0/17 162.158.0.0/15 104.16.0.0/13 104.24.0.0/14 172.64.0.0/13 131.0.72.0/22 2400:cb00::/32 2606:4700::/32 2803:f800::/32 2405:b500::/32 2405:8100::/32 2a06:98c0::/29 2c0f:f248::/32
		client_ip_headers CF-Connecting-IP
	}
}

app.vasiavoron.ru {
	reverse_proxy 127.0.0.1:8080 {
		header_up X-Forwarded-For {client_ip}
	}
}

site.vasiavoron.ru {
	reverse_proxy 127.0.0.1:8080 {
		header_up X-Forwarded-For {client_ip}
	}
}
```

- The ranges above are Cloudflare's published IPv4/IPv6 lists at
  `https://www.cloudflare.com/ips-v4` and `https://www.cloudflare.com/ips-v6`; update them in
  Caddy when Cloudflare publishes changes. Cloudflare ranges belong only in Caddy, never in the
  app's `TRUSTED_PROXIES`.
- Caddy trusts `CF-Connecting-IP` only from Cloudflare peers. The
  `header_up X-Forwarded-For {client_ip}` directive in every `reverse_proxy` block replaces the
  forwarded chain with the resolved client address (`CF-Connecting-IP` for Cloudflare peers, the
  real socket address for direct connections). Without that override `reverse_proxy` carries the
  incoming header and appends the socket peer (the Cloudflare edge IP), so the app would select
  the edge IP as the rightmost untrusted hop; direct connections to the origin cannot spoof the
  header because Caddy overwrites it. The app ignores `CF-Connecting-IP` entirely, trusts
  `X-Forwarded-For` only from an immediate peer in `TRUSTED_PROXIES` (loopback here), and picks
  the rightmost untrusted hop.
- Cloudflare SSL/TLS encryption mode: **Full (strict)**.
- The VPS must accept inbound 80 and 443; the HTTP-01 challenge works through the Cloudflare proxy.
- `~/bot/.env` on the server gets `WEBAPP_URL=https://app.vasiavoron.ru`. A non-`https` value stops
  the bot at startup.
- Rollout: update Caddy (the global `servers` block and both site blocks, including
  `header_up X-Forwarded-For {client_ip}`) and reload it, and update `docker-compose.yml`
  (`scp docker-compose.yml user@host:~/bot/`, then on the server
  `cd ~/bot && docker compose up -d`) before or together with the new image. With the old compose
  bridge port mapping the app sees the Docker gateway address, and without
  `header_up X-Forwarded-For {client_ip}` in Caddy (including the old plain blocks) it sees the
  Cloudflare edge IP, so users are grouped into one or a few throttle buckets.
- Verification: after the rollout, make password-login attempts from two different client
  networks, then inspect
  `SELECT DISTINCT key FROM login_attempts WHERE key LIKE 'ip:%'` in `~/bot/data/bot.db`.
  Confirm the recorded IPs are the real client addresses (not `127.0.0.1`, a Docker gateway such
  as `172.*`, or Cloudflare edge addresses; Cloudflare edge addresses mean
  `header_up X-Forwarded-For {client_ip}` is missing or Caddy was not reloaded). Also send a
  request with a spoofed `X-Forwarded-For`/`CF-Connecting-IP` directly to Caddy on the VPS
  (bypassing Cloudflare) and confirm the recorded IP is the real direct connection address, not
  the spoofed value.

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
volume and the host-network loopback listener are already correct.

1. Cloudflare DNS: add a proxied (orange-cloud) A record `site` pointing at the same VPS IP as the
   existing `app` record. SSL/TLS encryption mode stays **Full (strict)**.
2. Caddy on the VPS: make sure the global `servers` block from the Web app section
   (`trusted_proxies` with Cloudflare's published ranges and `client_ip_headers
   CF-Connecting-IP`) is present, add the `site` block next to `app` with
   `header_up X-Forwarded-For {client_ip}`, and reload Caddy:

   ```
   site.vasiavoron.ru {
       reverse_proxy 127.0.0.1:8080 {
           header_up X-Forwarded-For {client_ip}
       }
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

```bash
cargo test
cargo build --release
./target/release/bot   # reads .env from the current directory
```

With Docker:

```bash
docker build -t bot:local .
mkdir -p data && sudo chown 10001:10001 data
docker run --rm --env-file .env -v "$PWD/data:/data" bot:local
```

## One-time server setup

1. Install Docker and the compose plugin on the VPS. Add the deploy user to the `docker` group.
2. Create the bot directory and copy the compose file:
   ```bash
   ssh user@host 'mkdir -p ~/bot/data && sudo chown 10001:10001 ~/bot/data'
   scp docker-compose.yml user@host:~/bot/
   ```
3. Create `~/bot/.env` on the server with `TELOXIDE_TOKEN`, `ADMIN_ID` and any optional settings. Do not set `DATABASE_URL`; the image already points it at `/data`. Never commit this file.
4. Optional: move the existing database so no data is lost:
   ```bash
   scp bot.db user@host:~/bot/data/bot.db
   ssh user@host 'sudo chown 10001:10001 ~/bot/data/bot.db'
   ```
5. Create a deploy key and authorize it on the server:
   ```bash
   ssh-keygen -t ed25519 -f deploy_key -N ""
   ssh-copy-id -i deploy_key.pub user@host
   ```
6. In GitHub → Settings → Secrets and variables → Actions, add:
   - `SSH_HOST` — server IP or hostname
   - `SSH_USER` — the deploy user
   - `SSH_KEY` — the contents of `deploy_key` (private key)
   - `SSH_HOST_FINGERPRINT` — optional; the VPS Ed25519 host key fingerprint (see [SSH host fingerprint](#ssh-host-fingerprint)). Adding this secret does not rotate or replace `SSH_KEY`.
7. GHCR packages are private by default. After the first successful build, either make the package public (GitHub → Packages → bot → Package settings) or log in on the server with a personal access token that has `read:packages`:
   ```bash
   echo <PAT> | docker login ghcr.io -u <github-user> --password-stdin
   ```

### SSH host fingerprint

`SSH_HOST_FINGERPRINT` is optional during the migration. While it is absent, the deploy workflow
emits a `::warning::` and continues with the legacy behavior (SSH host key verification disabled
for that run). Adding the secret is not a key rotation: `SSH_HOST`, `SSH_USER`, `SSH_KEY` and the
server-side authorized key stay exactly as they are. Once the secret is configured, any host key
mismatch fails the deploy before the remote script runs, and the warning disappears automatically;
no workflow change is needed.

Obtain the VPS Ed25519 host key fingerprint from an already trusted SSH session. On the server,
print the public host key fingerprint:

```bash
ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}'
```

Verify that `SHA256:...` value against the host key presented through your trusted SSH
connection (for example the entry already in `known_hosts`, or
`ssh-keygen -lf <(ssh-keyscan -t ed25519 <host> 2>/dev/null) | awk '{print $2}'` from a machine
that already trusts the server). Both must match. Then add it as a GitHub Actions secret either in
Settings → Secrets and variables → Actions → New repository secret, or with:

```bash
gh secret set SSH_HOST_FINGERPRINT
```

## Deploying

Deploy through the workflow: push to `master`, or run it manually with `workflow_dispatch`. Run the
[backup procedure](#backup-before-an-upgrade) **immediately before** either action, with `new_sha`
set to the commit the workflow will build; the procedure stops the bot, and the workflow then starts
the new image. Push:

```bash
git push origin master
gh run watch
```

Or trigger the workflow by hand:

```bash
gh workflow run deploy.yml
gh run watch
```

The workflow deploys the exact image digest produced by the build and verifies that the running
container's image ID matches it; `latest` and commit-SHA tags are kept for compatibility only and
deployment never resolves them. Manual `docker compose` deployments should use a digest-pinned
image or the `BOT_IMAGE` variable, never an unpinned `docker compose pull`:

```bash
cd ~/bot
BOT_IMAGE='ghcr.io/russianscumer/bot@sha256:<digest>' docker compose up -d --no-build
```

On the server:

```bash
cd ~/bot
docker compose logs -f bot     # follow logs
docker compose ps              # status
docker compose restart         # restart; data in ./data persists
```

## Backup before an upgrade

Run this once on the server, in `~/bot`, immediately before the deploy action (push or manual
workflow), and before changing the production image. Run from an account that can write
`~/bot/data`; the host needs `docker compose`, `sqlite3`, `tar`, `sha256sum` and `date`, plus free
space for a database copy and the uploads archive. `~/bot/data` is the `./data:/data` volume from
`docker-compose.yml`; all paths below are host paths, so no extra volume mount is needed.

The snippets here and in [Rollback](#rollback) are **Bash** and must run under `bash` (an
interactive shell, or a block fed to `bash -s`), not under `sh`/dash: they use `[[ ]]`,
`pipefail` and `sha256sum -c`. Set `new_sha` to the full 40-character commit SHA of the image being
deployed; the script rejects a placeholder, a short SHA or anything that is not a plain commit id.

The bot is the only writer. The script stops it, checks the live database, writes the database copy,
the uploads archive and a checksum manifest into a fresh staging directory while the bot is stopped,
verifies all three, and publishes them as one backup directory with a single atomic rename. A run
that fails leaves no published backup: `data/backups/<sha>.*` either holds the complete verified
pair or does not exist. A completed backup is never overwritten; every run gets a new UTC run id, so
a fresh backup can always be taken after writes resume. A killed run may leave
`data/backups/.staging.*`; that directory is not a backup and can be removed.

```bash
set -euo pipefail
cd ~/bot

new_sha='<new-sha>'   # full 40-character commit SHA of the image being deployed
[[ "$new_sha" =~ ^[0-9a-f]{40}$ ]] || { echo "new_sha must be a full 40-character lowercase commit SHA" >&2; exit 1; }

for tool in docker sqlite3 tar sha256sum date; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done
docker compose version >/dev/null

db='data/bot.db'
uploads='data/uploads'
backup_root='data/backups'
run_id=$(date -u +%Y%m%dT%H%M%SZ)
final="$backup_root/$new_sha.$run_id"
[[ -f "$db" && -d "$uploads" ]] || { echo "missing $db or $uploads under $(pwd)" >&2; exit 1; }
[[ ! -e "$final" ]] || { echo "$final already exists; rerun to get a new run id" >&2; exit 1; }
mkdir -p "$backup_root"

stage=$(mktemp -d "$backup_root/.staging.XXXXXX")
trap '[[ -z "${stage:-}" ]] || rm -rf "$stage"' EXIT

# Stop the writer so the database and uploads describe the same moment.
docker compose stop bot

sqlite3 "$db" 'PRAGMA integrity_check;' | grep -qx ok
sqlite3 "$db" ".backup '$stage/bot.db'"
sqlite3 "$stage/bot.db" 'PRAGMA integrity_check;' | grep -qx ok

tar -C data -czf "$stage/uploads.tgz" uploads
tar -tzf "$stage/uploads.tgz" >/dev/null

# Manifest/checksums for the pair; verified in staging and again after publishing.
( cd "$stage" && sha256sum bot.db uploads.tgz > SHA256SUMS && sha256sum -c SHA256SUMS )

# Publish the complete directory with one atomic rename; never merge into an existing backup.
mv -T "$stage" "$final"
stage=''
( cd "$final" && sha256sum -c SHA256SUMS )

ls -l "$final"
echo "backup ready: $final"
```

Run it before pushing the commit or starting the manual workflow that triggers the deploy. The bot
stays stopped until the new image starts; if the deploy will not run immediately, start the current
image again with `docker compose up -d`. Do not change the image tag until the printed backup
directory holds `bot.db`, `uploads.tgz` and `SHA256SUMS`, and `sha256sum -c` passes. If you restart
the current image, writes resume and that backup is stale: run the procedure again before the
deploy, so the restored pair describes the moment immediately before the upgrade.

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

Before the first start on the new schema, run the canonical
[backup procedure](#backup-before-an-upgrade) with `new_sha` set to the deployed commit. Run it
immediately before the push or the manual workflow dispatch that triggers the deploy, because it
stops the bot; the deploy workflow then starts the new image. Do not continue until the printed
backup directory holds `bot.db`, `uploads.tgz` and `SHA256SUMS`, and the manifest verifies. If the
bot is restarted and writes resume, take a fresh backup before the deploy.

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

## Token hash migration

This release's migration stores only SHA-256 token hashes for login links, Telegram link tokens
and invitations. Pending `web_logins` and `telegram_links` rows (ten-minute browser login and
Telegram linking links) are intentionally invalidated; users simply request a new link. Existing
invitations are preserved by the atomic startup hash backfill, which runs once before the server
starts and is idempotent on later restarts. No token values are logged or included in this note.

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

Every build is also tagged with the commit SHA, but those tags are kept for compatibility only.
To deploy or roll back by hand, use a digest-pinned image reference or the `BOT_IMAGE` compose
variable, never an unpinned `docker compose pull`:

```bash
# obtain the digest for a built image (for example its commit-SHA tag)
docker buildx imagetools inspect ghcr.io/russianscumer/bot:<sha> | awk '/^Digest:/ { print $2 }'
# then deploy that exact image
cd ~/bot
BOT_IMAGE='ghcr.io/russianscumer/bot@sha256:<digest>' docker compose up -d --no-build
```

To roll back to a build whose database schema is compatible, deploy the previous image by its
digest (as above, or set `image:` in the server compose file to the same digest-pinned reference on
an older server compose file without `BOT_IMAGE`) and run `docker compose up -d --no-build`. This
image-only rollback is not valid across a release that changed keys: the old binary may refuse to
start or read the migrated rows under the wrong owner, so restore the pre-upgrade database and
uploads first as described below.

Migrations are forward-only and run automatically on startup. The multi-tutor releases rebuild
tables and change per-tutor keys (`students`, `parents`, `groups`, `material_drafts`,
`payment_settings`), and an older image cannot read the migrated database reliably. Run the
[backup procedure](#backup-before-an-upgrade) before every upgrade across such a release; it
verifies the manifest and stops the writer.

To roll back across a release that changed keys, restore **both** snapshots from the same backup
directory, the one printed by the run immediately before the deploy. The script accepts only the
published `data/backups/<sha>.<run-id>/` name, so a `data/backups/.staging.*` directory is not a
backup. That directory must hold `bot.db`, `uploads.tgz` and `SHA256SUMS`; a missing file is rejected
as an incomplete pair. `SHA256SUMS` must contain exactly one checksum line for `bot.db` and one for
`uploads.tgz`, with no other lines. All of these checks and the checksum verification run before the
container is stopped or any live file is touched. The script
then stages the database and uploads under `data/` (the same filesystem as the live files), verifies
the staged copy, preserves the current database (with `-wal`/`-shm`) and uploads folder, and only
then swaps the verified files in. It validates `sudo` before moving a live path and uses it for the
live moves, because `data/uploads` is owned by the container's uid/gid 10001. It fails before
replacing anything if a file, a checksum, a check or the privilege is missing.

Run from an account that can read the backup directory and use Docker; the host needs `docker
compose`, `sqlite3`, `tar`, `sha256sum` and `sudo`. The restore uses `sudo` for every write inside
`~/bot/data`, including creating the staging directories and moving the 10001-owned `uploads/`, so
the account needs `sudo` rather than ownership of the volume. The snippet is **Bash** and must run
under `bash`, not `sh`/dash. Set `backup` to the printed directory, and `previous_digest` to the
`sha256:` digest of the image you are returning to (obtain it with
`docker buildx imagetools inspect ghcr.io/russianscumer/bot:<sha>`):

```bash
set -euo pipefail
cd ~/bot

backup='data/backups/<new-sha>.<run-id>'          # directory printed by the backup run
previous_digest='sha256:<64-hex-digest>'          # image to return to
[[ "$backup" =~ ^data/backups/[0-9a-f]{40}\.[0-9]{8}T[0-9]{6}Z$ && ! -L "$backup" ]] || { echo "backup must be the published data/backups/<sha>.<run-id> directory" >&2; exit 1; }
[[ -d "$backup" ]] || { echo "missing backup directory: $backup" >&2; exit 1; }
for f in bot.db uploads.tgz SHA256SUMS; do
  [[ -f "$backup/$f" ]] || { echo "incomplete backup: missing $backup/$f" >&2; exit 1; }
done
[[ "$previous_digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "previous_digest must be sha256:<64 lowercase hex>" >&2; exit 1; }

for tool in docker sqlite3 tar sha256sum sudo; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

# Reject a damaged, mismatched or incomplete pair and validate sudo before stopping anything.
manifest="$backup/SHA256SUMS"
[[ "$(awk 'END { print NR }' "$manifest")" -eq 2 ]] || { echo "SHA256SUMS must contain exactly 2 checksum lines" >&2; exit 1; }
for name in bot.db uploads.tgz; do
  count=$(grep -cE "^[0-9a-f]{64} [ *]?${name//./\\.}$" "$manifest" || true)
  [[ "$count" -eq 1 ]] || { echo "SHA256SUMS must contain exactly one checksum line for $name" >&2; exit 1; }
done
( cd "$backup" && sha256sum --strict -c SHA256SUMS )
tar -tzf "$backup/uploads.tgz" | grep '^uploads/' >/dev/null || { echo "uploads archive did not contain uploads/" >&2; exit 1; }
sudo -v

db='data/bot.db'
uploads='data/uploads'

# Fail before stopping if the previous image is not available locally. A private GHCR package
# needs the server login from the one-time setup above.
previous_image="ghcr.io/russianscumer/bot@$previous_digest"
docker image inspect "$previous_image" >/dev/null 2>&1 || docker pull "$previous_image"

# Stage both snapshots on the same filesystem and verify them before touching the live files.
stage=$(sudo mktemp -d "$PWD/data/restore.XXXXXX")
saved=$(sudo mktemp -d "$PWD/data/rollback.XXXXXX")
sudo chown "$(id -u):$(id -g)" "$stage" "$saved"
echo "current files will be preserved in $saved"

docker compose stop bot

cp "$backup/bot.db" "$stage/bot.db"
sqlite3 "$stage/bot.db" 'PRAGMA integrity_check;' | grep -qx ok
tar -tzf "$backup/uploads.tgz" >/dev/null
tar -C "$stage" -xzf "$backup/uploads.tgz"
[[ -d "$stage/uploads" ]] || { echo "uploads archive did not contain uploads/" >&2; exit 1; }
sudo chown -R 10001:10001 "$stage/bot.db" "$stage/uploads"

# Preserve the current files, including the upgraded database's WAL/SHM, then install the staged
# snapshots. Nothing is deleted. The moves run as root because data/uploads is owned by 10001:10001.
[[ -f "$db" && -d "$uploads" ]] || { echo "missing live $db or $uploads" >&2; exit 1; }
sudo -v
sudo mv "$db" "$saved/bot.db"
[[ ! -e "${db}-wal" ]] || sudo mv "${db}-wal" "$saved/bot.db-wal"
[[ ! -e "${db}-shm" ]] || sudo mv "${db}-shm" "$saved/bot.db-shm"
sudo mv "$uploads" "$saved/uploads"
sudo mv "$stage/bot.db" "$db"
sudo mv "$stage/uploads" "$uploads"
sudo rmdir "$stage"
[[ -f "$db" && -d "$uploads" ]] || { echo "restore did not install both snapshots" >&2; exit 1; }

echo "current files preserved in $saved"
```

Keep `$saved` until the previous image has started and the data has been checked. It contains the
upgraded database with its WAL/SHM files and the uploads folder that were live before the restore.
Do not keep the live `uploads/` as a shortcut instead of the snapshot: a rollback restores the
database and uploads as one pair, and files written after the snapshot are not part of that pair.

The container is still stopped: the restored database has the old schema, so the current image must
not start against it. Deploy the previous image by digest through `BOT_IMAGE` (on an older server
compose file without `BOT_IMAGE`, set `image:` in the server copy to the same digest-pinned
reference instead; do not commit it), then verify the resolved image and start it:

```bash
set -euo pipefail
cd ~/bot
previous_digest='sha256:<64-hex-digest>'
[[ "$previous_digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "previous_digest must be sha256:<64 lowercase hex>" >&2; exit 1; }
previous_image="ghcr.io/russianscumer/bot@$previous_digest"
docker pull "$previous_image"
BOT_IMAGE="$previous_image" docker compose config --images | grep -Fxq "$previous_image" \
  || { echo "compose does not select $previous_image; set image: in the server docker-compose.yml or use BOT_IMAGE; stop" >&2; exit 1; }
BOT_IMAGE="$previous_image" docker compose up -d --no-build
```

Without restoring the pre-upgrade database and uploads, rolling back past a key-changing migration
is unsupported: the old binary may refuse to start or read the rows under the wrong owner. An old
image must never start against the migrated database without that restore.

## Notes

- Only one instance may poll Telegram per token. Stop the local bot once the server is running, otherwise you get `TerminatedByOtherGetUpdates`.
- Migrations in `migrations/` are embedded in the binary and applied automatically on startup.
- Back up `~/bot/data` regularly — both `bot.db` and the `uploads/` folder. For the database, e.g. a cron job that runs `sqlite3 bot.db ".backup backup.db"`.
