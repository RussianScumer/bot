-- Цена занятия ученика в целых рублях; NULL — цена не задана.
ALTER TABLE students ADD COLUMN price INTEGER CHECK (price IS NULL OR price >= 0);