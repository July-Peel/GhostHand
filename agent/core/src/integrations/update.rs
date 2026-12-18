//! Core binary update self-check (`--check-core-update <platform>`) and Ed25519 signature
//! verification compatible with Go `proto.Release.SignedBytes` (Stage 4 C02).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use gh_protocol::{Release, CORE_UPDATE_COMPONENT};

use crate::identity::current_goos;

/// Handle `--check-core-update [platform]` returning `Some("core-binary")` if valid for this platform.
pub fn check_core_update_arg(platform_arg: Option<&str>) -> Result<&'static str, String> {
    if let Some(p) = platform_arg {
        if p != current_goos() {
            return Err(format!(
                "platform mismatch: requested `{p}`, binary built for `{}`",
                current_goos()
            ));
        }
    }
    Ok(CORE_UPDATE_COMPONENT)
}

/// Verify a `Release` manifest signature against the base64url Ed25519 public update key received at pair time.
pub fn verify_release_signature(update_key_b64: &str, release: &Release) -> Result<(), &'static str> {
    let key_bytes = URL_SAFE_NO_PAD
        .decode(update_key_b64.trim())
        .map_err(|_| "invalid update public key base64")?;
    let key_arr: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| "update public key must be 32 bytes")?;
    let verifying_key =
        VerifyingKey::from_bytes(&key_arr).map_err(|_| "invalid Ed25519 verifying key")?;

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(release.signature.trim())
        .map_err(|_| "invalid release signature base64")?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "release signature must be 64 bytes")?;
    let signature = Signature::from_bytes(&sig_arr);

    verifying_key
        .verify(&release.signed_bytes(), &signature)
        .map_err(|_| "release Ed25519 signature verification failed")
}
