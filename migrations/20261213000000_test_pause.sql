-- Пауза прохождения теста: репетитор разрешает приостановить сдачу, ученик
-- сохраняет ответы и продолжает позже. Флаг живёт в библиотечном тесте:
-- снимок назначения его не хранит.
ALTER TABLE tests ADD COLUMN pausable INTEGER NOT NULL DEFAULT 0
    CHECK (pausable IN (0, 1));

-- Ответы SurveyJS на момент паузы. NULL, пока паузы не было или после сдачи.
ALTER TABLE test_assignments ADD COLUMN draft TEXT;

-- Время паузы в UTC. NULL, когда тест не на паузе.
ALTER TABLE test_assignments ADD COLUMN paused_at TEXT;

-- Версия попытки: растёт на каждой паузе, продолжении и сдаче. Устаревшая
-- вкладка с прежней версией не перезапишет новое состояние.
ALTER TABLE test_assignments ADD COLUMN attempt_version INTEGER NOT NULL DEFAULT 0;
