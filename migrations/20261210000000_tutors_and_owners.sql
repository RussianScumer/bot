-- Multi-tutor ownership, slice 1: additive only.
--
-- This migration adds the tutors table and nullable owner columns. It does not
-- rebuild a table, change a key or install a trigger. Production SQL is
-- unmodified in this release and still relies on students.user_id UNIQUE,
-- parents.user_id UNIQUE, groups.name UNIQUE, app_settings/payment_settings
-- CHECK (id = 1), digests_sent.day PK and releases_sent.id PK: those are the
-- ON CONFLICT targets of add_student, add_parent, ensure_app_settings,
-- save_app_settings, set_payment_phone, set_payment_qr and the INSERT OR IGNORE
-- of mark_digest/mark_release. Per-tutor keys and the owner/role guards arrive
-- in the slice that converts their callers.
--
-- Every owner_id is nullable and every legacy row keeps owner_id IS NULL until
-- Db::bootstrap_owner adopts it at startup.

CREATE TABLE tutors (
    id           INTEGER PRIMARY KEY NOT NULL REFERENCES users (id),
    name         TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'active'
                 CHECK (status IN ('active', 'suspended')),
    created_at   TEXT NOT NULL,
    activated_at TEXT
);

ALTER TABLE users ADD COLUMN role TEXT
    CHECK (role IS NULL OR role IN ('tutor', 'student', 'parent'));
ALTER TABLE users ADD COLUMN legacy_ambiguous INTEGER NOT NULL DEFAULT 0
    CHECK (legacy_ambiguous IN (0, 1));
ALTER TABLE users ADD COLUMN active_tutor_id INTEGER REFERENCES tutors (id);

ALTER TABLE sessions ADD COLUMN tutor_id INTEGER REFERENCES tutors (id);
ALTER TABLE web_logins ADD COLUMN tutor_id INTEGER REFERENCES tutors (id);

ALTER TABLE students ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE parents ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE parent_students ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE groups ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE group_members ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE lessons ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE reminders_sent ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE materials ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE homework ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE homework_works ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE homework_submissions ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE homework_reminders_sent ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE homework_overdue_sent ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE material_drafts ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE invites ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE tests ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE test_assignments ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE test_submissions ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE test_uploads ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE payments ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE payment_receipts ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE payment_consumptions ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE payment_reminders_sent ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE lesson_warnings ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE student_comments ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE app_settings ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE payment_settings ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE digests_sent ADD COLUMN owner_id INTEGER REFERENCES tutors (id);
ALTER TABLE releases_sent ADD COLUMN owner_id INTEGER REFERENCES tutors (id);

-- Owner filters of the later slices. Join tables are reached through their
-- parent id, so they need no index of their own.
CREATE INDEX tutors_status ON tutors (status);
CREATE INDEX students_owner ON students (owner_id);
CREATE INDEX parents_owner ON parents (owner_id);
CREATE INDEX lessons_owner_starts_at ON lessons (owner_id, starts_at);
CREATE INDEX payments_owner ON payments (owner_id);
CREATE INDEX invites_owner ON invites (owner_id);
CREATE INDEX tests_owner ON tests (owner_id);
CREATE INDEX materials_owner ON materials (owner_id);
CREATE INDEX homework_owner ON homework (owner_id);
CREATE INDEX test_assignments_owner ON test_assignments (owner_id);
CREATE INDEX student_comments_owner ON student_comments (owner_id);