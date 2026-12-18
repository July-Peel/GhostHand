//! Constant-time CSRF token derivation matching Go `auth.CSRF(token)`.

use gh_protocol::sha256_hex;
use subtle::ConstantTimeEq;

pub fn derive_csrf(session_token: &str) -> String {
    let mut input = Vec::with_capacity(15 + session_token.len());
    input.extend_from_slice(b"ghosthand-csrf\0");
    input.extend_from_slice(session_token.as_bytes());
    sha256_hex(&input)
}

pub fn verify_csrf(session_token: &str, candidate: &str) -> bool {
    let expected = derive_csrf(session_token);
    expected.len() == candidate.len()
        && bool::from(expected.as_bytes().ct_eq(candidate.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csrf_verification_is_deterministic() {
        let tok = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let csrf = derive_csrf(tok);
        assert_eq!(csrf.len(), 64);
        assert!(verify_csrf(tok, &csrf));
        assert!(!verify_csrf(tok, "wrong"));
    }
}
