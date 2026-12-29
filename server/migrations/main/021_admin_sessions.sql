-- Existing cookies have neither a trustworthy idle timestamp nor a fresh authentication time.
DELETE FROM sessions;
ALTER TABLE sessions ADD COLUMN last_activity INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN verified_at INTEGER NOT NULL DEFAULT 0;
CREATE INDEX sessions_activity ON sessions(last_activity);
PRAGMA user_version = 21;
