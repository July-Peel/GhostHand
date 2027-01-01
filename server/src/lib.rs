//! GhostHand 2.0 Rust controller server library.
//!
//! Exposes `build_server_app` so both `main.rs` and integration tests share the exact same
//! bootstrap, dual-database migration, WSS hub, and Axum router.

pub mod agents;
pub mod auth;
pub mod brain;
pub mod config;
pub mod db;
pub mod fleet;
pub mod http;
pub mod integrations;
pub mod music;
pub mod probe;
pub mod shutdown;
pub mod themes;
pub mod workbench;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;

use crate::agents::{run_startup_recovery, AgentHub};
use crate::auth::{AgentKeys, AuthService, SettingsCipher};
use crate::config::ServerConfig;
use crate::db::DbStores;
use crate::http::{build_router, AppState, CoreEventBus};
use crate::music::MusicRequestService;
use crate::probe::{
    process_purge_queue, run_retention_sweep, HostStateCache, ProbeLiveHub, ProbeRuntimeRegistry,
    TcpWindowCache,
};
use crate::shutdown::ShutdownController;
use crate::themes::ThemeManager;

pub struct RunningServer {
    pub local_addr: SocketAddr,
    pub state: AppState,
    pub shutdown: ShutdownController,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub async fn stop(self) {
        self.shutdown.trigger();
        let _ = self.handle.await;
    }
}

/// Initialize stores, keys, auth, runtime registries, and return `(AppState, axum::Router)`.
pub async fn init_app(mut config: ServerConfig) -> Result<(AppState, axum::Router), String> {
    if config.read_only_verify {
        return Err("只读核验请使用 verify-db，禁止启动可写服务。".into());
    }
    if config.secure_origin && config.trusted_proxies.is_empty() {
        tracing::warn!("Web and MCP access require GH_TRUSTED_PROXIES when GH_PUBLIC_URL uses HTTPS");
    }
    crate::auth::keys::preflight_keys(&config.data_dir, config.node_key_env.as_deref())
        .map_err(|e| format!("validate data directory keys: {e}"))?;
    let stores = DbStores::open(&config.data_dir).map_err(|e| format!("open db: {e}"))?;
    let cipher = SettingsCipher::load_or_create(&stores.main, &config.data_dir)
        .await
        .map_err(|e| format!("load settings.key: {e}"))?;
    let agent_keys = Arc::new(
        AgentKeys::load_or_create(&config.data_dir, config.node_key_env.clone())
            .map_err(|e| format!("load agent keys: {e}"))?,
    );

    let auth = Arc::new(
        AuthService::new(stores.main.clone(), config.password_blocklist.as_deref())
            .map_err(|e| format!("password blocklist: {e}"))?,
    );
    auth.bootstrap(&std::mem::take(&mut config.admin_password))
        .await
        .map_err(|e| format!("bootstrap admin: {e}"))?;
    run_startup_recovery(&stores.main)
        .await
        .map_err(|e| format!("startup recovery: {e}"))?;
    if config.demo_devices {
        crate::workbench::demo::seed_demo_devices(&stores.main)
            .await
            .map_err(|e| format!("seed demo devices: {e}"))?;
    }

    let events = CoreEventBus::new();
    let probe_runtime = Arc::new(ProbeRuntimeRegistry::new());
    let probe_windows = Arc::new(TcpWindowCache::new());
    let probe_host_cache = Arc::new(HostStateCache::new());
    let probe_live = ProbeLiveHub::new();

    if let Err(err) = crate::probe::purge_retired_targets(&stores, &probe_windows).await {
        tracing::warn!(error = %err, "startup retired target purge failed");
    }
    if let Some(metrics) = &stores.metrics {
        let _ = probe_windows.hydrate_from_metrics(metrics).await;
    }

    let music_requests = Arc::new(MusicRequestService::new(
        stores.main.clone(),
        events.clone(),
    ));
    let themes = ThemeManager::load_or_init(
        &stores.main,
        config.themes_dir.clone(),
        config.force_default_theme,
    )
    .await
    .map_err(|e| format!("init theme manager: {e}"))?;
    let hub = AgentHub::new(
        stores.clone(),
        agent_keys.clone(),
        events.clone(),
        Arc::clone(&probe_runtime),
        Arc::clone(&probe_windows),
        Arc::clone(&probe_host_cache),
        probe_live.clone(),
        Arc::clone(&music_requests),
        config.behind_cloudflare,
    );

    let state = AppState {
        mcp_streams: Default::default(),
        session_locks: Default::default(),
        pair_limiter: Arc::new(crate::agents::PairRateLimiter::new()),
        rdp_ops: Arc::new(crate::agents::RdpOperationManager::new()),
        ssh_sessions: Arc::clone(&hub.ssh_sessions),
        config: Arc::new(config),
        stores,
        auth,
        cipher,
        agent_keys,
        events,
        hub,
        probe_runtime,
        probe_windows,
        probe_host_cache,
        probe_live,
        music_requests,
        themes,
    };

    let router = build_router(state.clone());
    Ok((state, router))
}

/// Bind TCP listener, spawn background maintenance (purge queue + retention rollup), and serve HTTP/WSS.
pub async fn spawn_server(config: ServerConfig) -> Result<RunningServer, String> {
    let listen = config.listen_addr.clone();
    let (state, router) = init_app(config).await?;
    let listener = TcpListener::bind(&listen)
        .await
        .map_err(|e| format!("bind {listen}: {e}"))?;
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
    let shutdown = ShutdownController::new();

    let relay_state = state.clone();
    let relay_shutdown = shutdown.clone();
    let relay_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = relay_shutdown.wait() => break,
                _ = tick.tick() => {
                    if let Err(err) = crate::fleet::ssh_recovery::maintain(&relay_state).await {
                        tracing::warn!(error = %err, "SSH recovery pass failed");
                    }
                }
            }
        }
    });

    // Background maintenance loop: cross-DB purge queue + hourly rollup + retention pruning.
    let maint_state = state.clone();
    let maint_shutdown = shutdown.clone();
    let maint_task = tokio::spawn(async move {
        let mut refresh = tokio::time::interval(Duration::from_secs(15));
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = maint_shutdown.wait() => break,
                _ = refresh.tick() => {
                    crate::workbench::tasks::maintain_tasks(&maint_state).await;
                    maint_state.probe_live.refresh_windows(&maint_state).await;
                },
                _ = tick.tick() => {
                    if let Err(err) = maint_state.auth.expire_sessions().await {
                        tracing::warn!(error = %err, "session cleanup failed");
                    }
                    if let Err(err) = maint_state.music_requests.maintain().await {
                        tracing::warn!(error = %err, "music request maintenance failed");
                    }
                    let _ = process_purge_queue(
                        &maint_state.stores,
                        &maint_state.probe_runtime,
                        &maint_state.probe_windows,
                        &maint_state.probe_host_cache,
                        &maint_state.probe_live,
                    ).await;
                    if let Some(metrics) = &maint_state.stores.metrics {
                        if let Err(err) = run_retention_sweep(metrics).await {
                            tracing::warn!(error = %err, "metrics retention failed");
                        } else if let Err(err) = crate::probe::purge_retired_targets(
                            &maint_state.stores,
                            &maint_state.probe_windows,
                        )
                        .await
                        {
                            tracing::warn!(error = %err, "retired target cleanup failed");
                        }
                    }
                }
            }
        }
    });

    let demo_task = if state.config.demo_devices {
        Some(crate::workbench::demo::spawn_demo_runner(
            state.clone(),
            shutdown.clone(),
        ))
    } else {
        None
    };

    let cleanup_state = state.clone();
    let cleanup_shutdown = shutdown.clone();
    let cleanup = tokio::spawn(async move {
        let mut last_backup_day = None;
        let mut metrics_backup_day = None;
        let mut last_prune_day = None;
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cleanup_shutdown.wait() => break,
                _ = tick.tick() => {
                    let day = time::OffsetDateTime::now_utc().date();
                    if last_backup_day != Some(day) {
                        match crate::db::daily_backup(
                            &cleanup_state.stores.main,
                            &cleanup_state.config.data_dir,
                            day,
                        )
                        .await
                        {
                            Err(e) => tracing::warn!(error = %e, "daily backup failed"),
                            Ok(()) => last_backup_day = Some(day),
                        }
                    }
                    if metrics_backup_day != Some(day) {
                        if let Some(metrics) = cleanup_state.stores.metrics.as_ref() {
                            match crate::db::daily_metrics_backup(metrics, &cleanup_state.config.data_dir, day).await {
                                Ok(()) => metrics_backup_day = Some(day),
                                Err(e) => tracing::warn!(error = %e, "metrics backup failed"),
                            }
                        }
                    }
                    if last_prune_day != Some(day) {
                        match crate::workbench::attachments::prune(&cleanup_state).await {
                            Err(e) => tracing::warn!(error = %e, "chat retention failed"),
                            Ok(()) => last_prune_day = Some(day),
                        }
                    }
                    if let Err(e) = crate::workbench::attachments::retry_deletes(&cleanup_state).await {
                        tracing::warn!(error = %e, "attachment cleanup failed");
                    }
                }
            }
        }
    });

    let srv_shutdown = shutdown.clone();
    let shutdown_ssh = Arc::clone(&state.ssh_sessions);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move { srv_shutdown.wait().await })
        .await;
        relay_task.abort();
        let _ = relay_task.await;
        shutdown_ssh.clear_all();
        let _ = tokio::time::timeout(Duration::from_secs(5), cleanup).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), maint_task).await;
        if let Some(demo) = demo_task {
            let _ = tokio::time::timeout(Duration::from_secs(5), demo).await;
        }
    });

    Ok(RunningServer {
        local_addr,
        state,
        shutdown,
        handle,
    })
}
