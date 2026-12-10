-- Votes on "closest match" uploads (a Spotify / Apple Music track played as another upload because
-- the exact recording was not found). One row per (source track, upload): the last vote decides,
-- for every server. correct = 1: play it as the right song from now on; 0: never pick that upload
-- for that track again. source_key is matcher::cache_key (isrc:..., sp:..., am:...).
CREATE TABLE IF NOT EXISTS match_verdicts (
    source_key TEXT    NOT NULL,
    video_id   TEXT    NOT NULL,
    correct    INTEGER NOT NULL CHECK (correct IN (0, 1)),
    user_id    INTEGER NOT NULL,
    at         INTEGER NOT NULL,
    PRIMARY KEY (source_key, video_id)
) WITHOUT ROWID;
