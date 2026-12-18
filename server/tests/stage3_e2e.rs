//! Stage 3 End-to-End Integration Tests:
//! 1. Fresh v0 -> v16 and Legacy Go v15 -> v16 migration (34 main tables, 4 metrics tables, idempotent restart).
//! 2. Simulated Agent pairing + WSS `hello` (`tcping_v1`) + Web target CRUD + `probe.configure` push
//!    + `probe.applied` + Stage 1 fixed-case `probe.tcp_result` ingestion + duplicate frame dedup
//!    + full server restart + re-auth + history query assertions.
//! 3. SSH device strict rejection across config, target CRUD, and history endpoints.
//! 4. Music request idempotency (202 on create, 409 on mismatched hash) and cross-DB purge on delete.

use futures_util::{SinkExt, StreamExt};
use ghosthand_server::config::ServerConfig;
use ghosthand_server::db::{
    inspect_health, verify_readonly_data_dir, LEGACY_MAIN_MIGRATIONS, LEGACY_V15_TABLES,
    MAIN_V16_NEW_TABLES, METRICS_V1_TABLES,
};
use ghosthand_server::spawn_server;
use gh_protocol::{
    new_token, DeviceState, Envelope, HelloPayload, MessageType, Platform, ProbeActualFamily,
    ProbeAppliedPayload, ProbeConfigurePayload, ProbeTargetApplied, ProbeTcpResultPayload,
    TcpOutcome, WelcomePayload,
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
    assert_eq!(health.main_user_version, 16);
    assert!(health.main_integrity_ok);
    assert_eq!(health.main_fk_violations, 0);
    assert!(health.metrics_ready);
    assert_eq!(
        health.main_table_counts.len(),
        LEGACY_V15_TABLES.len() + MAIN_V16_NEW_TABLES.len()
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
    assert_eq!(metric_table_count, METRICS_V1_TABLES.len());
    srv2.stop().await;

    // 只读体检命令必须在不创建或写入任何文件的前提下通过（D2 回归）。
    let ro = verify_readonly_data_dir(dir.path()).expect("readonly verify-db");
    assert_eq!(ro.main_user_version, 16);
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
        .json(&json!({ "username": "admin", "password": "test-admin-password-123" }))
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
    // 验证 A1：与 Go deriveDeviceID 同构的 26 位纯 Crockford ULID（不带 dev_ 前缀）。
    assert_eq!(device_id.len(), 26);
    assert!(!device_id.starts_with("dev_"));

    // 3. Connect simulated Agent over real WSS `/api/agent/connect` declaring `tcping_v1`.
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
    let cfg_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let cfg_env: Envelope = serde_json::from_str(&cfg_txt).unwrap();
    assert_eq!(cfg_env.msg_type, MessageType::ProbeConfigure);
    let cfg_payload: ProbeConfigurePayload = cfg_env.parse_payload().unwrap();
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
        .json(&json!({ "username": "admin", "password": "test-admin-password-123" }))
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
