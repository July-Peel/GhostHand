//! 设备指纹计算模块：与旧版 Go `machine_windows.go`、`machine_other.go`、`machine_android_agent.go` 保持字节级一致，
//! 确保 Go→Rust 升级或回退不会生成重复设备（A2 修复）。

#[cfg(not(target_os = "windows"))]
use std::fs;
#[cfg(any(target_os = "android", all(target_os = "linux", feature = "android-module")))]
use std::path::Path;

use gh_protocol::{sha256_hex, Platform};

#[cfg(not(any(target_os = "android", all(target_os = "linux", feature = "android-module"))))]
use crate::config::default_hostname;

/// 计算桌面端标准 SHA-256 设备指纹：`sha256("ghosthand-machine-v1:" + goos + ":" + lower(raw))`。
pub fn format_machine_fingerprint(goos: &str, raw_identifier: &str) -> Result<String, &'static str> {
    let normalized = raw_identifier.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err("unable to determine machine identifier");
    }
    let material = format!("ghosthand-machine-v1:{goos}:{normalized}");
    Ok(sha256_hex(material.as_bytes()))
}

/// 校验并复用旧版 Android `machine_id` 文件中的 64 位十六进制 SHA-256 摘要（不再二次哈希，对齐 Go `machine_android_agent.go`）。
pub fn parse_existing_android_machine_id(content: &str) -> Result<String, &'static str> {
    let trimmed = content.trim();
    if trimmed.len() == 64 && hex::decode(trimmed).is_ok() {
        Ok(trimmed.to_owned())
    } else {
        Err("invalid Android machine_id")
    }
}

/// 按旧版 Go Android 规则首次生成设备指纹：`sha256("ghosthand:android:" + serial_or_token)`。
pub fn generate_android_machine_id(serial_or_token: &str) -> String {
    let material = format!("ghosthand:android:{}", serial_or_token.trim());
    sha256_hex(material.as_bytes())
}

/// 返回当前编译目标对应的协议平台枚举。
pub fn current_platform() -> Platform {
    if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(any(target_os = "android", all(target_os = "linux", feature = "android-module"))) {
        Platform::Android
    } else if cfg!(target_os = "linux") {
        Platform::Linux
    } else {
        Platform::Unknown
    }
}

/// 返回当前目标平台对应的 Go `GOOS` 标识。
pub fn current_goos() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(any(target_os = "android", all(target_os = "linux", feature = "android-module"))) {
        "android"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

/// 返回当前目标架构对应的 Go `GOARCH` 标识。
pub fn current_goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    }
}

/// 按各平台旧版 Go 规则读取设备唯一指纹。
pub fn read_machine_fingerprint() -> Result<String, String> {
    if let Ok(override_id) = std::env::var("GH_MACHINE_ID_RAW") {
        if !override_id.trim().is_empty() {
            return format_machine_fingerprint(current_goos(), &override_id)
                .map_err(|e| e.to_owned());
        }
    }

    #[cfg(any(target_os = "android", all(target_os = "linux", feature = "android-module")))]
    {
        return read_or_create_android_machine_id(Path::new("/data/adb/ghosthand/machine_id"));
    }

    #[cfg(not(any(target_os = "android", all(target_os = "linux", feature = "android-module"))))]
    {
        let raw = read_raw_machine_id();
        format_machine_fingerprint(current_goos(), &raw).map_err(|e| e.to_owned())
    }
}

#[cfg(any(target_os = "android", all(target_os = "linux", feature = "android-module")))]
/// 读取现有 Android `machine_id` 文件；不存在时按 Go `machine_android_agent.go` 规则生成并原子写入 0600 文件。
fn read_or_create_android_machine_id(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(text) => parse_existing_android_machine_id(&text).map_err(|e| e.to_owned()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let serial = std::process::Command::new("getprop")
                .arg("ro.serialno")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
                .unwrap_or_else(gh_protocol::new_token);
            let digest = generate_android_machine_id(&serial);
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("tmp");
            fs::write(&tmp, format!("{digest}\n")).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            }
            fs::rename(&tmp, path).map_err(|e| e.to_string())?;
            Ok(digest)
        }
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(not(any(target_os = "android", all(target_os = "linux", feature = "android-module"))))]
fn read_raw_machine_id() -> String {
    #[cfg(target_os = "windows")]
    {
        if let Some(guid) = query_windows_reg_value(
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "MachineGuid",
        ) {
            return guid;
        }
        if let Some(hw) = query_windows_reg_value(
            r"HKLM\SYSTEM\CurrentControlSet\Control\IDConfigDB\Hardware Profiles\0001",
            "HwProfileGuid",
        ) {
            return hw;
        }
        return format!("{}|", default_hostname());
    }

    #[cfg(not(target_os = "windows"))]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(text) = fs::read_to_string(path) {
                let t = text.trim();
                if !t.is_empty() {
                    return t.to_owned();
                }
            }
        }
        // Linux 缺失 machine-id 时保留排序后的非回环 MAC 地址回退规则（对齐 Go `machine_other.go`）。
        let mut macs = Vec::new();
        if let Ok(entries) = fs::read_dir("/sys/class/net") {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == "lo" {
                    continue;
                }
                if let Ok(addr) = fs::read_to_string(entry.path().join("address")) {
                    let trimmed = addr.trim();
                    if !trimmed.is_empty() && trimmed != "00:00:00:00:00:00" {
                        macs.push(trimmed.to_owned());
                    }
                }
            }
        }
        macs.sort();
        format!("{}|{}", default_hostname(), macs.join(","))
    }
}

#[cfg(target_os = "windows")]
fn query_windows_reg_value(key_path: &str, value_name: &str) -> Option<String> {
    let output = std::process::Command::new("reg")
        .args(["query", key_path, "/v", value_name, "/reg:64"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if line.contains(value_name) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                return Some(parts[2..].join(" "));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_go_sha256_formula() {
        let fp = format_machine_fingerprint("linux", "ABCDEF123456").unwrap();
        let expected = sha256_hex(b"ghosthand-machine-v1:linux:abcdef123456");
        assert_eq!(fp, expected);

        let android_fp = generate_android_machine_id("SERIAL123");
        assert_eq!(android_fp, sha256_hex(b"ghosthand:android:SERIAL123"));
        assert_eq!(parse_existing_android_machine_id(&format!("{android_fp}\n")).unwrap(), android_fp);
        assert!(parse_existing_android_machine_id("not-a-sha256").is_err());
    }
}
