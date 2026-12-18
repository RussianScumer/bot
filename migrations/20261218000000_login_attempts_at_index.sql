-- Глобальная чистка истёкших попыток по времени.
CREATE INDEX login_attempts_at ON login_attempts (at);
