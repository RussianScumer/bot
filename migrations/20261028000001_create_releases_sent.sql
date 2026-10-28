-- Release notes (entries of src/RELEASES.md) already announced to students and the
-- tutor, so a restart or redeploy does not send them again.
CREATE TABLE releases_sent (
    id TEXT PRIMARY KEY NOT NULL
);
