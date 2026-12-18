# Deployment instructions — security fixes

The key points:

- **The SSH key is not rotated.** Only deploy the new commit; optionally add `SSH_HOST_FINGERPRINT` as an extra check.
- **Back up first.** The token migration changes token storage and invalidates pending short login/Telegram links.
- **Update the server Compose file and Caddy config** before the new image starts.
- **Deploy through GitHub Actions**, which builds a digest-pinned image and verifies the running container.

---

## 1. Prepare the deployment commit locally

Current work is on `dev`. Merge it into `master` locally before taking the backup so the commit SHA is fixed.

```bash
cd /home/ilia/ruststudy/bot
git status
git checkout master
git fetch origin
git pull --ff-only origin master
git merge --no-ff dev
```

Run the final checks on `master`:

```bash
cargo test --locked
cd webapp && pnpm install --frozen-lockfile && pnpm audit && pnpm build && cd ..
```

Record the full commit SHA that will be deployed:

```bash
NEW_SHA=$(git rev-parse HEAD)
echo "$NEW_SHA"
```

Use this exact 40-character SHA in the backup step below. Do not make commits after taking the backup.

---

## 2. Update the server one-time prerequisites

Set these shell variables locally for the server connection, replacing the placeholders:

```bash
SSH_USER=<deploy-user>
SSH_HOST=<server-ip-or-hostname>
cd /home/ilia/ruststudy/bot
```

### 2.1 Replace the server Compose file

The new Compose file uses host networking with loopback-only binding, and supports `BOT_IMAGE` for digest-pinned deployment:

```bash
scp docker-compose.yml "$SSH_USER@$SSH_HOST":~/bot/docker-compose.yml
```

The resulting server file should contain:

```yaml
image: ${BOT_IMAGE:-ghcr.io/russianscumer/bot:latest}
network_mode: host
environment:
  HTTP_ADDR: "127.0.0.1:8080"
```

### 2.2 Check the server `.env`

Do not print or commit secret values. On the server, confirm these entries exist or adjust them:

```ini
WEBAPP_URL=https://app.vasiavoron.ru
SITE_URL=https://site.vasiavoron.ru
# Leave TRUSTED_PROXIES unset or:
TRUSTED_PROXIES=127.0.0.1,::1
# Keep production registration closed:
# PUBLIC_REGISTRATION=0
```

Do **not** set `DATABASE_URL`; the image already points it to `/data/bot.db`.

### 2.3 Update Caddy

Requires Caddy **2.8+**. Configure the global server block with Cloudflare's published IP ranges, and add `header_up X-Forwarded-For {client_ip}` to **both** site blocks:

```caddyfile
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

Validate and reload:

```bash
sudo caddy validate --config /etc/caddy/Caddyfile
sudo systemctl reload caddy
```

`header_up X-Forwarded-For {client_ip}` is required. Without it, Caddy forwards the Cloudflare edge address and login throttling groups users into shared buckets.

### 2.4 Configure GitHub secrets

Confirm these existing repository secrets remain configured:

- `SSH_HOST`
- `SSH_USER`
- `SSH_KEY` — keep your new key

Add the recommended host fingerprint check. On the VPS, obtain the host fingerprint:

```bash
ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub | awk '{print $2}'
```

Verify the resulting `SHA256:...` value matches the host key already in your trusted `known_hosts`, then add it locally from the repository:

```bash
gh secret set SSH_HOST_FINGERPRINT
```

Paste the verified `SHA256:...` value when prompted. This does **not** rotate or replace `SSH_KEY`.

If `SSH_HOST_FINGERPRINT` is absent, the workflow emits a warning and continues during the migration period. Once present, a host key mismatch fails the deploy.

---

## 3. Back up the server immediately before deploying

Run this **on the server**, in `~/bot`, from **Bash**, not `sh`. Replace `new_sha` with the full 40-character commit SHA from step 1.

```bash
set -euo pipefail
cd ~/bot

new_sha='<FULL-40-CHAR-COMMIT-SHA>'
[[ "$new_sha" =~ ^[0-9a-f]{40}$ ]] || {
  echo "new_sha must be a full 40-character lowercase commit SHA" >&2
  exit 1
}

for tool in docker sqlite3 tar sha256sum date; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done
docker compose version >/dev/null

db='data/bot.db'
uploads='data/uploads'
backup_root='data/backups'
run_id=$(date -u +%Y%m%dT%H%M%SZ)
final="$backup_root/$new_sha.$run_id"

[[ -f "$db" && -d "$uploads" ]] || {
  echo "missing $db or $uploads under $(pwd)" >&2
  exit 1
}
[[ ! -e "$final" ]] || { echo "$final already exists; rerun" >&2; exit 1; }
mkdir -p "$backup_root"

stage=$(mktemp -d "$backup_root/.staging.XXXXXX")
trap '[[ -z "${stage:-}" ]] || rm -rf "$stage"' EXIT

# Stop the only writer while taking a consistent snapshot.
docker compose stop bot

sqlite3 "$db" 'PRAGMA integrity_check;' | grep -qx ok
sqlite3 "$db" ".backup '$stage/bot.db'"
sqlite3 "$stage/bot.db" 'PRAGMA integrity_check;' | grep -qx ok

tar -C data -czf "$stage/uploads.tgz" uploads
tar -tzf "$stage/uploads.tgz" >/dev/null

( cd "$stage" && sha256sum bot.db uploads.tgz > SHA256SUMS && sha256sum -c SHA256SUMS )

mv -T "$stage" "$final"
stage=''
( cd "$final" && sha256sum -c SHA256SUMS )

ls -l "$final"
echo "backup ready: $final"
```

The bot is now stopped. Deploy immediately. If the deploy cannot start promptly, start the current image again with `docker compose up -d`, and rerun the backup immediately before the real deploy.

---

## 4. Trigger deployment

From the local repository, now on `master` at the commit whose SHA you backed up:

```bash
git push origin master
gh run watch
```

Pushing to `master` triggers the workflow. It will:

1. Run `cargo test --locked`.
2. Build and push the image.
3. Capture the exact image digest.
4. SSH to the VPS.
5. Pull that exact digest, not `latest`.
6. Recreate the container using `BOT_IMAGE`.
7. Verify the running container's image ID matches the digest.

If you prefer to trigger manually instead of by push:

```bash
gh workflow run deploy.yml --ref master
gh run watch
```

Do not run an unpinned `docker compose pull` on the server.

---

## 5. Handle the startup migration

On first start, the bot automatically applies the new migrations:

- Existing pending browser login links and Telegram linking links are invalidated because they are very short-lived; users request new ones.
- Existing invitations are preserved through an atomic hash backfill.
- If the invite backfill fails, startup stops instead of dropping invitations. Check logs and restore the backup if needed.

---

## 6. Verify post-deploy

Check the workflow completed successfully:

```bash
gh run list --workflow=deploy.yml
```

On the VPS:

```bash
ssh "$SSH_USER@$SSH_HOST"
cd ~/bot
docker compose ps
docker compose logs --tail=100 bot
curl -fsS http://127.0.0.1:8080/api/auth/info
```

Confirm:

- No migration or backfill errors in logs.
- Container is running.
- The app listens only on `127.0.0.1:8080`, not `0.0.0.0`.
- `https://app.vasiavoron.ru` loads inside Telegram.
- `https://site.vasiavoron.ru` allows browser login.
- File upload/download works.
- Pending login links created before deploy may be invalid; request new ones.

Verify real client IPs behind Cloudflare/Caddy:

```bash
sqlite3 -readonly ~/bot/data/bot.db \
  "SELECT DISTINCT key FROM login_attempts WHERE key LIKE 'ip:%';"
```

The recorded addresses should be real client IPs, not `127.0.0.1`, `172.*` Docker gateway addresses, or Cloudflare edge IPs.

---

## 7. Rollback

Because this release changes database schema and token storage, **do not start the old image against the migrated database**.

If you need to roll back:

1. Restore **both** `data/bot.db` and `data/uploads` from the backup directory, using the full rollback script in `deploy.md` under **Rollback**.
2. Deploy the previous image by its digest, for example:

```bash
cd ~/bot
BOT_IMAGE='ghcr.io/russianscumer/bot@sha256:<previous-digest>' \
  docker compose up -d --no-build bot
```

Get the previous digest from the previous commit tag:

```bash
docker buildx imagetools inspect ghcr.io/russianscumer/bot:<previous-sha> \
  | awk '/^Digest:/ {print $2}'
```

The backup script and the full restore/rollback procedure are documented in `deploy.md` under **Backup before an upgrade** and **Rollback**.
