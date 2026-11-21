//! Command line of `loghub-hub`.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use url::Url;

use crate::api::collectors::hub_url_from;

pub const DEFAULT_LISTEN: &str = "0.0.0.0:8443";
pub const DEFAULT_DATA_DIR: &str = "/var/lib/loghub";

#[derive(Debug, Parser)]
#[command(
    name = "loghub-hub",
    version,
    about = "Loghub hub: stores logs and CPU/RAM stats from collectors and serves the dashboard"
)]
pub struct Cli {
    /// Address to serve HTTPS on (UI, API and collector link)
    #[arg(long, value_name = "ADDR", default_value = DEFAULT_LISTEN)]
    pub listen: SocketAddr,

    /// Data directory (database, certificate, secret key); created with mode 0700
    #[arg(
        long,
        value_name = "DIR",
        env = "LOGHUB_DATA_DIR",
        default_value = DEFAULT_DATA_DIR
    )]
    pub data_dir: PathBuf,

    /// Hub URL given to collectors (https:// or wss://), e.g. behind a proxy
    #[arg(long, value_name = "URL", value_parser = parse_public_url)]
    pub public_url: Option<Url>,
}

fn parse_public_url(s: &str) -> Result<Url, String> {
    let url = Url::parse(s).map_err(|e| e.to_string())?;
    hub_url_from(url.as_str())
        .map(|_| url)
        .ok_or_else(|| "must be an https:// or wss:// URL with a plain host name".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let c = Cli::try_parse_from(["loghub-hub"]).unwrap();
        assert_eq!(c.listen, DEFAULT_LISTEN.parse().unwrap());
        assert!(c.public_url.is_none());
        let c = Cli::try_parse_from([
            "loghub-hub",
            "--listen",
            "127.0.0.1:9443",
            "--data-dir",
            "/tmp/x",
            "--public-url",
            "https://logs.example.org",
        ])
        .unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/tmp/x"));
        assert!(c.public_url.is_some());
        assert!(Cli::try_parse_from(["loghub-hub", "--public-url", "http://x.example"]).is_err());
        assert!(Cli::try_parse_from(["loghub-hub", "--listen", "nope"]).is_err());
    }
}
