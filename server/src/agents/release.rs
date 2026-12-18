//! Release manifest signing (`Release.signed_bytes`) compatible with Go Core Ed25519 verification.

use gh_protocol::Release;

use crate::auth::AgentKeys;

pub fn sign_release(keys: &AgentKeys, release: &mut Release) {
    release.signature.clear();
    let bytes = release.signed_bytes();
    release.signature = keys.sign_bytes(&bytes);
}
