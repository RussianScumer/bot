-- One-time invite links: t.me/<bot>?start=<token> makes whoever opens it a student.
-- The name and note are copied into the student card on acceptance.
CREATE TABLE invites (
    id         INTEGER PRIMARY KEY NOT NULL,
    token      TEXT NOT NULL UNIQUE,
    name       TEXT NOT NULL,
    note       TEXT,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    -- NULL until someone accepts the invite.
    used_by    INTEGER REFERENCES users (id)
);
