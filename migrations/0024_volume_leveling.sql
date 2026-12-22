-- Volume levelling: the measured loudness of each saved track (once per video, shared by every
-- server), and a per-server switch (on by default).
CREATE TABLE track_loudness (
    track_id TEXT PRIMARY KEY,
    -- EBU R128 integrated loudness (LUFS) and sample peak (dBFS).
    lufs REAL NOT NULL,
    peak_db REAL NOT NULL,
    measured_at INTEGER NOT NULL
);

ALTER TABLE guild_settings ADD COLUMN volume_leveling INTEGER NOT NULL DEFAULT 1;
