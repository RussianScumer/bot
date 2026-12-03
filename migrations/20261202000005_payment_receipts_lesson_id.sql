-- Чеки об оплате: файлы на диске, загруженные учеником или родителем.
-- Счёт может быть привязан к уроку (per_lesson); NULL — пакетный счёт.
ALTER TABLE payments ADD COLUMN lesson_id INTEGER REFERENCES lessons (id);

CREATE TABLE payment_receipts (
    id            INTEGER PRIMARY KEY,
    payment_id    INTEGER NOT NULL REFERENCES payments (id),
    path          TEXT NOT NULL,
    filename      TEXT NOT NULL,
    mime          TEXT NOT NULL,
    size          INTEGER NOT NULL,
    uploader_role TEXT NOT NULL CHECK (uploader_role IN ('student', 'parent')),
    uploader_id   INTEGER NOT NULL REFERENCES users (id),
    created_at    TEXT NOT NULL
);

CREATE INDEX payment_receipts_payment_id ON payment_receipts (payment_id);
