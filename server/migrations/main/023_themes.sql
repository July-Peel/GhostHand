CREATE TABLE IF NOT EXISTS ui_theme_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    active_theme TEXT NOT NULL DEFAULT 'default',
    updated_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS ui_theme_configs (
    theme_short TEXT PRIMARY KEY,
    config_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL DEFAULT 0
);

PRAGMA user_version = 23;
