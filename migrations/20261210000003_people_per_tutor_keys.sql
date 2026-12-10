-- Per-tutor people keys: students, parents and groups are rebuilt so that a
-- second tutor can hold the same user or the same group name as its own row,
-- instead of reactivating or colliding with another tutor's row.
--
-- students and groups are referenced by child tables (lessons, group_members,
-- parent_students, homework, tests, payments, comments, ...). Foreign key
-- checks are deferred to COMMIT: DROP TABLE counts a violation for every child
-- row, and re-creating the table under the original name settles them.
-- Do not use ALTER TABLE ... RENAME on these tables: it would repoint the
-- children's REFERENCES to the renamed table.
--
-- A database with zero tutors keeps today's global uniqueness through partial
-- unique indexes (owner_id IS NULL). They are what keeps the legacy writers and
-- the zero-tutor tests behaving exactly as before until every caller is bound
-- to a tutor. The startup backfill adopts the rows afterwards.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE students_new (
    id       INTEGER PRIMARY KEY NOT NULL,
    user_id  INTEGER NOT NULL REFERENCES users (id),
    name     TEXT NOT NULL,
    note     TEXT,
    active   INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    stream_url TEXT,
    price    INTEGER CHECK (price IS NULL OR price >= 0),
    lesson_minutes INTEGER CHECK (lesson_minutes IS NULL OR lesson_minutes > 0),
    payment_mode_individual TEXT NOT NULL DEFAULT 'package'
        CHECK (payment_mode_individual IN ('package', 'per_lesson')),
    payment_mode_group TEXT NOT NULL DEFAULT 'package'
        CHECK (payment_mode_group IN ('package', 'per_lesson')),
    payment_reminder_recipient TEXT NOT NULL DEFAULT 'student'
        CHECK (payment_reminder_recipient IN ('student', 'both', 'parent')),
    owner_id INTEGER REFERENCES tutors (id),
    board_url TEXT,
    UNIQUE (owner_id, user_id)
);

INSERT INTO students_new (
    id, user_id, name, note, active, stream_url, price, lesson_minutes,
    payment_mode_individual, payment_mode_group, payment_reminder_recipient,
    owner_id, board_url
)
SELECT id, user_id, name, note, active, stream_url, price, lesson_minutes,
       payment_mode_individual, payment_mode_group, payment_reminder_recipient,
       owner_id, board_url
FROM students;

DROP TABLE students;

CREATE TABLE students (
    id       INTEGER PRIMARY KEY NOT NULL,
    user_id  INTEGER NOT NULL REFERENCES users (id),
    name     TEXT NOT NULL,
    note     TEXT,
    active   INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    stream_url TEXT,
    price    INTEGER CHECK (price IS NULL OR price >= 0),
    lesson_minutes INTEGER CHECK (lesson_minutes IS NULL OR lesson_minutes > 0),
    payment_mode_individual TEXT NOT NULL DEFAULT 'package'
        CHECK (payment_mode_individual IN ('package', 'per_lesson')),
    payment_mode_group TEXT NOT NULL DEFAULT 'package'
        CHECK (payment_mode_group IN ('package', 'per_lesson')),
    payment_reminder_recipient TEXT NOT NULL DEFAULT 'student'
        CHECK (payment_reminder_recipient IN ('student', 'both', 'parent')),
    owner_id INTEGER REFERENCES tutors (id),
    board_url TEXT,
    UNIQUE (owner_id, user_id)
);

INSERT INTO students (
    id, user_id, name, note, active, stream_url, price, lesson_minutes,
    payment_mode_individual, payment_mode_group, payment_reminder_recipient,
    owner_id, board_url
)
SELECT id, user_id, name, note, active, stream_url, price, lesson_minutes,
       payment_mode_individual, payment_mode_group, payment_reminder_recipient,
       owner_id, board_url
FROM students_new;

DROP TABLE students_new;

CREATE TABLE parents_new (
    id         INTEGER PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL REFERENCES users (id),
    name       TEXT NOT NULL,
    active     INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL,
    owner_id   INTEGER REFERENCES tutors (id),
    UNIQUE (owner_id, user_id)
);

INSERT INTO parents_new (id, user_id, name, active, created_at, owner_id)
SELECT id, user_id, name, active, created_at, owner_id FROM parents;

DROP TABLE parents;

CREATE TABLE parents (
    id         INTEGER PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL REFERENCES users (id),
    name       TEXT NOT NULL,
    active     INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL,
    owner_id   INTEGER REFERENCES tutors (id),
    UNIQUE (owner_id, user_id)
);

INSERT INTO parents (id, user_id, name, active, created_at, owner_id)
SELECT id, user_id, name, active, created_at, owner_id FROM parents_new;

DROP TABLE parents_new;

CREATE TABLE groups_new (
    id       INTEGER PRIMARY KEY NOT NULL,
    name     TEXT NOT NULL COLLATE NOCASE,
    stream_url TEXT,
    lesson_minutes INTEGER CHECK (lesson_minutes IS NULL OR lesson_minutes > 0),
    owner_id INTEGER REFERENCES tutors (id),
    board_url TEXT,
    UNIQUE (owner_id, name)
);

INSERT INTO groups_new (id, name, stream_url, lesson_minutes, owner_id, board_url)
SELECT id, name, stream_url, lesson_minutes, owner_id, board_url FROM groups;

DROP TABLE groups;

CREATE TABLE groups (
    id       INTEGER PRIMARY KEY NOT NULL,
    name     TEXT NOT NULL COLLATE NOCASE,
    stream_url TEXT,
    lesson_minutes INTEGER CHECK (lesson_minutes IS NULL OR lesson_minutes > 0),
    owner_id INTEGER REFERENCES tutors (id),
    board_url TEXT,
    UNIQUE (owner_id, name)
);

INSERT INTO groups (id, name, stream_url, lesson_minutes, owner_id, board_url)
SELECT id, name, stream_url, lesson_minutes, owner_id, board_url FROM groups_new;

DROP TABLE groups_new;

-- Legacy rows (owner_id IS NULL) keep the global uniqueness of the old schema:
-- one student or parent per user, one group per name. WITHOUT the owner these
-- indexes match the old keys exactly, so the zero-tutor writes stay unchanged.
CREATE UNIQUE INDEX students_legacy_user ON students (user_id) WHERE owner_id IS NULL;
CREATE INDEX students_owner ON students (owner_id);
CREATE UNIQUE INDEX parents_legacy_user ON parents (user_id) WHERE owner_id IS NULL;
CREATE INDEX parents_owner ON parents (owner_id);
CREATE UNIQUE INDEX groups_legacy_name ON groups (name) WHERE owner_id IS NULL;