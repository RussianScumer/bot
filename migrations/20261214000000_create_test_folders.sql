-- Папки библиотеки тестов: репетитор раскладывает тесты по папкам.
-- Папка принадлежит одному кабинету; NULL — прежняя база без кабинетов.
CREATE TABLE test_folders (
    id         INTEGER PRIMARY KEY NOT NULL,
    owner_id   INTEGER REFERENCES tutors (id),
    name       TEXT NOT NULL,
    -- Имя в нижнем регистре для сравнения без учёта регистра. Пишет Rust:
    -- lower() в SQLite знает только ASCII, а имена папок русские.
    name_key   TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX test_folders_owner ON test_folders (owner_id);

-- Имя папки уникально в своём кабинете. NULL-владельцы в SQLite не
-- конфликтуют друг с другом, поэтому для прежних строк — отдельный индекс.
CREATE UNIQUE INDEX test_folders_owner_name ON test_folders (owner_id, name_key);
CREATE UNIQUE INDEX test_folders_legacy_name ON test_folders (name_key)
    WHERE owner_id IS NULL;

-- Тест лежит не больше чем в одной папке; NULL — «Без папки».
-- Существующие тесты получают NULL и остаются в библиотеке.
ALTER TABLE tests ADD COLUMN folder_id INTEGER REFERENCES test_folders (id);
CREATE INDEX tests_folder ON tests (folder_id);