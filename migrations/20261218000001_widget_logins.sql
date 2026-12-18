-- Повторы входа через Telegram Login Widget: ключ — SHA-256 канонической
-- подписанной строки виджета (поля и hash), срок — не позже auth_date + 86400.
-- Истёкшие строки удаляются при следующей попытке входа.
CREATE TABLE widget_logins (
    proof_hash TEXT PRIMARY KEY NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE INDEX widget_logins_expires_at ON widget_logins (expires_at);
