//! Atomic generation-swapped LX music source registry (Stage 4 M01).
//!
//! Preserves previous valid snapshot on total failure, supports partial load reporting,
//! and completely clears loaded sources when controller pushes an empty bundle.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use gh_js_host::{JsExecutionLimits, SandboxJsHost};
use gh_protocol::{
    music_bundle_hash, now_unix_ms, sha256_hex, LoadedMusicSourceStatus, MusicPlatformCaps,
    MusicSourceItem, MusicSourceSyncPayload, MusicSourceSyncResultPayload, MAX_MUSIC_SCRIPT,
    MAX_MUSIC_SOURCES,
};

#[derive(Debug, Clone)]
pub struct ActiveMusicSource {
    pub id: String,
    pub name: String,
    pub version: String,
    pub priority: i32,
    pub sha256: String,
    pub script: String,
    pub capabilities: BTreeMap<String, MusicPlatformCaps>,
}

#[derive(Debug, Clone)]
pub struct RegistrySnapshot {
    pub generation: u64,
    pub bundle_hash: String,
    pub sources: Vec<ActiveMusicSource>,
    pub proxy_url: String,
    pub allowed_hosts: Vec<String>,
}

impl Default for RegistrySnapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            bundle_hash: String::new(),
            sources: Vec::new(),
            proxy_url: String::new(),
            allowed_hosts: Vec::new(),
        }
    }
}

pub struct MusicSourceRegistry {
    current: RwLock<Arc<RegistrySnapshot>>,
    js_host: RwLock<Arc<SandboxJsHost>>,
    gen_counter: AtomicU64,
}

impl Default for MusicSourceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicSourceRegistry {
    pub fn new() -> Self {
        Self {
            current: RwLock::new(Arc::new(RegistrySnapshot::default())),
            js_host: RwLock::new(Arc::new(SandboxJsHost::new())),
            gen_counter: AtomicU64::new(1),
        }
    }

    pub fn snapshot(&self) -> Arc<RegistrySnapshot> {
        Arc::clone(&self.current.read().expect("registry lock"))
    }

    pub fn js_host(&self) -> Arc<SandboxJsHost> {
        Arc::clone(&self.js_host.read().expect("registry js_host lock"))
    }

    /// 原子应用 `music.source_sync` 音源包：先校验整包 `bundle_hash` 与单项摘要，再在独立新宿主中加载并原子切换（M3 修复）。
    pub fn apply_sync_bundle(
        &self,
        payload: &MusicSourceSyncPayload,
        limits: &JsExecutionLimits,
    ) -> MusicSourceSyncResultPayload {
        self.apply_verified_bundle(payload, limits, None)
    }

    pub fn apply_verified_bundle(
        &self,
        payload: &MusicSourceSyncPayload,
        limits: &JsExecutionLimits,
        reports: Option<&[LoadedMusicSourceStatus]>,
    ) -> MusicSourceSyncResultPayload {
        let now = now_unix_ms();

        // 显式空包 => 彻底清空已加载音源与新代次宿主（M01）。
        if payload.sources.is_empty() {
            let next_gen = self.gen_counter.fetch_add(1, Ordering::SeqCst);
            *self.js_host.write().expect("registry js_host lock") = Arc::new(SandboxJsHost::new());
            *self.current.write().expect("registry lock") = Arc::new(RegistrySnapshot {
                generation: next_gen,
                bundle_hash: String::new(),
                sources: Vec::new(),
                proxy_url: payload.proxy_url.clone(),
                allowed_hosts: payload.allowed_hosts.clone(),
            });
            return MusicSourceSyncResultPayload {
                operation_id: payload.operation_id.clone(),
                applied_bundle_hash: String::new(),
                state: "synced".into(),
                detail: "cleared all music sources".into(),
                loaded_sources: Vec::new(),
                applied_at: now,
            };
        }

        if payload.sources.len() > MAX_MUSIC_SOURCES {
            let prev_hash = self.snapshot().bundle_hash.clone();
            return MusicSourceSyncResultPayload {
                operation_id: payload.operation_id.clone(),
                applied_bundle_hash: prev_hash,
                state: "failed".into(),
                detail: format!("bundle exceeds max {MAX_MUSIC_SOURCES} sources"),
                loaded_sources: Vec::new(),
                applied_at: now,
            };
        }

        // 校验下发包声明的完整 `bundle_hash` 是否与实际条目摘要一致（M3 修复）。
        if !payload.bundle_hash.is_empty() {
            let expected_bundle = music_bundle_hash(&payload.sources);
            if expected_bundle != payload.bundle_hash {
                let prev_hash = self.snapshot().bundle_hash.clone();
                return MusicSourceSyncResultPayload {
                    operation_id: payload.operation_id.clone(),
                    applied_bundle_hash: prev_hash,
                    state: "failed".into(),
                    detail: "bundle_hash mismatch; kept previous snapshot".into(),
                    loaded_sources: Vec::new(),
                    applied_at: now,
                };
            }
        }

        // 在独立的新 SandboxJsHost 实例中装载，失败时不污染正在运行的旧代次（M3 修复）。
        let staged_host = Arc::new(SandboxJsHost::new());
        let mut loaded_items: Vec<ActiveMusicSource> = Vec::new();
        let mut statuses: Vec<LoadedMusicSourceStatus> = Vec::new();
        let mut applied_wire_items: Vec<MusicSourceItem> = Vec::new();
        let mut failed_count = 0usize;

        for item in &payload.sources {
            if item.script.len() > MAX_MUSIC_SCRIPT {
                failed_count += 1;
                statuses.push(LoadedMusicSourceStatus {
                    id: item.id.clone(),
                    name: item.name.clone(),
                    sha256: item.sha256.clone(),
                    state: "failed".into(),
                    init_ms: 0,
                    sources: BTreeMap::new(),
                    update_alert: None,
                    error: "script exceeds 1 MiB limit".into(),
                });
                continue;
            }
            let actual_sha = sha256_hex(item.script.as_bytes());
            if !item.sha256.is_empty() && actual_sha != item.sha256 {
                failed_count += 1;
                statuses.push(LoadedMusicSourceStatus {
                    id: item.id.clone(),
                    name: item.name.clone(),
                    sha256: item.sha256.clone(),
                    state: "failed".into(),
                    init_ms: 0,
                    sources: BTreeMap::new(),
                    update_alert: None,
                    error: "sha256 checksum mismatch".into(),
                });
                continue;
            }
            if let Some(reports) = reports {
                let Some(report) = reports
                    .iter()
                    .find(|r| r.id == item.id && r.sha256 == actual_sha)
                else {
                    failed_count += 1;
                    continue;
                };
                statuses.push(report.clone());
                if report.state != "loaded" {
                    failed_count += 1;
                    continue;
                }
                loaded_items.push(ActiveMusicSource {
                    id: item.id.clone(),
                    name: item.name.clone(),
                    version: item.version.clone(),
                    priority: item.priority,
                    sha256: actual_sha,
                    script: item.script.clone(),
                    capabilities: report.sources.clone(),
                });
                applied_wire_items.push(item.clone());
                continue;
            }
            match staged_host.load_source(&item.id, &item.script, limits) {
                Ok(report) => {
                    statuses.push(LoadedMusicSourceStatus {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        sha256: actual_sha.clone(),
                        state: "loaded".into(),
                        init_ms: report.init_ms,
                        sources: report.sources.clone(),
                        update_alert: None,
                        error: String::new(),
                    });
                    loaded_items.push(ActiveMusicSource {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        version: item.version.clone(),
                        priority: item.priority,
                        sha256: actual_sha,
                        script: item.script.clone(),
                        capabilities: report.sources,
                    });
                    applied_wire_items.push(item.clone());
                }
                Err(err) => {
                    failed_count += 1;
                    statuses.push(LoadedMusicSourceStatus {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        sha256: item.sha256.clone(),
                        state: "failed".into(),
                        init_ms: 0,
                        sources: BTreeMap::new(),
                        update_alert: None,
                        error: err.to_string(),
                    });
                }
            }
        }

        // 全部失败时保留旧快照与旧宿主（Stage 4 M01/M3）。
        if loaded_items.is_empty() {
            let prev_hash = self.snapshot().bundle_hash.clone();
            return MusicSourceSyncResultPayload {
                operation_id: payload.operation_id.clone(),
                applied_bundle_hash: prev_hash,
                state: "failed".into(),
                detail: "all sources in bundle failed validation; kept previous snapshot".into(),
                loaded_sources: statuses,
                applied_at: now,
            };
        }

        loaded_items.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        let applied_hash = music_bundle_hash(&applied_wire_items);
        let next_gen = self.gen_counter.fetch_add(1, Ordering::SeqCst);
        *self.js_host.write().expect("registry js_host lock") = staged_host;
        *self.current.write().expect("registry lock") = Arc::new(RegistrySnapshot {
            generation: next_gen,
            bundle_hash: applied_hash.clone(),
            sources: loaded_items,
            proxy_url: payload.proxy_url.clone(),
            allowed_hosts: payload.allowed_hosts.clone(),
        });

        let state = if failed_count == 0 {
            "synced"
        } else {
            "partial"
        };
        MusicSourceSyncResultPayload {
            operation_id: payload.operation_id.clone(),
            applied_bundle_hash: applied_hash,
            state: state.into(),
            detail: format!(
                "loaded {}/{} sources",
                applied_wire_items.len(),
                payload.sources.len()
            ),
            loaded_sources: statuses,
            applied_at: now,
        }
    }
}
