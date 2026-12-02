-- Ограничение частоты входа: ключи ip:<адрес>, login:<телефон>, user:<id>.
-- Строки старше окна удаляются при проверке (inline pruning), отдельного чистильщика нет.
CREATE TABLE login_attempts (
    key TEXT NOT NULL,
    at  TEXT NOT NULL
);

CREATE INDEX login_attempts_key_at ON login_attempts (key, at);