//! Android update operations are run by the module Core, independent of APK IPC.
use super::ops_exec::atomic_write_file;
use crate::platform::android::{ANDROID_DIR, ANDROID_PACKAGE};
use gh_protocol::{file_sha256_hex, is_valid_ulid, OperationOutcome};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const PM: &str = "/system/bin/pm";

async fn run(mut cmd: Command, input: Option<&[u8]>, seconds: u64) -> Result<String, String> {
    let program = cmd.as_std().get_program().to_string_lossy().into_owned();
    timeout(Duration::from_secs(seconds), async {
        let mut child = cmd
            .kill_on_drop(true)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{program} 启动失败：{e}"))?;
        let stdin = child.stdin.take();
        // Drain both outputs even if PackageManager rejects the stream early.
        let (sent, result) = tokio::join!(
            async move {
                if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                    pipe.write_all(bytes).await?;
                }
                Ok::<(), std::io::Error>(())
            },
            child.wait_with_output()
        );
        let out = result.map_err(|e| format!("{program} 执行失败：{e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() || sent.is_err() {
            let reason = format!("{} {}", String::from_utf8_lossy(&out.stderr), text);
            return Err(format!(
                "{program} 执行失败 ({})：{}",
                out.status,
                reason.trim().chars().take(400).collect::<String>()
            ));
        }
        Ok(text)
    })
    .await
    .map_err(|_| format!("{program} 执行超过 {seconds} 秒，未能确认结果"))?
}

fn base_apk(paths: &str) -> Result<&Path, String> {
    let mut bases = paths
        .lines()
        .filter_map(|line| line.trim().strip_prefix("package:"))
        .filter(|s| {
            s.starts_with('/') && s.ends_with("/base.apk") && !s.split('/').any(|p| p == "..")
        });
    let base = bases
        .next()
        .ok_or("未找到用户 0 已安装的 GhostHand base.apk")?;
    if bases.next().is_some() {
        return Err("GhostHand 的 base.apk 路径不唯一".into());
    }
    Ok(Path::new(base))
}

pub(super) async fn installed_apk() -> Result<String, String> {
    let mut cmd = Command::new(PM);
    cmd.args(["path", "--user", "0", ANDROID_PACKAGE]);
    let paths = run(cmd, None, 15).await?;
    let path = base_apk(&paths)?.to_owned();
    tokio::task::spawn_blocking(move || file_sha256_hex(&path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("读取已安装的 APK 失败：{e}"))
}

fn apk_version(info: &str) -> Result<(&str, &str), String> {
    let field = |key: &str| {
        info.lines()
            .find_map(|line| line.trim().strip_prefix(key)?.split_whitespace().next())
    };
    let name = field("versionName=").ok_or("无法确认 APK 版本名")?;
    let code = field("versionCode=")
        .filter(|s| s.parse::<u64>().is_ok())
        .ok_or("无法确认 APK 版本号")?;
    Ok((name, code))
}

pub(super) async fn apk_receipt(sha: &str) -> Result<String, String> {
    let mut cmd = Command::new("/system/bin/dumpsys");
    cmd.args(["package", ANDROID_PACKAGE]);
    let info = run(cmd, None, 15).await?;
    let (version, code) = apk_version(&info)?;
    Ok(format!(
        "stage=confirmed: 已核实 {ANDROID_PACKAGE} {version} ({code})，SHA-256 {sha}"
    ))
}

pub(super) async fn install_apk(bytes: &[u8], sha: &str) -> Result<String, String> {
    let mut cmd = Command::new(PM);
    cmd.args([
        "install",
        "--user",
        "0",
        "-r",
        "--pkg",
        ANDROID_PACKAGE,
        "-S",
        &bytes.len().to_string(),
    ]);
    let result = run(cmd, Some(bytes), 180).await?;
    if !result.lines().any(|line| line.trim() == "Success") {
        return Err(format!(
            "包管理器未确认安装：{}",
            result.chars().take(400).collect::<String>()
        ));
    }
    let installed = installed_apk().await?;
    if installed != sha {
        return Err(format!("安装后 APK 摘要与目标不一致，实际为 {installed}"));
    }
    apk_receipt(sha).await
}

pub(super) async fn stage_core(id: &str, sha: &str, bytes: &[u8]) -> Result<String, String> {
    if !is_valid_ulid(id) {
        return Err("Core 升级操作 ID 无效".into());
    }
    let root = Path::new(ANDROID_DIR);
    let stage = root.join(format!("bin/.ghosthand-core-update-{id}"));
    let trial = root.join("run/core-trial");
    if trial.exists() {
        return Err("上一版 Android Core 仍在试运行".into());
    }
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(&stage)
        .map_err(|e| format!("无法创建独立的 Core 暂存目录：{e}"))?;
    let candidate = stage.join("ghosthand-core");
    let result = async {
        atomic_write_file(&stage.join("expected"), sha.as_bytes())?;
        atomic_write_file(&candidate, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let mut cmd = Command::new("/system/bin/sh");
        cmd.arg(root.join("module/service.sh"))
            .arg("--apply-update")
            .arg(&stage)
            .arg(std::process::id().to_string())
            .arg("--defer-restart");
        run(cmd, None, 60).await?;
        if !matches_trial(root, &stage, sha) || candidate.exists() {
            return Err("模块未确认 Core 试运行，请检查模块版本及守护进程".to_string());
        }
        Ok(())
    }
    .await;
    if let Err(err) = result {
        // Never remove the watchdog's state if the updater timed out during the switch.
        if !trial.exists() {
            let _ = fs::remove_dir_all(&stage);
            return Err(err);
        }
        if !matches_trial(root, &stage, sha)
            || file_sha256_hex(&root.join("bin/ghosthand-core"))
                .ok()
                .as_deref()
                != Some(sha)
        {
            return Err(err);
        }
    }
    // Timed bridge across process exit and the new process's first Hello.
    let _ = crate::platform::android::acquire_wake_lock("ghosthand_trial", Duration::from_secs(45));
    Ok("stage=staged: Android Core 已通过自检并保留旧版，等待新进程重连确认。".into())
}

fn matches_trial(root: &Path, stage: &Path, sha: &str) -> bool {
    !stage.is_symlink()
        && !stage.join("expected").is_symlink()
        && fs::read_to_string(root.join("run/core-trial"))
            .is_ok_and(|s| Path::new(s.trim_end()) == stage)
        && fs::read_to_string(stage.join("expected")).is_ok_and(|s| s.trim_end() == sha)
}

pub(super) fn confirm_core(
    root: &Path,
    expected: &str,
    running: &str,
    fresh: bool,
) -> Option<OperationOutcome> {
    if running.len() != 64 || !running.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let record = fs::read_to_string(root.join("run/core-record")).ok()?;
    let fields = record.split_whitespace().collect::<Vec<_>>();
    let [id, target, previous] = fields.as_slice() else {
        return None;
    };
    let id = *id;
    if !is_valid_ulid(id) || target == previous {
        return None;
    }
    let trial = root.join("run/core-trial");
    if fresh
        && expected.is_empty()
        && !trial.exists()
        && *previous == running
        && fs::read_to_string(root.join("run/core-rollback")).is_ok_and(|s| s.trim_end() == id)
    {
        return Some(OperationOutcome {
            id: id.into(),
            success: false,
            detail: "stage=rolled_back: Android Core 未通过试运行，已恢复旧版并重连。".into(),
        });
    }
    if expected != id || *target != running || root.join("run/core-rollback").exists() {
        return None;
    }
    // A reconnect may repeat a confirmation after the watcher removed the stage.
    if trial.exists() {
        let stage = root.join(format!("bin/.ghosthand-core-update-{id}"));
        if !matches_trial(root, &stage, running) {
            return None;
        }
        let ready = stage.join("ready");
        // The watchdog atomically links a nonempty timeout marker at the same path.
        match fs::File::create_new(&ready) {
            Ok(_) => (),
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && !ready.is_symlink()
                    && ready.metadata().is_ok_and(|m| m.is_file() && m.len() == 0) =>
            {
                ()
            }
            Err(e) => {
                tracing::warn!(%e,"Android Core trial confirmation declined");
                return None;
            }
        }
    }
    Some(OperationOutcome {
        id: id.into(),
        success: true,
        detail: format!(
            "stage=confirmed: Android Core {} 已重连，SHA-256 {running}",
            crate::config::CORE_VERSION
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn identical_core_still_requires_a_signed_manifest_and_never_restarts() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use ed25519_dalek::{Signer, SigningKey};
        use gh_protocol::{MessageType, Operation, Platform, Release};
        let signing = SigningKey::from_bytes(&[7; 32]);
        let cfg: crate::config::CoreConfig = serde_json::from_value(serde_json::json!({
            "server":"http://127.0.0.1:1", "key":"test", "service_mode":true,
            "update_key":URL_SAFE_NO_PAD.encode(signing.verifying_key().as_bytes())
        }))
        .unwrap();
        let sha = crate::transport::current_core_sha256();
        let mut release = Release {
            id: gh_protocol::new_id(),
            version: sha.clone(),
            platform: Platform::Android,
            arch: crate::identity::current_goarch().into(),
            component: gh_protocol::CORE_UPDATE_COMPONENT.into(),
            size: std::env::current_exe().unwrap().metadata().unwrap().len() as i64,
            sha256: sha,
            signature: String::new(),
        };
        release.signature =
            URL_SAFE_NO_PAD.encode(signing.sign(&release.signed_bytes()).to_bytes());
        let mut op = Operation {
            id: gh_protocol::new_id(),
            hours: 0,
            release: Some(release),
        };
        let bridge = std::sync::Arc::new(crate::ipc::NativeHelperBridge::new(&Platform::Android));
        let execute = |op| {
            crate::integrations::handle_core_operation(
                &cfg,
                &Platform::Android,
                &bridge,
                MessageType::AgentUpdate,
                op,
            )
        };
        let result = execute(op.clone()).await;
        assert!(result.outcome.success && result.outcome.detail.starts_with("stage=confirmed:"));
        assert!(!result.request_process_restart);
        op.release.as_mut().unwrap().version.push('x');
        let invalid = execute(op).await;
        assert!(!invalid.outcome.success && invalid.outcome.detail.contains("Ed25519"));
        assert!(!invalid.request_process_restart);
    }

    #[test]
    fn package_manager_output_must_identify_one_base_and_a_version() {
        assert_eq!(
            base_apk("package:/data/app/p/base.apk\npackage:/data/app/p/split.apk\n").unwrap(),
            Path::new("/data/app/p/base.apk")
        );
        for invalid in [
            "",
            "package:relative/base.apk",
            "package:/../base.apk",
            "package:/a/base.apk\npackage:/b/base.apk",
        ] {
            assert!(base_apk(invalid).is_err());
        }
        assert_eq!(
            apk_version("    versionCode=2006 minSdk=28\n    versionName=2.0.6\n").unwrap(),
            ("2.0.6", "2006")
        );
        assert!(apk_version("versionCode=unknown\nversionName=2").is_err());
        assert!(apk_version("versionCode=2006").is_err());
    }

    fn fixture() -> (tempfile::TempDir, String, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = gh_protocol::new_id();
        let stage = root.join(format!("bin/.ghosthand-core-update-{id}"));
        fs::create_dir_all(&stage).unwrap();
        fs::create_dir(root.join("run")).unwrap();
        fs::write(
            root.join("run/core-trial"),
            format!("{}\n", stage.display()),
        )
        .unwrap();
        fs::write(
            root.join("run/core-record"),
            format!("{id} {} {}\n", "a".repeat(64), "b".repeat(64)),
        )
        .unwrap();
        fs::write(stage.join("expected"), "a".repeat(64)).unwrap();
        (dir, id, stage)
    }

    #[test]
    fn trial_requires_the_matching_operation_directory_and_running_image() {
        let (dir, id, stage) = fixture();
        let root = dir.path();
        let sha = "a".repeat(64);
        for other in ["", "../bad", &gh_protocol::new_id()] {
            assert!(confirm_core(root, other, &sha, true).is_none());
        }
        assert!(confirm_core(root, &id, &"b".repeat(64), true).is_none());
        fs::write(stage.join("expected"), "c".repeat(64)).unwrap();
        assert!(confirm_core(root, &id, &sha, true).is_none());
        fs::write(stage.join("expected"), &sha).unwrap();
        fs::write(root.join("run/core-trial"), "another-directory").unwrap();
        assert!(confirm_core(root, &id, &sha, true).is_none());
        assert!(!stage.join("ready").exists());
    }

    #[test]
    fn accepted_receipt_survives_reconnect_and_stage_cleanup() {
        let (dir, id, stage) = fixture();
        let sha = "a".repeat(64);
        let result = confirm_core(dir.path(), &id, &sha, true).unwrap();
        assert!(result.success && result.detail.starts_with("stage=confirmed:"));
        assert_eq!(fs::metadata(stage.join("ready")).unwrap().len(), 0);
        assert_eq!(confirm_core(dir.path(), &id, &sha, false).unwrap(), result);
        fs::remove_file(dir.path().join("run/core-trial")).unwrap();
        fs::remove_dir_all(stage).unwrap();
        assert_eq!(confirm_core(dir.path(), &id, &sha, false).unwrap(), result);
    }

    #[test]
    fn timeout_blocks_late_acceptance_and_only_the_fallback_reports_rollback() {
        let (dir, id, stage) = fixture();
        let root = dir.path();
        let old = "b".repeat(64);
        let new = "a".repeat(64);
        fs::hard_link(stage.join("expected"), stage.join("ready")).unwrap();
        assert!(confirm_core(root, &id, &new, true).is_none());
        fs::write(root.join("run/core-rollback"), &id).unwrap();
        assert!(confirm_core(root, "", &old, true).is_none());
        fs::remove_file(root.join("run/core-trial")).unwrap();
        assert!(confirm_core(root, &id, &new, true).is_none());
        assert!(confirm_core(root, "", &new, true).is_none());
        assert!(confirm_core(root, "", &old, false).is_none());
        let receipt = confirm_core(root, "", &old, true).unwrap();
        assert_eq!(receipt.id, id);
        assert!(!receipt.success && receipt.detail.starts_with("stage=rolled_back:"));
    }
}
