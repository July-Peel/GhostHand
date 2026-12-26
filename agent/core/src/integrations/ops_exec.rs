//! Core 十类运维操作的真实执行引擎：涵盖日志采集脱敏上传、签名验证热更新、回滚、APK 升级、卸载与原生设备控制（对齐 H02.3）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use flate2::write::GzEncoder;
use flate2::Compression;
use gh_protocol::{now_unix_ms, sha256_hex, Operation, Platform, Release};
use serde_json::{json, Value};

use crate::config::{CoreConfig, CORE_VERSION};
use crate::integrations::ops_models::{
    CoreHealthConfirmSignal, CoreTrialState, CoreVersionsState, DurableOpIntent,
};
use crate::integrations::update::verify_release_signature;
use crate::ipc::NativeHelperBridge;
use crate::transport::connect::{
    build_controller_download_http_client, build_controller_http_client, CORE_DOWNLOAD_TIMEOUT,
};

/// 采集日志原始文本上限（6 MiB），保证压缩后始终远小于服务端 8 MiB 上限。
const MAX_RAW_LOG_BYTES: usize = 6 << 20;

/// 采集指定小时窗口内的本地脱敏日志、gzip 压缩并通过固定 TLS HTTP 客户端换票上传（仅在 HTTP 204 后返回成功）。
pub async fn execute_log_collect(cfg: &CoreConfig, op: &Operation) -> Result<String, String> {
    if !(1..=168).contains(&op.hours) {
        return Err("日志收集时间范围非法（须为 1-168 小时）".into());
    }
    if cfg.device_id.is_empty() || cfg.token.is_empty() {
        return Err("节点凭据未就绪，无法申请日志上传票据".into());
    }

    let raw_jsonl = collect_redacted_logs(cfg, op.hours);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(raw_jsonl.as_bytes())
        .map_err(|e| format!("压缩日志失败：{e}"))?;
    let gz_bytes = encoder
        .finish()
        .map_err(|e| format!("完成日志压缩失败：{e}"))?;
    if gz_bytes.is_empty() || gz_bytes.len() > gh_protocol::MAX_LOG_SIZE {
        return Err("压缩后的日志大小超出协议限制（8 MiB）".into());
    }

    let client = build_controller_http_client(cfg)
        .map_err(|e| format!("构造控制端安全 HTTP 客户端失败：{e}"))?;

    // 1. 申请一次性日志上传票据。
    let ticket_url = format!("{}/api/agent/logs/{}/ticket", cfg.server, op.id);
    let ticket_resp = client
        .post(&ticket_url)
        .header("X-GhostHand-Device", &cfg.device_id)
        .header("X-GhostHand-Token", &cfg.token)
        .send()
        .await
        .map_err(|e| format!("申请日志上传票据失败：{e}"))?;
    if !ticket_resp.status().is_success() {
        return Err(format!(
            "申请日志上传票据被拒绝：HTTP {}",
            ticket_resp.status().as_u16()
        ));
    }
    let ticket_json: Value = ticket_resp
        .json()
        .await
        .map_err(|e| format!("解析日志上传票据失败：{e}"))?;
    let ticket = ticket_json
        .get("ticket")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "控制端未返回有效的一次性日志上传票据".to_owned())?;

    // 2. 携带 Bearer 票据上传 gzip 日志，严格要求 HTTP 204 No Content 才视为上传完成。
    let upload_url = format!("{}/api/agent/logs/{}/upload", cfg.server, op.id);
    let upload_resp = client
        .post(&upload_url)
        .header("Authorization", format!("Bearer {ticket}"))
        .header("Content-Type", "application/gzip")
        .body(gz_bytes.clone())
        .send()
        .await
        .map_err(|e| format!("上传日志压缩包失败：{e}"))?;
    if upload_resp.status().as_u16() != 204 {
        return Err(format!(
            "日志上传未确认（预期 HTTP 204，实际 {}）",
            upload_resp.status().as_u16()
        ));
    }

    Ok(format!("已安全上传脱敏日志（{} 字节）", gz_bytes.len()))
}

/// 验证签名、下载校验核心二进制包并按平台暂存切换（Windows 写入 Launcher `versions/{id}` 与试用状态；Linux 原子替换二进制）。
pub async fn execute_agent_update(
    cfg: &CoreConfig,
    platform: &Platform,
    op: &Operation,
) -> Result<String, String> {
    let release = verify_signed_release(cfg, op, platform, gh_protocol::CORE_UPDATE_COMPONENT)?;
    let bytes = download_and_verify_release_bytes(cfg, release).await?;

    match platform {
        Platform::Windows => {
            let root = resolve_launcher_root();
            let versions_path = root.join("runtime").join("versions.json");
            let mut state = read_core_versions(&versions_path)?;
            if !gh_protocol::is_valid_ulid(&release.id) || !gh_protocol::is_valid_ulid(&op.id)
                || state.trial.is_some() || release.id == state.active {
                return Err("候选版本标识无效、已启用或仍有试用版本。".into());
            }
            let ver_dir = root.join("versions").join(&release.id);
            if ver_dir.ancestors().any(Path::is_symlink) {
                return Err("候选版本路径无效。".into());
            }
            fs::create_dir_all(&ver_dir)
                .map_err(|e| format!("创建候选版本目录失败：{e}"))?;
            let target = ver_dir.join("ghosthand-core.exe");
            atomic_write_file(&target, &bytes)?;

            let old_active = state.active.clone();
            state.previous = old_active.clone();
            state.active = release.id.clone();
            state.lifecycle_state = "staged".into();
            state.trial = Some(CoreTrialState {
                id: op.id.clone(),
                candidate: release.id.clone(),
                rollback: false,
                fallback: old_active,
                deadline: now_unix_ms() + 180_000,
                failures: 0,
            });
            write_core_versions(&versions_path, &state)?;
            Ok(format!(
                "stage=staged: 已验证并暂存候选核心版本 {}，即将重启进入 Launcher 试用校验",
                release.id
            ))
        }
        Platform::Linux => {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取当前 Core 可执行文件路径：{e}"))?;
            let backup_path = linux_previous_backup_path(&exe);
            // 先保存可回滚副本，再按是否处于 systemd/OpenRC 托管选择带健康观察期自动回滚脚本或原子替换。
            if let Ok(current_bytes) = fs::read(&exe) {
                let _ = atomic_write_executable(&backup_path, &current_bytes);
            }
            if let Some(manager) = detect_linux_service_manager() {
                stage_linux_supervised_update(&exe, &op.id, &release.sha256, &bytes, manager)?;
                return Ok(format!(
                    "stage=staged: 已校验并暂存 Linux Core（{}），已由 {} 启动带 120s 健康确认与失败自动回滚的平滑切换",
                    release.id, manager
                ));
            }
            atomic_write_executable(&exe, &bytes)?;
            Ok(format!(
                "stage=staged: 已验证并保留旧版备份后原子替换 Linux Core 二进制（{}），即将重启生效",
                release.id
            ))
        }
        _ => Err("当前平台不支持核心二进制原地热更新".into()),
    }
}

/// 验证签名、下载并校验 Android APK 升级包后，经原生 IPC 交由 Android 客户端触发安装流程。
pub async fn execute_android_apk_update(
    cfg: &CoreConfig,
    platform: &Platform,
    native: &Arc<NativeHelperBridge>,
    op: &Operation,
) -> Result<String, String> {
    if !matches!(platform, Platform::Android) {
        return Err("仅 Android 节点支持 APK 升级操作".into());
    }
    let release = verify_signed_release(cfg, op, platform, gh_protocol::ANDROID_APK_UPDATE_COMPONENT)?;
    if native.snapshot().helper_state != "ready" {
        return Err("Android 原生客户端 IPC 尚未就绪，无法移交 APK 安装".into());
    }
    let bytes = download_and_verify_release_bytes(cfg, release).await?;
    let update_dir = cfg.audio_root.join("updates");
    fs::create_dir_all(&update_dir).map_err(|e| format!("创建 APK 暂存目录失败：{e}"))?;
    let apk_path = update_dir.join(format!("{}.apk", release.id));
    atomic_write_file(&apk_path, &bytes)?;

    let reply = native
        .call_method(
            "apk.update",
            json!({
                "operation_id": op.id,
                "release_id": release.id,
                "version": release.version,
                "sha256": release.sha256,
                "path": apk_path.to_string_lossy(),
            }),
            Duration::from_secs(60),
        )
        .await?;
    let ok = reply.get("ok").and_then(Value::as_bool).unwrap_or(true);
    if !ok {
        return Err(reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Android 客户端拒绝或取消了 APK 安装")
            .to_owned());
    }
    Ok(format!("已验证并移交 Android APK 升级包 {}", release.version))
}

/// 执行版本回滚：Windows 切换 Launcher `versions.json` 至已确认 `previous` 版本；Linux 原子恢复 `.previous` 备份二进制。
pub fn execute_agent_rollback(platform: &Platform, op: &Operation) -> Result<String, String> {
    if matches!(platform, Platform::Linux) {
        let exe = std::env::current_exe()
            .map_err(|e| format!("无法获取当前 Core 可执行文件路径：{e}"))?;
        let backup = linux_previous_backup_path(&exe);
        if !backup.is_file() || backup.ancestors().any(Path::is_symlink) {
            return Err("未发现可回退的 Linux 历史备份版本，保持当前版本运行".into());
        }
        let bytes = fs::read(&backup)
            .map_err(|e| format!("读取 Linux 历史备份二进制失败：{e}"))?;
        atomic_write_executable(&exe, &bytes)?;
        return Ok(format!(
            "stage=rollback_requested: 已原子恢复 Linux 历史版本（op={}），即将重启生效",
            op.id
        ));
    }
    if !matches!(platform, Platform::Windows) {
        return Err("仅 Windows 与 Linux 节点支持版本回滚操作".into());
    }
    let root = resolve_launcher_root();
    let versions_path = root.join("runtime").join("versions.json");
    let mut state = read_core_versions(&versions_path)?;
    if state.trial.is_some() || !gh_protocol::is_valid_ulid(&op.id) {
        return Err("版本试用尚未完成或操作标识无效。".into());
    }
    let target_ver = state.previous.trim().to_owned();
    if target_ver.is_empty() || target_ver == state.active {
        return Err("未发现可回退的已确认历史版本记录，保持当前版本运行".into());
    }
    if target_ver != "base" {
        let bin = root
            .join("versions")
            .join(&target_ver)
            .join("ghosthand-core.exe");
        if !bin.is_file() || bin.ancestors().any(Path::is_symlink) {
            return Err(format!("历史版本 {} 二进制文件已缺失，无法回滚", target_ver));
        }
    }
    let old_active = state.active.clone();
    state.active = target_ver.clone();
    state.previous = old_active.clone();
    state.lifecycle_state = "rollback_requested".into();
    state.trial = Some(CoreTrialState {
        id: op.id.clone(),
        candidate: target_ver.clone(),
        rollback: true,
        fallback: old_active,
        deadline: now_unix_ms() + 180_000,
        failures: 0,
    });
    write_core_versions(&versions_path, &state)?;
    Ok(format!(
        "stage=rollback_requested: 已将活跃版本回滚至 {}，即将重启恢复",
        target_ver
    ))
}

/// 通过原生 IPC 请求重启 Helper 或执行 Android 设备电源操作（`device.reboot`/`wake`/`screen_off`）。
pub async fn execute_native_rpc_op(
    native: &Arc<NativeHelperBridge>,
    method: &str,
    op_id: &str,
) -> Result<String, String> {
    if native.snapshot().helper_state != "ready" {
        return Err("原生 Helper/APK 客户端尚未注册就绪，无法执行该操作".into());
    }
    let res = native
        .call_method(
            method,
            json!({ "operation_id": op_id }),
            Duration::from_secs(15),
        )
        .await?;
    if res.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(res
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("原生客户端拒绝了该运维操作")
            .to_owned());
    }
    Ok(res
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or("原生客户端已确认执行该运维操作")
        .to_owned())
}

/// 在发送重启、升级、回滚或卸载 ACK 之前原子落盘本地持久化操作意图 `runtime/op_intent.json`。
pub fn write_durable_op_intent(op_id: &str, kind: &str, stage: &str) -> Result<PathBuf, String> {
    let path = resolve_launcher_root().join("runtime").join("op_intent.json");
    let intent = DurableOpIntent {
        operation_id: op_id.to_owned(),
        kind: kind.to_owned(),
        stage: stage.to_owned(),
        created_at: now_unix_ms(),
    };
    let raw = serde_json::to_vec_pretty(&intent)
        .map_err(|e| format!("序列化持久化操作意图失败：{e}"))?;
    atomic_write_file(&path, &raw)?;
    Ok(path)
}

/// 清理已执行完毕的本地持久化操作意图文件 `runtime/op_intent.json`。
pub fn clear_durable_op_intent() {
    let path = resolve_launcher_root().join("runtime").join("op_intent.json");
    let _ = fs::remove_file(&path);
}

/// A successful handshake is only one part of a Windows trial. Wait for the
/// supervisor to commit the result for this exact process version. Never infer
/// confirmation from the presence of the candidate directory or health file.
pub async fn confirmed_core_outcome(
    platform: &Platform,
    expected: &str,
    running_sha256: &str,
    fresh: bool,
) -> Option<gh_protocol::OperationOutcome> {
    let matched = gh_protocol::is_valid_ulid(expected);
    if *platform == Platform::Linux && matched {
        let exe = std::env::current_exe().ok()?;
        if let Err(err) = mark_linux_update_ready(exe.parent()?, expected, running_sha256) {
            tracing::warn!(error = %err, "Linux Core update confirmation failed");
            return Some(gh_protocol::OperationOutcome {
                id: expected.to_owned(),
                success: false,
                detail: format!("Linux Core 未能确认升级，监控脚本将尝试回滚：{err}"),
            });
        }
        return Some(gh_protocol::OperationOutcome {
            id: expected.to_owned(),
            success: true,
            detail: "stage=confirmed: 新进程已连接，运行中的 Core 摘要与目标版本一致。".into(),
        });
    }
    if *platform != Platform::Windows { return None; }
    let version = std::env::var("GH_ACTIVE_VERSION").ok()?;
    let path = resolve_launcher_root().join("runtime").join("versions.json");
    let mut trial_id = None;
    for _ in 0..=185 {
        let file = path.clone();
        let state = tokio::task::spawn_blocking(move || read_core_versions(&file))
            .await.ok()?.ok()?;
        if state.active != version { return None; }
        if let Some(trial) = state.trial {
            if state.lifecycle_state != "trial_running"
                || (trial.deadline > 0 && trial.deadline <= now_unix_ms())
                || trial_id.as_ref().is_some_and(|id| id != &trial.id)
                || (!trial.rollback && trial.id != expected)
            {
                return None;
            }
            trial_id = Some(trial.id);
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let outcome = state.outcomes.last()?;
        if !gh_protocol::is_valid_ulid(&outcome.id)
            || trial_id.as_ref().is_some_and(|id| id != &outcome.id)
            || (matched && outcome.id != expected)
            || (!matched && !fresh && trial_id.is_none())
        {
            return None;
        }
        let detail = match (state.lifecycle_state.as_str(), outcome.success) {
            ("confirmed", true) => "stage=confirmed: Launcher 已确认 Core 健康检查和稳定观察期通过。",
            ("rolled_back", false) => "stage=rolled_back: 试用未通过，Launcher 已恢复原版本。",
            _ => return None,
        };
        return Some(gh_protocol::OperationOutcome {
            id: outcome.id.clone(), success: outcome.success, detail: detail.into(),
        });
    }
    None
}

/// 在完成配置加载与控制端 `welcome` 握手后原子写入健康确认信号 `runtime/health_confirm.json`，供 Launcher 确认试用版本。
pub fn write_core_health_confirm(core_sha256: &str) {
    if core_sha256.len() != 64 || !core_sha256.bytes().all(|v| v.is_ascii_hexdigit()) { return; }
    let root = resolve_launcher_root();
    let path = root.join("runtime").join("health_confirm.json");
    let active_version = std::env::var("GH_ACTIVE_VERSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "base".to_owned());
    if active_version != "base" && !gh_protocol::is_valid_ulid(&active_version) { return; }
    let probe = path.with_extension(format!("{}.probe", gh_protocol::new_id()));
    let nonce = gh_protocol::new_id();
    if atomic_write_file(&probe, nonce.as_bytes()).is_err() { return; }
    let readable = fs::read(&probe).is_ok_and(|bytes| bytes == nonce.as_bytes());
    if fs::remove_file(&probe).is_err() || !readable {
        tracing::warn!("launcher runtime directory failed read/write check");
        return;
    }
    let signal = CoreHealthConfirmSignal {
        active_version,
        core_version: CORE_VERSION.to_owned(),
        core_sha256: core_sha256.to_owned(),
        pid: std::process::id(),
        confirmed_at: now_unix_ms(),
        ws_welcomed: true,
        storage_ok: true,
        config_ok: true,
    };
    if let Ok(raw) = serde_json::to_vec_pretty(&signal) {
        if let Err(err) = atomic_write_file(&path, &raw) {
            tracing::debug!(error = %err, "skipped writing runtime/health_confirm.json");
        }
    }
}

/// 在已向控制端发送 ACK 之后执行平台服务卸载与残留清理（仅服务模式下调用）。
pub fn run_post_ack_uninstall(platform: &Platform) {
    match platform {
        Platform::Linux => {
            if let Err(err) = crate::platform::linux::uninstall_linux_service() {
                tracing::warn!(error = %err, "linux service uninstall failed");
            }
            if let Ok(exe) = std::env::current_exe() {
                let _ = fs::remove_file(linux_previous_backup_path(&exe));
                if let Some(parent) = exe.parent() {
                    let _ = fs::remove_dir_all(parent.join(".gh-update-stage"));
                }
            }
        }
        Platform::Windows => {
            // 1. 停止并移除系统服务注册。
            for service in ["GhostHandSvc", "GhostHandAgent"] {
                let _ = std::process::Command::new("sc.exe")
                    .args(["stop", service])
                    .status();
                let _ = std::process::Command::new("sc.exe")
                    .args(["delete", service])
                    .status();
            }
            // 2. 清理 Chrome / Edge Native Messaging 扩展宿主注册表键。
            for reg_key in [
                r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.ghosthand.nativemessage",
                r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.ghosthand.nativemessage",
            ] {
                let _ = std::process::Command::new("reg.exe")
                    .args(["delete", reg_key, "/f"])
                    .status();
            }
            // 3. 终止关联辅助进程（保留当前 Core 进程直至退出收尾）。
            for img in ["GhostHand.Helper.exe", "wfreerdp.exe"] {
                let _ = std::process::Command::new("taskkill.exe")
                    .args(["/F", "/T", "/IM", img])
                    .status();
            }
            // 4. 清理运行态与日志、临时文件（严禁跟随符号链接/重解析点）。
            let root = resolve_launcher_root();
            for sub in ["runtime", "logs"] {
                let dir = root.join(sub);
                if dir.exists() && !dir.ancestors().any(Path::is_symlink) && !dir.is_symlink() {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
            let temp_gh = std::env::temp_dir().join("GhostHand");
            if temp_gh.exists() && !temp_gh.is_symlink() {
                let _ = fs::remove_dir_all(&temp_gh);
            }
        }
        Platform::Android => {
            for path in [
                Path::new("/data/adb/ghosthand/tmp"),
                Path::new("/data/adb/ghosthand/runtime/op_intent.json"),
            ] {
                if path.is_dir() && !path.is_symlink() {
                    let _ = fs::remove_dir_all(path);
                } else if path.is_file() && !path.is_symlink() {
                    let _ = fs::remove_file(path);
                }
            }
        }
        _ => {}
    }
}

/// 返回 Linux Core 二进制同目录下的上一版本回滚备份路径。
fn linux_previous_backup_path(exe: &Path) -> PathBuf {
    let name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ghosthand-core");
    exe.with_file_name(format!("{name}.previous"))
}

/// 检测 Linux 宿主是否存在可托管的 `systemd` 或 `OpenRC` 服务管理器。
fn detect_linux_service_manager() -> Option<&'static str> {
    if Path::new("/run/systemd/system").exists()
        && Path::new("/etc/systemd/system/ghosthand-core.service").exists()
    {
        return Some("systemd");
    }
    if Path::new("/etc/init.d/ghosthand-core").exists() {
        return Some("openrc");
    }
    None
}

/// 在 Linux 上落盘候选二进制与带 120s 健康确认自动回滚脚本（对齐 Go `update_linux.sh`）并后台拉起。
fn stage_linux_supervised_update(
    exe: &Path,
    operation_id: &str,
    expected_sha256: &str,
    bytes: &[u8],
    manager: &str,
) -> Result<(), String> {
    let parent = exe
        .parent()
        .ok_or_else(|| "无法推导 Linux Core 所在目录".to_owned())?;
    let stage = linux_update_dir(parent, operation_id);
    if stage.ancestors().any(Path::is_symlink) {
        return Err("更新暂存路径包含非法符号链接".into());
    }
    fs::create_dir(&stage).map_err(|e| format!("创建 Linux 更新暂存目录失败：{e}"))?;
    atomic_write_file(&stage.join("expected"), expected_sha256.as_bytes())?;
    let candidate = stage.join("ghosthand-core");
    atomic_write_executable(&candidate, bytes)?;
    let apply_script = stage.join("apply.sh");
    let script_body = r#"#!/bin/sh
set -eu
manager=$1
core=$2
stage=$3
candidate="$stage/ghosthand-core"
backup="$stage/previous"
stopping=0
replaced=0
service_action() {
    if [ "$manager" = systemd ]; then
        systemctl "$1" ghosthand-core.service
    else
        rc-service ghosthand-core "$1"
    fi
}
finish() {
    status=$?
    trap - EXIT HUP INT TERM
    if [ "$status" -ne 0 ] && [ "$stopping" -eq 1 ]; then
        if [ "$replaced" -eq 1 ]; then
            service_action stop || true
            if [ -f "$stage/ready" ]; then
                status=0
            else
                mv -f "$backup" "$core" || exit "$status"
            fi
        fi
        service_action start || exit 1
    fi
    rm -f "$candidate" "$backup" "$stage/expected" "$stage/ready" "$stage/apply.sh"
    rmdir "$stage" 2>/dev/null || true
    exit "$status"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM
cp -f "$core" "$backup"
stopping=1
service_action stop
mv -f "$candidate" "$core"
chmod 0755 "$core"
replaced=1
service_action start
count=0
while [ "$count" -lt 120 ]; do
    [ ! -f "$stage/ready" ] || exit 0
    count=$((count + 1))
    sleep 1
done
[ -f "$stage/ready" ]
"#;
    atomic_write_executable(&apply_script, script_body.as_bytes())?;
    // systemctl stop kills every process in the service cgroup, including a direct child.
    let mut worker = if manager == "systemd" {
        let mut cmd = std::process::Command::new("systemd-run");
        cmd.args(["--quiet", "--collect", "--property=RuntimeMaxSec=5min", "--", "/bin/sh"]);
        cmd
    } else {
        std::process::Command::new("/bin/sh")
    };
    let mut child = worker
        .arg(&apply_script)
        .arg(manager)
        .arg(exe)
        .arg(&stage)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 Linux 监控更新脚本失败：{e}"))?;
    if manager == "systemd" && !child.wait().map_err(|e| e.to_string())?.success() {
        return Err("systemd 未能启动 Linux 更新监控服务。".into());
    }
    Ok(())
}

// Shared with the Go 0.4.x updater. The operation ID is distinct from the release ID.
fn linux_update_dir(parent: &Path, operation_id: &str) -> PathBuf {
    parent.join(format!(".ghosthand-core-update-{operation_id}"))
}

fn mark_linux_update_ready(parent: &Path, operation_id: &str, running_sha256: &str) -> Result<(), String> {
    let stage = linux_update_dir(parent, operation_id);
    if stage.is_symlink() || stage.join("expected").is_symlink() {
        return Err("更新暂存路径包含非法符号链接".into());
    }
    if !stage.try_exists().map_err(|e| e.to_string())? {
        // A manual replacement or an already cleaned-up trial has no waiting supervisor.
        return Ok(());
    }
    let expected = fs::read_to_string(stage.join("expected")).map_err(|e| e.to_string())?;
    if expected != running_sha256 || expected.len() != 64 {
        return Err("运行中的 Core 摘要与暂存记录不匹配".into());
    }
    atomic_write_file(&stage.join("ready"), b"ready\n")
}

#[cfg(test)]
#[test]
fn linux_update_only_confirms_the_matching_go_trial() {
    let root = tempfile::tempdir().unwrap();
    let id = gh_protocol::new_id();
    let stage = root.path().join(format!(".ghosthand-core-update-{id}"));
    let other = linux_update_dir(root.path(), &gh_protocol::new_id());
    let digest = "a".repeat(64);
    for dir in [&stage, &other] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("expected"), &digest).unwrap();
    }
    assert!(mark_linux_update_ready(root.path(), &id, &"b".repeat(64)).is_err());
    assert!(!stage.join("ready").exists());
    mark_linux_update_ready(root.path(), &id, &digest).unwrap();
    assert!(stage.join("ready").is_file());
    assert!(!other.join("ready").exists());
}

/// 校验运维指令附带的发行清单与 Ed25519 签名。
fn verify_signed_release<'a>(cfg: &CoreConfig, op: &'a Operation, platform: &Platform, component: &str) -> Result<&'a Release, String> {
    let release = op
        .release
        .as_ref()
        .ok_or_else(|| "更新指令缺少签名发行清单".to_owned())?;
    if !gh_protocol::is_valid_ulid(&op.id) || !gh_protocol::is_valid_ulid(&release.id)
        || &release.platform != platform || release.arch != crate::identity::current_goarch()
        || release.component != component || release.version.trim().is_empty()
        || !(1..=gh_protocol::MAX_CORE_UPDATE_SIZE as i64).contains(&release.size)
        || release.sha256.len() != 64 || !release.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("更新清单标识、目标平台、组件或文件信息不符合要求。".into());
    }
    if cfg.update_key.trim().is_empty() {
        return Err("节点未保存控制端更新公钥，拒绝执行更新".into());
    }
    verify_release_signature(&cfg.update_key, release)
        .map_err(|err| format!("更新包 Ed25519 签名验证失败，已保留原版本：{err}"))?;
    Ok(release)
}

/// 通过安全固定 TLS 客户端下载发行包（支持 HTTP Range 断点续传与自动重试），并逐字节校验 SHA-256 摘要与大小。
async fn download_and_verify_release_bytes(
    cfg: &CoreConfig,
    release: &Release,
) -> Result<Vec<u8>, String> {
    let client = build_controller_download_http_client(cfg, CORE_DOWNLOAD_TIMEOUT)
        .map_err(|e| format!("构造控制端安全 HTTP 客户端失败：{e}"))?;
    let url = format!("{}/api/agent/core-updates/{}", cfg.server, release.id);
    let total = release.size as usize;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(total)
        .map_err(|_| "更新包缓冲区分配失败。")?;

    let deadline = tokio::time::Instant::now() + CORE_DOWNLOAD_TIMEOUT;
    let mut consecutive_failures: u32 = 0;
    let mut last_error = String::new();

    while bytes.len() < total {
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err(format!(
                "下载更新包超时（已接收 {}/{} 字节）：{}",
                bytes.len(),
                total,
                if last_error.is_empty() { "超过 20 分钟限制" } else { &last_error }
            ));
        };
        if remaining.is_zero() {
            return Err(format!(
                "下载更新包超时（已接收 {}/{} 字节）",
                bytes.len(),
                total
            ));
        }

        let offset = bytes.len();
        let mut req = client
            .get(&url)
            .header("X-GhostHand-Device", &cfg.device_id)
            .header("X-GhostHand-Token", &cfg.token)
            .timeout(remaining);
        if offset > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }

        let mut resp = match req.send().await {
            Ok(resp) => resp,
            Err(e) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                last_error = format!("下载更新包失败：{e}");
                let backoff = Duration::from_secs((2u64 << consecutive_failures.min(4)).min(30));
                tracing::warn!(
                    downloaded = bytes.len(),
                    total,
                    backoff_secs = backoff.as_secs(),
                    error = %e,
                    "core update request failed; retrying"
                );
                let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
                    return Err(format!("{last_error}（已接收 {}/{} 字节）", bytes.len(), total));
                };
                if rem <= Duration::from_millis(500) {
                    return Err(format!("{last_error}（已接收 {}/{} 字节）", bytes.len(), total));
                }
                tokio::time::sleep(backoff.min(rem)).await;
                continue;
            }
        };

        let status = resp.status();
        match status {
            reqwest::StatusCode::OK => {
                if offset > 0 {
                    // 旧版控制端不支持 Range 时回退为从头接收。
                    bytes.clear();
                }
                if resp.content_length().is_some_and(|size| size != release.size as u64) {
                    return Err("更新包声明长度与签名清单不符。".into());
                }
            }
            reqwest::StatusCode::PARTIAL_CONTENT if offset > 0 => {
                let valid_range = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|cr| {
                        cr.starts_with(&format!("bytes {offset}-"))
                            && cr.ends_with(&format!("/{total}"))
                    });
                if !valid_range {
                    return Err("更新包断点续传区间与签名清单不符。".into());
                }
            }
            s if s == reqwest::StatusCode::REQUEST_TIMEOUT
                || s == reqwest::StatusCode::TOO_MANY_REQUESTS
                || s.is_server_error() =>
            {
                consecutive_failures = consecutive_failures.saturating_add(1);
                last_error = format!("下载更新包失败：HTTP {}", s.as_u16());
                let backoff = Duration::from_secs((2u64 << consecutive_failures.min(4)).min(30));
                tracing::warn!(
                    downloaded = bytes.len(),
                    total,
                    status = s.as_u16(),
                    backoff_secs = backoff.as_secs(),
                    "core update HTTP error; retrying"
                );
                let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
                    return Err(last_error);
                };
                if rem <= Duration::from_millis(500) {
                    return Err(last_error);
                }
                tokio::time::sleep(backoff.min(rem)).await;
                continue;
            }
            s => {
                return Err(format!("下载更新包失败：HTTP {}", s.as_u16()));
            }
        }

        let before = bytes.len();
        let mut chunk_err: Option<String> = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if chunk.len() > total - bytes.len() {
                        return Err("更新包数据超过签名清单指定的大小。".into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    chunk_err = Some(format!("读取更新包失败：{e}"));
                    break;
                }
            }
        }

        if bytes.len() == total {
            break;
        }

        if bytes.len() > before {
            consecutive_failures = 0;
        } else {
            consecutive_failures = consecutive_failures.saturating_add(1);
        }
        last_error = chunk_err.unwrap_or_else(|| {
            format!("更新包传输提前中断（已接收 {}/{} 字节）", bytes.len(), total)
        });
        let backoff = Duration::from_secs((2u64 << consecutive_failures.min(4)).min(30));
        tracing::warn!(
            downloaded = bytes.len(),
            total,
            backoff_secs = backoff.as_secs(),
            error = %last_error,
            "core update stream interrupted; resuming via HTTP Range"
        );
        let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err(format!("{last_error}（已超时，进度 {}/{} 字节）", bytes.len(), total));
        };
        if rem <= Duration::from_millis(500) {
            return Err(format!("{last_error}（已超时，进度 {}/{} 字节）", bytes.len(), total));
        }
        tokio::time::sleep(backoff.min(rem)).await;
    }

    if bytes.len() as i64 != release.size {
        return Err(format!(
            "更新包大小不匹配（预期 {}，实际 {}）",
            release.size,
            bytes.len()
        ));
    }
    let actual_sha = sha256_hex(&bytes);
    if !actual_sha.eq_ignore_ascii_case(&release.sha256) {
        return Err("更新包 SHA-256 摘要校验失败，已丢弃损坏文件".into());
    }
    Ok(bytes)
}

/// 收集指定小时窗口内的本地脱敏诊断日志行（若本地目录无文件则输出结构化节点诊断快照行）。
fn collect_redacted_logs(cfg: &CoreConfig, hours: i32) -> String {
    let mut out = String::new();
    let header = json!({
        "ts": now_unix_ms(),
        "level": "info",
        "event": "log.collect",
        "agent_version": CORE_VERSION,
        "device_id": cfg.device_id,
        "hours": hours,
        "service_mode": cfg.service_mode,
    });
    out.push_str(&header.to_string());
    out.push('\n');

    let log_dir = std::env::var("GH_LOG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_launcher_root().join("logs"));
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs((hours as u64) * 3600))
        .unwrap_or(SystemTime::UNIX_EPOCH);

    if let Ok(entries) = fs::read_dir(&log_dir) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() {
                    return None;
                }
                let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                if !matches!(ext, "log" | "jsonl" | "txt") {
                    return None;
                }
                let modified = e.metadata().ok()?.modified().ok()?;
                (modified >= cutoff).then_some(p)
            })
            .collect();
        files.sort();
        for path in files {
            if out.len() >= MAX_RAW_LOG_BYTES {
                break;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                for line in text.lines() {
                    if out.len() >= MAX_RAW_LOG_BYTES {
                        break;
                    }
                    let safe = redact_sensitive_line(line);
                    out.push_str(&safe);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// 对日志行中的明文令牌、密码和 Authorization 头部执行强制脱敏，避免凭据泄露。
pub fn redact_sensitive_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("bearer ")
        || lower.contains("x-ghosthand-token")
        || lower.contains("\"token\"")
        || lower.contains("\"password\"")
        || lower.contains("secret")
    {
        return json!({
            "redacted": true,
            "reason": "sensitive_credential_filtered",
            "len": line.len()
        })
        .to_string();
    }
    line.to_owned()
}

/// 推导 Launcher 数据根目录（优先 `GH_LAUNCHER_ROOT`，Windows 回退 `%ProgramData%\GhostHand`）。
fn resolve_launcher_root() -> PathBuf {
    if let Ok(v) = std::env::var("GH_LAUNCHER_ROOT") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    if cfg!(target_os = "windows") {
        let pd = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_owned());
        PathBuf::from(pd).join("GhostHand")
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("/var/lib/ghosthand"))
    }
}

/// 读取 Launcher `versions.json`（文件不存在时返回默认 `base` 状态，损坏时明确报错绝不覆盖）。
fn read_core_versions(path: &Path) -> Result<CoreVersionsState, String> {
    match fs::read(path) {
        Ok(bytes) => {
            let state: CoreVersionsState = serde_json::from_slice(&bytes)
                .map_err(|e| format!("versions.json 已损坏，拒绝覆盖：{e}"))?;
            let valid = |v: &str| v == "base" || gh_protocol::is_valid_ulid(v);
            if !valid(&state.active) || (!state.previous.is_empty() && !valid(&state.previous))
                || state.trial.as_ref().is_some_and(|t|
                    !gh_protocol::is_valid_ulid(&t.id) || !valid(&t.fallback) || t.fallback == state.active
                    || (!t.candidate.is_empty() && t.candidate != state.active) || t.deadline < 0) {
                return Err("版本状态无效，拒绝覆盖。".into());
            }
            Ok(state)
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CoreVersionsState {
            active: "base".into(),
            previous: String::new(),
            lifecycle_state: "confirmed".into(),
            trial: None,
            outcomes: Vec::new(),
        }),
        Err(e) => Err(format!("读取 versions.json 失败：{e}")),
    }
}

/// 原子写入 Launcher `versions.json`（先写同目录临时文件再替换）。
fn write_core_versions(path: &Path, state: &CoreVersionsState) -> Result<(), String> {
    let raw = serde_json::to_vec_pretty(state)
        .map_err(|e| format!("序列化 versions.json 失败：{e}"))?;
    atomic_write_file(path, &raw)
}

/// 通过同目录唯一临时文件与重命名原子落盘普通文件。
fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败：{e}"))?;
    }
    let tmp = target.with_extension(format!("tmp.{}", gh_protocol::new_id()));
    let result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)?;
        #[cfg(unix)]
        if let Some(dir) = target.parent() { fs::File::open(dir)?.sync_all()?; }
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(&tmp); }
    result.map_err(|e| format!("原子写入失败：{e}"))
}

/// 在 Unix 平台上写入可执行权限后原子替换目标二进制。
fn atomic_write_executable(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败：{e}"))?;
    }
    let tmp = target.with_extension(format!("tmp.{}", gh_protocol::new_id()));
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时二进制失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
    }
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("原子替换二进制失败：{err}"));
    }
    Ok(())
}
