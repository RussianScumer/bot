-- Режимы оплаты ученика и получатель напоминаний; реквизиты репетитора
-- (телефон + QR) одной строкой; предупреждения «не смогу» по уроку.
ALTER TABLE students ADD COLUMN payment_mode_individual TEXT NOT NULL DEFAULT 'package'
    CHECK (payment_mode_individual IN ('package', 'per_lesson'));
ALTER TABLE students ADD COLUMN payment_mode_group TEXT NOT NULL DEFAULT 'package'
    CHECK (payment_mode_group IN ('package', 'per_lesson'));
ALTER TABLE students ADD COLUMN payment_reminder_recipient TEXT NOT NULL DEFAULT 'student'
    CHECK (payment_reminder_recipient IN ('student', 'both', 'parent'));

CREATE TABLE payment_settings (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    phone       TEXT,
    qr_path     TEXT,
    qr_filename TEXT,
    qr_mime     TEXT,
    qr_size     INTEGER,
    CHECK ((qr_path IS NULL AND qr_filename IS NULL AND qr_mime IS NULL AND qr_size IS NULL)
        OR (qr_path IS NOT NULL AND qr_filename IS NOT NULL AND qr_mime IS NOT NULL AND qr_size IS NOT NULL))
);

CREATE TABLE lesson_warnings (
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    warned_at  TEXT NOT NULL,
    PRIMARY KEY (lesson_id, student_id)
);