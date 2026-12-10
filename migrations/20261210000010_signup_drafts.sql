-- Черновик самостоятельной регистрации репетитора из чата: имя кабинета и
-- часовой пояс до подтверждения. Глобальная таблица: у пользователя ещё нет
-- кабинета, поэтому owner_id не нужен. Срок и шаг проверяет приложение.
CREATE TABLE signup_drafts (
    user_id INTEGER PRIMARY KEY NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT,
    timezone TEXT,
    stage TEXT NOT NULL CHECK (stage IN ('name', 'timezone', 'confirm')),
    expires_at TEXT NOT NULL
);