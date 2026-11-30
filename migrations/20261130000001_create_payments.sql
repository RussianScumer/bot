-- Счета за пакеты занятий: ручные записи репетитора об оплате.
CREATE TABLE payments (
    id         INTEGER PRIMARY KEY NOT NULL,
    student_id INTEGER NOT NULL REFERENCES students (id),
    -- Серия уроков, к которой привязан счёт; NULL — счёт без серии.
    series_id  INTEGER,
    lessons    INTEGER NOT NULL CHECK (lessons > 0),
    -- Сумма в целых рублях; правится отдельно от цена×N.
    amount     INTEGER NOT NULL CHECK (amount >= 0),
    -- Срок оплаты: локальная дата репетитора, YYYY-MM-DD.
    due        TEXT NOT NULL,
    paid       INTEGER NOT NULL DEFAULT 0 CHECK (paid IN (0, 1)),
    -- Когда отметили оплаченным (UTC); NULL, пока не оплачен.
    paid_at    TEXT,
    created_at TEXT NOT NULL
);

CREATE INDEX payments_student_id ON payments (student_id);

-- Отправленные напоминания об оплате: одна строка на счёт и окно в днях.
CREATE TABLE payment_reminders_sent (
    payment_id  INTEGER NOT NULL REFERENCES payments (id),
    days_before INTEGER NOT NULL,
    PRIMARY KEY (payment_id, days_before)
);