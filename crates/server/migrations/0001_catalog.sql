CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE albums (
    id INTEGER PRIMARY KEY, artist_id INTEGER NOT NULL REFERENCES artists(id),
    title TEXT NOT NULL, year INTEGER, cover_path TEXT,
    UNIQUE (artist_id, title)
);
CREATE TABLE tracks (
    id INTEGER PRIMARY KEY, album_id INTEGER NOT NULL REFERENCES albums(id),
    artist_id INTEGER NOT NULL REFERENCES artists(id), title TEXT NOT NULL,
    track_number INTEGER, duration_secs REAL NOT NULL, sample_rate INTEGER NOT NULL,
    bit_depth INTEGER NOT NULL, file_path TEXT NOT NULL UNIQUE, file_size INTEGER NOT NULL,
    play_count INTEGER NOT NULL DEFAULT 0, last_played_at TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
