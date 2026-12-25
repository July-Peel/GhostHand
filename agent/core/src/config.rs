//! CLI argument parsing, environment variable precedence, and JSON config loading
//! compatible with Go `frontend/core/cmd/core/main.go` and `config.go` (Stage 4 C01).

use std::env;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

pub const CORE_VERSION: &str = if cfg!(any(target_os = "android", all(target_os = "linux", feature = "android-module"))) {
    "2.0.1"
} else {
    env!("CARGO_PKG_VERSION")
};

#[derive(Debug, Error)]
pub enum CoreConfigError {
    #[error("usage: ghosthand-core [--server URL --key KEY] [options]")]
    Usage,
    #[error("server and key are required: ghosthand-core --server <URL> --key <KEY>")]
    MissingServerOrKey,
    #[error("controller URL must be an HTTP/HTTPS origin without path, query, or credentials")]
    InvalidServerUrl,
    #[error("invalid HTTPS certificate fingerprint (expected 64 hex chars for HTTPS origin)")]
    InvalidFingerprint,
    #[error("io error reading config: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid JSON config: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreCommand {
    CheckCoreUpdate(Option<String>),
    PrepareAndroidHelper,
    EnableAndroidAccessibility,
    InstallService(CoreConfig),
    UninstallService,
    Run(CoreConfig),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreConfig {
    pub server: String,
    pub key: String,
    #[serde(default)]
    pub pin: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub machine_id: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub update_key: String,
    #[serde(default)]
    pub helper_path: Option<PathBuf>,
    #[serde(default)]
    pub service_mode: bool,
    #[serde(default)]
    pub audio_root: PathBuf,
    #[serde(default)]
    pub probe_allow_private: bool,
}

#[derive(Debug, Deserialize)]
struct SavedConfigFile {
    #[serde(alias = "Server", default)]
    server: String,
    #[serde(alias = "Key", default)]
    key: String,
    #[serde(alias = "Fingerprint", default)]
    fingerprint: String,
    #[serde(alias = "Name", default)]
    name: String,
    #[serde(alias = "Group", default)]
    group: String,
}

/// Parse CLI args preserving exact Go `ghosthand-core` subcommands (`run`, `pair`, `connect`),
/// flags (`--config`, `--server`, `--key`, `--fingerprint`, `--name`, `--group`, `--helper`,
/// `--service`, `--install`, `--uninstall`, `--check-core-update`), and env fallback order.
pub fn parse_cli_args(raw_args: &[String]) -> Result<CoreCommand, CoreConfigError> {
    if !raw_args.is_empty() && raw_args[0] == "--check-core-update" {
        return Ok(CoreCommand::CheckCoreUpdate(raw_args.get(1).cloned()));
    }
    if raw_args.len() == 1 && raw_args[0] == "--prepare-android-helper" {
        return Ok(CoreCommand::PrepareAndroidHelper);
    }
    if raw_args.len() == 1 && raw_args[0] == "--enable-android-accessibility" {
        return Ok(CoreCommand::EnableAndroidAccessibility);
    }

    let mut args = raw_args;
    if let Some(first) = args.first() {
        if !first.starts_with('-') {
            match first.as_str() {
                "run" | "pair" | "connect" => args = &args[1..],
                _ => return Err(CoreConfigError::Usage),
            }
        }
    }

    let mut config_path: Option<PathBuf> = None;
    let mut server = env::var("GH_SERVER").unwrap_or_default();
    let mut key = env::var("GH_KEY").unwrap_or_default();
    let mut pin = env::var("GH_FINGERPRINT").unwrap_or_default();
    let mut name = env::var("GH_NAME").unwrap_or_else(|_| default_hostname());
    let mut group = env::var("GH_GROUP").unwrap_or_default();
    let mut helper_path: Option<PathBuf> = None;
    let mut service_mode = false;
    let mut do_install = false;
    let mut do_uninstall = false;
    let mut audio_root_override: Option<PathBuf> = None;

    let mut flag_set_server = false;
    let mut flag_set_key = false;
    let mut flag_set_pin = false;
    let mut flag_set_name = false;
    let mut flag_set_group = false;

    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        let (flag, inline_val) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (arg, None),
        };
        let next_val = |idx: &mut usize, inline: Option<&str>| -> Result<String, CoreConfigError> {
            if let Some(v) = inline {
                return Ok(v.to_owned());
            }
            *idx += 1;
            args.get(*idx).cloned().ok_or(CoreConfigError::Usage)
        };

        match flag {
            "--config" | "-config" => {
                config_path = Some(PathBuf::from(next_val(&mut idx, inline_val)?));
            }
            "--server" | "-server" => {
                server = next_val(&mut idx, inline_val)?;
                flag_set_server = true;
            }
            "--key" | "-key" => {
                key = next_val(&mut idx, inline_val)?;
                flag_set_key = true;
            }
            "--fingerprint" | "-fingerprint" => {
                pin = next_val(&mut idx, inline_val)?;
                flag_set_pin = true;
            }
            "--name" | "-name" => {
                name = next_val(&mut idx, inline_val)?;
                flag_set_name = true;
            }
            "--group" | "-group" => {
                group = next_val(&mut idx, inline_val)?;
                flag_set_group = true;
            }
            "--helper" | "-helper" => {
                let p = next_val(&mut idx, inline_val)?;
                if !p.trim().is_empty() {
                    helper_path = Some(PathBuf::from(p.trim()));
                }
            }
            "--service" | "-service" => {
                service_mode = true;
            }
            "--install" | "-install" => {
                do_install = true;
            }
            "--uninstall" | "-uninstall" => {
                do_uninstall = true;
            }
            "--audio-dir" => {
                audio_root_override = Some(PathBuf::from(next_val(&mut idx, inline_val)?));
            }
            // Deprecated flags ignored for backward CLI compatibility with Go launcher.
            "--data" | "-data" | "--trial" | "-trial" => {
                let _ = next_val(&mut idx, inline_val)?;
            }
            "--verify-helper" | "-verify-helper" => {}
            _ => return Err(CoreConfigError::Usage),
        }
        idx += 1;
    }

    if do_uninstall {
        return Ok(CoreCommand::UninstallService);
    }

    if let Some(path) = config_path {
        let bytes = fs::read(&path)?;
        let saved: SavedConfigFile = serde_json::from_slice(&bytes)?;
        if !flag_set_server && !saved.server.is_empty() {
            server = saved.server;
        }
        if !flag_set_key && !saved.key.is_empty() {
            key = saved.key;
        }
        if !flag_set_pin && !saved.fingerprint.is_empty() {
            pin = saved.fingerprint;
        }
        if !flag_set_name && !saved.name.is_empty() {
            name = saved.name;
        }
        if !flag_set_group && !saved.group.is_empty() {
            group = saved.group;
        }
    }

    let srv = server.trim().trim_end_matches('/').to_owned();
    let access_key = key.trim().to_owned();
    if srv.is_empty() || access_key.is_empty() {
        return Err(CoreConfigError::MissingServerOrKey);
    }

    let parsed = Url::parse(&srv).map_err(|_| CoreConfigError::InvalidServerUrl)?;
    let scheme = parsed.scheme();
    if (scheme != "http" && scheme != "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || (parsed.path() != "" && parsed.path() != "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(CoreConfigError::InvalidServerUrl);
    }

    let normalized_pin = pin.trim().replace(':', "").to_ascii_lowercase();
    if !normalized_pin.is_empty() {
        let ok = normalized_pin.len() == 64
            && hex::decode(&normalized_pin).is_ok()
            && scheme == "https";
        if !ok {
            return Err(CoreConfigError::InvalidFingerprint);
        }
    }

    let final_name = if name.trim().is_empty() {
        "node".to_owned()
    } else {
        name.trim().to_owned()
    };

    let probe_allow_private = env::var("GH_PROBE_ALLOW_PRIVATE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    let cfg = CoreConfig {
        server: srv,
        key: access_key,
        pin: normalized_pin,
        name: final_name,
        group: group.trim().to_owned(),
        machine_id: String::new(),
        token: String::new(),
        device_id: String::new(),
        update_key: String::new(),
        helper_path,
        service_mode,
        audio_root: audio_root_override.unwrap_or_else(default_audio_root),
        probe_allow_private,
    };

    if do_install {
        Ok(CoreCommand::InstallService(cfg))
    } else {
        Ok(CoreCommand::Run(cfg))
    }
}

pub fn default_hostname() -> String {
    env::var("COMPUTERNAME")
        .or_else(|_| env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "node".to_owned())
}

/// Default audio runtime directory matching Go Windows (`ProgramData/GhostHand/runtime/audio`)
/// and Android (`/data/adb/ghosthand/audio`) paths (Stage 4 M01).
pub fn default_audio_root() -> PathBuf {
    if cfg!(any(target_os = "android", all(target_os = "linux", feature = "android-module"))) {
        PathBuf::from("/data/adb/ghosthand/audio")
    } else if cfg!(target_os = "windows") {
        let base = env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_owned());
        PathBuf::from(base)
            .join("GhostHand")
            .join("runtime")
            .join("audio")
    } else {
        let home = env::var("HOME").unwrap_or_else(|_| "/var/lib/ghosthand".to_owned());
        PathBuf::from(home).join(".ghosthand").join("audio")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_go_compat_cli_subcommands_and_check_update() {
        let chk = parse_cli_args(&["--check-core-update".into(), "linux".into()]).unwrap();
        assert_eq!(chk, CoreCommand::CheckCoreUpdate(Some("linux".into())));
        assert_eq!(
            parse_cli_args(&["--prepare-android-helper".into()]).unwrap(),
            CoreCommand::PrepareAndroidHelper
        );
        assert_eq!(
            parse_cli_args(&["--enable-android-accessibility".into()]).unwrap(),
            CoreCommand::EnableAndroidAccessibility
        );

        let run = parse_cli_args(&[
            "run".into(),
            "--server".into(),
            "https://gh.example.com/".into(),
            "--key".into(),
            "fixed-key-123".into(),
            "--service".into(),
        ])
        .unwrap();
        match run {
            CoreCommand::Run(cfg) => {
                assert_eq!(cfg.server, "https://gh.example.com");
                assert_eq!(cfg.key, "fixed-key-123");
                assert!(cfg.service_mode);
            }
            _ => panic!("expected Run command"),
        }
    }
}
