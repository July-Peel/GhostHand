#![cfg(windows)]

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use gh_protocol::{
    new_id, DeviceState, Envelope, MessageType, OperationOutcome, Platform, Release,
};
use ghosthand_launcher::events::ServiceEvent;
use ghosthand_launcher::service::{read_versions, LauncherLayout};
use ghosthand_launcher::supervisor::{run_supervisor, SupervisorConfig};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

async fn receive(ws: &mut WebSocket, kind: MessageType) -> Envelope {
    while let Some(Ok(Message::Text(raw))) = ws.recv().await {
        let frame: Envelope = serde_json::from_str(&raw).unwrap();
        if frame.msg_type == kind {
            return frame;
        }
    }
    panic!("Core disconnected before {kind:?}");
}

async fn welcome(ws: &mut WebSocket, generation: u64, update_id: &str) {
    receive(ws, MessageType::Hello).await;
    let frame = Envelope::new(
        MessageType::Welcome,
        &json!({
            "conn_gen": generation, "heartbeat_sec": 60, "server_time": gh_protocol::now_unix_ms(),
            "last_ack": 0, "need_caps": false, "core_update_id": update_id
        }),
    )
    .unwrap();
    ws.send(Message::Text(serde_json::to_string(&frame).unwrap()))
        .await
        .unwrap();
}

// Keep the real supervisor's stdin pipe open throughout the handoff. Closing it
// after the staged receipt would mask a deadlock between Core and Launcher.
#[tokio::test]
async fn staged_core_restarts_and_confirms_without_stopping_the_launcher() {
    let temp = tempfile::tempdir().unwrap();
    let layout = LauncherLayout {
        root: temp.path().to_owned(),
        bootstrap: temp.path().to_owned(),
    };
    let exe = env!("CARGO_BIN_EXE_ghosthand-core");
    std::fs::copy(exe, layout.core_binary_path("base")).unwrap();
    let bytes = axum::body::Bytes::from(std::fs::read(exe).unwrap());
    let key = SigningKey::from_bytes(&rand::random());
    let mut release = Release {
        id: new_id(),
        version: env!("CARGO_PKG_VERSION").into(),
        platform: Platform::Windows,
        arch: ghosthand_core::identity::current_goarch().into(),
        component: gh_protocol::CORE_UPDATE_COMPONENT.into(),
        size: bytes.len() as i64,
        sha256: gh_protocol::sha256_hex(&bytes),
        signature: String::new(),
    };
    release.signature = URL_SAFE_NO_PAD.encode(key.sign(&release.signed_bytes()).to_bytes());
    let pair = json!({
        "device_id": new_id(), "update_key": URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes())
    });
    let (connected, mut sessions) = mpsc::channel(2);
    let app = Router::new()
        .route("/api/agent/pair", post(move || async move { Json(pair) }))
        .route(
            &format!("/api/agent/core-updates/{}", release.id),
            get(move || async move { bytes }),
        )
        .route(
            gh_protocol::AGENT_SOCKET_PATH,
            get(move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |ws| async move {
                    let _ = connected.send(ws).await;
                })
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let controller = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let cfg = SupervisorConfig {
        layout: layout.clone(),
        core_args: vec![
            "--server".into(),
            server,
            "--key".into(),
            "test".into(),
            "--audio-dir".into(),
            temp.path().join("audio").to_string_lossy().into_owned(),
        ],
    };
    let (events, event_rx) = mpsc::channel(1);
    let (stop, stop_rx) = watch::channel(false);
    let supervisor = tokio::spawn(run_supervisor(cfg, event_rx, stop_rx));
    let id = new_id();
    let result = timeout(Duration::from_secs(120), async {
        let mut old = sessions.recv().await.unwrap();
        welcome(&mut old, 1, "").await;
        // Verify the pipe reader is active and forwarding events before the update.
        events.send(ServiceEvent::power_change(4)).await.unwrap();
        let state: DeviceState = receive(&mut old, MessageType::StateUpdate)
            .await
            .parse_payload()
            .unwrap();
        assert_eq!(state.desktop_state, "screen_off");

        let mut update = Envelope::new(
            MessageType::AgentUpdate,
            &json!({"id": id, "release": release}),
        )
        .unwrap();
        update.seq = 1;
        old.send(Message::Text(serde_json::to_string(&update).unwrap()))
            .await
            .unwrap();
        let staged: OperationOutcome = receive(&mut old, MessageType::AgentUpdateResult)
            .await
            .parse_payload()
            .unwrap();
        assert_eq!(staged.id, id);
        assert!(
            staged.success && staged.detail.starts_with("stage=staged:"),
            "{staged:?}"
        );

        let mut new = sessions.recv().await.unwrap();
        welcome(&mut new, 2, &id).await;
        let confirmed: OperationOutcome = receive(&mut new, MessageType::AgentUpdateResult)
            .await
            .parse_payload()
            .unwrap();
        assert_eq!(confirmed.id, id);
        assert!(
            confirmed.success && confirmed.detail.starts_with("stage=confirmed:"),
            "{confirmed:?}"
        );
        new
    })
    .await;
    let _ = stop.send(true);
    timeout(Duration::from_secs(10), supervisor)
        .await
        .unwrap()
        .unwrap();
    controller.abort();
    let state = read_versions(&layout).unwrap();
    assert!(result.is_ok(), "timed out during upgrade: {state:?}");
    assert_eq!(state.active, release.id);
    assert!(state.trial.is_none());
}
