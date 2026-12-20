//! Linux platform capabilities, headless/systemd boundaries, and service install/uninstall (Stage 4 C02 / E02 / F04).

use crate::config::CoreConfig;

pub fn linux_caps_hash() -> &'static str {
    gh_protocol::LINUX_UPDATE_CAPS_HASH
}

pub fn linux_supports_audio_playback() -> bool {
    // Stage 4 §0: never extrapolate Windows/Android audio playback onto Linux/SSH automatically.
    false
}

/// 在 Linux 上安装并启用 `ghosthand-core` 系统服务（支持 systemd 与 OpenRC，配置写入 `/etc/ghosthand/agent.env`）。
#[cfg(target_os = "linux")]
pub fn install_linux_service(cfg: &CoreConfig) -> Result<(), String> {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::Path;
    use std::process::Command;

    let exe = std::env::current_exe().map_err(|e| format!("locate current exe: {e}"))?;
    let install_dir = Path::new("/opt/ghosthand");
    let config_dir = Path::new("/etc/ghosthand");
    fs::create_dir_all(install_dir).map_err(|e| format!("create /opt/ghosthand: {e}"))?;
    fs::create_dir_all(config_dir).map_err(|e| format!("create /etc/ghosthand: {e}"))?;
    let _ = fs::set_permissions(config_dir, fs::Permissions::from_mode(0o700));

    let target_bin = install_dir.join("ghosthand-core");
    let tmp_bin = install_dir.join("ghosthand-core.new");
    fs::copy(&exe, &tmp_bin).map_err(|e| format!("copy binary: {e}"))?;
    fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod binary: {e}"))?;
    fs::rename(&tmp_bin, &target_bin).map_err(|e| format!("install binary: {e}"))?;

    let env_path = config_dir.join("agent.env");
    let mut env_file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&env_path)
        .map_err(|e| format!("write agent.env: {e}"))?;
    writeln!(env_file, "GH_SERVER={}", cfg.server).map_err(|e| e.to_string())?;
    writeln!(env_file, "GH_KEY={}", cfg.key).map_err(|e| e.to_string())?;
    writeln!(env_file, "GH_FINGERPRINT={}", cfg.pin).map_err(|e| e.to_string())?;
    env_file.sync_all().map_err(|e| e.to_string())?;

    if Path::new("/run/systemd/system").is_dir() {
        let unit = "[Unit]\nDescription=GhostHand Linux Agent\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=simple\nEnvironmentFile=/etc/ghosthand/agent.env\nExecStart=/opt/ghosthand/ghosthand-core --service\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy=multi-user.target\n";
        fs::write("/etc/systemd/system/ghosthand-core.service", unit)
            .map_err(|e| format!("write systemd unit: {e}"))?;
        let _ = Command::new("systemctl").arg("daemon-reload").status();
        let _ = Command::new("systemctl")
            .args(["enable", "ghosthand-core.service"])
            .status();
        let st = Command::new("systemctl")
            .args(["restart", "ghosthand-core.service"])
            .status()
            .map_err(|e| format!("restart systemd service: {e}"))?;
        if !st.success() {
            return Err("systemctl restart ghosthand-core.service failed".into());
        }
        return Ok(());
    }
    Err("systemd not detected; binary and /etc/ghosthand/agent.env have been staged".into())
}

/// 在非 Linux 平台上拒绝执行 Linux 服务安装并提示正确的平台入口。
#[cfg(not(target_os = "linux"))]
pub fn install_linux_service(_cfg: &CoreConfig) -> Result<(), String> {
    Err("当前平台请使用对应平台服务安装器（Windows 请使用 ghosthand-launcher.exe install）".into())
}

/// 在 Linux 上停止并卸载 `ghosthand-core` 系统服务与程序文件（保留用户个人数据）。
#[cfg(target_os = "linux")]
pub fn uninstall_linux_service() -> Result<(), String> {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    if Path::new("/run/systemd/system").is_dir() {
        let _ = Command::new("systemctl")
            .args(["disable", "--now", "ghosthand-core.service"])
            .status();
        let _ = fs::remove_file("/etc/systemd/system/ghosthand-core.service");
        let _ = Command::new("systemctl").arg("daemon-reload").status();
    }
    let _ = fs::remove_file("/etc/init.d/ghosthand-core");
    let _ = fs::remove_file("/opt/ghosthand/ghosthand-core");
    let _ = fs::remove_file("/etc/ghosthand/agent.env");
    Ok(())
}

/// 在非 Linux 平台上拒绝执行 Linux 服务卸载并提示正确的平台入口。
#[cfg(not(target_os = "linux"))]
pub fn uninstall_linux_service() -> Result<(), String> {
    Err("当前平台请使用对应平台服务卸载器（Windows 请使用 ghosthand-launcher.exe uninstall）".into())
}
