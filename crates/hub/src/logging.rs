//! Log filter setup shared by `main`.

use tracing_subscriber::EnvFilter;

/// Crates that log request headers (the collector token travels in
/// `Authorization` on the WebSocket upgrade) or key material at debug/trace.
/// Appended after the user's directives so `RUST_LOG` cannot lower them.
const QUIET: &str =
    "tungstenite=info,tokio_tungstenite=info,hyper=info,hyper_util=info,rustls=info,reqwest=info";

/// The filter for `RUST_LOG` value `user` (default `info`; an invalid value
/// also falls back to `info`), with [`QUIET`] forced on top.
pub fn log_filter(user: Option<&str>) -> EnvFilter {
    let base = user
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("info");
    EnvFilter::try_new(format!("{base},{QUIET}"))
        .unwrap_or_else(|_| EnvFilter::new(format!("info,{QUIET}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;
    use tracing_subscriber::layer::SubscriberExt;

    /// Whether `target` at `level` is enabled under `log_filter(user)`.
    fn enabled(user: Option<&str>, target: &'static str, level: Level) -> bool {
        let sub = tracing_subscriber::registry().with(log_filter(user));
        tracing::subscriber::with_default(sub, || match (target, level) {
            ("tungstenite::handshake", Level::TRACE) => {
                tracing::enabled!(target: "tungstenite::handshake", Level::TRACE)
            }
            ("tungstenite::handshake", Level::INFO) => {
                tracing::enabled!(target: "tungstenite::handshake", Level::INFO)
            }
            ("hyper::proto", Level::TRACE) => {
                tracing::enabled!(target: "hyper::proto", Level::TRACE)
            }
            ("rustls", Level::DEBUG) => tracing::enabled!(target: "rustls", Level::DEBUG),
            ("reqwest", Level::TRACE) => tracing::enabled!(target: "reqwest", Level::TRACE),
            ("loghub", Level::TRACE) => tracing::enabled!(target: "loghub", Level::TRACE),
            ("loghub", Level::DEBUG) => tracing::enabled!(target: "loghub", Level::DEBUG),
            ("loghub", Level::INFO) => tracing::enabled!(target: "loghub", Level::INFO),
            _ => unreachable!("add a case"),
        })
    }

    #[test]
    fn rust_log_trace_cannot_reach_header_logging_crates() {
        for user in [
            Some("trace"),
            Some("tungstenite=trace,hyper=trace,rustls=trace,reqwest=trace"),
        ] {
            assert!(
                !enabled(user, "tungstenite::handshake", Level::TRACE),
                "{user:?}"
            );
            assert!(!enabled(user, "hyper::proto", Level::TRACE), "{user:?}");
            assert!(!enabled(user, "rustls", Level::DEBUG), "{user:?}");
            assert!(!enabled(user, "reqwest", Level::TRACE), "{user:?}");
            assert!(
                enabled(user, "tungstenite::handshake", Level::INFO),
                "{user:?}"
            );
        }
        // Our own code still follows RUST_LOG.
        assert!(enabled(Some("trace"), "loghub", Level::TRACE));
    }

    #[test]
    fn default_and_invalid_values_are_info() {
        for user in [None, Some(""), Some("not a [valid filter")] {
            assert!(enabled(user, "loghub", Level::INFO), "{user:?}");
            assert!(!enabled(user, "loghub", Level::DEBUG), "{user:?}");
        }
    }
}
