//! Embedded SQL migrations for the legacy Go database, Rust controller and metrics.

pub const MAIN_LEGACY_VERSION: i32 = 15;
pub const MAIN_TARGET_VERSION: i32 = 23;
pub const METRICS_TARGET_VERSION: i32 = 2;

/// Exact 15-step replay order matching `backend/internal/db/db.go`.
pub const LEGACY_MAIN_MIGRATIONS: &[(&str, i32, &str)] = &[
    ("schema.sql", 1, include_str!("../../migrations/main/legacy/schema.sql")),
    ("settings.sql", 2, include_str!("../../migrations/main/legacy/settings.sql")),
    ("m2.sql", 3, include_str!("../../migrations/main/legacy/m2.sql")),
    ("m3.sql", 4, include_str!("../../migrations/main/legacy/m3.sql")),
    ("m35.sql", 5, include_str!("../../migrations/main/legacy/m35.sql")),
    ("m45.sql", 6, include_str!("../../migrations/main/legacy/m45.sql")),
    ("m46.sql", 7, include_str!("../../migrations/main/legacy/m46.sql")),
    ("m47.sql", 8, include_str!("../../migrations/main/legacy/m47.sql")),
    ("m48.sql", 9, include_str!("../../migrations/main/legacy/m48.sql")),
    ("m49.sql", 10, include_str!("../../migrations/main/legacy/m49.sql")),
    ("m50.sql", 11, include_str!("../../migrations/main/legacy/m50.sql")),
    ("m51.sql", 12, include_str!("../../migrations/main/legacy/m51.sql")),
    ("m52.sql", 13, include_str!("../../migrations/main/legacy/m52.sql")),
    ("m53.sql", 14, include_str!("../../migrations/main/legacy/m53.sql")),
    ("m54.sql", 15, include_str!("../../migrations/main/legacy/m54.sql")),
];

pub const MAIN_V16_MIGRATION: &str = include_str!("../../migrations/main/016_probe_music.sql");
pub const MAIN_V17_MIGRATION: &str = include_str!("../../migrations/main/017_llm_max_steps.sql");
pub const MAIN_V18_MIGRATION: &str = include_str!("../../migrations/main/018_probe_presets.sql");
pub const MAIN_V19_MIGRATION: &str = include_str!("../../migrations/main/019_sort_order.sql");
pub const MAIN_V20_MIGRATION: &str = include_str!("../../migrations/main/020_ssh_recovery.sql");
pub const MAIN_V21_MIGRATION: &str = include_str!("../../migrations/main/021_admin_sessions.sql");
pub const MAIN_V22_MIGRATION: &str = include_str!("../../migrations/main/022_persistent_sessions.sql");
pub const MAIN_V23_MIGRATION: &str = include_str!("../../migrations/main/023_themes.sql");
pub const METRICS_V1_MIGRATION: &str = include_str!("../../migrations/metrics/001_metrics.sql");
pub const METRICS_V2_MIGRATION: &str = include_str!("../../migrations/metrics/002_traffic_daily.sql");

/// All 30 legacy v15 business tables.
pub const LEGACY_V15_TABLES: &[&str] = &[
    "users",
    "sessions",
    "mcp_credentials",
    "integration_settings",
    "devices",
    "device_credentials",
    "device_sessions",
    "pairing_codes",
    "outbox",
    "device_inbox",
    "agent_releases",
    "device_operations",
    "device_ssh_credentials",
    "device_rdp_credentials",
    "tasks",
    "chat_messages",
    "task_events",
    "brain_calls",
    "confirmations",
    "device_llm_sessions",
    "screenshot_tickets",
    "attachments",
    "chat_attachment_deletions",
    "browser_events",
    "audit_logs",
    "music_sources",
    "device_music_sources",
    "device_music_sync_state",
    "tts_configs",
    "device_tts_sync_state",
];

/// 4 new tables introduced in main DB v16 (total 34).
pub const MAIN_V16_NEW_TABLES: &[&str] = &[
    "device_probe_config",
    "probe_targets",
    "probe_purge_queue",
    "music_requests",
];

/// Global TCPing preset pool table introduced in main DB v18.
pub const MAIN_V18_NEW_TABLES: &[&str] = &["probe_target_presets"];

/// UI theme state and per-theme configuration tables introduced in main DB v23.
pub const MAIN_V23_NEW_TABLES: &[&str] = &["ui_theme_state", "ui_theme_configs"];

/// 4 tables in `metrics.db` v1.
pub const METRICS_V1_TABLES: &[&str] = &[
    "tcping_samples",
    "tcping_buckets",
    "metric_buckets",
    "metric_cursor",
];

/// Persistent daily traffic table introduced in `metrics.db` v2.
pub const METRICS_V2_NEW_TABLES: &[&str] = &["traffic_daily"];
