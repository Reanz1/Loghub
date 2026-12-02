use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use loghub_collector::cli::{Cli, Cmd};
use loghub_collector::config::{Config, DEFAULT_CONFIG_PATH};
use loghub_collector::logging::log_filter;
use loghub_collector::{check, identity, run};

fn load_config(path: Option<PathBuf>) -> Result<Config, ExitCode> {
    let explicit = path.is_some();
    let path = path.unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
    Config::load(&path, explicit, |k| std::env::var(k).ok()).map_err(|e| {
        eprintln!("error: {e}");
        ExitCode::from(run::EXIT_CONFIG)
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse(); // usage errors exit 2
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(log_filter(std::env::var("RUST_LOG").ok().as_deref()))
        .init();
    match cli.cmd {
        Cmd::Run { config } => match load_config(config) {
            Ok(cfg) => ExitCode::from(run::run(cfg).await),
            Err(code) => code,
        },
        Cmd::Check { config, json } => match load_config(config) {
            Ok(cfg) => {
                let report = check::run(&cfg).await;
                if json {
                    println!(
                        "{}",
                        serde_json::to_string(&report).expect("report serializes")
                    );
                } else {
                    print!("{}", report.text());
                }
                ExitCode::from(if report.ok {
                    run::EXIT_OK
                } else {
                    run::EXIT_FAILURE
                })
            }
            Err(code) => code,
        },
        Cmd::Fingerprint { config } => match load_config(config) {
            Ok(cfg) => match identity::load(&cfg.state_dir) {
                Ok(Some(id)) => {
                    println!("{}", id.fingerprint);
                    ExitCode::from(run::EXIT_OK)
                }
                Ok(None) => {
                    eprintln!(
                        "no listen certificate yet: it is created when the collector first starts in listen mode"
                    );
                    ExitCode::from(run::EXIT_FAILURE)
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::from(run::EXIT_FAILURE)
                }
            },
            Err(code) => code,
        },
    }
}
