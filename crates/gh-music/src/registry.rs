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
    pub verified_platforms: Vec<String>,
    pub failed_platforms: Vec<String>,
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
        self.apply_with_commit(payload, limits, reports, || Ok(()))
    }

    /// The controller identifies the full bundle, including sources that failed to
    /// initialize. Persist that exact bundle before publishing either a partial
    /// registry or an explicit clear, so a failed write leaves the old one usable.
    pub fn apply_with_commit(
        &self,
        payload: &MusicSourceSyncPayload,
        limits: &JsExecutionLimits,
        reports: Option<&[LoadedMusicSourceStatus]>,
        commit: impl FnOnce() -> std::io::Result<()>,
    ) -> MusicSourceSyncResultPayload {
        let now = now_unix_ms();
        let failure = |detail: &str| MusicSourceSyncResultPayload {
            operation_id: payload.operation_id.clone(),
            applied_bundle_hash: self.snapshot().bundle_hash.clone(),
            state: "failed".into(),
            detail: detail.into(),
            loaded_sources: Vec::new(),
            applied_at: 0,
        };
        let mut ids = std::collections::HashSet::new();
        if payload.sources.len() > MAX_MUSIC_SOURCES
            || music_bundle_hash(&payload.sources) != payload.bundle_hash
            || payload.sources.iter().any(|item| {
                item.id.is_empty()
                    || item.id.len() > 128
                    || !ids.insert(item.id.as_str())
                    || item.script.trim().is_empty()
                    || item.script.len() > MAX_MUSIC_SCRIPT
                    || sha256_hex(item.script.as_bytes()) != item.sha256
            })
        {
            return failure("音源包数量、标识、脚本或摘要无效，已保留原音源。");
        }
        if let Some(reports) = reports {
            if reports.len() != payload.sources.len()
                || payload.sources.iter().any(|src| {
                    !reports.iter().any(|r| {
                        r.id == src.id
                            && r.sha256 == src.sha256
                            && matches!(r.state.as_str(), "loaded" | "failed" | "deprecated")
                            && (r.state != "loaded" || !r.sources.is_empty())
                            && r.sources.len() <= 32
                            && r.sources.iter().all(|(p, c)| {
                                !p.is_empty()
                                    && p.len() <= 40
                                    && !c.actions.is_empty()
                                    && c.actions.len() <= 16
                                    && c.qualitys.len() <= 20
                                    && c.actions.iter().all(|a| {
                                        matches!(
                                            a.as_str(),
                                            "musicUrl" | "lyric" | "musicSearch" | "pic"
                                        )
                                    })
                                    && c.qualitys
                                        .iter()
                                        .all(|q| crate::QualityTier::from_wire(q).is_some())
                            })
                    })
                })
            {
                return failure("音源加载回执与推送清单不一致。");
            }
        }

        // 在独立的新 SandboxJsHost 实例中装载，失败时不污染正在运行的旧代次（M3 修复）。
        let staged_host = Arc::new(SandboxJsHost::new());
        let mut loaded_items: Vec<ActiveMusicSource> = Vec::new();
        let mut statuses: Vec<LoadedMusicSourceStatus> = Vec::new();
        let mut failed_count = 0usize;

        for item in &payload.sources {
            let actual_sha = item.sha256.clone();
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
                    verified_platforms: item.verified_platforms.clone(),
                    failed_platforms: item.failed_platforms.clone(),
                    capabilities: report.sources.clone(),
                });
                continue;
            }
            match staged_host.load_source(&item.id, &item.script, limits) {
                Ok(report) if report.sources.is_empty() || !report.has_handler => {
                    failed_count += 1;
                    let deprecated = report.sources.is_empty() && report.update_alert.is_some();
                    statuses.push(LoadedMusicSourceStatus {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        sha256: actual_sha,
                        init_ms: report.init_ms,
                        sources: report.sources,
                        update_alert: report.update_alert,
                        state: if deprecated { "deprecated" } else { "failed" }.into(),
                        error: if deprecated {
                            "音源要求更新"
                        } else {
                            "音源未注册请求处理器"
                        }
                        .into(),
                    });
                }
                Ok(report) => {
                    statuses.push(LoadedMusicSourceStatus {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        sha256: actual_sha.clone(),
                        state: "loaded".into(),
                        init_ms: report.init_ms,
                        sources: report.sources.clone(),
                        update_alert: report.update_alert,
                        error: String::new(),
                    });
                    loaded_items.push(ActiveMusicSource {
                        id: item.id.clone(),
                        name: item.name.clone(),
                        version: item.version.clone(),
                        priority: item.priority,
                        sha256: actual_sha,
                        script: item.script.clone(),
                        verified_platforms: item.verified_platforms.clone(),
                        failed_platforms: item.failed_platforms.clone(),
                        capabilities: report.sources,
                    });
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
        if loaded_items.is_empty() && !payload.sources.is_empty() {
            let mut failed = failure("没有音源完成初始化，已保留原音源。");
            for status in statuses.iter().take(4) {
                let reason = status
                    .update_alert
                    .as_ref()
                    .map(|alert| alert.log.as_str())
                    .unwrap_or(&status.error);
                failed.detail.push_str(&format!(
                    "\n{}：{}",
                    status.name.chars().take(64).collect::<String>(),
                    reason.chars().take(160).collect::<String>()
                ));
            }
            return failed;
        }
        loaded_items.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        let loaded_count = loaded_items.len();
        let applied_hash = payload.bundle_hash.clone();
        let mut host = self.js_host.write().expect("registry js_host lock");
        let mut current = self.current.write().expect("registry lock");
        if let Err(err) = commit() {
            return MusicSourceSyncResultPayload {
                operation_id: payload.operation_id.clone(),
                applied_bundle_hash: current.bundle_hash.clone(),
                state: "failed".into(),
                detail: format!("音源保存失败，已保留原音源。({})", err.kind()),
                loaded_sources: Vec::new(),
                applied_at: 0,
            };
        }
        let next_gen = self.gen_counter.fetch_add(1, Ordering::SeqCst);
        *host = staged_host;
        *current = Arc::new(RegistrySnapshot {
            generation: next_gen,
            bundle_hash: applied_hash.clone(),
            sources: loaded_items,
            proxy_url: payload.proxy_url.clone(),
            allowed_hosts: Vec::new(),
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
            detail: format!("loaded {}/{} sources", loaded_count, payload.sources.len()),
            loaded_sources: statuses,
            applied_at: now,
        }
    }
}
