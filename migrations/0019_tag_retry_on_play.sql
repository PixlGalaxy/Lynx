-- 1.2.0: a track whose genres are not found yet (too new for MusicBrainz, say) is not given up on
-- at once. It waits (tag_retry_at) and is looked up again the next time it is played after that:
-- 7 days after the first round, 14 after the second; a third round without genres fails it.
ALTER TABLE tracks ADD COLUMN tag_rounds INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tracks ADD COLUMN tag_retry_at INTEGER;
