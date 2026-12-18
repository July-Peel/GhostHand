//! Machine fingerprint calculation byte-identical to Go `machine_windows.go` / `machine_other.go`
//! so upgrading from Go Core to Rust Core NEVER creates a duplicate device (Stage 4 C01).

#[cfg(not(target_os = "windows"))]
use std::fs;

use gh_protocol::{sha256_hex, Platform};

use crate::config::default_hostname;

/// Compute canonical SHA-256 fingerprint: `sha256("ghosthand-machine-v1:" + goos + ":" + lower(raw))`.
pub fn format_machine_fingerprint(goos: &str, raw_identifier: &str) -> Result<String, &'static str> {
    let normalized = raw_identifier.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err("unable to determine machine identifier");
    }
    let material = format!("ghosthand-machine-v1:{goos}:{normalized}");
    Ok(sha256_hex(material.as_bytes()))
}

pub fn current_platform() -> Platform {
    if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "android") {
        Platform::Android
    } else if cfg!(target_os = "linux") {
        Platform::Linux
    } else {
        Platform::Unknown
    }
}

pub fn current_goos() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

pub fn current_goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    }
}

/// Read the OS machine identifier using the exact legacy priority per platform.
pub fn read_machine_fingerprint() -> Result<String, String> {
    if let Ok(override_id) = std::env::var("GH_MACHINE_ID_RAW") {
        if !override_id.trim().is_empty() {
            return format_machine_fingerprint(current_goos(), &override_id)
                .map_err(|e| e.to_owned());
        }
    }

    let raw = read_raw_machine_id();
    format_machine_fingerprint(current_goos(), &raw).map_err(|e| e.to_owned())
}

fn read_raw_machine_id() -> String {
    #[cfg(target_os = "windows")]
    {
        // Query HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid (64-bit view) via reg.exe
        // so we avoid heavy Win32 crates while matching Go's `MachineGuid` byte-for-byte.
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

    #[cfg(target_os = "android")]
    {
        for path in [
            "/data/adb/ghosthand/machine-id",
            "/etc/machine-id",
            "/sys/devices/virtual/dmi/id/product_uuid",
        ] {
            if let Ok(text) = fs::read_to_string(path) {
                let t = text.trim();
                if !t.is_empty() {
                    return t.to_owned();
                }
            }
        }
        return default_hostname();
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "android")))]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(text) = fs::read_to_string(path) {
                let t = text.trim();
                if !t.is_empty() {
                    return t.to_owned();
                }
            }
        }
        format!("{}|", default_hostname())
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
    }
}
