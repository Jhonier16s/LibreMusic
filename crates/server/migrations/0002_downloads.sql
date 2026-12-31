CREATE TABLE downloads (
    id TEXT PRIMARY KEY,
    peer TEXT NOT NULL,
    remote_path TEXT NOT NULL,
    name TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size > 0),
    received INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL CHECK (state IN ('pending','queued','downloading','verifying','ready','failed')),
    track_id INTEGER REFERENCES tracks(id) ON DELETE SET NULL,
    message TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE UNIQUE INDEX downloads_active_name ON downloads(name COLLATE NOCASE)
    WHERE state NOT IN ('ready','failed');
