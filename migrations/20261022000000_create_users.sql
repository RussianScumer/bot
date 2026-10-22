-- Telegram user id is used directly as the primary key.
CREATE TABLE users (
    id       INTEGER PRIMARY KEY NOT NULL,
    username TEXT,
    name     TEXT NOT NULL
);
