-- Ссылка на доску ученика или группы: одна на ученика или группу, NULL — ссылки нет.
--
-- Заодно расширяется CHECK вида черновика: `boardlink` — следующий вид
-- `material_drafts`. SQLite не умеет менять CHECK: новая таблица, копия строк
-- (с owner_id из multi-tutor миграции), DROP, rename. На material_drafts никто
-- не ссылается, defer_foreign_keys не нужен.
ALTER TABLE students ADD COLUMN board_url TEXT;
ALTER TABLE groups ADD COLUMN board_url TEXT;

CREATE TABLE material_drafts_new (
    user_id    INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL DEFAULT 'materials'
               CHECK (kind IN ('materials', 'link', 'homework', 'submission', 'duration', 'boardlink')),
    expires_at TEXT NOT NULL,
    owner_id   INTEGER REFERENCES tutors (id)
);

INSERT INTO material_drafts_new (user_id, lesson_id, kind, expires_at, owner_id)
SELECT user_id, lesson_id, kind, expires_at, owner_id FROM material_drafts;

DROP TABLE material_drafts;

ALTER TABLE material_drafts_new RENAME TO material_drafts;