//! XChaCha20-Poly1305 sealing of stored integration credentials.
//!
//! The key comes from `LOGHUB_SECRET_KEY` (base64, 32 bytes) or, failing that,
//! from `<data_dir>/secret.key` (created with mode 0600 on first use). It is
//! never stored in the database.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::Aead;
use chacha20poly1305::{Key, KeyInit, XChaCha20Poly1305, XNonce};

use super::{CryptoError, Result, write_atomic};

const NONCE_LEN: usize = 24;
/// Env var holding the key; it wins over the key file.
pub const ENV_VAR: &str = "LOGHUB_SECRET_KEY";
/// Key file name inside the data dir.
pub const KEY_FILE: &str = "secret.key";

pub struct SecretBox {
    cipher: XChaCha20Poly1305,
}

impl std::fmt::Debug for SecretBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretBox(<redacted>)")
    }
}

fn decode_key(s: &str, what: &str) -> Result<[u8; 32]> {
    let bytes = STANDARD
        .decode(s.trim())
        .map_err(|_| CryptoError::Key(format!("{what} is not valid base64")))?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| CryptoError::Key(format!("{what} must decode to exactly 32 bytes")))
}

impl SecretBox {
    /// Use `LOGHUB_SECRET_KEY` if set, else the key file in `data_dir`.
    pub fn load_or_create(data_dir: &Path) -> Result<SecretBox> {
        match std::env::var(ENV_VAR) {
            Ok(v) => Self::from_env_value(Some(&v), data_dir),
            Err(std::env::VarError::NotPresent) => Self::from_env_value(None, data_dir),
            Err(std::env::VarError::NotUnicode(_)) => {
                Err(CryptoError::Key(format!("{ENV_VAR} is not valid unicode")))
            }
        }
    }

    /// Like [`load_or_create`](Self::load_or_create) with the env value passed
    /// in. `Some(_)` must be a valid key; it never falls back to the file.
    pub fn from_env_value(env: Option<&str>, data_dir: &Path) -> Result<SecretBox> {
        let key = match env {
            Some(v) => decode_key(v, ENV_VAR)?,
            None => {
                let path = data_dir.join(KEY_FILE);
                match std::fs::read_to_string(&path) {
                    Ok(s) => decode_key(&s, KEY_FILE)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let mut k = [0u8; 32];
                        rand::fill(&mut k);
                        let mut text = STANDARD.encode(k);
                        text.push('\n');
                        write_atomic(&path, text.as_bytes(), 0o600)?;
                        k
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        };
        Ok(SecretBox {
            cipher: XChaCha20Poly1305::new(&Key::from(key)),
        })
    }

    /// Returns 24-byte random nonce followed by the ciphertext and tag.
    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::fill(&mut nonce);
        let ct = self
            .cipher
            .encrypt(&XNonce::from(nonce), plain)
            .expect("XChaCha20-Poly1305 encryption of in-memory data cannot fail");
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    /// Reverse of [`seal`](Self::seal); fails on wrong key, truncation or tampering.
    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < NONCE_LEN {
            return Err(CryptoError::Open);
        }
        let (nonce, ct) = sealed.split_at(NONCE_LEN);
        let nonce = XNonce::try_from(nonce).map_err(|_| CryptoError::Open)?;
        self.cipher
            .decrypt(&nonce, ct)
            .map_err(|_| CryptoError::Open)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_dir;
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn secretbox_round_trip() {
        let d = test_dir("sb-rt");
        let sb = SecretBox::from_env_value(None, &d).unwrap();
        let sealed = sb.seal(b"token-secret");
        assert_eq!(sealed.len(), 24 + 12 + 16);
        assert!(!sealed.windows(12).any(|w| w == b"token-secret"));
        assert_eq!(sb.open(&sealed).unwrap(), b"token-secret");
        assert_ne!(sb.seal(b"x"), sb.seal(b"x"));
        // Reloading from the file gives the same key.
        let sb2 = SecretBox::from_env_value(None, &d).unwrap();
        assert_eq!(sb2.open(&sealed).unwrap(), b"token-secret");
        let mode = std::fs::metadata(d.join("secret.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn secretbox_tamper_fails() {
        let d = test_dir("sb-tamper");
        let sb = SecretBox::from_env_value(None, &d).unwrap();
        let mut sealed = sb.seal(b"hello");
        *sealed.last_mut().unwrap() ^= 1;
        assert!(sb.open(&sealed).is_err());
        assert!(sb.open(&sealed[..10]).is_err());
        assert!(sb.open(&[]).is_err());
    }

    #[test]
    fn env_key_overrides_file() {
        let d = test_dir("sb-env");
        let file_sb = SecretBox::from_env_value(None, &d).unwrap();
        let env = STANDARD.encode([7u8; 32]);
        let env_sb = SecretBox::from_env_value(Some(&env), &d).unwrap();
        let sealed = env_sb.seal(b"v");
        assert!(file_sb.open(&sealed).is_err());
        assert_eq!(
            SecretBox::from_env_value(Some(&env), &test_dir("sb-env2"))
                .unwrap()
                .open(&sealed)
                .unwrap(),
            b"v"
        );
        // Bad env values are errors, never a fallback to the file.
        assert!(SecretBox::from_env_value(Some("not base64!!"), &d).is_err());
        assert!(SecretBox::from_env_value(Some(&STANDARD.encode([1u8; 16])), &d).is_err());
        assert!(SecretBox::from_env_value(Some(""), &d).is_err());
    }

    #[test]
    fn debug_is_redacted() {
        let sb = SecretBox::from_env_value(Some(&STANDARD.encode([7u8; 32])), &test_dir("sb-dbg"))
            .unwrap();
        assert_eq!(format!("{sb:?}"), "SecretBox(<redacted>)");
    }
}
