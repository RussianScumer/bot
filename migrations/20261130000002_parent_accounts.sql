-- Родительские аккаунты: зеркало students без заметки и цены.
CREATE TABLE parents (
    id         INTEGER PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL UNIQUE REFERENCES users (id),
    name       TEXT NOT NULL,
    active     INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL
);

-- Связка родитель-ученик: один родитель может иметь несколько учеников,
-- у одного ученика может быть несколько родителей (мама+папа), без ограничений.
CREATE TABLE parent_students (
    parent_id  INTEGER NOT NULL REFERENCES parents (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    PRIMARY KEY (parent_id, student_id)
);

-- Приглашение может делать родителем; существующие строки получают 'student'.
ALTER TABLE invites ADD COLUMN kind TEXT NOT NULL DEFAULT 'student'
    CHECK (kind IN ('student', 'parent'));

-- Отметка репетитора у прошедшего урока: был / пропустил; NULL — не отмечен.
ALTER TABLE lessons ADD COLUMN attendance TEXT
    CHECK (attendance IN ('attended', 'absent'));

-- Комментарий репетитора к сданной работе ДЗ.
ALTER TABLE homework_works ADD COLUMN comment TEXT;

-- Лента заметок репетитора по ученику.
CREATE TABLE student_comments (
    id         INTEGER PRIMARY KEY NOT NULL,
    student_id INTEGER NOT NULL REFERENCES students (id),
    text       TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX student_comments_student ON student_comments (student_id);