-- Файлы из браузера: у материалов, заданий и работ четыре дисковых поля.
-- Telegram-строки хранят file_id, браузерные — path (случайное имя на диске)
-- вместе с filename/mime/size; текст не хранит ни того, ни другого.
-- SQLite не умеет менять CHECK: новая таблица, копия строк с id, DROP, rename.
-- На эти три таблицы никто не ссылается, defer_foreign_keys не нужен.

CREATE TABLE materials_new (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
    -- NULL для kind = 'text' и для файлов с диска.
    file_id    TEXT,
    -- Текст сообщения или подпись к файлу.
    text       TEXT,
    -- Отправлено ученику и репетитору с напоминанием.
    sent       INTEGER NOT NULL DEFAULT 0 CHECK (sent IN (0, 1)),
    created_at TEXT NOT NULL,
    -- Случайное имя файла на диске; NULL у Telegram-файлов и текста.
    path       TEXT,
    filename   TEXT,
    mime       TEXT,
    size       INTEGER,
    CHECK ((kind = 'text') = (file_id IS NULL AND path IS NULL)),
    CHECK (file_id IS NULL OR path IS NULL),
    CHECK (path IS NULL OR (filename IS NOT NULL AND mime IS NOT NULL AND size IS NOT NULL))
);

INSERT INTO materials_new (id, lesson_id, kind, file_id, text, sent, created_at)
SELECT id, lesson_id, kind, file_id, text, sent, created_at FROM materials;

DROP TABLE materials;

ALTER TABLE materials_new RENAME TO materials;

CREATE INDEX materials_lesson ON materials (lesson_id);

CREATE TABLE homework_new (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
    file_id    TEXT,
    text       TEXT,
    created_at TEXT NOT NULL,
    path       TEXT,
    filename   TEXT,
    mime       TEXT,
    size       INTEGER,
    CHECK ((kind = 'text') = (file_id IS NULL AND path IS NULL)),
    CHECK (file_id IS NULL OR path IS NULL),
    CHECK (path IS NULL OR (filename IS NOT NULL AND mime IS NOT NULL AND size IS NOT NULL))
);

INSERT INTO homework_new (id, lesson_id, kind, file_id, text, created_at)
SELECT id, lesson_id, kind, file_id, text, created_at FROM homework;

DROP TABLE homework;

ALTER TABLE homework_new RENAME TO homework;

CREATE INDEX homework_lesson ON homework (lesson_id);

CREATE TABLE homework_works_new (
    id         INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    kind       TEXT NOT NULL
               CHECK (kind IN ('text', 'document', 'photo', 'video', 'audio', 'voice')),
    file_id    TEXT,
    text       TEXT,
    created_at TEXT NOT NULL,
    path       TEXT,
    filename   TEXT,
    mime       TEXT,
    size       INTEGER,
    CHECK ((kind = 'text') = (file_id IS NULL AND path IS NULL)),
    CHECK (file_id IS NULL OR path IS NULL),
    CHECK (path IS NULL OR (filename IS NOT NULL AND mime IS NOT NULL AND size IS NOT NULL))
);

INSERT INTO homework_works_new (id, lesson_id, student_id, kind, file_id, text, created_at)
SELECT id, lesson_id, student_id, kind, file_id, text, created_at FROM homework_works;

DROP TABLE homework_works;

ALTER TABLE homework_works_new RENAME TO homework_works;

CREATE INDEX homework_works_lesson_student ON homework_works (lesson_id, student_id);