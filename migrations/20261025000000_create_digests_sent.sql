-- Days for which the tutor's daily digest has been sent, so a restart does not
-- send it twice.
CREATE TABLE digests_sent (
    day TEXT PRIMARY KEY NOT NULL
);
