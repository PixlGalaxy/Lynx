-- Better Stack status page integration (admin panel > Status page). Times are epoch seconds (UTC).

-- One row (id = 1): the Better Stack API token, encrypted with the key file in APPDATA_DIR
-- (XChaCha20-Poly1305; the token itself is never stored in the clear), the chosen status page,
-- the "Lynx Discord Bot" section Lynx made on it and the last successful sync.
CREATE TABLE IF NOT EXISTS status_page_settings (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    token_cipher   BLOB,
    token_nonce    BLOB,
    -- Last 4 characters of the token, shown as "ends in ...abcd".
    token_hint     TEXT,
    page_id        TEXT,
    page_name      TEXT,
    section_id     TEXT,
    -- Page the section and resources were made on (differs from page_id after a page change).
    synced_page_id TEXT,
    email_alerts   INTEGER NOT NULL DEFAULT 1,
    synced_at      INTEGER,
    synced_url     TEXT
);

-- What Lynx made in Better Stack, one row per component ("web", "core", "bot0", "bot1"...).
CREATE TABLE IF NOT EXISTS status_page_items (
    key         TEXT PRIMARY KEY,
    position    INTEGER NOT NULL,
    monitor_id  TEXT,
    resource_id TEXT,
    url         TEXT NOT NULL
);

-- Open "degraded" status reports Lynx posted, so a restart neither duplicates nor orphans them.
CREATE TABLE IF NOT EXISTS status_page_reports (
    key        TEXT PRIMARY KEY,
    page_id    TEXT NOT NULL,
    report_id  TEXT NOT NULL,
    opened_at  INTEGER NOT NULL
);
