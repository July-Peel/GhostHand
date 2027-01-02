//! Stage 3 End-to-End Integration Tests:
//! 1. Fresh and legacy migration to the current schema (35 main tables, 4 metrics tables, idempotent restart).
//! 2. Simulated Agent pairing + WSS `hello` (`tcping_v1`) + Web target CRUD + `probe.configure` push
//!    + `probe.applied` + Stage 1 fixed-case `probe.tcp_result` ingestion + duplicate frame dedup
//!    + full server restart + re-auth + history query assertions.
//! 3. SSH device strict rejection across config, target CRUD, and history endpoints.
//! 4. Music request idempotency (202 on create, 409 on mismatched hash) and cross-DB purge on delete.

use futures_util::{SinkExt, StreamExt};
use ghosthand_server::config::ServerConfig;
use ghosthand_server::db::{
    inspect_health, verify_readonly_data_dir, LEGACY_MAIN_MIGRATIONS, LEGACY_V15_TABLES,
    MAIN_TARGET_VERSION, MAIN_V16_MIGRATION, MAIN_V16_NEW_TABLES, MAIN_V18_NEW_TABLES,
    METRICS_V1_TABLES, METRICS_V2_NEW_TABLES,
};
use ghosthand_server::spawn_server;
use gh_protocol::{
    new_token, sha256_hex, DeviceState, Envelope, HelloPayload, MessageType, Operation,
    OperationOutcome, Platform, ProbeActualFamily, ProbeAppliedPayload, ProbeConfigurePayload,
    ProbeTargetApplied, ProbeTcpResultPayload, TaskAssignment, TaskResultPayload, TaskState,
    TcpOutcome, WelcomePayload, CORE_UPDATE_COMPONENT,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[tokio::test]
async fn legacy_v15_upgrades_cleanly_to_v16_preserving_data_and_restarts_idempotently() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("ghosthand.db");

    // Seed a genuine legacy Go v15 database (30 tables) with a pre-existing user & device.
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let _: String = conn.query_row("PRAGMA journal_mode=WAL;", [], |r| r.get(0)).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let tx = conn.transaction().unwrap();
        for (_name, ver, sql) in LEGACY_MAIN_MIGRATIONS {
            tx.execute_batch(sql).unwrap();
            if *ver > 1 {
                tx.execute_batch(&format!("PRAGMA user_version={ver};")).unwrap();
            }
        }
        tx.execute(
            "INSERT INTO devices(id, name, platform, arch, os_version, group_name, conn_state, helper_state, desktop_state, last_seen_at, is_demo)
             VALUES ('dev_legacy_1', '旧设备', 'linux', 'amd64', 'Debian 12', '测试', 'offline', 'none', 'headless', 1800000000000, 0)",
            [],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    // Boot Rust server 2.0 on the v15 directory -> migrates v15 -> v16 & creates metrics.db v1.
    let srv = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("start server on v15 db");
    let health = inspect_health(&srv.state.stores).await.unwrap();
    assert_eq!(health.main_user_version, MAIN_TARGET_VERSION);
    assert!(health.main_integrity_ok);
    assert_eq!(health.main_fk_violations, 0);
    assert!(health.metrics_ready);
    assert_eq!(
        health.main_table_counts.len(),
        LEGACY_V15_TABLES.len() + MAIN_V16_NEW_TABLES.len() + MAIN_V18_NEW_TABLES.len()
    );
    assert!(health.main_table_counts["devices"] >= 1);
    srv.stop().await;

    // Second startup on already-v16 DB must succeed idempotently.
    let srv2 = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("restart server on v16 db");
    let metrics = srv2.state.stores.metrics_store().unwrap();
    let metric_table_count: usize = metrics
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            )?;
            stmt.query_row([], |r| r.get::<_, i64>(0)).map(|n| n as usize)
        })
        .await
        .unwrap();
    assert_eq!(
        metric_table_count,
        METRICS_V1_TABLES.len() + METRICS_V2_NEW_TABLES.len()
    );
    srv2.stop().await;

    // 只读体检命令必须在不创建或写入任何文件的前提下通过（D2 回归）。
    let ro = verify_readonly_data_dir(dir.path()).expect("readonly verify-db");
    assert_eq!(ro.main_user_version, MAIN_TARGET_VERSION);
    assert!(ro.main_integrity_ok);
    assert_eq!(ro.main_fk_violations, 0);
}

#[tokio::test]
async fn simulated_agent_tcping_fixed_case_persists_across_restart_and_ssh_is_blocked() {
    let dir = TempDir::new().unwrap();
    let srv = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("start server");
    let base = format!("http://{}", srv.local_addr);
    let client = reqwest::Client::builder().cookie_store(true).build().unwrap();

    // 1. Login as admin and obtain CSRF token.
    let login_resp: Value = client
        .post(format!("{base}/api/login"))
        .json(&json!({ "password": "Test-admin-password-123!" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = login_resp["csrf_token"].as_str().unwrap().to_owned();

    // 2. Pair a simulated Agent with fixed node key.
    let device_token = new_token();
    let pair_resp: Value = client
        .post(format!("{base}/api/agent/pair"))
        .json(&json!({
            "key": "test-fixed-node-key-0123456789",
            "machine_id": "sim-machine-0001",
            "token": device_token,
            "name": "模拟探针节点",
            "group": "联调",
            "platform": "windows",
            "arch": "amd64",
            "os_version": "Windows 11"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_id = pair_resp["device_id"].as_str().unwrap().to_owned();
    // 验证 A1：与 Go deriveDeviceID 同构的 26 位纯 Crockford ULID（不带 dev_ 前缀）。
    assert_eq!(device_id.len(), 26);
    assert!(!device_id.starts_with("dev_"));

    // 3. Connect simulated Agent over real WSS `/api/agent/connect` declaring `tcping_v1`.
    let ws_url = format!("ws://{}/api/agent/connect", srv.local_addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let hello = HelloPayload {
        music_sources_hash: String::new(),
        tts_config_hash: String::new(),
        music_engine_ready: true,
        music_verify_ready: false,
        music_verify_max_script_size: 0,
        device_id: device_id.clone(),
        token: device_token.clone(),
        agent_version: "2.0.0-sim".into(),
        core_sha256: String::new(),
        platform: Platform::Windows,
        last_ack: 0,
        fresh: true,
        caps_hash: "m5-tasks-v2-linux-uninstall-update".into(),
        running_tasks: vec![],
        task_inventory: true,
        desktop_operations: false,
        terminal_operations: true,
        ssh_relay_v1: true,
        file_operations: false,
        sms_operations: false,
        pending_task_results: vec![],
        state: DeviceState {
            helper_state: "none".into(),
            desktop_state: "headless".into(),
            battery_pct: None,
            charging: None,
            heartbeat_sec: Some(30),
        },
        probe_versions: vec![1],
        probe_fields: vec!["tcping_v1".into()],
        music_download_manage: false,
        music_jobs_v1: true,
        music_strict_quality: true,
    };
    let hello_env = Envelope::new(MessageType::Hello, &hello).unwrap();
    ws.send(WsMessage::Text(serde_json::to_string(&hello_env).unwrap()))
        .await
        .unwrap();

    // Expect `welcome` with `probe_version: 1` and initial `probe.configure` snapshot.
    let w_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let w_env: Envelope = serde_json::from_str(&w_txt).unwrap();
    assert_eq!(w_env.msg_type, MessageType::Welcome);
    let welcome: WelcomePayload = w_env.parse_payload().unwrap();
    assert_eq!(welcome.probe_version, Some(1));
    assert!(welcome.music_jobs_v1);
    let _init_cfg = ws.next().await.unwrap().unwrap();

    // 4. Enable probe and create target via Web API.
    let en_resp: Value = client
        .post(format!("{base}/api/devices/{device_id}/probe"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "expected_revision": 0, "enabled": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(en_resp["revision"].as_u64(), Some(1));
    let _cfg_after_enable = ws.next().await.unwrap().unwrap();

    let create_resp: Value = client
        .post(format!("{base}/api/devices/{device_id}/probe/targets"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "expected_revision": 1,
            "label": "标准校验目标",
            "host": "service.example",
            "port": 443,
            "family": "ipv4",
            "interval_ms": 15000,
            "timeout_ms": 2000,
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(create_resp["revision"].as_u64(), Some(2));
    let target_id = create_resp["targets"][0]["target_id"].as_str().unwrap().to_owned();
    assert_eq!(
        create_resp["active_target_id"].as_str(),
        Some(target_id.as_str())
    );

    // Receive `probe.configure` containing `target_id` and reply with `probe.applied`.
    // An audio-capable peer may receive other initial sync frames before the probe update.
    let cfg_payload: ProbeConfigurePayload = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let frame = ws.next().await.unwrap().unwrap();
            if !frame.is_text() { continue; }
            let env: Envelope = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if env.msg_type == MessageType::ProbeConfigure {
                let payload: ProbeConfigurePayload = env.parse_payload().unwrap();
                if payload.revision >= 2 { break payload; }
            }
        }
    }).await.unwrap();
    assert_eq!(cfg_payload.revision, 2);
    assert_eq!(cfg_payload.targets.len(), 1);

    let applied = ProbeAppliedPayload {
        revision: 2,
        running: true,
        host_running: false,
        targets: vec![ProbeTargetApplied {
            target_id: target_id.clone(),
            effective_interval_ms: 15000,
            error_code: None,
        }],
        error_code: None,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&Envelope::new(MessageType::ProbeApplied, &applied).unwrap()).unwrap(),
    ))
    .await
    .unwrap();

    // 5. Report exact Stage 1 §4.4 fixed worked example (plus duplicate sample_no=1 to test dedup!).
    let base_ts = gh_protocol::now_unix_ms() - 60_000;
    let sequence = [
        (1u64, TcpOutcome::Ok, Some(20_000u64)),
        (1u64, TcpOutcome::Ok, Some(20_000u64)), // duplicate -> MUST NOT double count
        (2u64, TcpOutcome::Ok, Some(40_000u64)),
        (3u64, TcpOutcome::Timeout, None),
        (4u64, TcpOutcome::Refused, None),
        (5u64, TcpOutcome::DnsError, None),
    ];
    for (no, outcome, lat) in sequence {
        let res = ProbeTcpResultPayload {
            target_id: target_id.clone(),
            revision: 2,
            sample_no: no,
            sampled_at: base_ts + (no as i64) * 1000,
            outcome,
            latency_us: lat,
            dns_us: Some(2000),
            family: ProbeActualFamily::Ipv4,
            effective_interval_ms: 15000,
        };
        ws.send(WsMessage::Text(
            serde_json::to_string(&Envelope::new(MessageType::ProbeTcpResult, &res).unwrap()).unwrap(),
        ))
        .await
        .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // 6. Verify SSH device is strictly rejected on probe endpoints.
    let ssh_created: Value = client
        .post(format!("{base}/api/agents/ssh"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "name": "SSH编译机",
            "host": "10.0.0.5",
            "port": 22,
            "username": "root",
            "auth_kind": "password",
            "secret": "ssh-pass-123"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ssh_id = ssh_created["device_id"].as_str().unwrap().to_owned();
    let ssh_probe_status = client
        .post(format!("{base}/api/devices/{ssh_id}/probe"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "expected_revision": 0, "enabled": true }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(ssh_probe_status.as_u16(), 422);

    // 7. Test 2.0 music request idempotency (202 on create, 409 on same key with different params).
    // Seed the capability normally published by a Windows Core after hello.
    let audio_device = device_id.clone();
    srv.state.stores.main.write(move |tx| {
        tx.execute(r#"UPDATE devices SET mcp_tools='[{"name":"music.search"}]' WHERE id=?1"#, [audio_device])?;
        Ok(())
    }).await.unwrap();
    let m1 = client
        .post(format!("{base}/api/devices/{device_id}/music/requests"))
        .header("X-CSRF-Token", &csrf)
        .header("Idempotency-Key", "idem-search-001")
        .json(&json!({ "action": "music.search", "args": { "keyword": "司南 春三月" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(m1.status().as_u16(), 202);
    let m_conflict = client
        .post(format!("{base}/api/devices/{device_id}/music/requests"))
        .header("X-CSRF-Token", &csrf)
        .header("Idempotency-Key", "idem-search-001")
        .json(&json!({ "action": "music.search", "args": { "keyword": "胡歌 忘记时间" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(m_conflict.status().as_u16(), 409);

    // 验证附录 A 旧版 v1 兼容路由可用（不返回 404）。
    let music_devs = client
        .get(format!("{base}/api/music/devices"))
        .send()
        .await
        .unwrap();
    assert_eq!(music_devs.status().as_u16(), 200);
    let linux_files = client
        .get(format!("{base}/api/pairing/linux/files"))
        .send()
        .await
        .unwrap();
    assert_eq!(linux_files.status().as_u16(), 200);
    let linux_files_json: Value = linux_files.json().await.unwrap();
    assert_eq!(linux_files_json, json!([]));

    // 验证 Agent 端安全边界：未鉴权禁止访问私钥/发行包/上传/音源脚本/TTS/日志票据与安装清单。
    let anon = reqwest::Client::new();
    for secret_name in ["ed25519.key", "node.key"] {
        let r = anon
            .get(format!("{base}/api/agent/releases/{secret_name}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 401);
        // 即使携带有效设备令牌，也因发行包隔离于 `agents/packages/` 且无排队记录而被拒绝（404）。
        let authed_r = anon
            .get(format!("{base}/api/agent/releases/{secret_name}"))
            .header("X-GhostHand-Device", &device_id)
            .header("Authorization", format!("Bearer {device_token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(authed_r.status().as_u16(), 404);
    }
    assert_eq!(
        anon.post(format!("{base}/api/upload"))
            .header("Content-Type", "image/jpeg")
            .body(vec![0xffu8, 0xd8, 0xff, 0xe0])
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        anon.get(format!("{base}/api/agent/install/windows/manifest"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        anon.get(format!("{base}/api/agent/music/sources/ms_any"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        anon.post(format!("{base}/api/agent/tts/synthesize"))
            .json(&json!({ "text": "测试朗读" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        anon.post(format!("{base}/api/agent/logs/01TESTLOGOP000000000000000/ticket"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        anon.post(format!("{base}/api/agent/logs/01TESTLOGOP000000000000000/upload"))
            .body(vec![0x1fu8, 0x8b])
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        anon.get(format!("{base}/api/agent/components/freerdp"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );

    // 8. Stop server, restart fresh on same data_dir, re-authenticate, and verify persisted history!
    drop(ws);
    srv.stop().await;

    let srv_after = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("restart server");
    let base2 = format!("http://{}", srv_after.local_addr);
    let client2 = reqwest::Client::builder().cookie_store(true).build().unwrap();
    let _ = client2
        .post(format!("{base2}/api/login"))
        .json(&json!({ "password": "Test-admin-password-123!" }))
        .send()
        .await
        .unwrap();

    let now = gh_protocol::now_unix_ms();
    let hist: Value = client2
        .get(format!(
            "{base2}/api/devices/{device_id}/probe/targets/{target_id}/history?from={}&to={}&step=raw",
            now - 300_000,
            now + 60_000
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(hist["summary"]["connection_n"].as_u64(), Some(4));
    assert_eq!(hist["summary"]["timeout_rate_pct"].as_f64(), Some(25.0));
    assert_eq!(hist["summary"]["failure_rate_pct"].as_f64(), Some(50.0));
    assert_eq!(hist["summary"]["avg_latency_us"].as_f64(), Some(30_000.0));
    assert_eq!(hist["summary"]["p95_latency_us"].as_u64(), Some(40_000));
    assert_eq!(hist["summary"]["jitter_us"].as_f64(), Some(20_000.0));
    assert_eq!(hist["summary"]["dns_error_n"].as_u64(), Some(1));
    assert!(hist["summary"]["current_latency_us"].is_null());
    assert_eq!(hist["summary"]["last_ok_latency_us"].as_u64(), Some(40_000));

    srv_after.stop().await;
}

/// 验证旧版 Go 协议 Agent 的完整远程运维、快捷指令任务与 Ed25519 签名热更新下发闭环（且不向旧版节点下发 2.0 探针帧）。
#[tokio::test]
async fn legacy_agent_outbox_ops_quick_commands_and_signed_core_update_loop() {
    let dir = TempDir::new().unwrap();
    let srv = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("start server");
    let base = format!("http://{}", srv.local_addr);
    let client = reqwest::Client::builder().cookie_store(true).build().unwrap();

    // 1. 管理员登录并配对一台旧版 Go Linux Agent（不声明 probe_versions）。
    let login_resp: Value = client
        .post(format!("{base}/api/login"))
        .json(&json!({ "password": "Test-admin-password-123!" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = login_resp["csrf_token"].as_str().unwrap().to_owned();

    let pairing: Value = client.get(format!("{base}/api/pairing"))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(pairing["linux_install_command"], format!(
        "curl -fsSL '{base}/api/agent/install/linux/install.sh' | sh -s -- '{base}' 'test-fixed-node-key-0123456789'"
    ));

    let device_token = new_token();
    let mut enrollment = json!({
        "key": "test-fixed-node-key-0123456789",
        "machine_id": "legacy-go-machine-0001",
        "token": device_token,
        "name": "旧版节点",
        "group": "回归",
        "platform": "linux",
        "arch": "amd64",
        "os_version": "Debian 12"
    });
    let pair_resp: Value = client
        .post(format!("{base}/api/agent/pair"))
        .json(&enrollment)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_id = pair_resp["device_id"].as_str().unwrap().to_owned();

    let ws_url = format!("ws://{}/api/agent/connect", srv.local_addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let hello = HelloPayload {
        music_sources_hash: String::new(),
        tts_config_hash: String::new(),
        music_engine_ready: false,
        music_verify_ready: false,
        music_verify_max_script_size: 0,
        device_id: device_id.clone(),
        token: device_token.clone(),
        agent_version: "0.4.0".into(),
        core_sha256: "0".repeat(64),
        platform: Platform::Linux,
        last_ack: 0,
        fresh: true,
        caps_hash: "m5-tasks-v2-linux-uninstall-update".into(),
        running_tasks: vec![],
        task_inventory: true,
        desktop_operations: false,
        terminal_operations: true,
        ssh_relay_v1: true,
        file_operations: false,
        sms_operations: false,
        pending_task_results: vec![],
        state: DeviceState {
            helper_state: "none".into(),
            desktop_state: "headless".into(),
            battery_pct: None,
            charging: None,
            heartbeat_sec: Some(30),
        },
        probe_versions: vec![],
        probe_fields: vec![],
        music_download_manage: false,
        music_jobs_v1: false,
        music_strict_quality: false,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&Envelope::new(MessageType::Hello, &hello).unwrap()).unwrap(),
    ))
    .await
    .unwrap();

    // 旧版节点建连后 welcome 不得声明 probe_version，且服务端不得推送 probe.configure。
    let w_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let w_env: Envelope = serde_json::from_str(&w_txt).unwrap();
    assert_eq!(w_env.msg_type, MessageType::Welcome);
    let welcome: WelcomePayload = w_env.parse_payload().unwrap();
    assert!(welcome.probe_version.is_none());
    assert!(!welcome.music_jobs_v1);

    // 2. 下发 agent.restart -> Agent 收到 seq=1 的可靠帧 -> 回执 operation.result -> 状态变为 succeeded。
    let op_resp = client
        .post(format!("{base}/api/devices/{device_id}/operations"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "kind": "agent.restart" }))
        .send()
        .await
        .unwrap();
    assert_eq!(op_resp.status().as_u16(), 202);
    let op_body: Value = op_resp.json().await.unwrap();
    let op_id = op_body["id"].as_str().unwrap().to_owned();

    let restart_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let restart_env: Envelope = serde_json::from_str(&restart_txt).unwrap();
    assert_eq!(restart_env.msg_type, MessageType::AgentRestart);
    assert_eq!(restart_env.seq, 1);
    let restart_op: Operation = restart_env.parse_payload().unwrap();
    assert_eq!(restart_op.id, op_id);

    let mut outcome_env = Envelope::new(
        MessageType::OperationResult,
        &OperationOutcome {
            id: op_id.clone(),
            success: true,
            detail: "重启完成".into(),
        },
    )
    .unwrap();
    outcome_env.seq = 1;
    outcome_env.ack = 1;
    ws.send(WsMessage::Text(serde_json::to_string(&outcome_env).unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    let conn_hist: Value = client
        .get(format!("{base}/api/devices/{device_id}/connection"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conn_hist["operations"][0]["id"].as_str(), Some(op_id.as_str()));
    assert_eq!(conn_hist["operations"][0]["state"].as_str(), Some("succeeded"));

    // 3. 发送快捷指令 `/status` -> Agent 收到 seq=2 的 task.assign(device.info) -> 回执 task.result -> 前端收到水合后的 task_card 与 status_card。
    let msg_resp = client
        .post(format!("{base}/api/devices/{device_id}/messages"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "text": "/status" }))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_resp.status().as_u16(), 204);

    let assign_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let assign_env: Envelope = serde_json::from_str(&assign_txt).unwrap();
    assert_eq!(assign_env.msg_type, MessageType::TaskAssign);
    assert_eq!(assign_env.seq, 2);
    let assign: TaskAssignment = assign_env.parse_payload().unwrap();
    assert_eq!(assign.capability, "device.info");

    let mut task_res_env = Envelope::new(
        MessageType::TaskResult,
        &TaskResultPayload {
            task_id: assign.task_id.clone(),
            state: TaskState::Succeeded,
            result: Some(
                serde_json::value::to_raw_value(&json!({
                    "os_version": "Debian 12",
                    "arch": "amd64",
                    "desktop_state": "headless"
                }))
                .unwrap(),
            ),
            error_code: None,
            attachment_id: String::new(),
        },
    )
    .unwrap();
    task_res_env.seq = 2;
    task_res_env.ack = 2;
    ws.send(WsMessage::Text(serde_json::to_string(&task_res_env).unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    let page: Value = client
        .get(format!("{base}/api/devices/{device_id}/messages"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msgs = page["messages"].as_array().unwrap();
    assert!(msgs.iter().any(|m| {
        m["type"].as_str() == Some("task_card")
            && m["payload"]["id"].as_str() == Some(assign.task_id.as_str())
            && m["payload"]["state"].as_str() == Some("succeeded")
    }));
    assert!(msgs.iter().any(|m| m["type"].as_str() == Some("status_card")));

    // 4. 校验三平台配对文件清单默认均返回空数组，随后上传 Linux Core 安装包（构造合法 64 位 ELF 头）-> 发起 agent.update -> Agent 收到带 Ed25519 签名的 core-binary 清单并凭设备凭证下载字节。
    for platform in ["windows", "linux", "android"] {
        let resp = client
            .get(format!("{base}/api/pairing/{platform}/files"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body, json!([]));
    }
    let mut fake_core = vec![0u8; 96];
    fake_core[0..4].copy_from_slice(b"\x7fELF");
    fake_core[4] = 2; // ELFCLASS64
    fake_core[5] = 1; // ELFDATA2LSB
    fake_core[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    fake_core[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    fake_core[64..].copy_from_slice(b"ghosthand-2.0-rust-core-payload!");
    let expected_sha = sha256_hex(&fake_core);
    let upload_resp = client
        .post(format!("{base}/api/pairing/linux/files/ghosthand-core"))
        .header("X-CSRF-Token", &csrf)
        .body(fake_core.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(upload_resp.status().as_u16(), 201);
    let linux_files_after = client
        .get(format!("{base}/api/pairing/linux/files"))
        .send()
        .await
        .unwrap();
    assert_eq!(linux_files_after.status().as_u16(), 200);
    let linux_files_after_json: Value = linux_files_after.json().await.unwrap();
    let uploaded_arr = linux_files_after_json.as_array().expect("pairing files must be JSON array");
    assert_eq!(uploaded_arr.len(), 1);
    assert_eq!(uploaded_arr[0]["name"].as_str(), Some("ghosthand-core"));
    assert_eq!(uploaded_arr[0]["size"].as_u64(), Some(fake_core.len() as u64));

    let upd_resp = client
        .post(format!("{base}/api/devices/{device_id}/operations"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "kind": "agent.update" }))
        .send()
        .await
        .unwrap();
    assert_eq!(upd_resp.status().as_u16(), 202);

    let upd_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let upd_env: Envelope = serde_json::from_str(&upd_txt).unwrap();
    assert_eq!(upd_env.msg_type, MessageType::AgentUpdate);
    assert_eq!(upd_env.seq, 3);
    let upd_op: Operation = upd_env.parse_payload().unwrap();
    let rel = upd_op.release.expect("agent.update must carry signed release");
    assert_eq!(rel.component, CORE_UPDATE_COMPONENT);
    assert_eq!(rel.sha256, expected_sha);
    assert!(!rel.signature.is_empty());

    let dl_resp = reqwest::Client::new()
        .get(format!("{base}/api/agent/core-updates/{}", rel.id))
        .header("X-GhostHand-Device", &device_id)
        .header("Authorization", format!("Bearer {device_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(dl_resp.status().as_u16(), 200);
    assert_eq!(dl_resp.bytes().await.unwrap().as_ref(), fake_core.as_slice());

    // Go 0.4.x stops without a staging receipt. The new Linux process re-pairs
    // before its first hello. Only a matching running image can finish the trial.
    drop(ws);
    let mut restarted = hello;
    restarted.token = new_token();
    restarted.agent_version = "2.0.0-alpha.1".into();
    restarted.core_sha256 = expected_sha;
    enrollment["token"] = json!(restarted.token);
    let rejoined: Value = client.post(format!("{base}/api/agent/pair"))
        .json(&enrollment).send().await.unwrap().json().await.unwrap();
    assert_eq!(rejoined["device_id"], device_id);
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let hello_env = Envelope::new(MessageType::Hello, &restarted).unwrap();
    ws.send(WsMessage::Text(serde_json::to_string(&hello_env).unwrap())).await.unwrap();
    let w_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let w_env: Envelope = serde_json::from_str(&w_txt).unwrap();
    let welcome: WelcomePayload = w_env.parse_payload().unwrap();
    assert_eq!(welcome.core_update_id, upd_op.id);
    let mut receipt = Envelope::new(MessageType::AgentUpdateResult, &OperationOutcome {
        id: upd_op.id.clone(),
        success: true,
        detail: "stage=confirmed: 新进程已连接".into(),
    }).unwrap();
    receipt.seq = 1;
    ws.send(WsMessage::Text(serde_json::to_string(&receipt).unwrap())).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let history: Value = client.get(format!("{base}/api/devices/{device_id}/connection"))
                .send().await.unwrap().json().await.unwrap();
            let op = &history["operations"][0];
            assert_eq!(op["id"], upd_op.id);
            if op["state"] == "succeeded" { break; }
            assert_eq!(op["state"], "queued");
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    }).await.expect("Linux update confirmation");

    // A restart back into the previous image must not be reported as a successful update.
    let update: Value = client.post(format!("{base}/api/devices/{device_id}/operations"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "kind": "agent.update" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    drop(ws);
    restarted.token = new_token();
    restarted.core_sha256 = "0".repeat(64);
    enrollment["token"] = json!(restarted.token);
    client.post(format!("{base}/api/agent/pair")).json(&enrollment)
        .send().await.unwrap().error_for_status().unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let hello_env = Envelope::new(MessageType::Hello, &restarted).unwrap();
    ws.send(WsMessage::Text(serde_json::to_string(&hello_env).unwrap())).await.unwrap();
    let w_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let w_env: Envelope = serde_json::from_str(&w_txt).unwrap();
    let welcome: WelcomePayload = w_env.parse_payload().unwrap();
    assert!(welcome.core_update_id.is_empty());
    let history: Value = client.get(format!("{base}/api/devices/{device_id}/connection"))
        .send().await.unwrap().json().await.unwrap();
    let op = &history["operations"][0];
    assert_eq!(op["id"], update["id"]);
    assert_eq!(op["state"], "unknown");
    assert!(!op["detail"].as_str().unwrap().is_empty());
    drop(ws);
    srv.stop().await;
}

/// 验证 v16 升级到 v17 后默认最大推理步数为 188，并支持通过系统设置接口修改、校验与持久化。
#[tokio::test]
async fn llm_max_brain_steps_upgrades_from_v16_defaults_to_188_and_persists_via_settings_api() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("ghosthand.db");

    // 构造已有 LLM 配置行的 v16 数据库，验证升级到 v17 时默认值自动补全为 188。
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let _: String = conn.query_row("PRAGMA journal_mode=WAL;", [], |r| r.get(0)).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let tx = conn.transaction().unwrap();
        for (_name, ver, sql) in LEGACY_MAIN_MIGRATIONS {
            tx.execute_batch(sql).unwrap();
            if *ver > 1 {
                tx.execute_batch(&format!("PRAGMA user_version={ver};")).unwrap();
            }
        }
        tx.execute_batch(MAIN_V16_MIGRATION).unwrap();
        tx.execute(
            "INSERT INTO integration_settings(kind, endpoint, label, secret, updated_at, instructions, compact_threshold)
             VALUES ('llm', 'https://api.openai.com/v1', 'gpt-4o', NULL, 1800000000000, '', 60000)",
            [],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    let srv = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("start server on v16 db");
    let health = inspect_health(&srv.state.stores).await.unwrap();
    assert_eq!(health.main_user_version, MAIN_TARGET_VERSION);

    let base = format!("http://{}", srv.local_addr);
    let client = reqwest::Client::builder().cookie_store(true).build().unwrap();
    let login_resp: Value = client
        .post(format!("{base}/api/login"))
        .json(&json!({ "password": "Test-admin-password-123!" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = login_resp["csrf_token"].as_str().unwrap().to_owned();

    // 1. 升级后的默认最大推理步数应为 188。
    let initial: Value = client
        .get(format!("{base}/api/settings"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["llm"]["max_brain_steps"], 188);

    // 2. 越界值（0 或 1000）必须被拒绝。
    for bad in [0, 1000] {
        let status = client
            .post(format!("{base}/api/settings/llm"))
            .header("X-CSRF-Token", &csrf)
            .json(&json!({
                "base_url": "https://api.openai.com/v1",
                "model": "gpt-4o",
                "compact_threshold": 60000,
                "max_brain_steps": bad,
            }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status.as_u16(), 400);
    }

    // 3. 修改为 999（最大允许值）并验证读取生效。
    let save_status = client
        .post(format!("{base}/api/settings/llm"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o",
            "compact_threshold": 60000,
            "max_brain_steps": 999,
        }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(save_status.as_u16(), 204);

    let updated: Value = client
        .get(format!("{base}/api/settings"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["llm"]["max_brain_steps"], 999);

    // 4. 省略 max_brain_steps 保存时应保留原值 999。
    let keep_status = client
        .post(format!("{base}/api/settings/llm"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4o",
            "compact_threshold": 60000,
        }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(keep_status.as_u16(), 204);

    let preserved: Value = client
        .get(format!("{base}/api/settings"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preserved["llm"]["max_brain_steps"], 999);

    srv.stop().await;

    // 5. 重启服务后 v17 键预检与持久化值应保持正常。
    let srv2 = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("restart server on v17 db");
    let reloaded = ghosthand_server::integrations::read_system_settings(
        &srv2.state.stores.main,
        &srv2.state.cipher,
    )
    .await
    .unwrap();
    assert_eq!(reloaded.llm.max_brain_steps, 999);
    srv2.stop().await;
}

/// 验证退役探针（删除目标、修改端点重建、取消勾选全局模板、以及启动时已存在的历史退役记录）
/// 会立即删除历史样本与聚合桶，且不再出现在设备探针详情页中。
#[tokio::test]
async fn retired_probe_targets_purge_history_and_disappear_from_device_page() {
    let dir = TempDir::new().unwrap();
    let srv = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("start server");
    let base = format!("http://{}", srv.local_addr);
    let client = reqwest::Client::builder().cookie_store(true).build().unwrap();

    // 1. Admin login & pair a probe-capable agent.
    let login_resp: Value = client
        .post(format!("{base}/api/login"))
        .json(&json!({ "password": "Test-admin-password-123!" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csrf = login_resp["csrf_token"].as_str().unwrap().to_owned();

    let device_token = new_token();
    let pair_resp: Value = client
        .post(format!("{base}/api/agent/pair"))
        .json(&json!({
            "key": "test-fixed-node-key-0123456789",
            "machine_id": "retire-purge-machine-0001",
            "token": device_token,
            "name": "退役清理测试节点",
            "group": "联调",
            "platform": "linux",
            "arch": "amd64",
            "os_version": "Debian 12"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_id = pair_resp["device_id"].as_str().unwrap().to_owned();

    let ws_url = format!("ws://{}/api/agent/connect", srv.local_addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let hello = HelloPayload {
        music_sources_hash: String::new(),
        tts_config_hash: String::new(),
        music_engine_ready: false,
        music_verify_ready: false,
        music_verify_max_script_size: 0,
        device_id: device_id.clone(),
        token: device_token.clone(),
        agent_version: "2.0.0-sim".into(),
        core_sha256: String::new(),
        platform: Platform::Linux,
        last_ack: 0,
        fresh: true,
        caps_hash: "m5-tasks-v2-linux-uninstall-update".into(),
        running_tasks: vec![],
        task_inventory: true,
        desktop_operations: false,
        terminal_operations: true,
        ssh_relay_v1: true,
        file_operations: false,
        sms_operations: false,
        pending_task_results: vec![],
        state: DeviceState {
            helper_state: "none".into(),
            desktop_state: "headless".into(),
            battery_pct: None,
            charging: None,
            heartbeat_sec: Some(30),
        },
        probe_versions: vec![1],
        probe_fields: vec!["tcping_v1".into()],
        music_download_manage: false,
        music_jobs_v1: true,
        music_strict_quality: true,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&Envelope::new(MessageType::Hello, &hello).unwrap()).unwrap(),
    ))
    .await
    .unwrap();
    let _welcome = ws.next().await.unwrap().unwrap();
    let _init_cfg = ws.next().await.unwrap().unwrap();

    // 2. Enable probe, create a custom target and a global preset, bind the preset.
    let _: Value = client
        .post(format!("{base}/api/devices/{device_id}/probe"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "expected_revision": 0, "enabled": true }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let _ = ws.next().await.unwrap().unwrap();

    let create_resp: Value = client
        .post(format!("{base}/api/devices/{device_id}/probe/targets"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "expected_revision": 1,
            "label": "自定义目标",
            "host": "custom.example",
            "port": 443,
            "family": "ipv4",
            "interval_ms": 15000,
            "timeout_ms": 2000,
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let custom_tid = create_resp["active_target_id"].as_str().unwrap().to_owned();
    let _ = ws.next().await.unwrap().unwrap();

    let preset_resp: Value = client
        .post(format!("{base}/api/settings/probe-targets"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({
            "label": "全局目标",
            "host": "preset.example",
            "port": 443,
            "family": "ipv4",
            "interval_ms": 15000,
            "timeout_ms": 2000
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let preset_id = preset_resp["preset_id"].as_str().unwrap().to_owned();

    let bind_resp: Value = client
        .post(format!("{base}/api/devices/{device_id}/probe/bindings"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "expected_revision": 2, "preset_ids": [&preset_id] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let preset_tid = bind_resp["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["preset_id"].as_str() == Some(preset_id.as_str()))
        .unwrap()["target_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = ws.next().await.unwrap().unwrap();

    // 3. Report samples for both targets and confirm metrics rows exist.
    let applied = ProbeAppliedPayload {
        revision: 3,
        running: true,
        host_running: false,
        targets: vec![
            ProbeTargetApplied {
                target_id: custom_tid.clone(),
                effective_interval_ms: 15000,
                error_code: None,
            },
            ProbeTargetApplied {
                target_id: preset_tid.clone(),
                effective_interval_ms: 15000,
                error_code: None,
            },
        ],
        error_code: None,
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&Envelope::new(MessageType::ProbeApplied, &applied).unwrap()).unwrap(),
    ))
    .await
    .unwrap();

    let now_ts = gh_protocol::now_unix_ms();
    for tid in [&custom_tid, &preset_tid] {
        let sample = ProbeTcpResultPayload {
            target_id: tid.clone(),
            revision: 3,
            sample_no: 1,
            sampled_at: now_ts - 1000,
            outcome: TcpOutcome::Ok,
            latency_us: Some(18_000),
            dns_us: Some(1_000),
            family: ProbeActualFamily::Ipv4,
            effective_interval_ms: 15000,
        };
        ws.send(WsMessage::Text(
            serde_json::to_string(&Envelope::new(MessageType::ProbeTcpResult, &sample).unwrap())
                .unwrap(),
        ))
        .await
        .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let count_metrics = |metrics: &ghosthand_server::db::SqliteStore, dev: String, tid: String| {
        let metrics = metrics.clone();
        async move {
            metrics
                .read(move |conn| {
                    let s: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM tcping_samples WHERE device_id = ?1 AND target_id = ?2",
                        rusqlite::params![dev, tid],
                        |r| r.get(0),
                    )?;
                    let b: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM tcping_buckets WHERE device_id = ?1 AND target_id = ?2",
                        rusqlite::params![dev, tid],
                        |r| r.get(0),
                    )?;
                    Ok((s, b))
                })
                .await
                .unwrap()
        }
    };

    let metrics = srv.state.stores.metrics_store().unwrap();
    assert_eq!(count_metrics(metrics, device_id.clone(), custom_tid.clone()).await, (1, 1));
    assert_eq!(count_metrics(metrics, device_id.clone(), preset_tid.clone()).await, (1, 1));

    // 4. Delete custom target -> removed from detail API, history returns 404, metrics & DB row purged.
    let after_del: Value = client
        .post(format!(
            "{base}/api/devices/{device_id}/probe/targets/{custom_tid}/delete"
        ))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "expected_revision": 3 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let _ = ws.next().await.unwrap().unwrap();
    assert!(after_del["targets"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["target_id"].as_str() != Some(custom_tid.as_str()) && t["retired_at"].is_null()));
    assert_eq!(count_metrics(metrics, device_id.clone(), custom_tid.clone()).await, (0, 0));

    let hist_status = client
        .get(format!(
            "{base}/api/devices/{device_id}/probe/targets/{custom_tid}/history?from={}&to={}&step=raw",
            now_ts - 60_000,
            now_ts + 60_000
        ))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(hist_status.as_u16(), 404);

    // 5. Uncheck global preset binding -> preset target removed from detail API & metrics purged.
    let after_unbind: Value = client
        .post(format!("{base}/api/devices/{device_id}/probe/bindings"))
        .header("X-CSRF-Token", &csrf)
        .json(&json!({ "expected_revision": 4, "preset_ids": [] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let _ = ws.next().await.unwrap().unwrap();
    assert!(after_unbind["targets"].as_array().unwrap().is_empty());
    assert_eq!(count_metrics(metrics, device_id.clone(), preset_tid.clone()).await, (0, 0));

    // 6. Seed a pre-existing retired target + metrics directly in DB and verify startup purges both.
    let legacy_retired_tid = "t_legacy_retired_001".to_owned();
    let dev_clone = device_id.clone();
    let tid_clone = legacy_retired_tid.clone();
    srv.state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO probe_targets(
                    target_id, device_id, label, host, port, family,
                    interval_ms, timeout_ms, enabled, created_at, updated_at, retired_at
                 ) VALUES (?1, ?2, '旧退役目标', 'old.example', 443, 'ipv4', 15000, 2000, 0, ?3, ?3, ?3)",
                rusqlite::params![tid_clone, dev_clone, now_ts - 5000],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let dev_clone = device_id.clone();
    let tid_clone = legacy_retired_tid.clone();
    metrics
        .write(move |tx| {
            tx.execute(
                "INSERT INTO tcping_samples(
                    device_id, target_id, conn_gen, revision, sample_no,
                    sampled_at, received_at, family, effective_interval_ms, outcome, latency_us, dns_us
                 ) VALUES (?1, ?2, 1, 1, 1, ?3, ?3, 'ipv4', 15000, 'ok', 15000, 1000)",
                rusqlite::params![dev_clone, tid_clone, now_ts - 4000],
            )?;
            tx.execute(
                "INSERT INTO tcping_buckets(
                    device_id, target_id, step_ms, bucket_ms,
                    ok_n, timeout_n, refused_n, connect_error_n, dns_error_n, local_error_n,
                    latency_sum_us, latency_min_us, latency_max_us
                 ) VALUES (?1, ?2, 60000, ?3, 1, 0, 0, 0, 0, 0, 15000, 15000, 15000)",
                rusqlite::params![dev_clone, tid_clone, ((now_ts - 4000) / 60_000) * 60_000],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    drop(ws);
    srv.stop().await;

    let srv2 = spawn_server(ServerConfig::for_test(dir.path().to_path_buf()))
        .await
        .expect("restart server for startup retired purge");
    let metrics2 = srv2.state.stores.metrics_store().unwrap();
    assert_eq!(
        count_metrics(metrics2, device_id.clone(), legacy_retired_tid.clone()).await,
        (0, 0)
    );
    let remaining_targets: i64 = srv2
        .state
        .stores
        .main
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM probe_targets", [], |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(remaining_targets, 0);

    let base2 = format!("http://{}", srv2.local_addr);
    let client2 = reqwest::Client::builder().cookie_store(true).build().unwrap();
    let _ = client2
        .post(format!("{base2}/api/login"))
        .json(&json!({ "password": "Test-admin-password-123!" }))
        .send()
        .await
        .unwrap();
    let detail_after_restart: Value = client2
        .get(format!("{base2}/api/devices/{device_id}/probe"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(detail_after_restart["targets"].as_array().unwrap().is_empty());

    srv2.stop().await;
}
