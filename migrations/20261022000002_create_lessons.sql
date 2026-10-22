-- Times are stored in UTC; the tutor's timezone is applied only for display
-- and slot calculation.
CREATE TABLE lessons (
    id         INTEGER PRIMARY KEY NOT NULL,
    student_id INTEGER NOT NULL REFERENCES students (id),
    starts_at  TEXT NOT NULL,
    ends_at    TEXT NOT NULL,
    -- Shared by all lessons of one recurring series; NULL for a one-off lesson.
    series_id  INTEGER,
    status     TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'cancelled')),
    reminded   INTEGER NOT NULL DEFAULT 0 CHECK (reminded IN (0, 1)),
    CHECK (starts_at < ends_at)
);

-- Lessons are looked up by day.
CREATE INDEX lessons_starts_at ON lessons (starts_at);
