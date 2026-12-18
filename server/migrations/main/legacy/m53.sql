-- backend/internal/db/m53.sql

-- 1. 服务端音源仓库表
CREATE TABLE IF NOT EXISTS music_sources (
    id                 TEXT PRIMARY KEY,              -- ULID，例如 ms_01J...
    name               TEXT NOT NULL,                 -- 展示名称（默认解析自 @name，可编辑）
    description        TEXT NOT NULL DEFAULT '',      -- 描述（默认解析自 @description）
    version            TEXT NOT NULL DEFAULT '',      -- 版本号（默认解析自 @version）
    author             TEXT NOT NULL DEFAULT '',      -- 作者（默认解析自 @author）
    homepage           TEXT NOT NULL DEFAULT '',      -- 主页或来源链接（@homepage / 导入 URL）
    repository TEXT NOT NULL DEFAULT '',
    update_url TEXT NOT NULL DEFAULT '',
    import_url         TEXT NOT NULL DEFAULT '',      -- 若为 URL 在线导入，记录原始地址便于一键拉取更新
    script_content     TEXT NOT NULL,                 -- 完整 .js 源码（<= 512KB）
    script_sha256      TEXT NOT NULL,                 -- 源码十六进制 SHA-256（用于去重与节点完整性校验）
    script_size        INTEGER NOT NULL,              -- 字节大小
    priority           INTEGER NOT NULL DEFAULT 100,  -- 全局默认优先级（数值越小优先级越高）
    enabled            INTEGER NOT NULL DEFAULT 1,    -- 服务端是否启用 (0/1)

    -- 自动验证快照（最新一次验证结果）
    verify_status      TEXT NOT NULL DEFAULT 'pending', -- pending | running | verified | partial | deprecated | failed
    verify_summary     TEXT NOT NULL DEFAULT '',      -- 简短结论，例如 "4/5 平台可用 (wy,tx,kw,kg)"
    verify_detail_json TEXT NOT NULL DEFAULT '{}',    -- 完整验证报告 JSON（含各平台耗时、支持音质、updateAlert、错误信息）
    declared_caps_json TEXT NOT NULL DEFAULT '{}',    -- 脚本 inited 声明的能力矩阵 { "wy": {"actions":["musicUrl"],"qualitys":[...]} }
    verify_generation TEXT NOT NULL DEFAULT '',
    verified_at        INTEGER,                       -- 最近验证完成时间 (ms)

    created_by         INTEGER NOT NULL REFERENCES users(id),
    created_at         INTEGER NOT NULL,
    updated_at         INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_music_sources_enabled_priority
    ON music_sources(enabled, priority ASC, updated_at DESC);

CREATE UNIQUE INDEX IF NOT EXISTS idx_music_sources_sha256
    ON music_sources(script_sha256);

-- 2. 设备级音源绑定与推送状态表（支持按设备可选推送与差异化配置）
CREATE TABLE IF NOT EXISTS device_music_sources (
    device_id          TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    source_id          TEXT NOT NULL REFERENCES music_sources(id) ON DELETE CASCADE,
    priority           INTEGER NOT NULL DEFAULT 100,  -- 该设备上的生效优先级（可继承全局）
    enabled            INTEGER NOT NULL DEFAULT 1,    -- 是否包含在该设备的推送集合中
    assigned_by        INTEGER NOT NULL REFERENCES users(id),
    assigned_at        INTEGER NOT NULL,
    PRIMARY KEY (device_id, source_id)
);

-- 3. 设备音源同步状态总表（追踪每台设备的目标快照哈希 vs 实际生效哈希）
CREATE TABLE IF NOT EXISTS device_music_sync_state (
    device_id            TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    desired_bundle_hash  TEXT NOT NULL DEFAULT '',    -- 服务端为该设备计算的期望音源包 SHA-256
    applied_bundle_hash  TEXT NOT NULL DEFAULT '',    -- 节点最新回报已热加载生效的音源包 SHA-256
    sync_state           TEXT NOT NULL DEFAULT 'idle', -- idle | pending_offline | pushing | synced | partial | failed
    last_operation_id    TEXT NOT NULL DEFAULT '',    -- 最近一次推送操作 ID（ULID）
    last_sync_detail     TEXT NOT NULL DEFAULT '',    -- 节点回报的简要加载结果或错误
    loaded_sources_json  TEXT NOT NULL DEFAULT '[]',  -- 节点当前实际加载的各音源状态明细 JSON
    pushed_at            INTEGER,                     -- 最近一次下发时间
    applied_at           INTEGER,                     -- 最近一次生效时间
    updated_at           INTEGER NOT NULL
);

-- 4. Edge-TTS 音色与协议参数配置表（支持全局默认 scope='global' 及按设备独立覆盖 scope='device:<id>'）
CREATE TABLE IF NOT EXISTS tts_configs (
    scope                TEXT PRIMARY KEY,            -- 'global' 或 'device:<device_id>'
    provider             TEXT NOT NULL DEFAULT 'edge_tts', -- edge_tts | server_proxy | openai_compatible
    voice                TEXT NOT NULL DEFAULT 'zh-CN-YunxiNeural', -- 默认音色（云希/云健/晓晓等）
    rate                 TEXT NOT NULL DEFAULT '+0%', -- 语速，如 '-10%' / '+15%'
    pitch                TEXT NOT NULL DEFAULT '+0Hz',-- 音调，如 '+0Hz' / '-2Hz'
    volume_pct           INTEGER NOT NULL DEFAULT 90, -- 默认朗读音量 (0~100)
    music_policy         TEXT NOT NULL DEFAULT 'pause', -- 朗读时对正在播放音乐的策略：pause | duck | keep
    marquee_mode         TEXT NOT NULL DEFAULT 'flash_then_banner',
    -- Edge-TTS 协议热配参数（微软升级浏览器版本号或 token 时后台热改即可全网恢复，无需重编节点）
    edge_endpoint        TEXT NOT NULL DEFAULT 'wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1',
    edge_client_token    TEXT NOT NULL DEFAULT '6A5AA1D4EAFF4E9FB37E23D68491D6F4',
    edge_chromium_ver    TEXT NOT NULL DEFAULT '143.0.3650.75',
    edge_sec_gec_ver     TEXT NOT NULL DEFAULT '2-143.0.3650.75',
    proxy_url            TEXT NOT NULL DEFAULT '',    -- 可选：节点直连微软的代理地址
    config_sha256        TEXT NOT NULL DEFAULT '',    -- 生效配置哈希（用于节点握手比对）
    updated_by           INTEGER REFERENCES users(id),
    updated_at           INTEGER NOT NULL
);

ALTER TABLE device_music_sync_state ADD COLUMN desired_sources_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE browser_events ADD COLUMN event_type TEXT NOT NULL DEFAULT 'device.changed';
ALTER TABLE browser_events ADD COLUMN payload_json TEXT NOT NULL DEFAULT '{}';

CREATE TABLE IF NOT EXISTS device_tts_sync_state (
    device_id TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    config_sha256 TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    synced_at INTEGER NOT NULL
);
ALTER TABLE tts_configs ADD COLUMN overrides_json TEXT NOT NULL DEFAULT '{}';
