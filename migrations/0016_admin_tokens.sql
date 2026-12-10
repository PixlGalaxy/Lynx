-- Read-only access tokens for the admin API (made in the admin panel's Tokens section). Only the
-- SHA-256 of a token is kept; the token itself is shown once when it is made. Times are epoch
-- seconds (UTC).
CREATE TABLE IF NOT EXISTS admin_tokens (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER
);
