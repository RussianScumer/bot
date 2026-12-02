-- Срок сдачи ДЗ к уроку (UTC); NULL — срок не задан.
ALTER TABLE lessons ADD COLUMN homework_due TEXT;

-- Факт сдачи ДЗ учеником: нажатие «Готово». Повторное нажатие обновляет время сдачи.
CREATE TABLE homework_submissions (
    lesson_id    INTEGER NOT NULL REFERENCES lessons (id),
    student_id   INTEGER NOT NULL REFERENCES students (id),
    submitted_at TEXT NOT NULL,
    PRIMARY KEY (lesson_id, student_id)
);

CREATE INDEX homework_submissions_lesson ON homework_submissions (lesson_id);

-- Отправленные напоминания о ДЗ: одна строка на урок, ученика и окно в часах.
CREATE TABLE homework_reminders_sent (
    lesson_id    INTEGER NOT NULL REFERENCES lessons (id),
    student_id   INTEGER NOT NULL REFERENCES students (id),
    hours_before INTEGER NOT NULL,
    PRIMARY KEY (lesson_id, student_id, hours_before)
);

CREATE INDEX homework_reminders_sent_lesson ON homework_reminders_sent (lesson_id);

-- Уведомление репетитора о просрочке ДЗ: одно на урок.
CREATE TABLE homework_overdue_sent (
    lesson_id INTEGER PRIMARY KEY NOT NULL REFERENCES lessons (id),
    sent_at   TEXT NOT NULL
);