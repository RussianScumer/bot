-- Журнал списаний занятий: автоматические строки (посещение, оплата за урок,
-- решение репетитора) и ручные правки ±1. UNIQUE даёт идемпотентность
-- автоматических строк; у ручных строк урок NULL — их может быть много.
CREATE TABLE payment_consumptions (
    id         INTEGER PRIMARY KEY,
    payment_id INTEGER NOT NULL REFERENCES payments (id),
    lesson_id  INTEGER REFERENCES lessons (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    delta      INTEGER NOT NULL CHECK (delta IN (-1, 0, 1)),
    reason     TEXT NOT NULL CHECK (reason IN ('attended', 'absence_burn', 'paid', 'manual', 'forgiven', 'pending')),
    created_at TEXT NOT NULL,
    UNIQUE (lesson_id, student_id)
);

CREATE INDEX payment_consumptions_student_id ON payment_consumptions (student_id);
CREATE INDEX payment_consumptions_payment_id ON payment_consumptions (payment_id);
