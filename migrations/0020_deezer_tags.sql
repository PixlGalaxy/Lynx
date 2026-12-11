-- 1.2.0: Deezer is a genre source too (album genres, when MusicBrainz has none for a track).
-- SQLite cannot change a CHECK constraint: the table is made again with the new one.
CREATE TABLE track_tags_new (
    track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
    tag      TEXT    NOT NULL,
    weight   REAL    NOT NULL,
    source   TEXT    NOT NULL CHECK (source IN ('lastfm', 'musicbrainz', 'ollama', 'deezer')),
    PRIMARY KEY (track_id, tag)
) WITHOUT ROWID;
INSERT INTO track_tags_new (track_id, tag, weight, source) SELECT track_id, tag, weight, source FROM track_tags;
DROP TABLE track_tags;
ALTER TABLE track_tags_new RENAME TO track_tags;
CREATE INDEX IF NOT EXISTS track_tags_tag ON track_tags (tag, weight);
