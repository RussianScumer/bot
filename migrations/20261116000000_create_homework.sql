-- Домашнее задание к уроку: зеркало materials без sent (с напоминаниями не шлётся).
CREATE TABLE homework (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
    -- NULL для kind = 'text'.
    file_id    TEXT,
    -- Текст сообщения или подпись к файлу.
    text       TEXT,
    created_at TEXT NOT NULL,
    CHECK ((kind = 'text') = (file_id IS NULL))
);

CREATE INDEX homework_lesson ON homework (lesson_id);

-- Работы учеников: у группового урока каждый участник сдаёт свою.
CREATE TABLE homework_works (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
    file_id    TEXT,
    text       TEXT,
    created_at TEXT NOT NULL,
    CHECK ((kind = 'text') = (file_id IS NULL))
);

CREATE INDEX homework_works_lesson_student ON homework_works (lesson_id, student_id);

-- SQLite не умеет менять CHECK: новая таблица, копия строк, DROP, rename.
-- На material_drafts никто не ссылается, defer_foreign_keys не нужен.
CREATE TABLE material_drafts_new (
    user_id    INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL DEFAULT 'materials'
               CHECK (kind IN ('materials', 'link', 'homework', 'submission')),
    expires_at TEXT NOT NULL
);

INSERT INTO material_drafts_new (user_id, lesson_id, kind, expires_at)
SELECT user_id, lesson_id, kind, expires_at FROM material_drafts;

DROP TABLE material_drafts;

ALTER TABLE material_drafts_new RENAME TO material_drafts;
