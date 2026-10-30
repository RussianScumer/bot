-- Stream link: set once for a student or a group, shown in reminders, /my and the lesson card.
-- NULL means no link.
ALTER TABLE students ADD COLUMN stream_url TEXT;
ALTER TABLE groups ADD COLUMN stream_url TEXT;

-- What the tutor's next message means: a lesson material or the stream link.
ALTER TABLE material_drafts ADD COLUMN kind TEXT NOT NULL DEFAULT 'materials'
    CHECK (kind IN ('materials', 'link'));
