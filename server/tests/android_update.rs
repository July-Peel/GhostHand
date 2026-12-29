//! Exercise the real update endpoints and re-enrollment with a simulated Android peer.
//! Set GH_ANDROID_RELEASE_DIR to a built release directory to test the shipping files.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    new_token, sha256_hex, Envelope, MessageType, Operation, OperationOutcome, WelcomePayload,
};
use ghosthand_server::{config::ServerConfig, spawn_server};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next(ws: &mut Socket, kind: MessageType) -> Envelope {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let frame = ws.next().await.unwrap().unwrap();
            let env: Envelope = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if env.msg_type == kind {
                return env;
            }
        }
    })
    .await
    .unwrap()
}

async fn connect(
    client: &reqwest::Client,
    base: &str,
    sha: &str,
) -> (Socket, String, String, WelcomePayload, VerifyingKey) {
    let token = new_token();
    let pair: Value = client
        .post(format!("{base}/api/agent/pair"))
        .json(&json!({
            "key":"test-fixed-node-key-0123456789","machine_id":"android-update-test","token":token,
            "name":"Android","platform":"android","arch":"arm64","os_version":"Android 14"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = pair["device_id"].as_str().unwrap().to_string();
    let url = format!("{}/api/agent/connect", base.replacen("http", "ws", 1));
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let hello = Envelope::new(
        MessageType::Hello,
        &json!({
            "device_id":id,"token":token,"agent_ver":"2.0.6","core_sha256":sha,"platform":"android",
            "last_ack":0,"fresh":true,"caps_hash":gh_protocol::ANDROID_UPDATE_CAPS_HASH,
            "task_inventory":true,"state":{"helper_state":"ready","desktop_state":"screen_off"}
        }),
    )
    .unwrap();
    ws.send(Message::Text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    let welcome: WelcomePayload = next(&mut ws, MessageType::Welcome)
        .await
        .parse_payload()
        .unwrap();
    let update_key = URL_SAFE_NO_PAD
        .decode(pair["update_key"].as_str().unwrap())
        .unwrap();
    let key = VerifyingKey::from_bytes(&update_key.try_into().unwrap()).unwrap();
    (ws, id, token, welcome, key)
}

async fn receipt(ws: &mut Socket, id: String, success: bool, detail: &str, seq: u64, ack: u64) {
    let mut env = Envelope::new(
        MessageType::AgentUpdateResult,
        &OperationOutcome {
            id,
            success,
            detail: detail.into(),
        },
    )
    .unwrap();
    env.seq = seq;
    env.ack = ack;
    ws.send(Message::Text(serde_json::to_string(&env).unwrap()))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires GH_ANDROID_RELEASE_DIR with a signed APK and ARM64 Core"]
async fn android_signed_updates_and_trial_reconnect() {
    let files = std::path::PathBuf::from(std::env::var_os("GH_ANDROID_RELEASE_DIR").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let srv = spawn_server(ServerConfig::for_test(tmp.path().to_owned()))
        .await
        .unwrap();
    let base = format!("http://{}", srv.local_addr);
    let client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let login: Value = client
        .post(format!("{base}/api/login"))
        .json(&json!({"password": "Test-admin-password-123!"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = login["csrf_token"].as_str().unwrap();
    let old = "0".repeat(64);
    let (mut ws, device, token, _, key) = connect(&client, &base, &old).await;
    let endpoint = format!("{base}/api/devices/{device}");
    let wait_for = |id: String, state: &'static str| {
        let client = client.clone();
        let url = format!("{endpoint}/connection");
        async move {
            for _ in 0..60 {
                let body: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
                let op = &body["operations"][0];
                if op["id"] == id && op["state"] == state {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("missing {state} receipt for {id}");
        }
    };
    for (name, kind, msg, component) in [
        (
            "GhostHand.apk",
            "android.apk_update",
            MessageType::AndroidApkUpdate,
            gh_protocol::ANDROID_APK_UPDATE_COMPONENT,
        ),
        (
            "ghosthand-core",
            "agent.update",
            MessageType::AgentUpdate,
            gh_protocol::CORE_UPDATE_COMPONENT,
        ),
    ] {
        let data = std::fs::read(files.join(name)).unwrap();
        let sha = sha256_hex(&data);
        client
            .post(format!("{base}/api/pairing/android/files/{name}"))
            .header("X-CSRF-Token", csrf)
            .body(data)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        client
            .post(format!("{endpoint}/operations"))
            .header("X-CSRF-Token", csrf)
            .json(&json!({"kind":kind}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let env = next(&mut ws, msg).await;
        let op: Operation = env.parse_payload().unwrap();
        let rel = op.release.unwrap();
        assert_eq!(rel.component, component);
        assert_eq!(rel.sha256, sha);
        let signature =
            Signature::from_slice(&URL_SAFE_NO_PAD.decode(&rel.signature).unwrap()).unwrap();
        key.verify_strict(&rel.signed_bytes(), &signature).unwrap();
        let data = client
            .get(format!("{base}/api/agent/core-updates/{}", rel.id))
            .header("X-GhostHand-Device", &device)
            .header("X-GhostHand-Token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(sha256_hex(&data), sha);
        if kind == "android.apk_update" {
            receipt(
                &mut ws,
                op.id.clone(),
                true,
                "stage=confirmed: APK",
                1,
                env.seq,
            )
            .await;
            wait_for(op.id, "succeeded").await;
            continue;
        }
        // Lose the staging receipt. Only the matching new process gets the ID.
        drop(ws);
        let (mut new_ws, id, _, welcome, _) = connect(&client, &base, &sha).await;
        assert_eq!(device, id);
        assert_eq!(welcome.core_update_id, op.id);
        receipt(
            &mut new_ws,
            op.id.clone(),
            true,
            "stage=confirmed: Core",
            1,
            0,
        )
        .await;
        wait_for(op.id, "succeeded").await;
        client
            .post(format!("{endpoint}/operations"))
            .header("X-CSRF-Token", csrf)
            .json(&json!({"kind":kind}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let env = next(&mut new_ws, MessageType::AgentUpdate).await;
        let retry: Operation = env.parse_payload().unwrap();
        receipt(
            &mut new_ws,
            retry.id.clone(),
            true,
            "stage=staged: trial",
            2,
            env.seq,
        )
        .await;
        drop(new_ws);
        let (mut fallback, _, _, welcome, _) = connect(&client, &base, &old).await;
        assert!(welcome.core_update_id.is_empty());
        wait_for(retry.id.clone(), "unknown").await;
        receipt(
            &mut fallback,
            retry.id.clone(),
            false,
            "stage=rolled_back: timeout",
            1,
            0,
        )
        .await;
        wait_for(retry.id, "failed").await;
        break;
    }
    srv.stop().await;
}
