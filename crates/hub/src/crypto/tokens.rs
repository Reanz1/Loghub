//! Random collector tokens and session ids, plus their SHA-256 hashes.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

fn random_id() -> String {
    let mut b = [0u8; 32];
    rand::fill(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

/// New collector token (`lhc_` + 43 base64url chars) and its SHA-256 hash.
pub fn new_collector_token() -> (String, [u8; 32]) {
    let t = format!("lhc_{}", random_id());
    let h = hash(&t);
    (t, h)
}

/// New API token (`lht_` + 43 base64url chars) and its SHA-256 hash.
pub fn new_api_token() -> (String, [u8; 32]) {
    let t = format!("lht_{}", random_id());
    let h = hash(&t);
    (t, h)
}

/// New session id (43 base64url chars) and its SHA-256 hash.
pub fn new_session_id() -> (String, [u8; 32]) {
    let t = random_id();
    let h = hash(&t);
    (t, h)
}

/// SHA-256 of the UTF-8 bytes of `s`.
pub fn hash(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_prefix_and_hash_stable() {
        let (t, h) = new_collector_token();
        assert!(t.starts_with("lhc_"));
        assert_eq!(t.len(), 4 + 43);
        assert!(
            t[4..]
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert_eq!(h, hash(&t));
        assert_eq!(hash(&t), hash(&t));
        let (t2, h2) = new_collector_token();
        assert_ne!(t, t2);
        assert_ne!(h, h2);
        // SHA-256("abc")
        assert_eq!(hash("abc")[..4], [0xba, 0x78, 0x16, 0xbf]);
    }

    #[test]
    fn session_id_shape() {
        let (s, h) = new_session_id();
        assert_eq!(s.len(), 43);
        assert_eq!(h, hash(&s));
        assert_ne!(s, new_session_id().0);
    }

    #[test]
    fn api_token_shape() {
        let (t, h) = new_api_token();
        assert!(t.starts_with("lht_"));
        assert_eq!(t.len(), 47);
        assert_eq!(h, hash(&t));
        assert_ne!(t, new_api_token().0);
    }
}
