//! Proxmox VE integration: read-only guest inventory over the PVE API.
//!
//! The API token secret is stored sealed (see [`crate::crypto::secretbox`])
//! and never logged or returned by the API.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use loghub_tls::Fingerprint;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::crypto::secretbox::SecretBox;

pub mod client;
pub mod poller;

use client::{ProxmoxClient, ProxmoxError};

/// Setting key holding the [`ProxmoxConfig`].
pub const CONFIG_SETTING: &str = "proxmox";
/// Setting key holding the last poll outcome.
pub const STATUS_SETTING: &str = "proxmox_status";

/// Stored Proxmox connection settings (setting `proxmox`).
#[derive(Clone, PartialEq, Eq)]
pub struct ProxmoxConfig {
    pub base_url: Url,
    /// `user@realm!name`.
    pub token_id: String,
    /// Secret sealed with the hub's secretbox.
    pub token_secret_sealed: Vec<u8>,
    /// Pinned certificate; `None` until the owner trusts one.
    pub fingerprint: Option<Fingerprint>,
}

impl std::fmt::Debug for ProxmoxConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxmoxConfig")
            .field("base_url", &self.base_url.as_str())
            .field("token_id", &self.token_id)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct StoredConfig {
    base_url: String,
    token_id: String,
    token_secret_sealed: String,
    fingerprint: Option<Fingerprint>,
}

impl ProxmoxConfig {
    /// JSON stored in the settings table.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(StoredConfig {
            base_url: self.base_url.to_string(),
            token_id: self.token_id.clone(),
            token_secret_sealed: B64.encode(&self.token_secret_sealed),
            fingerprint: self.fingerprint,
        })
        .expect("config serialises")
    }

    /// Parses the stored JSON; `None` when it is malformed.
    pub fn from_json(v: &serde_json::Value) -> Option<ProxmoxConfig> {
        let s: StoredConfig = serde_json::from_value(v.clone()).ok()?;
        Some(ProxmoxConfig {
            base_url: Url::parse(&s.base_url).ok()?,
            token_id: s.token_id,
            token_secret_sealed: B64.decode(s.token_secret_sealed).ok()?,
            fingerprint: s.fingerprint,
        })
    }

    /// Opens the sealed secret.
    pub fn open_secret(&self, secrets: &SecretBox) -> Result<String, ProxmoxError> {
        let plain = secrets
            .open(&self.token_secret_sealed)
            .map_err(|_| ProxmoxError::BadConfig)?;
        String::from_utf8(plain).map_err(|_| ProxmoxError::BadConfig)
    }

    /// Client for the stored settings, pinned to the stored fingerprint.
    pub fn client(&self, secrets: &SecretBox) -> Result<ProxmoxClient, ProxmoxError> {
        Ok(ProxmoxClient::new(
            self.base_url.clone(),
            self.token_id.clone(),
            self.open_secret(secrets)?,
            self.fingerprint,
        ))
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
