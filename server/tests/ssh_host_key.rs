use futures_util::{SinkExt, StreamExt};
use gh_protocol::{new_token, Envelope, MessageType, SshConnectPayload};
use ghosthand_server::{config::ServerConfig, spawn_server};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn relay_requires_confirmation_of_the_current_observation() {
    let dir = tempfile::tempdir().unwrap();
    let srv = spawn_server(ServerConfig::for_test(dir.path().into()))
        .await
        .unwrap();
    let base = format!("http://{}/api", srv.local_addr);
    let http = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let login: Value = http
        .post(format!("{base}/login"))
        .json(&json!({"username":"admin","password":"test-admin-password-123"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let post = |path: &str| {
        http.post(format!("{base}/{path}"))
            .header("X-CSRF-Token", login["csrf_token"].as_str().unwrap())
    };
    let token = new_token();
    let host: Value = post("agent/pair")
        .json(&json!({
            "key":"test-fixed-node-key-0123456789", "machine_id":"ssh-relay-test-0001", "token":token,
            "name":"Relay", "platform":"linux", "arch":"amd64", "os_version":"Debian 12"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/api/agent/connect", srv.local_addr))
            .await
            .unwrap();
    let frame = |kind, payload: Value| {
        Message::Text(serde_json::to_string(&Envelope::new(kind, &payload).unwrap()).unwrap())
    };
    ws.send(frame(
        MessageType::Hello,
        json!({
            "device_id":host["device_id"], "token":token, "platform":"linux",
            "agent_ver":"2.0.0", "ssh_relay_v1":true, "file_operations":true, "last_ack":0, "fresh":true, "caps_hash":"test",
            "state":{"helper_state":"none","desktop_state":"headless"}
        }),
    ))
    .await
    .unwrap();
    let welcome: Envelope =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(welcome.msg_type, MessageType::Welcome);

    let target: Value = post("agents/ssh")
        .json(&json!({
            "name":"Test SSH", "host":"test.invalid", "port":22, "username":"test",
            "auth_kind":"password", "secret":"test-only", "host_agent_id":host["device_id"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let path = format!("devices/{}/ssh", target["device_id"].as_str().unwrap());
    let status = || async {
        http.get(format!("{base}/{path}"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let confirm = |body: &Value| post(&format!("{path}/confirm-host-key")).json(body);
    let fp = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    for (confirmed, failure) in [
        (false, Some(gh_protocol::E_SSH_KEX_UNSUPPORTED)),
        (false, None),
        (true, Some(gh_protocol::E_SSH_LOCAL_SETUP)),
        (true, None),
    ] {
        let result: Value = post(&format!("{path}/reconnect"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["phase"], "connecting");
        let req: SshConnectPayload = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let msg = ws.next().await.unwrap().unwrap();
                if !msg.is_text() {
                    continue;
                }
                let env: Envelope = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                if env.msg_type == MessageType::SshConnect {
                    env.validate().unwrap();
                    break env.parse_payload().unwrap();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(req.confirm_host_key, confirmed);
        assert_eq!(req.secret, if confirmed { "test-only" } else { "" });
        assert_eq!(req.host_key_fp, if confirmed { fp } else { "" });
        let phase = if failure.is_some() {
            "failed"
        } else if confirmed {
            "ready"
        } else {
            "awaiting_host_key"
        };
        ws.send(frame(MessageType::SshState, json!({
            "ssh_device_id":req.ssh_device_id, "generation":req.generation, "attempt_id":req.attempt_id,
            "phase":phase, "state":if phase == "ready" {"online"} else {"offline"},
            "error": failure.unwrap_or(""), "sftp_available": phase == "ready",
            "host_key_fp":if confirmed || failure.is_none() {fp} else {""}
        }))).await.unwrap();
        let current = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let current = status().await;
                if current["phase"] == phase {
                    break current;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(current["enabled"], phase == "ready");
        assert_eq!(current["keep_connected"], phase == "ready");
        if let Some(error) = failure {
            assert_eq!(current["last_error"], error);
            assert!(current["pending_host_key"].is_null());
            continue;
        }
        if confirmed {
            assert!(current["pending_host_key"].is_null());
            assert_eq!(current["host_key_fp"], fp);
            assert_eq!(current["sftp_available"], true);

            let files = post(&format!("devices/{}/files", req.ssh_device_id))
                .json(&json!({"op":"list","path":"/"}))
                .send();
            let relay = async {
                loop {
                    let msg = ws.next().await.unwrap().unwrap();
                    if !msg.is_text() {
                        continue;
                    }
                    let env: Envelope = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                    if env.msg_type != MessageType::FileRequest {
                        continue;
                    }
                    env.validate().unwrap();
                    let call: gh_files::Call = env.parse_payload().unwrap();
                    assert_eq!(call.generation, req.generation);
                    assert_eq!(call.target, req.ssh_device_id);
                    assert_eq!(call.request.path, "/");
                    ws.send(frame(
                        MessageType::FileResult,
                        json!({
                            "call_id":call.id, "target_device_id":call.target,
                            "generation":call.generation, "task_id":"", "data":{"entries":[]}
                        }),
                    ))
                    .await
                    .unwrap();
                    break;
                }
            };
            let (response, ()) =
                tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(files, relay) })
                    .await
                    .unwrap();
            assert_eq!(
                response
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap(),
                json!({"entries":[]})
            );

            ws.send(frame(MessageType::SshState, json!({
                "ssh_device_id":req.ssh_device_id, "generation":req.generation, "attempt_id":req.attempt_id,
                "phase":"failed", "state":"offline", "error":gh_protocol::E_SSH_DISCONNECTED,
                "host_key_fp":fp
            }))).await.unwrap();
            let retry: SshConnectPayload = tokio::time::timeout(Duration::from_secs(6), async {
                loop {
                    let msg = ws.next().await.unwrap().unwrap();
                    if !msg.is_text() {
                        continue;
                    }
                    let env: Envelope = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                    if env.msg_type == MessageType::SshConnect {
                        break env.parse_payload().unwrap();
                    }
                }
            })
            .await
            .unwrap();
            assert!(retry.generation > req.generation);
            assert_ne!(retry.attempt_id, req.attempt_id);
            assert_eq!(retry.host_key_fp, fp);
            assert_eq!(retry.ssh_device_id, req.ssh_device_id);
            assert_eq!(status().await["retry_count"], 1);
            post(&format!("{path}/disconnect"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            ws.send(frame(MessageType::SshState, json!({
                "ssh_device_id":retry.ssh_device_id, "generation":retry.generation,
                "attempt_id":retry.attempt_id, "phase":"ready", "state":"online", "host_key_fp":fp
            }))).await.unwrap();
            // The following ping is processed after the late receipt on this socket.
            ws.send(frame(MessageType::Ping, json!({}))).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(msg) = ws.next().await {
                    let msg = msg.unwrap();
                    if !msg.is_text() {
                        continue;
                    }
                    let env: Envelope = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                    if env.msg_type == MessageType::Pong {
                        return;
                    }
                }
                panic!("relay closed before pong");
            })
            .await
            .unwrap();
            let stopped = status().await;
            assert_eq!(stopped["enabled"], false);
            assert_eq!(stopped["keep_connected"], false);
            assert_eq!(stopped["retry_at"], 0);
            break;
        }
        assert_eq!(current["host_key_fp"], "");
        let pending = &current["pending_host_key"];
        assert_eq!(
            pending,
            &json!({"generation":req.generation, "host_key_fp":fp})
        );
        for invalid in [
            json!({"generation":req.generation + 1, "host_key_fp":fp}),
            json!({"generation":req.generation, "host_key_fp":"wrong"}),
        ] {
            assert_eq!(confirm(&invalid).send().await.unwrap().status(), 400);
        }
        assert_eq!(confirm(pending).send().await.unwrap().status(), 204);
        assert_eq!(confirm(pending).send().await.unwrap().status(), 400);
        assert_eq!(status().await["enabled"], false);
    }
    ws.close(None).await.unwrap();
    srv.stop().await;
}
