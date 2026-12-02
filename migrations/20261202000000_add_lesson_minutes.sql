-- Длительность занятия ученика или группы в целых минутах; NULL — глобальная длительность.
ALTER TABLE students ADD COLUMN lesson_minutes INTEGER CHECK (lesson_minutes IS NULL OR lesson_minutes > 0);
ALTER TABLE groups ADD COLUMN lesson_minutes INTEGER CHECK (lesson_minutes IS NULL OR lesson_minutes > 0);
