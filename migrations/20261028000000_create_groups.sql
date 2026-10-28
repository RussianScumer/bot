-- Groups of students who share lessons. A lesson belongs to exactly one student
-- or exactly one group.
--
-- Child tables (reminders_sent, materials, material_drafts) reference lessons (id).
-- SQLite cannot change NOT NULL in place, so lessons is rebuilt. Foreign key
-- checks are deferred to COMMIT: DROP TABLE counts a violation for every child
-- row, and inserting the same ids into the new lessons settles them.
-- Do not use ALTER TABLE lessons RENAME: it would repoint the children's
-- REFERENCES to the renamed table.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE groups (
    id   INTEGER PRIMARY KEY NOT NULL,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);

CREATE TABLE group_members (
    group_id   INTEGER NOT NULL REFERENCES groups (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    PRIMARY KEY (group_id, student_id)
);

CREATE TABLE lessons_old AS SELECT * FROM lessons;

DROP TABLE lessons;

CREATE TABLE lessons (
    id         INTEGER PRIMARY KEY NOT NULL,
    -- Exactly one of student_id and group_id is set.
    student_id INTEGER REFERENCES students (id),
    group_id   INTEGER REFERENCES groups (id),
    starts_at  TEXT NOT NULL,
    ends_at    TEXT NOT NULL,
    -- Shared by all lessons of one recurring series; NULL for a one-off lesson.
    series_id  INTEGER,
    status     TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'cancelled')),
    reminded   INTEGER NOT NULL DEFAULT 0 CHECK (reminded IN (0, 1)),
    CHECK (starts_at < ends_at),
    CHECK ((student_id IS NULL) <> (group_id IS NULL))
);

INSERT INTO lessons (id, student_id, starts_at, ends_at, series_id, status, reminded)
SELECT id, student_id, starts_at, ends_at, series_id, status, reminded FROM lessons_old;

DROP TABLE lessons_old;

-- Lessons are looked up by day.
CREATE INDEX lessons_starts_at ON lessons (starts_at);
