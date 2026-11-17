-- Библиотека тестов: тесты переиспользуются, назначения ссылаются на них.
CREATE TABLE tests (
    id            INTEGER PRIMARY KEY NOT NULL,
    title         TEXT NOT NULL,
    -- SurveyJS JSON, который собирает конструктор репетитора.
    json          TEXT NOT NULL,
    -- Правильные ответы для автопроверки: {"q1": "value", "q2": ["a", "b"]}.
    answers       TEXT NOT NULL,
    allow_retakes INTEGER NOT NULL DEFAULT 0 CHECK (allow_retakes IN (0, 1)),
    created_at    TEXT NOT NULL
);

-- По строке на ученика на назначение: группа раскрывается в строки.
-- Снимок json+answers на момент назначения: правки библиотечного теста
-- не ломают уже выданные попытки и проверку.
CREATE TABLE test_assignments (
    id         INTEGER PRIMARY KEY NOT NULL,
    test_id    INTEGER NOT NULL REFERENCES tests (id),
    student_id INTEGER NOT NULL REFERENCES students (id),
    lesson_id  INTEGER REFERENCES lessons (id),   -- NULL = без урока
    json       TEXT NOT NULL,
    answers    TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX test_assignments_student ON test_assignments (student_id);
CREATE INDEX test_assignments_test ON test_assignments (test_id);
CREATE INDEX test_assignments_lesson ON test_assignments (lesson_id);

-- Попытки. При allow_retakes = 0 сдача одна, при 1 считается последняя.
CREATE TABLE test_submissions (
    id            INTEGER PRIMARY KEY NOT NULL,
    assignment_id INTEGER NOT NULL REFERENCES test_assignments (id),
    -- JSON данных SurveyJS.
    answers       TEXT NOT NULL,
    auto_score    INTEGER,          -- верные ответы на вопросы с выбором
    auto_total    INTEGER,          -- сколько вопросов проверяется автоматически
    grade         TEXT,             -- оценка репетитора, NULL до проверки
    comment       TEXT,             -- комментарий репетитора
    status        TEXT NOT NULL CHECK (status IN ('submitted', 'reviewed')),
    submitted_at  TEXT NOT NULL,
    reviewed_at   TEXT
);
CREATE INDEX test_submissions_assignment ON test_submissions (assignment_id);

-- Файлы, загруженные при ответе (до сдачи), принадлежат ученику.
CREATE TABLE test_uploads (
    id            INTEGER PRIMARY KEY NOT NULL,
    assignment_id INTEGER NOT NULL REFERENCES test_assignments (id),
    question      TEXT NOT NULL,    -- имя вопроса SurveyJS
    filename      TEXT NOT NULL,    -- исходное имя файла
    mime          TEXT NOT NULL,
    size          INTEGER NOT NULL,
    path          TEXT NOT NULL,    -- случайное имя на диске
    created_at    TEXT NOT NULL
);
CREATE INDEX test_uploads_assignment ON test_uploads (assignment_id);