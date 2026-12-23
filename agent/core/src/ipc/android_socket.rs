//! Android IPC authentication and LocalSocket / loopback fallback boundary matching
//! `frontend/core/cmd/core/helper_android_agent.go` and `CoreIpcClient.kt` (Stage 4 C02).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

pub const ANDROID_LOCAL_SOCKET_NAME: &str = "ghosthand-core";
pub const ANDROID_IPC_FILE: &str = "ghosthand-ipc.json";
pub const ANDROID_PACKAGE: &str = "com.ghosthand.agent";

/// Publish into the existing package directory. The module runs as root under
/// umask 077, so a plain write leaves the APK unable to read its own endpoint.
#[cfg(unix)]
pub(super) fn publish_descriptor(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(parent)?;
    let uid = dir.metadata()?.uid();
    if uid < 10000 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Pin the directory and never follow a pre-existing, app-controlled temporary file.
    let base = std::path::PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let tmp = base.join(format!(".ghosthand-ipc-{}", gh_protocol::new_id()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let result = (|| {
        file.write_all(data)?;
        let fd = file.as_raw_fd();
        // SAFETY: both descriptors remain open and the xattr buffer is bounded by its size.
        unsafe {
            if libc::fchown(fd, uid, uid) != 0 { return Err(io::Error::last_os_error()); }
            let key = c"security.selinux".as_ptr();
            let mut label = [0u8; 1024];
            let n = libc::fgetxattr(dir.as_raw_fd(), key, label.as_mut_ptr().cast(), label.len());
            if n > 0 {
                let mut current = [0u8; 1024];
                let size = libc::fgetxattr(fd, key, current.as_mut_ptr().cast(), current.len());
                if (size != n || current != label)
                    && libc::fsetxattr(fd, key, label.as_ptr().cast(), n as usize, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        fs::rename(&tmp, base.join(name))
    })();
    if result.is_err() { let _ = fs::remove_file(tmp); }
    result
}

#[cfg(not(unix))]
pub(super) fn publish_descriptor(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)
}

/// Compute bidirectional HMAC-SHA256 proof byte-identical to Go `androidProof(nonce, role, challenge)`:
/// `hex(HMAC-SHA256(key=nonce, msg=role + ":" + challenge))`.
pub fn android_proof(nonce: &str, role: &str, challenge: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(nonce.as_bytes()).expect("hmac accepts any key len");
    mac.update(role.as_bytes());
    mac.update(b":");
    mac.update(challenge.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidRegisterParams {
    #[serde(alias = "Challenge")]
    pub challenge: String,
    #[serde(alias = "Proof")]
    pub proof: String,
    #[serde(alias = "Android", default)]
    pub android: bool,
    #[serde(alias = "Tasks", default)]
    pub tasks: bool,
    #[serde(alias = "MCP", default)]
    pub mcp: bool,
    #[serde(alias = "Audio", default)]
    pub audio: bool,
    #[serde(default)]
    pub audio_queue: bool,
    #[serde(default)]
    pub accessibility_ready: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidRegisterReply {
    pub ok: bool,
    pub proof: String,
    pub idle_heartbeat_sec: i32,
    pub screen_off_heartbeat_sec: i32,
    pub accessibility_heartbeat: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AndroidIpcDescriptor {
    pub port: u16,
    pub nonce: String,
}

/// Verify Android APK `helper.register` params and produce Core's counter-proof reply.
pub fn verify_android_registration(
    nonce: &str,
    params: &AndroidRegisterParams,
) -> Result<AndroidRegisterReply, &'static str> {
    if !params.android || !params.tasks {
        return Err("unsupported registration capabilities");
    }
    if params.challenge.len() != 64 {
        return Err("invalid challenge length (expected 64 hex chars)");
    }
    let expected = android_proof(nonce, "helper", &params.challenge);
    if expected.len() != params.proof.len()
        || !bool::from(expected.as_bytes().ct_eq(params.proof.as_bytes()))
    {
        return Err("invalid registration proof");
    }
    Ok(AndroidRegisterReply {
        ok: true,
        proof: android_proof(nonce, "core", &params.challenge),
        idle_heartbeat_sec: 45,
        screen_off_heartbeat_sec: 90,
        accessibility_heartbeat: true,
    })
}

/// Connection-instance isolated Android IPC state tracker preventing late replies from a stale
/// socket instance from matching a newer request (Stage 4 C02).
#[derive(Default)]
pub struct AndroidHelperRegistry {
    instance_seq: AtomicU64,
    active_instance: RwLock<Option<u64>>,
    capabilities: RwLock<HashMap<u64, AndroidRegisterParams>>,
}

impl AndroidHelperRegistry {
    pub fn register(&self, params: AndroidRegisterParams) -> u64 {
        let id = self.instance_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.capabilities.write().expect("android ipc lock").insert(id, params);
        *self.active_instance.write().expect("android ipc lock") = Some(id);
        id
    }

    pub fn is_active(&self, instance_id: u64) -> bool {
        *self.active_instance.read().expect("android ipc lock") == Some(instance_id)
    }

    pub fn disconnect(&self, instance_id: u64) {
        let mut active = self.active_instance.write().expect("android ipc lock");
        if *active == Some(instance_id) {
            *active = None;
        }
        self.capabilities.write().expect("android ipc lock").remove(&instance_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_bidirectional_hmac_challenge_matches_go_spec() {
        let nonce = "test-nonce-0123456789abcdef";
        let challenge = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let helper_proof = android_proof(nonce, "helper", challenge);
        let req = AndroidRegisterParams {
            challenge: challenge.into(),
            proof: helper_proof,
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
        let reply = verify_android_registration(nonce, &req).unwrap();
        assert!(reply.ok);
        assert_eq!(reply.proof, android_proof(nonce, "core", challenge));
        assert_eq!(reply.idle_heartbeat_sec, 45);
        assert_eq!(reply.screen_off_heartbeat_sec, 90);
    }
}
