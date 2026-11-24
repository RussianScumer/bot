-- Вход без Telegram: логин — нормализованный телефон, в базе только argon2-хеш пароля.
CREATE TABLE web_accounts (
    user_id       INTEGER PRIMARY KEY NOT NULL REFERENCES users (id),
    login         TEXT UNIQUE NOT NULL,
    password_hash TEXT NOT NULL,
    created_at    TEXT NOT NULL
);