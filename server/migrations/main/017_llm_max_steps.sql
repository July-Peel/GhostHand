ALTER TABLE integration_settings ADD COLUMN max_brain_steps INTEGER NOT NULL DEFAULT 188
    CHECK (max_brain_steps BETWEEN 1 AND 999);
PRAGMA user_version = 17;
