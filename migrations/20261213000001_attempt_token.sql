-- Непереиспользуемая метка строки назначения. `id` — rowid SQLite без
-- AUTOINCREMENT: после удаления последней строки следующий id повторяется,
-- и запоздавший запрос старой вкладки мог бы попасть в новую попытку.
ALTER TABLE test_assignments ADD COLUMN attempt_token TEXT NOT NULL DEFAULT '';

-- Существующие строки получают случайную метку; новые пишет код назначения.
UPDATE test_assignments SET attempt_token = lower(hex(randomblob(8)));