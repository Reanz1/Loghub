//! Command line.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "loghub-collector",
    version,
    about = "Loghub collector: sends container logs and CPU/RAM stats to the hub"
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Collect and send until stopped (SIGTERM / Ctrl-C)
    Run {
        /// Config file [default: /etc/loghub/collector.toml]
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Check config, Docker access and the hub link, then exit
    Check {
        /// Config file [default: /etc/loghub/collector.toml]
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// Machine-readable result on stdout
        #[arg(long)]
        json: bool,
    },
    /// Print the listen-mode certificate fingerprint to pin in the hub
    Fingerprint {
        /// Config file [default: /etc/loghub/collector.toml]
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}
