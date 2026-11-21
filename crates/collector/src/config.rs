//! Collector settings: TOML file plus environment overrides.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use loghub_tls::Fingerprint;
use serde::Deserialize;
use url::Url;

use crate::host::hostname;
use crate::link::LinkConfig;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/loghub/collector.toml";
const DEFAULT_STATE_DIR: &str = "/var/lib/loghub-collector";
const DEFAULT_ALLOW: &str = "/var/log";

/// A config problem. Displays as `config: <what>`; maps to exit code 2.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError(String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "config: {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

fn err(msg: impl Into<String>) -> ConfigError {
    ConfigError(msg.into())
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    hub_url: Option<String>,
    token: Option<String>,
    fingerprint: Option<String>,
    docker_host: Option<String>,
    state_dir: Option<String>,
    allow: Option<Vec<String>>,
}

#[derive(Clone)]
pub struct Config {
    pub hub_url: Url,
    pub token: String,
    pub fingerprint: Fingerprint,
    pub docker_host: Option<String>,
    pub state_dir: PathBuf,
    /// Paths a file source may read (phase 2).
    pub allow: Vec<PathBuf>,
}

// Hand-written so the token can never reach a log through `{:?}`.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("hub_url", &self.hub_url.as_str())
            .field("token", &"<redacted>")
            .field("fingerprint", &self.fingerprint)
            .field("docker_host", &self.docker_host)
            .field("state_dir", &self.state_dir)
            .field("allow", &self.allow)
            .finish()
    }
}

impl Config {
    /// Hub link settings derived from this config.
    pub fn link_config(&self) -> LinkConfig {
        LinkConfig {
            hub_url: self.hub_url.clone(),
            token: self.token.clone(),
            pin: self.fingerprint,
            hostname: hostname(),
        }
    }

    /// Reads `path` (a missing file is fine unless `explicit`), then applies
    /// env overrides read through `env`. Non-empty env values win.
    pub fn load(
        path: &Path,
        explicit: bool,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Config, ConfigError> {
        let file = match std::fs::read_to_string(path) {
            Ok(text) => {
                warn_if_world_readable(path);
                toml::from_str::<FileConfig>(&text)
                    .map_err(|e| err(format!("{}: {}", path.display(), e.message())))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => {
                FileConfig::default()
            }
            Err(e) => return Err(err(format!("cannot read {}: {e}", path.display()))),
        };
        let pick =
            |name: &str, file: Option<String>| env(name).filter(|v| !v.trim().is_empty()).or(file);

        let hub_url = pick("LOGHUB_HUB_URL", file.hub_url)
            .ok_or_else(|| err("hub_url missing (set it in the file or LOGHUB_HUB_URL)"))?;
        let hub_url = Url::parse(hub_url.trim())
            .map_err(|e| err(format!("hub_url is not a valid URL: {e}")))?;
        if hub_url.scheme() != "wss" {
            return Err(err("hub_url must use wss://"));
        }
        let token = pick("LOGHUB_TOKEN", file.token)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .ok_or_else(|| err("token missing (set it in the file or LOGHUB_TOKEN)"))?;
        let fp = pick("LOGHUB_FINGERPRINT", file.fingerprint)
            .ok_or_else(|| err("fingerprint missing (set it in the file or LOGHUB_FINGERPRINT)"))?;
        let fingerprint = Fingerprint::from_str(fp.trim())
            .map_err(|e| err(format!("fingerprint invalid: {e}")))?;
        let docker_host = pick("DOCKER_HOST", file.docker_host);
        let state_dir = pick("LOGHUB_STATE_DIR", file.state_dir)
            .unwrap_or_else(|| DEFAULT_STATE_DIR.to_string());
        let allow = file
            .allow
            .unwrap_or_else(|| vec![DEFAULT_ALLOW.to_string()])
            .into_iter()
            .map(PathBuf::from)
            .collect();
        Ok(Config {
            hub_url,
            token,
            fingerprint,
            docker_host,
            state_dir: PathBuf::from(state_dir),
            allow,
        })
    }
}

fn warn_if_world_readable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o004 != 0
    {
        tracing::warn!(path = %path.display(), "config file is world-readable but holds the token; chmod 600");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const FP: &str = "sha256:0000000000000000000000000000000000000000000000000000000000000000";

    fn write(body: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "loghub-cfg-{}-{}.toml",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&p, body).unwrap();
        p
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn env_overrides_file_values() {
        let p = write(&format!(
            "hub_url = \"wss://a:1\"\ntoken = \"file\"\nfingerprint = \"{FP}\"\n"
        ));
        let c = Config::load(
            &p,
            true,
            env(&[("LOGHUB_HUB_URL", "wss://b:2"), ("LOGHUB_TOKEN", "envtok")]),
        )
        .unwrap();
        assert_eq!(c.hub_url.host_str(), Some("b"));
        assert_eq!(c.token, "envtok");
    }

    #[test]
    fn defaults_apply() {
        let c = Config::load(
            Path::new("/nonexistent/x.toml"),
            false,
            env(&[
                ("LOGHUB_HUB_URL", "wss://h:1"),
                ("LOGHUB_TOKEN", "t"),
                ("LOGHUB_FINGERPRINT", FP),
            ]),
        )
        .unwrap();
        assert_eq!(c.state_dir, PathBuf::from("/var/lib/loghub-collector"));
        assert_eq!(c.allow, vec![PathBuf::from("/var/log")]);
        assert!(c.docker_host.is_none());
    }

    #[test]
    fn fingerprint_is_trimmed() {
        let padded = format!(" {FP}\n");
        let e = env(&[
            ("LOGHUB_HUB_URL", "wss://h:1"),
            ("LOGHUB_TOKEN", "t"),
            ("LOGHUB_FINGERPRINT", &padded),
        ]);
        assert!(Config::load(Path::new("/nonexistent"), false, e).is_ok());
    }

    #[test]
    fn explicit_missing_file_is_error() {
        let e = Config::load(Path::new("/nonexistent/x.toml"), true, env(&[])).unwrap_err();
        assert!(e.to_string().starts_with("config: cannot read"));
    }

    #[test]
    fn debug_hides_token() {
        let c = Config::load(
            Path::new("/nonexistent"),
            false,
            env(&[
                ("LOGHUB_HUB_URL", "wss://h:1"),
                ("LOGHUB_TOKEN", "sekrit"),
                ("LOGHUB_FINGERPRINT", FP),
            ]),
        )
        .unwrap();
        assert!(!format!("{c:?}").contains("sekrit"));
    }
}
