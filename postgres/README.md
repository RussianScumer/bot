# PostgreSQL schema baseline

`migrations/0001_baseline.sql` is a schema-only PostgreSQL translation of the final SQLite
schema: 39 tables, 20 generated surrogate keys, 77 foreign keys, 30 nullable `owner_id` columns
and 41 named indexes. It is not connected to the bot; the bot keeps using SQLite, and this
directory is deliberately outside `migrations/` so the SQLite build never embeds it.

There is no data importer, no dual write, no migration runner, no `_sqlx_migrations` table and no
down migration. The baseline is applied once to an empty database.

## Isolation

Use a disposable local PostgreSQL only. Do not use the bot's `.env`, `DATABASE_URL`, database or
configuration; no command below reads any of them, and the connection is always passed explicitly
to `psql` through `docker exec`. Never point this baseline at bot data.

## Requirements

- Docker with the official `postgres:17` image (already cached locally is fine).
- Run the commands from the repository root.
- The `citext` extension, used only for `groups.name` to keep SQLite's `COLLATE NOCASE` group
  key. The official image ships it, and its `postgres` superuser is allowed to create it. If a
  server cannot create `citext`, stop; do not substitute a different collation silently.

## Apply

The database must be empty. The baseline starts with `BEGIN;`, so a failure leaves nothing behind.
The blocks below are meant to be pasted into one shell, in order: `cid` holds the id of the
container this run created, and the verification and cleanup commands use it. No existing
container is removed or reused.

```bash
cid=$(docker run --rm -d \
  -e POSTGRES_PASSWORD=bot_schema_only \
  -e POSTGRES_DB=bot_schema \
  postgres:17)

ready=
for attempt in $(seq 1 60); do
  if docker exec -e PGPASSWORD=bot_schema_only "$cid" \
      psql -h 127.0.0.1 -U postgres -d bot_schema -Atc 'select 1' >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 1
done

if [ -n "$ready" ]; then
  docker exec -i "$cid" \
    psql -X -v ON_ERROR_STOP=1 -U postgres -d bot_schema \
    < postgres/migrations/0001_baseline.sql
else
  echo "postgres: no TCP connection on 127.0.0.1:5432 after 60s; container logs follow" >&2
  docker logs "$cid" >&2
fi
```

The readiness probe goes through `127.0.0.1:5432` on purpose: the image's temporary init server
answers on the Unix socket first, so a socket probe would report ready too early. The wait is
bounded to 60 seconds and prints the container logs on failure, and the baseline is applied only
inside the success branch, so a failed start cannot fall through to it.

## Verify

```bash
docker exec -i "$cid" psql -X -v ON_ERROR_STOP=1 -U postgres -d bot_schema -At <<'SQL'
select 'tables', count(*) from information_schema.tables
  where table_schema = 'public' and table_type = 'BASE TABLE';            -- 39
select 'columns', count(*) from information_schema.columns
  where table_schema = 'public';                                          -- 263
select 'foreign keys', count(*) from information_schema.table_constraints
  where constraint_schema = 'public' and constraint_type = 'FOREIGN KEY'; -- 77
select 'identity columns', count(*) from information_schema.columns
  where table_schema = 'public' and is_identity = 'YES';                  -- 20
select 'owner_id columns', count(*) from information_schema.columns
  where table_schema = 'public' and column_name = 'owner_id';             -- 30
select 'nullable owner_id columns', count(*) from information_schema.columns
  where table_schema = 'public' and column_name = 'owner_id'
    and is_nullable = 'YES';                                              -- 30
select 'named indexes', count(*) from pg_indexes
  where schemaname = 'public' and indexname ~
    '^(app_settings_legacy_single|digests_sent_legacy_day|groups_legacy_name|material_drafts_legacy_user|parents_legacy_user|payment_settings_legacy_single|releases_sent_legacy_id|students_legacy_user|test_folders_legacy_name|test_folders_owner_name|devices_user_id|homework_lesson|homework_owner|homework_reminders_sent_lesson|homework_submissions_lesson|homework_works_lesson_student|invites_owner|lessons_owner_starts_at|lessons_starts_at|login_attempts_key_at|materials_lesson|materials_owner|parents_owner|payment_consumptions_payment_id|payment_consumptions_student_id|payment_receipts_payment_id|payments_owner|payments_student_id|student_comments_owner|student_comments_student|students_owner|test_assignments_lesson|test_assignments_owner|test_assignments_student|test_assignments_test|test_folders_owner|test_submissions_assignment|test_uploads_assignment|tests_folder|tests_owner|tutors_status)$'; -- 41
select 'groups.name type', udt_name from information_schema.columns
  where table_schema = 'public' and table_name = 'groups' and column_name = 'name'; -- citext
SQL
```

## Clean up

```bash
docker rm -f "$cid"
```

## Notes

- `groups.name` is `citext`, so its `(owner_id, name)` key stays case-insensitive. `citext` folds
  more Unicode than SQLite's ASCII-only `NOCASE`, but that matches the bot's existing
  `name.to_lowercase()` group lookup.
- `digests_sent` and `releases_sent` have no primary key: their SQLite key contains the nullable
  `owner_id`, so they use `UNIQUE (owner_id, ...)` plus a partial unique index for the legacy
  `owner_id IS NULL` rows.
- Instants are `timestamptz` and calendar days are `date`. These are native PostgreSQL types, not
  the textual values SQLite stores.
- The baseline seeds no rows and needs no follow-up step.
