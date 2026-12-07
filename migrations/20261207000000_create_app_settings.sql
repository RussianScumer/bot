-- Настройки расписания репетитора одной строкой. Значения хранятся в форматах
-- env: время — ЧЧ:ММ, списки — через запятую. Строку засевает Rust из env при
-- первом старте, поэтому SQL её не вставляет.
CREATE TABLE app_settings (
    id                      INTEGER PRIMARY KEY CHECK (id = 1),
    digest_time             TEXT,
    timezone                TEXT NOT NULL,
    work_start              TEXT NOT NULL,
    work_end                TEXT NOT NULL,
    step_minutes            INTEGER NOT NULL CHECK (step_minutes > 0),
    lesson_minutes          INTEGER NOT NULL CHECK (lesson_minutes > 0),
    reminder_minutes        TEXT NOT NULL,
    payment_reminder_days   TEXT NOT NULL,
    homework_reminder_hours TEXT NOT NULL
);