# Multi-tutor model

One bot process and one SQLite database can serve several tutor workspaces. This page explains the
model, the compatibility rules and the rollout boundary. `deploy.md` is the command sheet for the
backup, verification and rollback steps.

## Model

- **One database, one owner per row.** Tenant tables carry `owner_id`. `Db::scoped(tutor)` sets the
  handle's owner and `Db::tenant()` returns it; every tenant read and write goes through the scoped
  handle. `Db::tenant()` fails closed with `запрос без репетитора: нет контекста` when the handle is
  unscoped.
- **Identity is global by design.** `users`, `tutors`, `sessions`, `web_logins`, `web_accounts`,
  `devices`, `login_attempts` and the pre-workspace `signup_drafts` are not tenant tables: they are
  keyed by user id and answer before a workspace exists. They must not gain a `tenant()` filter.
- **`people_owner()` is transitional.** It is the sanctioned helper for the legacy tenant tables.
  A scoped handle returns its owner; an unscoped handle with one active tutor returns that tutor;
  with several tutors it fails closed (`запрос без репетитора: несколько кабинетов`); an empty
  database returns `None` for the legacy `owner_id IS NULL` rows.

## Registration

`PUBLIC_REGISTRATION` is a process-wide startup flag, read once in `src/config.rs` and passed by
`src/main.rs` to both the bot context and the web `AppState`. The Mini App has no separate build
flag: it learns the state from `GET /api/me` (`can_register`) and `POST /api/workspaces`.

- Unset, empty, `0` and `false` are closed, including whitespace-only values.
- `1` and `true` are open, case-insensitive.
- Any other value stops startup with
  `PUBLIC_REGISTRATION должен быть 1 или 0 (true или false), а получено «<value>»`.

The flag is closed by default and there is no per-tutor override. The bot welcome wizard and the
signed Telegram `initData` `POST /api/workspaces` are the only signup surfaces. No website signup
exists; a browser session without a tutor stays refused even with the flag on, and adding a browser
signup would be a separate change.

## Jobs and commands

Every background loop (`reminders`, `payment_reminders`, `consumption`, `homework_reminders`,
`digest`, `releases`) iterates `jobs::scopes`, which returns one scope per active tutor in id order.
A tutor whose settings cannot be read is logged and skipped; the other workspaces still run. Per-job
send and mark logic is unchanged, and marks are keyed by the scoped owner.

`/users` lists only the workspace's students and parents, through `Db::people()`. A tutor no longer
sees people who only ever wrote to another workspace. Former members stay listed because rows are
not deleted.

## Audit evidence

- The two-tutor matrix covers people, files, lesson cards, payments, the test library, settings,
  password logins, receipts, links, invites, groups, callbacks, drafts, push and roles.
- The six job tests are `two_tutors_get_their_own_reminders`,
  `two_tutors_get_their_own_payment_reminders`, `two_tutors_consume_their_own_lessons`,
  `two_tutors_get_their_own_homework_reminders`, `two_tutors_get_their_own_digest` and
  `announce_once_marks_each_tutor`.
- Bootstrap and role regressions:
  `bootstrap_adopts_nothing_after_a_second_tutor_is_registered`,
  `bootstrap_refuses_a_foreign_admin_id`, `register_refuses_a_legacy_role_after_upgrade` and
  `a_second_tutor_is_a_tutor_only_in_its_workspace`.
- The unscoped-query audit allowlists the identity tables, `signup_drafts` and `people_owner()`.
  Production `.scoped(` calls are expected only in the tenant resolvers, the startup settings seed
  and command menus, bot signup provisioning, the link merge and `jobs::scopes`. The single-tutor
  gate (`GateState`) and `Db::tutors()` are gone.

## Compatibility

- `Db::bootstrap_owner(ADMIN_ID)` recognizes the existing admin on the migrated database: the same
  `ADMIN_ID` owns the bootstrap workspace, `Config::is_admin`/`Role::of` keep recognizing it in the
  bot and Mini App, and the tutor does **not** register again.
- Do not change `ADMIN_ID` on an existing database. Bootstrap refuses an id that does not match the
  stored tutors, and a legacy student or parent role cannot register as a tutor.
- Existing sessions, password logins, Telegram links and invites keep working. Legacy sessions
  resolve until they expire; global identity rows stay global.

## Rollout and rollback

The rollout keeps registration closed in production. One release, one schema: migrations are
forward-only, and an old image must not start against the migrated database.

Before the first start on the new schema, immediately before the push or manual workflow that
starts the new image, run the fail-fast backup procedure in `deploy.md`. It publishes one verified
directory per run, `data/backups/<new-sha>.<run-id>/`, holding the database copy, the uploads
archive and a `SHA256SUMS` manifest taken at the same stopped moment; a completed backup is never
overwritten and a run that fails publishes nothing. If the bot is restarted and writes resume, take
a fresh backup before the deploy. If registration alone must be disabled, remove
`PUBLIC_REGISTRATION` or set it to `0` and recreate the container (`docker compose up -d`);
existing tutors keep working and no data restore is needed.

A hard rollback across the schema change restores the pre-upgrade database **and** the matching
uploads snapshot from one backup directory after verifying its manifest, then runs the previous
image after verifying its tag. See `deploy.md` for the exact commands, the staged restore, WAL
handling, ownership fix, image-tag check and verification steps.

## PostgreSQL later

PostgreSQL is deferred until after this rollout; it is not a deployment choice for this release.
The port stays confined to the scoped-`Db` boundary: the rest of the code keeps addressing a scoped
handle rather than raw SQLite. There is no second database, no per-tutor database files or uploads
folders, and no dual write now.

## Out of scope

Public website signup, billing, per-tutor uploads folders, and workspace switching or rename UI are
not part of the multi-tutor rollout.