-- Per-tutor settings and sent-books: app_settings is rebuilt so that every
-- tutor keeps one schedule row instead of the single CHECK (id = 1) row, and
-- digests_sent / releases_sent gain the owner in their primary keys so each
-- cabinet marks its own sends.
--
-- Nothing references these three tables and no query addresses app_settings.id
-- after this migration, so each rebuild follows 20261210000005: create the
-- replacement, copy with an explicit column list, drop, rename.
-- defer_foreign_keys is not needed.
--
-- The copied rows keep their ids, values and owners (NULL until the startup
-- backfill adopts them). A database with zero tutors keeps today's one-row and
-- one-mark-per-day/release rules through the partial unique indexes below.
-- invites is not rebuilt: its token stays globally unique and only the insert
-- gains the issuing owner.
CREATE TABLE app_settings_new (
    id                      INTEGER PRIMARY KEY NOT NULL,
    owner_id                INTEGER UNIQUE REFERENCES tutors (id),
    digest_time             TEXT,
    timezone                TEXT NOT NULL,
    work_start              TEXT NOT NULL,
    work_end                TEXT NOT NULL,
    step_minutes            INTEGER NOT NULL CHECK (step_minutes > 0),
    lesson_minutes          INTEGER NOT NULL CHECK (lesson_minutes > 0),
    reminder_minutes        TEXT NOT NULL,
    payment_reminder_days   TEXT NOT NULL,
    homework_reminder_hours TEXT NOT NULL
);

INSERT INTO app_settings_new (
    id, owner_id, digest_time, timezone, work_start, work_end, step_minutes,
    lesson_minutes, reminder_minutes, payment_reminder_days, homework_reminder_hours
)
SELECT id, owner_id, digest_time, timezone, work_start, work_end, step_minutes,
       lesson_minutes, reminder_minutes, payment_reminder_days, homework_reminder_hours
FROM app_settings;

DROP TABLE app_settings;
ALTER TABLE app_settings_new RENAME TO app_settings;

CREATE UNIQUE INDEX app_settings_legacy_single
    ON app_settings ((owner_id IS NULL)) WHERE owner_id IS NULL;

CREATE TABLE digests_sent_new (
    owner_id INTEGER REFERENCES tutors (id),
    day      TEXT NOT NULL,
    PRIMARY KEY (owner_id, day)
);

INSERT INTO digests_sent_new (owner_id, day) SELECT owner_id, day FROM digests_sent;
DROP TABLE digests_sent;
ALTER TABLE digests_sent_new RENAME TO digests_sent;

CREATE UNIQUE INDEX digests_sent_legacy_day
    ON digests_sent (day) WHERE owner_id IS NULL;

CREATE TABLE releases_sent_new (
    owner_id INTEGER REFERENCES tutors (id),
    id       TEXT NOT NULL,
    PRIMARY KEY (owner_id, id)
);

INSERT INTO releases_sent_new (owner_id, id) SELECT owner_id, id FROM releases_sent;
DROP TABLE releases_sent;
ALTER TABLE releases_sent_new RENAME TO releases_sent;

CREATE UNIQUE INDEX releases_sent_legacy_id
    ON releases_sent (id) WHERE owner_id IS NULL;