-- Одноразовые ссылки привязки web-аккаунта к Telegram: зеркало web_logins.
-- user_id без внешнего ключа: хранит синтетический отрицательный id web-аккаунта.
CREATE TABLE telegram_links (
    token      TEXT PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    -- NULL, пока ссылку не открыли в боте.
    used_at    TEXT
);