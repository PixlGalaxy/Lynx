-- 1.2.0: shuffle is a switch. While it is on, the order of the upcoming tracks without it (a JSON
-- array of track uids) is kept here, so a restart resumes shuffled and turning it off still
-- brings that order back. NULL: shuffle off.
ALTER TABLE sessions ADD COLUMN shuffle_order TEXT;
