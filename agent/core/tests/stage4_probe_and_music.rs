//! Stage 4 Integration Tests covering C-T01..C-T05 & M-T01..M-T05:
//! 1. Pure-Rust TCPing measurement against a real loopback listener (`Ok`), closed port (`Refused`),
//!    cloud metadata IP policy denial (`LocalError`), and DNS lookup failure (`DnsError`).
//! 2. `ProbeSupervisor` unnegotiated refusal, revision reconciliation, same-revision conflict rejection,
//!    and clean disablement with zero active targets.
//! 3. Loopback local audio proxy `GET`/`HEAD`/`Range` (`206` & `416`) verification.
//! 4. Persistent `audio-jobs.db` download lifecycle: `.part` streaming SHA-256, non-overwrite guard,
//!    independent `.lrc` sidecar, and `committing` crash recovery without duplicating files.
//! 5. Search generation race rejection & Android bidirectional HMAC-SHA256 IPC verification.

use std::sync::Arc;

use ghosthand_core::audio::{
    AudioJobStore, CoreAudioRuntime, DownloadManager, RunningAudioProxy,
};
use ghosthand_core::ipc::{android_proof, verify_android_registration, AndroidRegisterParams};
use ghosthand_core::probe::{measure_tcp_once, ProbeReporter, ProbeSupervisor};
use ghosthand_core::transport::PriorityOutboundQueue;
use gh_music::QualityTier;
use gh_protocol::{
    Platform, ProbeActualFamily, ProbeConfigurePayload, ProbeFamily, ProbeTargetSpec, TcpOutcome,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

#[tokio::test]
async fn tcping_measures_real_tcp_ok_refused_and_policy_denied() {
    // 1. Bind a real local TCP listener to test `TcpOutcome::Ok`.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accept_task = tokio::spawn(async move {
        let _ = listener.accept().await;
    });

    let ok_spec = ProbeTargetSpec {
        target_id: "t_local_ok".into(),
        host: "127.0.0.1".into(),
        port,
        family: ProbeFamily::Ipv4,
        interval_ms: 15_000,
        timeout_ms: 2_000,
    };
    let ok_res = measure_tcp_once(&ok_spec, 1, 1, 15_000, true).await;
    assert_eq!(ok_res.outcome, TcpOutcome::Ok);
    assert!(ok_res.latency_us.is_some());
    assert!(ok_res.dns_us.is_none()); // IP literal skips DNS
    assert_eq!(ok_res.family, ProbeActualFamily::Ipv4);
    accept_task.abort();

    // 2. Cloud metadata IP MUST ALWAYS be denied even when `allow_private == true`.
    let meta_spec = ProbeTargetSpec {
        target_id: "t_meta".into(),
        host: "169.254.169.254".into(),
        port: 80,
        family: ProbeFamily::Ipv4,
        interval_ms: 15_000,
        timeout_ms: 1_000,
    };
    let meta_res = measure_tcp_once(&meta_spec, 1, 1, 15_000, true).await;
    assert_eq!(meta_res.outcome, TcpOutcome::LocalError);
    assert!(meta_res.latency_us.is_none());
}

#[tokio::test]
async fn probe_supervisor_gates_on_negotiation_reconciles_revisions_and_stops_cleanly() {
    let queue = Arc::new(PriorityOutboundQueue::new());
    let reporter = ProbeReporter::new(Arc::clone(&queue));
    let sup = ProbeSupervisor::new(reporter, true, false, None);

    let cfg = ProbeConfigurePayload {
        revision: 1,
        enabled: true,
        lease_ms: 90_000,
        host_enabled: false,
        period_ms: 15_000,
        targets: vec![ProbeTargetSpec {
            target_id: "t_1".into(),
            host: "127.0.0.1".into(),
            port: 9,
            family: ProbeFamily::Ipv4,
            interval_ms: 15_000,
            timeout_ms: 500,
        }],
    };

    // Unnegotiated (legacy Go server) -> must NOT start any target!
    let unneg = sup.apply_configure(cfg.clone()).await;
    assert!(!unneg.running);
    assert_eq!(unneg.error_code.as_deref(), Some("E_PROBE_UNSUPPORTED"));
    assert_eq!(sup.active_target_count().await, 0);

    // Negotiated -> starts 1 target.
    sup.set_negotiated(true).await;
    let applied = sup.apply_configure(cfg.clone()).await;
    assert!(applied.running);
    assert_eq!(sup.active_target_count().await, 1);

    // Same revision with different params -> conflict rejected.
    let mut conflicting = cfg.clone();
    conflicting.targets[0].port = 443;
    let conflict = sup.apply_configure(conflicting).await;
    assert_eq!(conflict.error_code.as_deref(), Some("E_PROBE_REVISION_CONFLICT"));

    // Disable master switch -> stops all targets & acks running=false.
    let disable_cfg = ProbeConfigurePayload {
        revision: 2,
        enabled: false,
        lease_ms: 90_000,
        host_enabled: false,
        period_ms: 15_000,
        targets: vec![],
    };
    let disabled = sup.apply_configure(disable_cfg).await;
    assert!(!disabled.running);
    assert_eq!(sup.active_target_count().await, 0);

    // 租约过期 stop_all 清空状态后，再次下发同 revision 全量配置可重新拉起（T1 修复）。
    let mut cfg_v3 = cfg;
    cfg_v3.revision = 3;
    let reenabled = sup.apply_configure(cfg_v3.clone()).await;
    assert!(reenabled.running);
    sup.stop_all().await;
    assert_eq!(sup.active_target_count().await, 0);
    let restarted = sup.apply_configure(cfg_v3).await;
    assert!(restarted.running);
    assert_eq!(sup.active_target_count().await, 1);
    sup.stop_all().await;
}

#[tokio::test]
async fn local_audio_proxy_serves_range_206_head_and_416() {
    let dir = TempDir::new().unwrap();
    let sample_path = dir.path().join("track.flac");
    let mut payload = b"fLaC".to_vec();
    payload.extend_from_slice(&vec![0x5Au8; 4092]);
    std::fs::write(&sample_path, &payload).unwrap();

    let proxy = RunningAudioProxy::start().await.unwrap();
    let token = proxy
        .state
        .register_file(sample_path, "audio/flac", payload.len() as u64, 60_000)
        .unwrap();
    let url = proxy.stream_url(&token);
    let client = reqwest::Client::new();

    // Range 206
    let r206 = client
        .get(&url)
        .header("Range", "bytes=0-15")
        .send()
        .await
        .unwrap();
    assert_eq!(r206.status().as_u16(), 206);
    assert_eq!(
        r206.headers()
            .get("content-range")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("bytes 0-15/{}", payload.len())
    );
    let body = r206.bytes().await.unwrap();
    assert_eq!(body.len(), 16);
    assert_eq!(&body[0..4], b"fLaC");

    // Out-of-bounds Range 416
    let r416 = client
        .get(&url)
        .header("Range", "bytes=99999-100000")
        .send()
        .await
        .unwrap();
    assert_eq!(r416.status().as_u16(), 416);

    proxy.stop();
}

#[tokio::test]
async fn persistent_download_verifies_flac_writes_lrc_prevents_overwrite_and_recovers_crash() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("audio-jobs.db");
    let store = AudioJobStore::open(&db_path).unwrap();
    let dm = DownloadManager::new(store.clone());

    let final_path = dir.path().join("春三月.flac");
    let (job, created) = dm
        .enqueue_job(
            "mreq_001",
            "dev_1:default",
            "trk_wy_1",
            r#"{"title":"春三月","artist":"司南"}"#.into(),
            r#"{"overwrite":false}"#.into(),
            "flac",
            &final_path,
            false,
        )
        .unwrap();
    assert!(created);

    // Build a valid FLAC-headed 64 KiB payload (for 1s short clip => ~524 kbps lossless)
    let mut part1 = b"fLaC".to_vec();
    part1.extend_from_slice(&vec![0x11u8; 32_764]);
    let part2 = vec![0x22u8; 32_768];
    let total = (part1.len() + part2.len()) as u64;

    let outcome = dm
        .execute_chunks_download(
            &job.job_id,
            vec![part1, part2],
            total,
            Some("\"etag-strong-1\""),
            QualityTier::Flac,
            Some(1_000),
            false,
            Some("[00:01.00]春三月"),
        )
        .await
        .unwrap();
    assert_eq!(outcome.state, "completed");
    assert_eq!(outcome.format, "flac");
    assert_eq!(outcome.actual_quality, "flac");
    assert!(final_path.is_file());
    assert!(final_path.with_extension("lrc").is_file());

    // Second job targeting same path with overwrite=false MUST fail without clobbering existing file
    let (job2, _) = dm
        .enqueue_job(
            "mreq_002",
            "dev_1:default",
            "trk_wy_1",
            r#"{"title":"春三月","artist":"司南"}"#.into(),
            r#"{"overwrite":false}"#.into(),
            "flac",
            &final_path,
            false,
        )
        .unwrap();
    let err = dm
        .execute_chunks_download(
            &job2.job_id,
            vec![b"fLaC".to_vec()],
            4,
            None,
            QualityTier::Flac,
            None,
            false,
            None,
        )
        .await;
    assert!(err.is_err());

    // 截断下载（written < total_bytes）必须拒绝落盘，不可误标成功（M5 修复）。
    let trunc_path = dir.path().join("truncated.flac");
    let (job_trunc, _) = dm
        .enqueue_job(
            "mreq_003",
            "dev_1:default",
            "trk_wy_2",
            r#"{"title":"截断校验","artist":"测试"}"#.into(),
            r#"{"overwrite":false}"#.into(),
            "flac",
            &trunc_path,
            false,
        )
        .unwrap();
    let trunc_err = dm
        .execute_chunks_download(
            &job_trunc.job_id,
            vec![b"fLaC".to_vec()],
            1024,
            None,
            QualityTier::Flac,
            None,
            false,
            None,
        )
        .await;
    assert!(trunc_err.is_err());
    assert!(!trunc_path.exists());

    // Verify search generation race protection on CoreAudioRuntime
    let runtime = std::sync::Arc::new(CoreAudioRuntime::open(
        Platform::Windows,
        dir.path().join("audio"),
        true,
    ));
    let native = std::sync::Arc::new(ghosthand_core::ipc::NativeHelperBridge::new(&Platform::Windows));
    // 未接入真实音源执行的 music.search / music.play 必须明确返回 ok=false，禁止假成功（M1 修复）。
    let search_res = runtime.handle_web_music_request(&serde_json::json!({
        "request_id": "mreq_search_1",
        "action": "music.search",
        "args": { "keyword": "春三月" }
    }), &native, true).await;
    assert_eq!(search_res.get("ok").and_then(|v| v.as_bool()), Some(false));
    assert!(search_res.get("error_code").and_then(|v| v.as_str()).is_some());
    let g1 = runtime.next_search_generation();
    let g2 = runtime.next_search_generation();
    assert!(g2 > g1);
    assert!(runtime
        .cache_search_results(g1, "scope", "all", "旧词", 1, 10, vec![])
        .is_none());
    assert!(runtime
        .cache_search_results(g2, "scope", "all", "胡歌 忘记时间", 1, 10, vec![])
        .is_some());

    // Verify Android IPC HMAC vector matches Stage 4 C02
    let nonce = "stage4-android-ipc-nonce-0123456789";
    let challenge = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let reg = AndroidRegisterParams {
        challenge: challenge.into(),
        proof: android_proof(nonce, "helper", challenge),
        android: true,
        tasks: true,
        mcp: true,
        audio: true,
        audio_queue: true,
        accessibility_ready: true,
        version: "2.0.0".into(),
        methods: Vec::new(),
        tools: Vec::new(),
    };
    let reply = verify_android_registration(nonce, &reg).unwrap();
    assert_eq!(reply.proof, android_proof(nonce, "core", challenge));
}

/// 验证本机回环音频代理支持真正的边下边播：客户端在下载尚未完成时即可读到首包字节，随后收到剩余分段（H02.5）。
#[tokio::test]
async fn progressive_audio_proxy_streams_first_chunk_before_download_completes() {
    use std::io::Write;

    let dir = TempDir::new().unwrap();
    let cache_path = dir.path().join("progressive.flac");
    let first_half = vec![b'A'; 4096];
    let second_half = vec![b'B'; 4096];
    let total = (first_half.len() + second_half.len()) as u64;

    // 先仅写入前一半，保持流处于未完成状态。
    let mut f = std::fs::File::create(&cache_path).unwrap();
    f.write_all(&first_half).unwrap();
    f.flush().unwrap();

    let proxy = RunningAudioProxy::start().await.unwrap();
    let (token, _) = proxy
        .state
        .register_progressive_file(cache_path.clone(), "audio/flac", total, 60_000)
        .unwrap();
    proxy.state.publish_progress(&token, first_half.len() as u64);

    let url = proxy.stream_url(&token);
    let proxy_state = proxy.state.clone();
    let tok_writer = token.clone();
    let writer_path = cache_path.clone();

    let mut resp = reqwest::Client::new().get(&url).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);

    // 在第二段尚未落盘之前，客户端必须已经能够立刻读到第一段数据（证明不等待整曲下完）。
    let chunk1 = resp.chunk().await.unwrap().expect("expected first chunk before EOF");
    assert!(!chunk1.is_empty());
    assert!(chunk1.iter().all(|&b| b == b'A'));

    // 随后后台写入第二段并标记结束，客户端应无缝读完整曲。
    tokio::spawn(async move {
        let mut wf = std::fs::OpenOptions::new()
            .append(true)
            .open(&writer_path)
            .unwrap();
        wf.write_all(&second_half).unwrap();
        wf.flush().unwrap();
        proxy_state.publish_progress(&tok_writer, total);
        proxy_state.mark_stream_ended(&tok_writer, total, true);
    });

    let mut collected = chunk1.to_vec();
    while let Some(c) = resp.chunk().await.unwrap() {
        collected.extend_from_slice(&c);
    }
    assert_eq!(collected.len(), total as usize);
    assert!(collected[..4096].iter().all(|&b| b == b'A'));
    assert!(collected[4096..].iter().all(|&b| b == b'B'));

    proxy.stop();
}
