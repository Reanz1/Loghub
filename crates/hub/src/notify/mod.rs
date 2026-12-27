//! Push notifications to the owner's ntfy or Gotify server: one message per
//! OS update run, and one per batch of container image updates, on any host.
//!
//! The notifier follows [`AppState::live`], so it only ever sees line text as
//! stored, that is already masked. The server token is sealed at rest and is
//! never logged or returned by the API.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use loghub_proto::{SourceInfo, SourceKind};
use loghub_tls::Fingerprint;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::crypto::secretbox::SecretBox;
use crate::store::{self, Store};

pub mod run;
pub mod send;
mod task;

pub use task::{NotifierHandle, spawn};

/// Setting key holding the [`NotifyConfig`].
pub const SETTING: &str = "notifications";

const MAX_URL_BYTES: usize = 512;
const MAX_TOPIC_BYTES: usize = 64;
const MAX_TOKEN_BYTES: usize = 512;
const QUIET_SECS: std::ops::RangeInclusive<u32> = 10..=3600;

/// An OS update log: a followed file named `<os>-updates.log`. The same rule
/// as the web UI's `isUpdatesLog`.
pub fn is_updates_log(source: &SourceInfo) -> bool {
    source.kind == SourceKind::File && source.key.ends_with("-updates.log")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    #[default]
    Ntfy,
    Gotify,
}

impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Service::Ntfy => "ntfy",
            Service::Gotify => "gotify",
        }
    }
}

/// The part of the settings the owner types, apart from the token.
///
/// A save (`PUT`) is a full replace: an omitted field takes its default, so
/// leaving out `enabled` disables notifications and leaving out `fingerprint`
/// removes the pin. Only the token is carried over (see [`update`]).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Input {
    pub enabled: bool,
    pub service: Service,
    pub url: String,
    pub topic: String,
    pub fingerprint: Option<String>,
    pub quiet_secs: u32,
    /// Send a message for OS update runs.
    pub os_updates: bool,
    /// Send a message for container image updates.
    pub container_updates: bool,
}

impl Default for Input {
    fn default() -> Self {
        Input {
            enabled: false,
            service: Service::Ntfy,
            url: String::new(),
            topic: String::new(),
            fingerprint: None,
            quiet_secs: 60,
            os_updates: true,
            container_updates: true,
        }
    }
}

/// The stored token cannot be opened with the hub's secret key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnreadableToken;

/// Stored notification settings (setting `notifications`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    pub enabled: bool,
    pub service: Service,
    /// Server base URL without a trailing slash; empty when unset.
    pub url: String,
    /// ntfy only.
    pub topic: String,
    /// Token sealed with the hub's secretbox, base64.
    pub token_sealed: Option<String>,
    /// Pinned certificate, for a self-signed server.
    pub fingerprint: Option<Fingerprint>,
    /// Silence that ends an update run.
    pub quiet_secs: u32,
    pub os_updates: bool,
    pub container_updates: bool,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        let i = Input::default();
        NotifyConfig {
            enabled: i.enabled,
            service: i.service,
            url: i.url,
            topic: i.topic,
            token_sealed: None,
            fingerprint: None,
            quiet_secs: i.quiet_secs,
            os_updates: i.os_updates,
            container_updates: i.container_updates,
        }
    }
}

// Keep even the sealed token out of logs.
impl std::fmt::Debug for NotifyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyConfig")
            .field("enabled", &self.enabled)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl NotifyConfig {
    /// Everything a send needs is there.
    pub fn complete(&self) -> bool {
        !self.url.is_empty()
            && match self.service {
                Service::Ntfy => !self.topic.is_empty(),
                Service::Gotify => self.token_sealed.is_some(),
            }
    }

    /// The token in the clear, `None` when none is stored.
    pub fn open_token(&self, secrets: &SecretBox) -> Result<Option<String>, UnreadableToken> {
        let Some(sealed) = &self.token_sealed else {
            return Ok(None);
        };
        let bytes = B64.decode(sealed).map_err(|_| UnreadableToken)?;
        let plain = secrets.open(&bytes).map_err(|_| UnreadableToken)?;
        String::from_utf8(plain)
            .map(Some)
            .map_err(|_| UnreadableToken)
    }
}

/// Whether a sealed token is stored, even in settings that no longer parse.
pub fn has_sealed_token(store: &dyn Store) -> store::Result<bool> {
    Ok(store.get_setting(SETTING)?.is_some_and(|v| {
        v.get("token_sealed")
            .and_then(|t| t.as_str())
            .is_some_and(|t| !t.is_empty())
    }))
}

/// The stored settings; defaults when unset or unreadable.
pub fn stored(store: &dyn Store) -> store::Result<NotifyConfig> {
    Ok(match store.get_setting(SETTING)? {
        None => NotifyConfig::default(),
        Some(v) => serde_json::from_value(v).unwrap_or_else(|_| {
            tracing::warn!("stored notification settings are malformed; using defaults");
            NotifyConfig::default()
        }),
    })
}

/// `http(s)://host[:port][/path]`, trailing slashes trimmed.
fn parse_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.len() > MAX_URL_BYTES || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let ok = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|h| !h.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    ok.then(|| url.as_str().trim_end_matches('/').to_string())
}

fn valid_topic(t: &str) -> bool {
    t.len() <= MAX_TOPIC_BYTES
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The settings to store for a save request, or the error code.
///
/// A blank token keeps the stored one, but only for the same service, URL and
/// pinned certificate: a token must never be sent to a server it was not
/// entered for.
pub fn update(
    stored: &NotifyConfig,
    input: Input,
    token: Option<&str>,
    clear_token: bool,
    secrets: &SecretBox,
) -> Result<NotifyConfig, &'static str> {
    let url = match input.url.trim() {
        "" => String::new(),
        raw => parse_url(raw).ok_or("notify_bad_url")?,
    };
    let topic = input.topic.trim().to_string();
    if !valid_topic(&topic) {
        return Err("notify_bad_topic");
    }
    if !QUIET_SECS.contains(&input.quiet_secs) {
        return Err("notify_bad_quiet_secs");
    }
    let fingerprint = match input.fingerprint.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(s) => Some(s.parse().map_err(|_| "bad_fingerprint")?),
    };
    // A pin on plain http would protect nothing.
    if fingerprint.is_some() && url.starts_with("http://") {
        return Err("notify_pin_needs_https");
    }
    let token = token.map(str::trim).filter(|t| !t.is_empty());
    if token.is_some() && clear_token {
        return Err("notify_token_conflict");
    }
    let token_sealed = match token {
        Some(t) => {
            if t.len() > MAX_TOKEN_BYTES || !t.bytes().all(|b| b.is_ascii_graphic()) {
                return Err("notify_bad_token");
            }
            Some(B64.encode(secrets.seal(t.as_bytes())))
        }
        None if clear_token || stored.token_sealed.is_none() => None,
        None if stored.service == input.service
            && stored.url == url
            && stored.fingerprint == fingerprint =>
        {
            stored.token_sealed.clone()
        }
        None => return Err("notify_token_reenter"),
    };
    if input.enabled {
        if url.is_empty() {
            return Err("notify_url_required");
        }
        match input.service {
            Service::Ntfy if topic.is_empty() => return Err("notify_topic_required"),
            Service::Gotify if token_sealed.is_none() => return Err("notify_token_required"),
            _ => {}
        }
    }
    Ok(NotifyConfig {
        enabled: input.enabled,
        service: input.service,
        url,
        topic,
        token_sealed,
        fingerprint,
        quiet_secs: input.quiet_secs,
        os_updates: input.os_updates,
        container_updates: input.container_updates,
    })
}

#[cfg(test)]
mod tests {
    use loghub_proto::SourceState;

    use super::*;

    fn secrets() -> SecretBox {
        let key = B64.encode([7u8; 32]);
        SecretBox::from_env_value(Some(&key), std::path::Path::new("/nonexistent")).unwrap()
    }

    fn input() -> Input {
        Input {
            enabled: true,
            url: "https://ntfy.example.com/".into(),
            topic: "updates".into(),
            ..Input::default()
        }
    }

    fn save(input: Input) -> Result<NotifyConfig, &'static str> {
        update(&NotifyConfig::default(), input, None, false, &secrets())
    }

    #[test]
    fn updates_logs_are_file_sources_with_the_suffix() {
        let source = |key: &str, kind| SourceInfo {
            key: key.into(),
            name: "x".into(),
            kind,
            stack: None,
            logs_available: true,
            unavailable_reason: None,
            state: SourceState::Running,
            image: None,
        };
        let file = |key| is_updates_log(&source(key, SourceKind::File));
        assert!(file("file:/var/log/alpine-updates.log"));
        assert!(!file("file:/var/log/alpine-updates.log.1"));
        assert!(!file("file:/var/log/syslog"));
        assert!(!is_updates_log(&source(
            "docker:x-updates.log",
            SourceKind::Container
        )));
    }

    #[test]
    fn url_is_checked_and_trimmed() {
        assert_eq!(save(input()).unwrap().url, "https://ntfy.example.com");
        for (url, want) in [
            ("http://192.0.2.7:8080/push/", "http://192.0.2.7:8080/push"),
            ("https://example.com", "https://example.com"),
        ] {
            assert_eq!(parse_url(url).as_deref(), Some(want));
        }
        let long = format!("https://example.com/{}", "a".repeat(500));
        for bad in [
            "ftp://example.com",
            "https://u:p@example.com",
            "https://u@example.com",
            "https://example.com/?a=1",
            "https://example.com/#f",
            "example.com",
            "https://exa mple.com",
            long.as_str(),
        ] {
            let got = save(Input {
                url: bad.into(),
                ..input()
            });
            assert_eq!(got.unwrap_err(), "notify_bad_url", "{bad}");
        }
    }

    #[test]
    fn topic_quiet_time_and_fingerprint_are_checked() {
        for topic in ["a/b", "a b", "ä", &"a".repeat(65)] {
            let got = save(Input {
                topic: topic.into(),
                ..input()
            });
            assert_eq!(got.unwrap_err(), "notify_bad_topic", "{topic}");
        }
        for (quiet_secs, ok) in [(9, false), (10, true), (3600, true), (3601, false)] {
            let got = save(Input {
                quiet_secs,
                ..input()
            });
            assert_eq!(got.is_ok(), ok, "{quiet_secs}");
        }
        let got = save(Input {
            fingerprint: Some("nope".into()),
            ..input()
        });
        assert_eq!(got.unwrap_err(), "bad_fingerprint");
    }

    #[test]
    fn enabling_needs_a_complete_target() {
        let err = |i| save(i).unwrap_err();
        assert_eq!(
            err(Input {
                url: String::new(),
                ..input()
            }),
            "notify_url_required"
        );
        assert_eq!(
            err(Input {
                topic: String::new(),
                ..input()
            }),
            "notify_topic_required"
        );
        assert_eq!(
            err(Input {
                service: Service::Gotify,
                ..input()
            }),
            "notify_token_required"
        );
        // Disabled settings may be incomplete.
        assert!(!save(Input::default()).unwrap().complete());
    }

    #[test]
    fn token_is_sealed_kept_only_for_its_server_and_clearable() {
        let sb = secrets();
        let none = NotifyConfig::default();
        let first = update(&none, input(), Some(" tk_secret "), false, &sb).unwrap();
        let json = serde_json::to_string(&first).unwrap();
        assert!(!json.contains("tk_secret"), "{json}");
        assert_eq!(first.open_token(&sb).unwrap().as_deref(), Some("tk_secret"));

        let kept = update(&first, input(), Some(""), false, &sb).unwrap();
        assert_eq!(kept.token_sealed, first.token_sealed);

        let moved = Input {
            url: "https://other.example.com".into(),
            ..input()
        };
        assert_eq!(
            update(&first, moved.clone(), None, false, &sb).unwrap_err(),
            "notify_token_reenter"
        );
        let cleared = update(&first, moved, None, true, &sb).unwrap();
        assert_eq!(cleared.token_sealed, None);

        assert_eq!(
            update(&none, input(), Some("a b"), false, &sb).unwrap_err(),
            "notify_bad_token"
        );
    }

    #[test]
    fn a_new_pin_needs_the_token_again_and_pins_need_https() {
        let sb = secrets();
        let none = NotifyConfig::default();
        let first = update(&none, input(), Some("tk_x"), false, &sb).unwrap();
        let pinned = Input {
            fingerprint: Some(Fingerprint::of_der(b"server").to_string()),
            ..input()
        };
        assert_eq!(
            update(&first, pinned.clone(), None, false, &sb).unwrap_err(),
            "notify_token_reenter"
        );
        let with_pin = update(&first, pinned.clone(), Some("tk_x"), false, &sb).unwrap();
        assert!(update(&with_pin, pinned.clone(), None, false, &sb).is_ok());
        assert_eq!(
            update(&with_pin, input(), None, false, &sb).unwrap_err(),
            "notify_token_reenter"
        );
        let gotify = Input {
            service: Service::Gotify,
            ..input()
        };
        assert_eq!(
            update(&first, gotify, None, false, &sb).unwrap_err(),
            "notify_token_reenter"
        );
        assert_eq!(
            update(&first, input(), Some("tk_y"), true, &sb).unwrap_err(),
            "notify_token_conflict"
        );
        let plain = Input {
            url: "http://192.0.2.7".into(),
            ..pinned
        };
        assert_eq!(save(plain).unwrap_err(), "notify_pin_needs_https");
    }

    #[test]
    fn missing_fields_take_defaults() {
        let c: NotifyConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, NotifyConfig::default());
        assert!(!c.enabled);
        assert!(c.os_updates && c.container_updates);
        assert_eq!((c.service, c.quiet_secs), (Service::Ntfy, 60));
    }
}
