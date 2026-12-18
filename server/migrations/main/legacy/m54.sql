CREATE TABLE device_llm_sessions (
    device_id            TEXT PRIMARY KEY NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    session_id           TEXT NOT NULL,
    endpoint             TEXT NOT NULL DEFAULT '',
    model                TEXT NOT NULL DEFAULT '',
    instructions_hash    TEXT NOT NULL DEFAULT '',
    tools_hash           TEXT NOT NULL DEFAULT '',
    input_json           TEXT NOT NULL DEFAULT '[]',
    turn_starts_json     TEXT NOT NULL DEFAULT '[]',
    turn_count           INTEGER NOT NULL DEFAULT 0,
    compaction_count     INTEGER NOT NULL DEFAULT 0,
    last_input_tokens    INTEGER NOT NULL DEFAULT 0,
    last_cached_tokens   INTEGER NOT NULL DEFAULT 0,
    total_input_tokens   INTEGER NOT NULL DEFAULT 0,
    total_cached_tokens  INTEGER NOT NULL DEFAULT 0,
    total_output_tokens  INTEGER NOT NULL DEFAULT 0,
    compact_supported    INTEGER NOT NULL DEFAULT -1,
    cache_key_supported  INTEGER NOT NULL DEFAULT -1,
    quick_message_id     INTEGER NOT NULL DEFAULT 0,
    updated_at           INTEGER NOT NULL
);

ALTER TABLE integration_settings ADD COLUMN compact_threshold INTEGER NOT NULL DEFAULT 60000;
