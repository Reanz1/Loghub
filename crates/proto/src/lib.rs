//! Wire messages exchanged between the Loghub collector and hub.
//!
//! Message enums (`CollectorMsg`, `HubMsg`) are internally tagged with `type`;
//! unit enums serialise as bare snake_case strings; structs as plain objects.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Stdout,
    Stderr,
    Journal,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Container,
    Journal,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Running,
    Exited,
    Restarting,
    Paused,
    Created,
    Unknown,
}

/// A log source on a host. Container keys are `docker:<container name>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub key: String,
    pub name: String,
    pub kind: SourceKind,
    pub stack: Option<String>,
    pub logs_available: bool,
    pub unavailable_reason: Option<String>,
    pub state: SourceState,
    /// The image a container runs. `None` for other sources and from
    /// collectors before 0.2.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInfo {
    /// As the container was created, e.g. `jellyfin/jellyfin:latest`.
    pub reference: String,
    /// Full image id, `sha256:…`.
    pub id: String,
    /// The `org.opencontainers.image.version` label.
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub source: String,
    pub ts_ms: i64,
    pub level: Level,
    pub stream: Stream,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostMetrics {
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub mem_pct: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerMetrics {
    pub source: String,
    pub ts_ms: i64,
    pub cpu_pct: f32,
    pub cpu_docker_pct: f32,
    pub mem_pct: f32,
    pub mem_used_bytes: u64,
    pub mem_limit_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaskRuleSpec {
    pub id: String,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectorConfig {
    pub sample_interval_s: u32,
    pub custom_mask_rules: Vec<MaskRuleSpec>,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self {
            sample_interval_s: 5,
            custom_mask_rules: Vec::new(),
        }
    }
}

/// Messages sent collector -> hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CollectorMsg {
    Hello {
        protocol: u32,
        collector_version: String,
        hostname: String,
        cipher: String,
    },
    Sources {
        sources: Vec<SourceInfo>,
    },
    Logs {
        lines: Vec<LogLine>,
    },
    Metrics {
        host: HostMetrics,
        containers: Vec<ContainerMetrics>,
    },
    Dropped {
        count: u64,
    },
}

/// Messages sent hub -> collector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubMsg {
    Welcome { host_id: String },
    Config { config: CollectorConfig },
    Error { code: String, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_line_json_shape() {
        let m = CollectorMsg::Logs {
            lines: vec![LogLine {
                source: "docker:pihole".into(),
                ts_ms: 1,
                level: Level::Error,
                stream: Stream::Stderr,
                text: "x".into(),
            }],
        };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"type":"logs","lines":[{"source":"docker:pihole","ts_ms":1,"level":"error","stream":"stderr","text":"x"}]}"#
        );
    }

    fn sample_source() -> SourceInfo {
        SourceInfo {
            key: "docker:pihole".into(),
            name: "pihole".into(),
            kind: SourceKind::Container,
            stack: Some("dns".into()),
            logs_available: false,
            unavailable_reason: Some("log driver none".into()),
            state: SourceState::Restarting,
            image: None,
        }
    }

    #[test]
    fn source_info_round_trips_with_and_without_an_image() {
        let without = sample_source();
        let json = serde_json::to_string(&without).unwrap();
        assert!(!json.contains("image"), "{json}");
        assert_eq!(serde_json::from_str::<SourceInfo>(&json).unwrap(), without);

        for version in [Some("10.9.1".to_string()), None] {
            let with = SourceInfo {
                image: Some(ImageInfo {
                    reference: "jellyfin/jellyfin:latest".into(),
                    id: "sha256:abc".into(),
                    version,
                }),
                ..sample_source()
            };
            let json = serde_json::to_string(&with).unwrap();
            assert_eq!(serde_json::from_str::<SourceInfo>(&json).unwrap(), with);
        }
    }

    #[test]
    fn a_source_from_an_old_collector_has_no_image() {
        let old = r#"{"key":"docker:a","name":"a","kind":"container","stack":null,"logs_available":true,"unavailable_reason":null,"state":"running"}"#;
        assert_eq!(serde_json::from_str::<SourceInfo>(old).unwrap().image, None);
    }

    #[test]
    fn every_message_round_trips() {
        let collector = vec![
            CollectorMsg::Hello {
                protocol: PROTOCOL_VERSION,
                collector_version: "0.1.0".into(),
                hostname: "nas".into(),
                cipher: "TLS13_AES_256_GCM_SHA384".into(),
            },
            CollectorMsg::Sources {
                sources: vec![sample_source()],
            },
            CollectorMsg::Logs {
                lines: vec![LogLine {
                    source: "docker:pihole".into(),
                    ts_ms: -5,
                    level: Level::Unknown,
                    stream: Stream::Journal,
                    text: "line".into(),
                }],
            },
            CollectorMsg::Metrics {
                host: HostMetrics {
                    ts_ms: 10,
                    cpu_pct: 12.5,
                    mem_pct: 50.25,
                    mem_used_bytes: 4096,
                    mem_total_bytes: 8192,
                },
                containers: vec![ContainerMetrics {
                    source: "docker:pihole".into(),
                    ts_ms: 10,
                    cpu_pct: 1.5,
                    cpu_docker_pct: 2.5,
                    mem_pct: 3.75,
                    mem_used_bytes: 1024,
                    mem_limit_bytes: 2048,
                }],
            },
            CollectorMsg::Dropped { count: u64::MAX },
        ];
        for m in collector {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(
                serde_json::from_str::<CollectorMsg>(&json).unwrap(),
                m,
                "{json}"
            );
        }

        let hub = vec![
            HubMsg::Welcome {
                host_id: "h1".into(),
            },
            HubMsg::Config {
                config: CollectorConfig {
                    sample_interval_s: 10,
                    custom_mask_rules: vec![MaskRuleSpec {
                        id: "r1".into(),
                        pattern: "secret=\\w+".into(),
                    }],
                },
            },
            HubMsg::Error {
                code: "bad_token".into(),
                message: "nope".into(),
            },
        ];
        for m in hub {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<HubMsg>(&json).unwrap(), m, "{json}");
        }
    }

    #[test]
    fn unknown_type_is_an_error_not_a_panic() {
        assert!(serde_json::from_str::<CollectorMsg>(r#"{"type":"nope"}"#).is_err());
        assert!(serde_json::from_str::<HubMsg>(r#"{"type":"nope"}"#).is_err());
    }

    #[test]
    fn collector_config_default() {
        let c = CollectorConfig::default();
        assert_eq!(c.sample_interval_s, 5);
        assert!(c.custom_mask_rules.is_empty());
    }

    #[test]
    fn enums_serialise_snake_case() {
        assert_eq!(
            serde_json::to_string(&SourceState::Restarting).unwrap(),
            r#""restarting""#
        );
        assert_eq!(
            serde_json::to_string(&SourceKind::Container).unwrap(),
            r#""container""#
        );
        assert_eq!(
            serde_json::to_string(&Stream::Stdout).unwrap(),
            r#""stdout""#
        );
        assert_eq!(serde_json::to_string(&Level::Warn).unwrap(), r#""warn""#);
    }
}
