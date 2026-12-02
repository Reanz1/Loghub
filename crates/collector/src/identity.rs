//! The collector's own TLS identity for listen mode: a self-signed certificate
//! and key in the state directory, created on first use and never replaced.

use std::fmt;
use std::io;
use std::path::Path;

use loghub_tls::Fingerprint;

/// Certificate file name in the state directory (DER).
pub const CERT_FILE: &str = "listen-cert.der";
/// Private key file name in the state directory (PKCS#8 DER).
pub const KEY_FILE: &str = "listen-key.der";

/// Certificate and key the collector presents to the dialing hub.
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: Fingerprint,
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// `Ok(None)` if `path` does not exist; an empty file is an error.
fn read_opt(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) if b.is_empty() => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is empty", path.display()),
        )),
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("cannot read {}: {e}", path.display()),
        )),
    }
}

/// Reads the identity from `state_dir`. `Ok(None)`: neither file exists.
/// Only one of them, or an empty or unreadable one, is an error.
pub fn load(state_dir: &Path) -> io::Result<Option<Identity>> {
    let cert = read_opt(&state_dir.join(CERT_FILE))?;
    let key = read_opt(&state_dir.join(KEY_FILE))?;
    match (cert, key) {
        (None, None) => Ok(None),
        (Some(cert_der), Some(key_der)) => Ok(Some(Identity {
            fingerprint: Fingerprint::of_der(&cert_der),
            cert_der,
            key_der,
        })),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "incomplete listen certificate in {}: {CERT_FILE} and {KEY_FILE} must both exist \
                 (remove both to create a new certificate; the hub must then forget the old one)",
                state_dir.display()
            ),
        )),
    }
}

/// Reads the identity from `state_dir`, creating it if neither file exists.
/// Existing files are never replaced.
pub fn load_or_create(state_dir: &Path) -> io::Result<Identity> {
    if let Some(id) = load(state_dir)? {
        return Ok(id);
    }
    let ck = rcgen::generate_simple_self_signed(vec!["loghub-collector".to_string()])
        .map_err(io::Error::other)?;
    let id = Identity {
        cert_der: ck.cert.der().to_vec(),
        key_der: ck.signing_key.serialize_der(),
        fingerprint: Fingerprint::of_der(ck.cert.der()),
    };
    // Key first: a crash in between leaves a key without a certificate,
    // which `load` reports instead of silently creating a second identity.
    write_private(state_dir, KEY_FILE, &id.key_der)?;
    write_private(state_dir, CERT_FILE, &id.cert_der)?;
    Ok(id)
}

/// Writes `state_dir/name` atomically with mode 0600: temp file, then rename.
fn write_private(state_dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let tmp = state_dir.join(format!(".{name}.tmp"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    // `mode` applies only on creation; a stale temp file keeps its old mode.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, state_dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("loghub-id-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn creates_then_reloads_same_fingerprint() {
        let d = tmp_dir("reload");
        let a = load_or_create(&d).unwrap();
        let b = load_or_create(&d).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.cert_der, b.cert_der);
        assert_eq!(a.key_der, b.key_der);
        assert_eq!(a.fingerprint, Fingerprint::of_der(&a.cert_der));
        assert_eq!(load(&d).unwrap().unwrap().fingerprint, a.fingerprint);
    }

    #[test]
    fn files_are_mode_0600() {
        let d = tmp_dir("mode");
        load_or_create(&d).unwrap();
        for name in [CERT_FILE, KEY_FILE] {
            let mode = std::fs::metadata(d.join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}: {mode:o}");
        }
    }

    #[test]
    fn one_file_missing_is_an_error() {
        let d = tmp_dir("missing");
        load_or_create(&d).unwrap();
        let cert = std::fs::read(d.join(CERT_FILE)).unwrap();
        std::fs::remove_file(d.join(KEY_FILE)).unwrap();
        assert!(load_or_create(&d).is_err());
        assert_eq!(std::fs::read(d.join(CERT_FILE)).unwrap(), cert);
        assert!(!d.join(KEY_FILE).exists());
        assert!(load(&d).is_err());
    }

    #[test]
    fn empty_file_is_an_error() {
        let d = tmp_dir("empty");
        load_or_create(&d).unwrap();
        std::fs::write(d.join(CERT_FILE), b"").unwrap();
        assert!(load_or_create(&d).is_err());
        assert!(std::fs::read(d.join(CERT_FILE)).unwrap().is_empty());
    }

    #[test]
    fn load_without_files_is_none() {
        let d = tmp_dir("none");
        assert!(load(&d).unwrap().is_none());
        assert!(!d.join(CERT_FILE).exists());
    }

    #[test]
    fn debug_hides_the_key() {
        let d = tmp_dir("debug");
        let id = load_or_create(&d).unwrap();
        let s = format!("{id:?}");
        assert!(s.contains(&id.fingerprint.to_string()), "{s}");
        assert!(!s.contains("key_der"), "{s}");
        assert!(!s.contains("cert_der"), "{s}");
        let bytes = format!("{:?}", &id.key_der[..8]);
        assert!(!s.contains(bytes.trim_end_matches(']')), "{s}");
    }
}
