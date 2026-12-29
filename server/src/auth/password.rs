use argon2::{Algorithm, Argon2, Params, Version};
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use base64::Engine;
use rand::RngCore;
use subtle::ConstantTimeEq;

pub(super) const LEGACY_PREFIX: &str = "$argon2id$v=19$m=19456,t=2,p=1$";
const HASH_PREFIX: &str = "$argon2id$v=19$m=65536,t=3,p=1$";

pub fn valid_password(password: &str) -> bool {
    if !(12..=128).contains(&password.chars().count())
        || password.chars().any(char::is_control)
        || !password.bytes().any(|b| b.is_ascii_lowercase())
        || !password.bytes().any(|b| b.is_ascii_uppercase())
        || !password.bytes().any(|b| b.is_ascii_digit())
        || !password.bytes().any(|b| b.is_ascii_punctuation())
    {
        return false;
    }
    // Reject common words with predictable numeric and punctuation padding.
    let letters: String = password
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    !matches!(
        letters.as_str(),
        "password"
            | "passwrd"
            | "admin"
            | "administrator"
            | "ghosthand"
            | "qwerty"
            | "qwertyuiop"
            | "letmein"
            | "welcome"
            | "changeme"
            | "iloveyou"
    )
}

pub fn encode_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let key = argon2id_key(password, &salt, false);
    format!(
        "{HASH_PREFIX}{}${}",
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(key)
    )
}

pub fn check_password(password: &str, stored: &str) -> bool {
    let mut salt = [0u8; 16];
    let mut expected = [0u8; 32];
    let mut valid = false;

    let legacy = stored.starts_with(LEGACY_PREFIX);
    let prefix = if legacy { LEGACY_PREFIX } else { HASH_PREFIX };
    if let Some(rest) = stored.strip_prefix(prefix) {
        if let Some((salt_part, hash_part)) = rest.split_once('$') {
            if let (Ok(ds), Ok(dh)) = (
                STANDARD_NO_PAD.decode(salt_part),
                STANDARD_NO_PAD.decode(hash_part),
            ) {
                if ds.len() == 16 && dh.len() == 32 {
                    salt.copy_from_slice(&ds);
                    expected.copy_from_slice(&dh);
                    valid = true;
                }
            }
        }
    }

    let computed = argon2id_key(password, &salt, legacy);
    let matches = bool::from(computed.ct_eq(&expected));
    valid && matches
}

fn argon2id_key(password: &str, salt: &[u8; 16], legacy: bool) -> [u8; 32] {
    let (memory, passes) = if legacy { (19_456, 2) } else { (65_536, 3) };
    let params = Params::new(memory, passes, 1, Some(32)).expect("valid argon2id params");
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; 32];
    argon
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .expect("argon2id hashing");
    out
}

pub fn random_token(num_bytes: usize) -> String {
    let mut b = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_policy() {
        assert!(valid_password("Q8!vR7hs3eBx"));
        assert!(valid_password(&format!("Z9!{}", "a".repeat(125))));
        for bad in [
            "Q8!vR7hs3eB",
            "abcdefghi23!",
            "ABCDEFGHI23!",
            "Abcdefghijkl!",
            "Abcdefghij12",
            "Abcdefghij1 ",
            "Password123!",
        ] {
            assert!(!valid_password(bad));
        }
        assert!(!valid_password(&format!("Z9!{}", "a".repeat(126))));
    }

    #[test]
    fn current_and_legacy_argon2id_verify() {
        let encoded = encode_password("super-secure-pass-123");
        assert!(encoded.starts_with(HASH_PREFIX));
        let salt = [42; 16];
        let legacy = format!(
            "{LEGACY_PREFIX}{}${}",
            STANDARD_NO_PAD.encode(salt),
            STANDARD_NO_PAD.encode(argon2id_key("old", &salt, true))
        );
        assert!(check_password("old", &legacy));
        assert!(check_password("super-secure-pass-123", &encoded));
        assert!(!check_password("wrong-password-12345", &encoded));
    }
}
