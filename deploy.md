# Deploy

The bot runs on a VPS as a Docker container. Every push to `master` triggers GitHub Actions, which runs the tests, builds the image, pushes it to GHCR and restarts the container on the server over SSH.

## Files

- `Dockerfile` — multi-stage build; the runtime image is `debian:bookworm-slim`, runs as a non-root user (uid 10001) and stores the database in `/data/bot.db`.
- `.dockerignore` — keeps `.env`, `bot.db*`, `target` and `.git` out of the build context.
- `docker-compose.yml` — runs `ghcr.io/russianscumer/bot:latest` with `env_file: .env`, the `./data:/data` volume, `restart: unless-stopped` and log rotation.
- `.github/workflows/deploy.yml` — `test` → `build` (push to GHCR) → `deploy` (SSH: `docker compose pull && docker compose up -d`).

## Configuration

Settings come from environment variables (see `src/config.rs`):

| Variable | Required | Default |
|---|---|---|
| `TELOXIDE_TOKEN` | yes | — |
| `ADMIN_ID` | yes | — |
| `DATABASE_URL` | no | `sqlite://bot.db` (the image sets `sqlite:///data/bot.db`) |
| `TIMEZONE` | no | `Europe/Moscow` |
| `DIGEST_TIME` | no | no digest |
| `REMINDER_MINUTES` | no | `5,30,1440` |
| `WORK_START` / `WORK_END` | no | `09:00` / `21:00` |
| `STEP_MINUTES` / `LESSON_MINUTES` | no | `60` / `60` |
| `RUST_LOG` | no | `info` in the image |
| `WEBAPP_URL` | no | — (web app off; must start with `https://`) |
| `HTTP_ADDR` | no | `0.0.0.0:8080` |
| `WEBAPP_DIR` | no | `/app/webapp` |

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

## Release notes

To announce a release, add a new entry at the top of `src/RELEASES.md` before merging to `master`. On start the bot sends it once to the tutor and the active students.

- Ids are dates (`## YYYY-MM-DD`, `.2` for a second release on the same day). Never rename a deployed id: it would be sent again.
- A deploy without a new entry sends nothing.
- Running the bot locally with the production token and a copy of the production DB that lacks the mark would send the announcement for real.

## Rollback

Every build is also tagged with the commit SHA. To roll back, set the image tag in `~/bot/docker-compose.yml` to a previous SHA and run `docker compose up -d`.

## Notes

- Only one instance may poll Telegram per token. Stop the local bot once the server is running, otherwise you get `TerminatedByOtherGetUpdates`.
- Migrations in `migrations/` are embedded in the binary and applied automatically on startup.
- Back up `~/bot/data/bot.db` regularly, e.g. with a cron job that runs `sqlite3 bot.db ".backup backup.db"`.
