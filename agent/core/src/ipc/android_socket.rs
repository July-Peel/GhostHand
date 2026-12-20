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
