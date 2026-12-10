-- Per-tutor payment details: payment_settings is rebuilt so that every tutor
-- keeps one row (phone and QR), instead of the single CHECK (id = 1) row.
-- Nothing references payment_settings and no query addresses its id, so the
-- rebuild follows 20261210000004: create the replacement, copy, drop, rename.
-- defer_foreign_keys is not needed.
--
-- The copied row keeps its id, phone, QR and owner_id (NULL until the startup
-- backfill adopts it). A database with zero tutors keeps today's one-row rule
-- through a partial unique index (owner_id IS NULL).
CREATE TABLE payment_settings_new (
    id          INTEGER PRIMARY KEY NOT NULL,
    owner_id    INTEGER UNIQUE REFERENCES tutors (id),
    phone       TEXT,
    qr_path     TEXT,
    qr_filename TEXT,
    qr_mime     TEXT,
    qr_size     INTEGER,
    CHECK ((qr_path IS NULL AND qr_filename IS NULL AND qr_mime IS NULL AND qr_size IS NULL)
        OR (qr_path IS NOT NULL AND qr_filename IS NOT NULL AND qr_mime IS NOT NULL
            AND qr_size IS NOT NULL))
);

INSERT INTO payment_settings_new (id, owner_id, phone, qr_path, qr_filename, qr_mime, qr_size)
SELECT id, owner_id, phone, qr_path, qr_filename, qr_mime, qr_size FROM payment_settings;

DROP TABLE payment_settings;

ALTER TABLE payment_settings_new RENAME TO payment_settings;

CREATE UNIQUE INDEX payment_settings_legacy_single
    ON payment_settings ((owner_id IS NULL)) WHERE owner_id IS NULL;