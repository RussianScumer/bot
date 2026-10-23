-- Lesson materials: a comment or a file the tutor attached to one lesson.
-- Files are not downloaded: Telegram lets the bot resend them by file_id.
CREATE TABLE materials (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
    -- NULL for kind = 'text'.
    file_id    TEXT,
    -- Message text or file caption.
    text       TEXT,
    -- Sent to the student and the tutor with a reminder.
    sent       INTEGER NOT NULL DEFAULT 0 CHECK (sent IN (0, 1)),
    created_at TEXT NOT NULL,
    CHECK ((kind = 'text') = (file_id IS NULL))
);

CREATE INDEX materials_lesson ON materials (lesson_id);

-- Which lesson the user's next messages are attached to. Lives in the database
-- rather than in memory, like the rest of the dialog state, to survive restarts.
CREATE TABLE material_drafts (
    user_id    INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    expires_at TEXT NOT NULL
);
