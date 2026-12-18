-- Одноразовые ссылки входа/привязки живут 10 минут: старые строки с открытым
-- токеном не переносятся, pending-ссылки становятся недействительными.
-- Приглашения переносятся через invites_legacy и хешируются атомарно в Db::connect.
CREATE TABLE web_logins_new (
    token_hash TEXT PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL,
    tutor_id   INTEGER REFERENCES tutors (id),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at    TEXT
);
DROP TABLE web_logins;
ALTER TABLE web_logins_new RENAME TO web_logins;

CREATE TABLE telegram_links_new (
    token_hash TEXT PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL,
    tutor_id   INTEGER REFERENCES tutors (id),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_at    TEXT
);
DROP TABLE telegram_links;
ALTER TABLE telegram_links_new RENAME TO telegram_links;

ALTER TABLE invites RENAME TO invites_legacy;
DROP INDEX IF EXISTS invites_owner;
CREATE TABLE invites (
    id         INTEGER PRIMARY KEY NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL,
    note       TEXT,
    kind       TEXT NOT NULL DEFAULT 'student' CHECK (kind IN ('student', 'parent')),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    used_by    INTEGER REFERENCES users (id),
    owner_id   INTEGER REFERENCES tutors (id)
);
CREATE INDEX invites_owner ON invites (owner_id);
