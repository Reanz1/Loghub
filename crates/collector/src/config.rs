//! Collector settings: TOML file plus environment overrides.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use loghub_tls::Fingerprint;
use serde::Deserialize;
use url::Url;

use crate::host::hostname;
use crate::link::LinkConfig;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/loghub/collector.toml";
/// Default `listen` address.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8444";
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
    mode: Option<String>,
    listen: Option<String>,
    allow_from: Option<Vec<String>>,
    hub_url: Option<String>,
    token: Option<String>,
    fingerprint: Option<String>,
    docker_host: Option<String>,
    state_dir: Option<String>,
    allow: Option<Vec<String>>,
}

/// How the collector and hub connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkMode {
    /// The collector dials the hub.
    Dial { hub_url: Url },
    /// The hub dials the collector.
    Listen {
        addr: SocketAddr,
        /// Accepted hub addresses; empty accepts any.
        allow_from: Vec<IpAddr>,
    },
}

#[derive(Clone)]
pub struct Config {
    pub link: LinkMode,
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
            .field("link", &self.link)
            .field("token", &"<redacted>")
            .field("fingerprint", &self.fingerprint)
            .field("docker_host", &self.docker_host)
            .field("state_dir", &self.state_dir)
            .field("allow", &self.allow)
            .finish()
    }
}

impl Config {
    /// Dial-mode link settings for `hub_url` (from [`LinkMode::Dial`]).
    pub fn link_config(&self, hub_url: &Url) -> LinkConfig {
        LinkConfig {
            hub_url: hub_url.clone(),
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

        let mode = pick("LOGHUB_MODE", file.mode);
        let listen = match mode.as_deref().map(str::trim) {
            None | Some("dial") => false,
            Some("listen") => true,
            Some(_) => return Err(err("mode must be \"dial\" or \"listen\"")),
        };
        let link = if listen {
            let addr =
                pick("LOGHUB_LISTEN", file.listen).unwrap_or_else(|| DEFAULT_LISTEN.to_string());
            let addr = addr
                .trim()
                .parse::<SocketAddr>()
                .map_err(|_| err("listen is not a valid address (for example 0.0.0.0:8444)"))?;
            let raw: Vec<String> = match env("LOGHUB_ALLOW_FROM").filter(|v| !v.trim().is_empty()) {
                Some(v) => v.split(',').map(str::to_string).collect(),
                None => file.allow_from.unwrap_or_default(),
            };
            let allow_from = raw
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| {
                    s.parse::<IpAddr>()
                        .map_err(|_| err(format!("allow_from: \"{s}\" is not an IP address")))
                })
                .collect::<Result<Vec<_>, _>>()?;
            LinkMode::Listen { addr, allow_from }
        } else {
            let hub_url = pick("LOGHUB_HUB_URL", file.hub_url)
                .ok_or_else(|| err("hub_url missing (set it in the file or LOGHUB_HUB_URL)"))?;
            let hub_url = Url::parse(hub_url.trim())
                .map_err(|e| err(format!("hub_url is not a valid URL: {e}")))?;
            if hub_url.scheme() != "wss" {
                return Err(err("hub_url must use wss://"));
            }
            LinkMode::Dial { hub_url }
        };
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
            link,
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
        let LinkMode::Dial { hub_url } = &c.link else {
            panic!("dial expected")
        };
        assert_eq!(hub_url.host_str(), Some("b"));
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

    fn load_env(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        Config::load(Path::new("/nonexistent"), false, env(pairs))
    }

    #[test]
    fn listen_mode_defaults() {
        let c = load_env(&[
            ("LOGHUB_MODE", "listen"),
            ("LOGHUB_TOKEN", "t"),
            ("LOGHUB_FINGERPRINT", FP),
        ])
        .unwrap();
        assert_eq!(
            c.link,
            LinkMode::Listen {
                addr: "0.0.0.0:8444".parse().unwrap(),
                allow_from: vec![]
            }
        );
    }

    #[test]
    fn listen_mode_from_file() {
        let p = write(&format!(
            "mode = \"listen\"\nlisten = \"127.0.0.1:9000\"\nallow_from = [\"192.0.2.10\"]\n\
             token = \"t\"\nfingerprint = \"{FP}\"\n"
        ));
        let c = Config::load(&p, true, env(&[])).unwrap();
        assert_eq!(
            c.link,
            LinkMode::Listen {
                addr: "127.0.0.1:9000".parse().unwrap(),
                allow_from: vec!["192.0.2.10".parse().unwrap()]
            }
        );
    }

    #[test]
    fn allow_from_env_is_comma_separated() {
        let c = load_env(&[
            ("LOGHUB_MODE", "listen"),
            ("LOGHUB_TOKEN", "t"),
            ("LOGHUB_FINGERPRINT", FP),
            ("LOGHUB_ALLOW_FROM", "192.0.2.10, 2001:db8::1,"),
        ])
        .unwrap();
        let LinkMode::Listen { allow_from, .. } = c.link else {
            panic!("listen expected")
        };
        assert_eq!(
            allow_from,
            vec![
                "192.0.2.10".parse::<IpAddr>().unwrap(),
                "2001:db8::1".parse().unwrap()
            ]
        );
    }

    #[test]
    fn bad_mode_listen_allow_from_are_config_errors() {
        let base = [("LOGHUB_TOKEN", "t"), ("LOGHUB_FINGERPRINT", FP)];
        let with = |extra: &[(&'static str, &'static str)]| {
            let mut v = base.to_vec();
            v.extend_from_slice(extra);
            load_env(&v).unwrap_err().to_string()
        };
        assert_eq!(
            with(&[("LOGHUB_MODE", "push")]),
            "config: mode must be \"dial\" or \"listen\""
        );
        assert_eq!(
            with(&[("LOGHUB_MODE", "listen"), ("LOGHUB_LISTEN", "nope")]),
            "config: listen is not a valid address (for example 0.0.0.0:8444)"
        );
        assert_eq!(
            with(&[
                ("LOGHUB_MODE", "listen"),
                ("LOGHUB_ALLOW_FROM", "192.0.2.1,host")
            ]),
            "config: allow_from: \"host\" is not an IP address"
        );
    }

    #[test]
    fn dial_is_default_and_needs_hub_url() {
        let e = load_env(&[("LOGHUB_TOKEN", "t"), ("LOGHUB_FINGERPRINT", FP)]).unwrap_err();
        assert_eq!(
            e.to_string(),
            "config: hub_url missing (set it in the file or LOGHUB_HUB_URL)"
        );
    }
}
