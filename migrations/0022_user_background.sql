-- Panel background (Account > Appearance > Background): a small JSON object
-- {"style","intensity","motion","cards"}, validated by the API. NULL = the plain default.
ALTER TABLE user_prefs ADD COLUMN background TEXT;
