-- 1.1.1: genres only come from real tags (Last.fm, MusicBrainz).
-- 1. Tracks given up on (4 failed attempts) failed mostly because Last.fm refused the key ("Pro
--    Required") and stopped the tagger before MusicBrainz was tried: try them again.
UPDATE tracks SET tag_status = 'pending', tag_attempts = 0 WHERE tag_status = 'failed';
-- 2. Genres Ollama guessed from the artist and title are dropped; those tracks are tagged again
--    (they may end up without genres, which is better than a guess).
UPDATE tracks SET tag_status = 'pending', tag_attempts = 0
 WHERE id IN (SELECT DISTINCT track_id FROM track_tags WHERE source = 'ollama');
DELETE FROM track_tags WHERE source = 'ollama';
DELETE FROM artist_tags WHERE source = 'ollama';
-- 3. Every taste vector is computed again from the tags that are left.
UPDATE user_taste SET version = version + 1;
