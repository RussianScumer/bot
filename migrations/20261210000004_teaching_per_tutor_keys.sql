-- Per-tutor draft keys: material_drafts is rebuilt so that the same Telegram
-- user can keep one draft in each tutor, instead of the second start_draft
-- overwriting or hiding the first. A surrogate id replaces user_id as the
-- primary key; UNIQUE(owner_id, user_id) is the key of a tutor's draft.
--
-- Nothing references material_drafts and every query addresses user_id, so the
-- rebuild follows 20261210000002: create the replacement, copy, drop, rename.
-- defer_foreign_keys is not needed. The copied rows keep their lesson, kind,
-- expiry and owner; SQLite assigns the new id.
--
-- A database with zero tutors keeps today's one-draft-per-user rule through a
-- partial unique index (owner_id IS NULL), exactly like students_legacy_user.
CREATE TABLE material_drafts_new (
    id         INTEGER PRIMARY KEY NOT NULL,
    user_id    INTEGER NOT NULL,
    lesson_id  INTEGER NOT NULL REFERENCES lessons (id),
    kind       TEXT NOT NULL DEFAULT 'materials'
               CHECK (kind IN ('materials', 'link', 'homework', 'submission',
                               'duration', 'boardlink', 'board')),
    expires_at TEXT NOT NULL,
    owner_id   INTEGER REFERENCES tutors (id),
    UNIQUE (owner_id, user_id)
);

INSERT INTO material_drafts_new (user_id, lesson_id, kind, expires_at, owner_id)
SELECT user_id, lesson_id, kind, expires_at, owner_id FROM material_drafts;

DROP TABLE material_drafts;

ALTER TABLE material_drafts_new RENAME TO material_drafts;

CREATE UNIQUE INDEX material_drafts_legacy_user ON material_drafts (user_id)
    WHERE owner_id IS NULL;