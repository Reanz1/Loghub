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
/// Existing files are never replaced; if another process creates the pair at
/// the same time, its pair is returned.
pub fn load_or_create(state_dir: &Path) -> io::Result<Identity> {
    if let Some(id) = load(state_dir)? {
        return Ok(id);
    }
    let (cert, key) = generate().map_err(io::Error::other)?;
    let id = Identity {
        cert_der: cert.der().to_vec(),
        key_der: key.serialize_der(),
        fingerprint: Fingerprint::of_der(cert.der()),
    };
    // Key first: a crash in between leaves a key without a certificate,
    // which `load` reports instead of silently creating a second identity.
    // The directory is synced after each link, so the key's link is durable
    // before the certificate's.
    let sync_dir = || std::fs::File::open(state_dir)?.sync_all();
    let published = write_private(state_dir, KEY_FILE, &id.key_der)
        .and_then(|()| sync_dir())
        .and_then(|()| write_private(state_dir, CERT_FILE, &id.cert_der))
        .and_then(|()| sync_dir());
    match published {
        Ok(()) => Ok(id),
        // Another process created the pair first: use theirs.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            load(state_dir)?.ok_or_else(|| io::Error::other("listen certificate vanished"))
        }
        Err(e) => Err(e),
    }
}

/// A self-signed certificate with subject CN and SAN `loghub-collector`.
fn generate() -> Result<(rcgen::Certificate, rcgen::KeyPair), rcgen::Error> {
    const NAME: &str = "loghub-collector";
    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(vec![NAME.to_string()])?;
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, NAME);
    params.distinguished_name = dn;
    Ok((params.self_signed(&key)?, key))
}

/// Temp file name for `name`; per process, so concurrent creators never
/// touch each other's temp files.
fn temp_name(name: &str) -> String {
    format!(".{name}.{}.tmp", std::process::id())
}

/// Publishes `data` as `state_dir/name` with mode 0600 without ever replacing
/// an existing file: writes a new temp file, hard-links it to `name` (fails
/// with `AlreadyExists` if `name` exists), then unlinks the temp file.
fn write_private(state_dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let tmp = state_dir.join(temp_name(name));
    let open = || {
        // `create_new` (O_EXCL) never follows a symlink placed at `tmp`.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
    };
    let mut f = match open() {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // A stale temp file (or link) from an earlier crash of this pid.
            std::fs::remove_file(&tmp)?;
            open()?
        }
        r => r?,
    };
    let written = (|| {
        // The umask may have narrowed the creation mode; make it exactly 0600.
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::hard_link(&tmp, state_dir.join(name))
    })();
    let removed = std::fs::remove_file(&tmp);
    written.and(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// Test directory, removed when dropped (also when the test panics).
    struct TmpDir(PathBuf);

    impl std::ops::Deref for TmpDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp_dir(tag: &str) -> TmpDir {
        let d = std::env::temp_dir().join(format!("loghub-id-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        TmpDir(d)
    }

    fn entries(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn existing_target_is_never_replaced() {
        let d = tmp_dir("exists");
        std::fs::write(d.join(KEY_FILE), b"theirs").unwrap();
        let e = write_private(&d, KEY_FILE, b"mine").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(d.join(KEY_FILE)).unwrap(), b"theirs");
        assert_eq!(entries(&d), vec![KEY_FILE.to_string()], "temp file removed");
    }

    #[test]
    fn certificate_names_the_collector() {
        let d = tmp_dir("subject");
        let id = load_or_create(&d).unwrap();
        let count = |needle: &[u8]| {
            id.cert_der
                .windows(needle.len())
                .filter(|w| *w == needle)
                .count()
        };
        assert_eq!(count(b"rcgen self signed cert"), 0);
        // Issuer and subject CN (self-signed) plus the SAN.
        assert_eq!(count(b"loghub-collector"), 3);
    }

    #[test]
    fn symlink_at_the_temp_path_is_not_followed() {
        let d = tmp_dir("symlink");
        let victim = d.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, d.join(temp_name(KEY_FILE))).unwrap();
        std::os::unix::fs::symlink(&victim, d.join(temp_name(CERT_FILE))).unwrap();
        let id = load_or_create(&d).unwrap();
        assert!(
            std::fs::read(&victim).unwrap() == b"keep",
            "victim overwritten"
        );
        assert!(std::fs::read(d.join(KEY_FILE)).unwrap() == id.key_der);
        assert_eq!(
            entries(&d),
            vec![
                CERT_FILE.to_string(),
                KEY_FILE.to_string(),
                "victim".to_string()
            ]
        );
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
