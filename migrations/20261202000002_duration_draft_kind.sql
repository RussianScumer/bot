-- Длительность урока: новый вид черновика. SQLite не умеет менять CHECK:
-- новая таблица, копия строк, DROP, rename. На material_drafts никто не
-- ссылается, defer_foreign_keys не нужен.
CREATE TABLE material_drafts_new (
    user_id    INTEGER PRIMARY KEY NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL DEFAULT 'materials'
               CHECK (kind IN ('materials', 'link', 'homework', 'submission', 'duration')),
    expires_at TEXT NOT NULL
);

INSERT INTO material_drafts_new (user_id, lesson_id, kind, expires_at)
SELECT user_id, lesson_id, kind, expires_at FROM material_drafts;

DROP TABLE material_drafts;

ALTER TABLE material_drafts_new RENAME TO material_drafts;