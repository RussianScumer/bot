-- ДЗ на доске: новый вид задания `board` с обязательным описанием и черновик
-- `board` для его набора. SQLite не умеет менять CHECK: новая таблица, копия
-- строк (с owner_id из multi-tutor миграции), DROP, rename. На homework и
-- material_drafts никто не ссылается, defer_foreign_keys не нужен.
CREATE TABLE homework_new (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice', 'board')),
    file_id    TEXT,
    text       TEXT,
    created_at TEXT NOT NULL,
    path       TEXT,
    filename   TEXT,
    mime       TEXT,
    size       INTEGER,
    owner_id   INTEGER REFERENCES tutors (id),
    -- Текст и «на доске» — без файла; файл — без path.
    CHECK ((kind IN ('text', 'board')) = (file_id IS NULL AND path IS NULL)),
    -- У задания на доске описание обязательно и не пустое.
    CHECK (kind <> 'board' OR (text IS NOT NULL AND length(trim(text)) > 0)),
    CHECK (file_id IS NULL OR path IS NULL),
    CHECK (path IS NULL OR (filename IS NOT NULL AND mime IS NOT NULL AND size IS NOT NULL))
);

INSERT INTO homework_new (
    id, lesson_id, kind, file_id, text, created_at, path, filename, mime, size, owner_id
)
SELECT id, lesson_id, kind, file_id, text, created_at, path, filename, mime, size, owner_id
FROM homework;

DROP TABLE homework;

ALTER TABLE homework_new RENAME TO homework;

CREATE INDEX homework_lesson ON homework (lesson_id);
CREATE INDEX homework_owner ON homework (owner_id);

CREATE TABLE material_drafts_new (
    user_id    INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL DEFAULT 'materials'
               CHECK (kind IN ('materials', 'link', 'homework', 'submission', 'duration', 'boardlink', 'board')),
    expires_at TEXT NOT NULL,
    owner_id   INTEGER REFERENCES tutors (id)
);

INSERT INTO material_drafts_new (user_id, lesson_id, kind, expires_at, owner_id)
SELECT user_id, lesson_id, kind, expires_at, owner_id FROM material_drafts;

DROP TABLE material_drafts;

ALTER TABLE material_drafts_new RENAME TO material_drafts;