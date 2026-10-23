-- Reminders already sent: one row per lesson and offset. Replaces the single
-- lessons.reminded flag, which cannot tell "a day before" from "5 minutes before".
CREATE TABLE reminders_sent (
    lesson_id      INTEGER NOT NULL REFERENCES lessons (id),
    minutes_before INTEGER NOT NULL,
    PRIMARY KEY (lesson_id, minutes_before)
);
