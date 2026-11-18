-- Одноразовые ссылки для входа в браузере: бот отвечает на /start weblogin.
-- Токен хранится как у приглашений (не хеш), живёт 10 минут, тратится один раз.
CREATE TABLE web_logins (
    token      TEXT PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    -- NULL, пока ссылку не обменяли на сессию.
    used_at    TEXT
);