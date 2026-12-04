-- Push-устройства: FCM-токен регистрируется на пользователя; при переезде токена
-- на другой аккаунт строка обновляется (upsert по token).
CREATE TABLE devices (
    token      TEXT PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL REFERENCES users (id),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX devices_user_id ON devices (user_id);