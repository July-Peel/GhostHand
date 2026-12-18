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
pub async fn init_app(config: ServerConfig) -> Result<(AppState, axum::Router), String> {
    let stores = DbStores::open(&config.data_dir).map_err(|e| format!("open db: {e}"))?;
    let cipher = SettingsCipher::load_or_create(&stores.main, &config.data_dir)
        .await
        .map_err(|e| format!("load settings.key: {e}"))?;
    let agent_keys = Arc::new(
        AgentKeys::load_or_create(&config.data_dir, config.node_key_env.clone())
            .map_err(|e| format!("load agent keys: {e}"))?,
    );

    let auth = Arc::new(AuthService::new(stores.main.clone()));
    if !config.read_only_verify {
        if let Some(generated) = auth
            .bootstrap(
                &config.admin_user,
                &config.admin_password,
                !config.secure_origin,
            )
            .await
            .map_err(|e| format!("bootstrap admin: {e}"))?
        {
            tracing::info!(
                username = %config.admin_user,
                password = %generated,
                "generated local administrator credentials"
            );
        }
        run_startup_recovery(&stores.main)
            .await
            .map_err(|e| format!("startup recovery: {e}"))?;
    }

    let events = CoreEventBus::new();
    let probe_runtime = Arc::new(ProbeRuntimeRegistry::new());
    let probe_windows = Arc::new(TcpWindowCache::new());
    let probe_host_cache = Arc::new(HostStateCache::new());
    let probe_live = ProbeLiveHub::new();

    if let Some(metrics) = &stores.metrics {
        let _ = probe_windows.hydrate_from_metrics(metrics).await;
    }

    let music_requests = Arc::new(MusicRequestService::new(stores.main.clone(), events.clone()));
    let hub = AgentHub::new(
        stores.clone(),
        events.clone(),
        Arc::clone(&probe_runtime),
        Arc::clone(&probe_windows),
        Arc::clone(&probe_host_cache),
        probe_live.clone(),
        Arc::clone(&music_requests),
    );

    let state = AppState {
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

    // Background maintenance loop: cross-DB purge queue + hourly rollup + retention pruning.
    let maint_state = state.clone();
    let maint_shutdown = shutdown.clone();
    let maint_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = maint_shutdown.wait() => break,
                _ = tick.tick() => {
                    let _ = process_purge_queue(
                        &maint_state.stores,
                        &maint_state.probe_runtime,
                        &maint_state.probe_windows,
                        &maint_state.probe_host_cache,
                        &maint_state.probe_live,
                    ).await;
                    if let Some(metrics) = &maint_state.stores.metrics {
                        let _ = run_retention_sweep(metrics).await;
                    }
                }
            }
        }
    });

    let srv_shutdown = shutdown.clone();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { srv_shutdown.wait().await })
            .await;
        maint_task.abort();
    });

    Ok(RunningServer {
        local_addr,
        state,
        shutdown,
        handle,
    })
}
