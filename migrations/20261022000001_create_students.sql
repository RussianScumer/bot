-- A user can be a student at most once, hence UNIQUE on user_id.
CREATE TABLE students (
    id      INTEGER PRIMARY KEY NOT NULL,
    user_id INTEGER NOT NULL UNIQUE REFERENCES users (id),
    name    TEXT NOT NULL,
    -- Free-form note: grade, subject.
    note    TEXT,
    active  INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1))
);
