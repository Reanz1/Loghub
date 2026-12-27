//! `loghub-hub`: data dir, store, secret key, certificate, TLS strength,
//! Proxmox poller, then the HTTPS server until SIGINT/SIGTERM.
//!
//! Exit codes: 0 clean stop, 1 runtime failure, 2 usage error.

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use loghub_hub::api::{self, settings};
use loghub_hub::cli::Cli;
use loghub_hub::crypto::secretbox::{self, SecretBox};
use loghub_hub::crypto::tls::{self, ServerTls};
use loghub_hub::logging::log_filter;
use loghub_hub::notify;
use loghub_hub::proxmox::{self, CONFIG_SETTING};
use loghub_hub::state::AppState;
use loghub_hub::store::{SqliteStore, Store};
use tokio::signal::unix::{Signal, SignalKind, signal};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

#[tokio::main]
async fn main() -> ExitCode {
    // Everything the hub creates (database, WAL, keys) is owner-only.
    // SAFETY: umask(2) only swaps the process file-mode mask; it cannot fail.
    unsafe { libc::umask(0o077) };
    let cli = Cli::parse(); // usage errors exit 2
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_env_filter(log_filter(std::env::var("RUST_LOG").ok().as_deref()))
        .init();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("loghub: error: {msg}");
            ExitCode::from(1)
        }
    }
}

/// Creates `dir` with mode 0700, or tightens an existing one to 0700.
fn prepare_data_dir(dir: &Path) -> Result<(), String> {
    let shown = dir.display();
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("cannot create data dir {shown}: {e}"))?;
    let meta = std::fs::metadata(dir).map_err(|e| format!("data dir {shown}: {e}"))?;
    if !meta.is_dir() {
        return Err(format!("data dir {shown} is not a directory"));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot set mode 0700 on data dir {shown}: {e}"))?;
        tracing::info!(dir = %shown, "data dir mode set to 0700");
    }
    Ok(())
}

/// Refuses to start when `secret.key` is gone (and no env key is set) while
/// sealed credentials (Proxmox, notification token) are stored: a new key
/// could not open them.
fn check_secret_key(dir: &Path, store: &dyn Store) -> Result<(), String> {
    if std::env::var_os(secretbox::ENV_VAR).is_some() {
        return Ok(());
    }
    let path = dir.join(secretbox::KEY_FILE);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Ok(()),
    }
    let read_err = |e| format!("cannot read settings: {e}");
    let what = if store
        .get_setting(CONFIG_SETTING)
        .map_err(read_err)?
        .is_some()
    {
        "Proxmox credentials"
    } else if notify::stored(store)
        .map_err(read_err)?
        .token_sealed
        .is_some()
    {
        "a notification token"
    } else {
        return Ok(());
    };
    Err(format!(
        "{} is missing but {what} sealed with it is stored; \
         restore the file or set {env} (a new key would make it unreadable)",
        path.display(),
        env = secretbox::ENV_VAR
    ))
}

async fn run(cli: Cli) -> Result<(), String> {
    let dir = cli.data_dir.as_path();
    prepare_data_dir(dir)?;
    let db = dir.join("loghub.db");
    let store: Arc<dyn Store> =
        Arc::new(SqliteStore::open(&db).map_err(|e| format!("cannot open {}: {e}", db.display()))?);
    check_secret_key(dir, store.as_ref())?;
    let secrets = SecretBox::load_or_create(dir).map_err(|e| format!("secret key: {e}"))?;
    let cert = tls::load_or_create(dir).map_err(|e| format!("tls certificate: {e}"))?;
    let strength = settings::stored_strength(store.as_ref())
        .map_err(|e| format!("cannot read settings: {e}"))?;
    let server_tls =
        Arc::new(ServerTls::new(&cert, strength).map_err(|e| format!("tls config: {e}"))?);
    let mut state = AppState::new(store, secrets, cert.fingerprint, cli.public_url)
        .map_err(|e| format!("cannot read admin: {e}"))?;
    state.server_tls = Some(server_tls.clone());

    let listener = std::net::TcpListener::bind(cli.listen)
        .map_err(|e| format!("cannot listen on {}: {e}", cli.listen))?;
    let server = axum_server::from_tcp_rustls(listener, server_tls.rustls_config())
        .map_err(|e| format!("cannot listen on {}: {e}", cli.listen))?;
    // Handlers are installed now, before the hub reports itself ready, so an
    // early SIGINT/SIGTERM is a clean stop rather than the default kill.
    let int = signal(SignalKind::interrupt()).map_err(|e| format!("SIGINT handler: {e}"))?;
    let term = signal(SignalKind::terminate()).map_err(|e| format!("SIGTERM handler: {e}"))?;

    eprintln!("loghub: tls fingerprint: {}", cert.fingerprint);
    if let Some(code) = state.current_setup_code() {
        eprintln!("loghub: setup code: {code}");
    }
    tracing::info!(listen = %cli.listen, ?strength, "loghub hub listening");

    let poller = proxmox::poller::spawn(state.clone());
    let retention = loghub_hub::retention::spawn(state.store.clone());
    let history = loghub_hub::history::spawn(&state);
    let notifier = notify::spawn(&state);
    let dialer = loghub_hub::dialer::spawn(state.clone());
    let handle = axum_server::Handle::new();
    tokio::spawn(shutdown_on_signal(int, term, handle.clone(), state.clone()));
    let app = api::router(state);
    let res = server
        .handle(handle)
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await;
    poller.abort();
    retention.abort();
    history.abort();
    notifier.abort();
    dialer.abort();
    res.map_err(|e| format!("server: {e}"))?;
    tracing::info!("loghub hub stopped");
    Ok(())
}

async fn shutdown_on_signal(
    mut int: Signal,
    mut term: Signal,
    handle: axum_server::Handle<SocketAddr>,
    state: AppState,
) {
    tokio::select! {
        _ = int.recv() => {}
        _ = term.recv() => {}
    }
    tracing::info!("shutting down");
    state.registry.kick_all();
    handle.graceful_shutdown(Some(SHUTDOWN_GRACE));
}
