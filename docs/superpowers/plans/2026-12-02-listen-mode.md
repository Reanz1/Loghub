# Listen Mode (hub connects to the collector) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An opt-in collector mode in which the hub opens the connection to the collector, so that networks which must never reach the hub can still be collected.

**Architecture:** Only the TCP/TLS direction is reversed. The collector accepts a mutually authenticated TLS 1.3 connection from the hub, then runs its normal WebSocket *client* handshake (bearer token, `Hello`) on that stream; the hub serves its existing `/ingest/v1` route on the stream it dialed. The hub's ingest code and the collector's send loop are shared by both modes; `crates/proto` does not change.

**Tech Stack:** Rust 2024 (tokio, rustls 0.23 ring, tokio-rustls, tokio-tungstenite 0.30, axum 0.8, hyper 1 + hyper-util, rusqlite, rcgen), Svelte 5 runes + vitest, POSIX sh (BusyBox-compatible).

**Spec:** `docs/superpowers/specs/2026-12-02-listen-mode-design.md` (read it first; section numbers below refer to it).

## Global Constraints

- Branch `listen-mode` from `main`. The spec and this plan are untracked files: commit both first (`docs: listen mode design and plan`). Local commits only; never push, tag, publish images or touch Docker Hub. Releasing 0.2.0 needs the owner's explicit word (see "After the plan").
- Leave `git stash` entry "ha-addon WIP" alone. Do not edit `homeassistant/`.
- Commit trailer: the attribution line your session gives you. Run `/simplify` before each code commit (not for docs-only or test-only commits).
- `dial` stays the default. No installer, wizard, upgrade or migration may switch a collector to listen mode unless the user chooses it.
- `PROTOCOL_VERSION` stays `1`; no file under `crates/proto` changes.
- Default listen address `0.0.0.0:8444`; default dial port `8444`.
- Limits: at most `2` connections on the collector port; handshake time limit `10 s`; hub connect, TLS and request-header limits `10 s` each; hub retry delay `1 s` doubling to `30 s`, ±20 % jitter, reset after a session of `30 s`.
- Collector exit codes are unchanged (0, 1, 2, 3). In listen mode no remote event ends the process; exit 3 happens only in dial mode.
- Never log tokens, keys or line text. `Debug` output of any type holding a token or key must redact it.
- Phase-1 constraints still hold: one `rustls`, ring provider only (`cargo tree -p loghub-collector -i aws-lc-rs` and `-i openssl-sys` must both print "did not match any packages"), logs to stderr, machine output to stdout, no `{@html` in `web/src`.
- Public-repo hygiene: code, tests, docs and examples use `192.0.2.0/24`, `2001:db8::/32` and `*.lan`/`*.invalid` names only. Never the owner's real addresses.
- New dependencies allowed, nothing else: collector `rcgen` and `tokio-rustls` (move from dev-dependencies to dependencies); hub `hyper` (`http1`, `server`), `hyper-util` (`tokio`, `service`), `tokio-rustls`, and tokio feature `net`. Add `hyper = "1"` and `hyper-util = "0.1"` to `[workspace.dependencies]`.
- APIs below were checked against the vendored sources (hyper 1.12.0, hyper-util 0.1.21, tokio-tungstenite 0.30.0, rustls 0.23.46, axum 0.8.9, rcgen 0.14.10 in `~/.cargo/registry/src`). Check any other call there before using it.
- Gates before every commit: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the tests of each touched crate. Web: `npm test` and `npm run check` in `web/`.

## Review Focus

1. The hub restarts, or the link goes half-open: the collector must accept the hub's new connection while the old one still looks alive, and switch to it without waiting 75 s. → Task 3 `newer_hub_connection_replaces_the_current_one`.
2. A typo in the dashboard points collector B's address at collector A's host: A must keep running and B must show "token belongs to another collector". → Task 3 `http_401_from_hub_keeps_listening`, Task 6 `token_of_another_collector_is_rejected`.
3. A collector is purged and reinstalled (new certificate) while the hub holds the old pin: a clear "certificate changed" status and a one-click recovery, not a silent retry loop. → Task 6 `changed_collector_certificate_is_refused`, Task 8 Forget-certificate test.
4. An update while the old service still holds the port: `check` must warn, not fail, or `install.sh` leaves the service stopped. → Task 4 `listen_check_reports_port_in_use_as_warning`.
5. The collector listens on `[::]`: the hub's IPv4 address arrives as `::ffff:a.b.c.d` and must still match `allow_from`. → Task 3 `allowed_rules`.

## File Structure

| File | Responsibility |
|---|---|
| `crates/tls/src/lib.rs` (modify) | Mutual-pin TLS configs: listener (collector) and dialer (hub) |
| `crates/collector/src/link.rs` (modify) | Session code over any stream: `upgrade`, `await_welcome`, `pump` |
| `crates/collector/src/identity.rs` (create) | Collector certificate and key in the state directory |
| `crates/collector/src/listen.rs` (create) | Accept loop (allow-list, cap, TLS, handshake) and session loop |
| `crates/collector/src/config.rs`, `run.rs`, `check.rs`, `cli.rs`, `main.rs` (modify) | `LinkMode`, wiring, `check` items, `fingerprint` command |
| `crates/hub/src/store/migrations/004_collector_link.sql` (create), `store/mod.rs`, `store/sqlite.rs` (modify) | `dial_addr`, `peer_fingerprint` |
| `crates/hub/src/dialer.rs` (create) | Address rules, dial tasks, link status |
| `crates/hub/src/ingest/mod.rs`, `state.rs`, `crypto/tls.rs`, `main.rs` (modify) | Dialed-connection route, state, client config, startup |
| `crates/hub/src/api/collectors.rs` (modify), `deploy/collector/compose.listen.yaml` (create) | Enrol/list/patch API, listen-mode commands |
| `web/src/lib/types.ts`, `format.ts`, `views/AddCollectorDialog.svelte`, `views/SourcesSettings.svelte` (modify) | Dialog choice, collectors table |
| `deploy/collector/install.sh`, `openrc-collector.sh`, `systemd-collector.sh` (modify) | `--listen`, `--allow-from`, wizard questions |
| `README.md`, `docs/checklists/listen-mode.md`, version files | Docs, owner checklist, 0.2.0 |

---

### Task 1: Mutual-pin TLS configs

**Files:**
- Modify: `crates/tls/src/lib.rs` (new items after `server_config`; tests in its `mod tests`)

**Interfaces:**
- Consumes: `Fingerprint`, `PinnedVerifier`, `Strength`, `server_suites`, `client_suites`, `ring_provider`, `MISMATCH_TEXT` (same file).
- Produces:

```rust
/// Client-certificate verifier trusting only the pinned leaf (the hub).
pub struct PinnedClientVerifier { /* pin, algs */ }
impl PinnedClientVerifier { pub fn new(pin: Fingerprint) -> Arc<Self>; }

/// Collector listen-mode server config.
pub fn listener_server_config(cert_der: Vec<u8>, key_der: Vec<u8>, hub_pin: Fingerprint)
    -> Result<Arc<rustls::ServerConfig>, Error>;

/// What the dialing hub requires of the collector's certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerPin { Pinned(Fingerprint), FirstUse }

/// Hub dial config: presents `cert_der` as the client certificate.
pub fn dialer_client_config(cert_der: Vec<u8>, key_der: Vec<u8>, s: Strength, peer: PeerPin)
    -> Result<Arc<rustls::ClientConfig>, Error>;
```

- [ ] **Step 1: Write the failing tests.** Add a helper `mutual(client, server) -> (Result<Fingerprint, String>, Result<(), String>)` that runs one in-memory handshake, then has the client read once (TLS 1.3 reports a refused client certificate only on the first read) and returns the fingerprint of the peer certificate the client saw, plus the server-side result.

```rust
// C = collector cert, H = hub cert, X = unrelated cert (all from test_cert()).
mutual_pins_succeed:            listener(C, pin H) + dialer(H, Auto, Pinned(fp C)) -> (Ok(fp C), Ok(())); TLS 1.3; ALPN "http/1.1"
first_use_reports_the_collector_cert: dialer(H, Auto, FirstUse) -> client Ok(fp C)
wrong_hub_cert_is_refused_by_listener: dialer(X, ..) -> server Err containing MISMATCH_TEXT
client_without_cert_is_refused:  pinned_client_config(fp C) -> server Err
pinned_dialer_refuses_changed_collector_cert: Pinned(fp X) -> client Err containing MISMATCH_TEXT
stolen_hub_cert_without_key_is_refused: client resolver serving H's cert with X's key -> server Err containing "BadSignature"
first_use_still_checks_the_handshake_signature: stolen_cert_server(TLS13) + FirstUse -> client Err containing "BadSignature"
forced_strength_wins_when_dialing: for Aes256/ChaCha20/Aes128 the negotiated suite is the forced one
listener_refuses_tls12:          a TLS 1.2-only client -> Err
```

- [ ] **Step 2: Run** `cargo test -p loghub-tls` → the new tests fail to compile (items missing).
- [ ] **Step 3: Implement.**
  - `PinnedClientVerifier`: `impl rustls::server::danger::ClientCertVerifier` with `root_hint_subjects() -> &[]`, `verify_client_cert` comparing `Fingerprint::of_der(end_entity)` to the pin (same `FingerprintMismatch` error as `PinnedVerifier`), signature checks delegated to `rustls::crypto::verify_tls1{2,3}_signature`. Client auth stays mandatory (trait default).
  - `listener_server_config`: TLS 1.3 only, provider suites `client_suites()`, `ignore_client_order = true` (this CPU's order wins when the hub offers several), ALPN `http/1.1`, `.with_client_cert_verifier(PinnedClientVerifier::new(hub_pin))`.
  - `dialer_client_config`: TLS 1.3 only, provider suites `server_suites(s)`, ALPN `http/1.1`, `.with_client_auth_cert(..)`; verifier `PinnedVerifier::new(fp)` for `Pinned`, and for `FirstUse` a private verifier that accepts any leaf but verifies handshake signatures like `PinnedVerifier` does.
  - Update the module doc comment: both link directions.
- [ ] **Step 4: Run** `cargo test -p loghub-tls` → all pass (old and new).
- [ ] **Step 5: Commit** `feat(tls): mutual-pin configs for the hub-dials link`.

---

### Task 2: Collector session code over any stream

Pure refactor plus two new entry points. Dial-mode behaviour must not change.

**Files:**
- Modify: `crates/collector/src/link.rs`

**Interfaces:**
- Produces:

```rust
pub enum PumpEnd<T> { Closed, Stopped, Interrupted(T) }

/// WebSocket client handshake on an established stream, then `Hello`.
/// Request: GET ws://loghub-hub/ingest/v1 with `Authorization: Bearer <token>`.
pub async fn upgrade<S>(stream: S, token: &str, hostname: &str, cipher: String)
    -> Result<WebSocketStream<S>, LinkError>
where S: AsyncRead + AsyncWrite + Unpin;

pub async fn await_welcome<S>(ws: &mut WebSocketStream<S>, on_config: impl FnMut(CollectorConfig))
    -> Result<String, LinkError>
where S: AsyncRead + AsyncWrite + Unpin;

/// The flush/read loop of today's `run_inner`. `interrupt` is polled only at
/// the top of the loop, never during a flush.
pub async fn pump<S, I>(ws: &mut WebSocketStream<S>, outbox: &Arc<Mutex<Outbox>>,
    notify: &Arc<Notify>, config_tx: &watch::Sender<CollectorConfig>,
    stop: Option<watch::Receiver<bool>>, idle: Duration, interrupt: I)
    -> Result<PumpEnd<I::Output>, LinkError>
where S: AsyncRead + AsyncWrite + Unpin, I: Future;
```

- [ ] **Step 1: Write the failing tests** (in `link.rs` `mod tests`, using `tokio::io::duplex` and `tokio_tungstenite::accept_hdr_async` as the peer):

```rust
upgrade_sends_bearer_and_hello: peer sees header Authorization == "Bearer tok123"; first message is Hello { hostname: "h1", protocol: PROTOCOL_VERSION, .. }
upgrade_maps_401_to_rejected:  peer answers "HTTP/1.1 401 Unauthorized" -> Err(LinkError::Rejected(_))
pump_interrupt_does_not_lose_a_queued_line: one line in the outbox; interrupt resolves with 7 after the peer received it -> Ok(PumpEnd::Interrupted(7)), peer got exactly that line, outbox empty, no drop count
pump_stop_flushes_then_returns_stopped: stop = true with one line queued -> peer receives it, Ok(PumpEnd::Stopped)
```

- [ ] **Step 2: Run** `cargo test -p loghub-collector link::` → fail (items missing).
- [ ] **Step 3: Implement.** `upgrade` uses `tokio_tungstenite::client_async_with_config` under `CONNECT_TIMEOUT` and `classify_connect`. `run_inner` becomes `open` (unchanged) → `await_welcome` → `pump(.., std::future::pending::<std::convert::Infallible>())`, mapping `Closed | Stopped` to `Ok(())`. Keep `run`, `run_until_stopped`, `probe`, `READ_IDLE_TIMEOUT` and their signatures.
- [ ] **Step 4: Run** `cargo test -p loghub-collector` and `cargo test -p loghub-hub --test ingest` → all pass; the eight existing `link_*`/`failed_batch_*`/`silent_hub_*`/`stop_flushes_*` tests are untouched.
- [ ] **Step 5: Commit** `refactor(collector): session loop over any stream`.

---

### Task 3: Collector identity and listener

**Files:**
- Create: `crates/collector/src/identity.rs`, `crates/collector/src/listen.rs`
- Modify: `crates/collector/src/lib.rs` (`pub mod identity; pub mod listen;`), `crates/collector/Cargo.toml` (`rcgen.workspace = true`, `tokio-rustls.workspace = true` under `[dependencies]`)

**Interfaces:**
- Consumes: Task 1 `listener_server_config`, `dialer_client_config`, `PeerPin` (tests); Task 2 `upgrade`, `await_welcome`, `pump`, `PumpEnd`.
- Produces:

```rust
// identity.rs
pub const CERT_FILE: &str = "listen-cert.der";
pub const KEY_FILE: &str = "listen-key.der";
pub struct Identity { pub cert_der: Vec<u8>, pub key_der: Vec<u8>, pub fingerprint: Fingerprint } // Debug prints the fingerprint only
pub fn load(state_dir: &Path) -> std::io::Result<Option<Identity>>;   // Ok(None): neither file exists
pub fn load_or_create(state_dir: &Path) -> std::io::Result<Identity>;

// listen.rs
pub const MAX_CONNS: usize = 2;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub type HubStream = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
pub struct ListenConfig { pub allow_from: Vec<IpAddr>, pub tls: Arc<rustls::ServerConfig>,
    pub token: String, pub hostname: String, pub handshake_timeout: Duration }
pub struct Ready { pub ws: WebSocketStream<HubStream>, pub host_id: String, /* private: connection permit */ }
pub fn allowed(allow_from: &[IpAddr], peer: IpAddr) -> bool;
pub async fn accept_loop(listener: TcpListener, cfg: ListenConfig,
    config_tx: watch::Sender<CollectorConfig>, ready_tx: mpsc::Sender<Ready>);
pub async fn session_loop(ready_rx: mpsc::Receiver<Ready>, outbox: Arc<Mutex<Outbox>>,
    notify: Arc<Notify>, config_tx: watch::Sender<CollectorConfig>, stop: watch::Receiver<bool>);
```

- [ ] **Step 1: Write the failing identity tests.**

```rust
creates_then_reloads_same_fingerprint: load_or_create twice -> same fingerprint; fingerprint == Fingerprint::of_der(&cert_der)
files_are_mode_0600:             both files have mode & 0o777 == 0o600
one_file_missing_is_an_error:    delete KEY_FILE -> load_or_create is Err, CERT_FILE bytes unchanged; load is Err too
load_without_files_is_none:      load(empty dir) == Ok(None)
debug_hides_the_key:             format!("{id:?}") has the fingerprint and no byte dump of key_der
```

- [ ] **Step 2: Implement `identity.rs`.** `rcgen::generate_simple_self_signed(vec!["loghub-collector".into()])`; write key then cert, each to a temp file in `state_dir` (mode 0600 set before the rename). Existing but incomplete or unreadable files are an error; never regenerate over them.
- [ ] **Step 3: Write the failing listener tests.** Test helper `FakeHub`: connects to the listener, TLS client from `dialer_client_config(hub cert, Strength::Auto, PeerPin::FirstUse)`, then `accept_hdr_async` on the TLS stream capturing the `Authorization` header, reads `Hello`, sends `Welcome { host_id: "h1" }`. All listeners bind `127.0.0.1:0`; `handshake_timeout` is 300 ms in tests.

```rust
allowed_rules: allowed(&[], any) ; allowed(&[192.0.2.10], 192.0.2.10) ; allowed(&[192.0.2.10], ::ffff:192.0.2.10) ;
               !allowed(&[192.0.2.10], 192.0.2.11) ; allowed(&[2001:db8::1], 2001:db8::1)
peer_outside_allow_from_is_closed_before_tls: allow_from = [192.0.2.10], client from 127.0.0.1 -> TLS handshake Err; no Ready within 300 ms
hub_with_pinned_cert_gets_token_and_lines: header == "Bearer tok123"; Hello received; a line pushed to the outbox arrives as Logs
wrong_hub_cert_never_receives_the_token: FakeHub with another cert -> it receives 0 bytes of HTTP request; a following good hub is served
third_connection_is_closed_at_once: two idle TCP connections hold both slots -> a third reads EOF within 1 s; after 300 ms the slots are free and a good hub connects
stalled_handshake_times_out:    a TCP connection that sends nothing is closed after handshake_timeout
newer_hub_connection_replaces_the_current_one: hub A welcomed, then hub B welcomed -> A's stream ends; a line pushed afterwards arrives at B only
http_401_from_hub_keeps_listening: a hub answering the upgrade with 401 -> no Ready; the next good hub is served
stop_with_a_session_flushes_then_returns: stop = true -> the queued line reaches the hub, session_loop returns
stop_without_a_session_returns:  stop = true while waiting -> session_loop returns
```

- [ ] **Step 4: Implement `listen.rs`.**
  - `allowed`: empty list → true; otherwise compare `to_canonical()` forms.
  - `accept_loop`: per accepted socket: allow-list (else drop, `debug` log with the address) → `Semaphore(MAX_CONNS)::try_acquire_owned` (else drop) → spawn: TLS accept under `handshake_timeout` → `link::upgrade` → `link::await_welcome` (config pushes go to `config_tx`) → send `Ready`. The `cipher` given to `upgrade` is the accepted stream's negotiated suite, in the same text form `link::open` reports (`TLS13_…`); `hostname` comes from the same source as `Config::link_config`. Failures log at `warn` with the peer address and a reason, never the token. An `accept` error logs and retries after 1 s.
  - `session_loop`: holds at most one `Ready`; runs `link::pump(.., Some(stop.clone()), READ_IDLE_TIMEOUT, ready_rx.recv())`. `Interrupted(Some(newer))` → drop the current one, continue with `newer`. `Closed`/`Err` → log, wait for the next `Ready` or stop. `Stopped` → return.
- [ ] **Step 5: Run** `cargo test -p loghub-collector` → all pass. Run both `cargo tree` checks from Global Constraints.
- [ ] **Step 6: Commit** `feat(collector): listen-mode identity and listener`.

---

### Task 4: Collector config, wiring, `check`, `fingerprint`

**Files:**
- Modify: `crates/collector/src/config.rs`, `run.rs`, `check.rs`, `cli.rs`, `main.rs`
- Test: `crates/collector/src/config.rs`, `check.rs` (unit), `crates/collector/tests/cli.rs`

**Interfaces:**
- Consumes: Task 1 `listener_server_config`; Task 3 `identity`, `listen`.
- Produces:

```rust
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8444";
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkMode { Dial { hub_url: Url }, Listen { addr: SocketAddr, allow_from: Vec<IpAddr> } }
pub struct Config { pub link: LinkMode, /* token, fingerprint, docker_host, state_dir, allow: unchanged */ }
impl Config { pub fn link_config(&self, hub_url: &Url) -> LinkConfig; }
// cli.rs
Cmd::Fingerprint { config: Option<PathBuf> }
```

Config keys and environment: `mode` / `LOGHUB_MODE`, `listen` / `LOGHUB_LISTEN`, `allow_from` (array) / `LOGHUB_ALLOW_FROM` (comma-separated, blanks ignored). Error texts (after the `config: ` prefix): `mode must be "dial" or "listen"`, `listen is not a valid address (for example 0.0.0.0:8444)`, `allow_from: "<value>" is not an IP address`. In listen mode `hub_url` is not required and is ignored; in dial mode today's rules and messages stay.

- [ ] **Step 1: Write the failing tests.**

```rust
// config.rs
listen_mode_defaults:        LOGHUB_MODE=listen + token + fingerprint -> LinkMode::Listen { addr: "0.0.0.0:8444", allow_from: [] }
listen_mode_from_file:       mode/listen = "127.0.0.1:9000"/allow_from = ["192.0.2.10"] -> parsed as given
allow_from_env_is_comma_separated: "192.0.2.10, 2001:db8::1," -> two addresses
bad_mode_listen_allow_from_are_config_errors: the three messages above
dial_is_default_and_needs_hub_url: no mode, no hub_url -> "config: hub_url missing (set it in the file or LOGHUB_HUB_URL)"
// check.rs
listen_check_reports_port_in_use_as_warning: bind 127.0.0.1:0 first -> item "listen" is Warn and Report.ok is true
listen_check_warns_on_empty_allow_from:     item "allow_from" is Warn
// tests/cli.rs
help_lists_subcommands:      now also "fingerprint"
fingerprint_without_certificate_exits_1: stderr has "no listen certificate yet"
fingerprint_prints_the_identity: identity::load_or_create(dir) first -> stdout == "<fp>\n", exit 0
listen_mode_runs_without_hub_url: `run` with LOGHUB_MODE=listen LOGHUB_LISTEN=127.0.0.1:0 -> CERT_FILE appears; SIGTERM -> exit 0
listen_port_in_use_exits_1:  `run` with a port the test holds -> exit 1, stderr names the address
```

- [ ] **Step 2: Run** `cargo test -p loghub-collector` → fail.
- [ ] **Step 3: Implement.**
  - `config.rs` as specified; `Debug` keeps redacting the token.
  - `run.rs`: dial arm exactly as today. Listen arm: `identity::load_or_create` and `TcpListener::bind` (either failing → error log, `EXIT_FAILURE`), `listener_server_config(cert, key, cfg.fingerprint)`, an `mpsc::channel::<Ready>(1)`, spawn `listen::accept_loop` and `listen::session_loop` (the latter is the `link_task`; wrap it so the task type stays `Option<String>` and yields `None`). A stopped accept task ends the process with `EXIT_FAILURE` (use the `pending` stand-in pattern of `files_task` in dial mode). Start-up log: `listening for the hub` with address, certificate fingerprint and whether `allow_from` is set.
  - `check.rs`: in listen mode replace the `hub` item with `listen` (free → Ok; `AddrInUse` → Warn "…is in use (normal while the collector service runs)"; other errors → Fail), `allow_from` (Ok "only <ips> may connect" / Warn "any address may connect; set allow_from to the hub's IP"), `certificate` (Ok fingerprint / Ok "created at first start").
  - `main.rs`: `Fingerprint` prints `identity::load`'s fingerprint; `None` → stderr `no listen certificate yet: it is created when the collector first starts in listen mode`, exit 1.
- [ ] **Step 4: Run** `cargo test -p loghub-collector` → all pass.
- [ ] **Step 5: Commit** `feat(collector): listen mode config, check and fingerprint command`.

---

### Task 5: Hub store

**Files:**
- Create: `crates/hub/src/store/migrations/004_collector_link.sql`
- Modify: `crates/hub/src/store/mod.rs`, `crates/hub/src/store/sqlite.rs`; every `CollectorRow { .. }` literal in the crate and its tests
- Test: `crates/hub/src/store/tests.rs`

**Interfaces:**
- Produces:

```sql
ALTER TABLE collectors ADD COLUMN dial_addr TEXT;
ALTER TABLE collectors ADD COLUMN peer_fingerprint TEXT;
CREATE UNIQUE INDEX collectors_dial_addr ON collectors(dial_addr) WHERE dial_addr IS NOT NULL;
```

```rust
pub struct CollectorRow { /* existing fields */ pub dial_addr: Option<String>, pub peer_fingerprint: Option<Fingerprint> }
// trait Store
/// Sets both link columns. `NotFound` when the collector does not exist;
/// `AlreadyExists` when another collector has that address.
fn set_collector_link(&self, id: &CollectorId, dial_addr: Option<&str>, peer_fingerprint: Option<&Fingerprint>) -> Result<()>;
/// Stores `fp` only if no fingerprint is stored. True when the stored value equals `fp` afterwards. `NotFound` when the collector does not exist.
fn pin_collector_peer(&self, id: &CollectorId, fp: &Fingerprint) -> Result<bool>;
```

- [ ] **Step 1: Write the failing tests.**

```rust
migration_4_adds_link_columns:  fresh store: user_version() == 4; a new collector has dial_addr None and peer_fingerprint None
set_collector_link_round_trips: ("192.0.2.50:8444", Some(fp)) visible in list_collectors and collector_by_token; (None, None) clears both; unknown id -> NotFound
set_collector_link_refuses_a_used_address: second collector, same address -> AlreadyExists; the same collector setting its own address again -> Ok; two collectors with None -> Ok
pin_collector_peer_sets_only_once: pin(fp1) -> true; pin(fp1) -> true; pin(fp2) -> false and stored is still fp1; unknown id -> NotFound
```

- [ ] **Step 2: Run** `cargo test -p loghub-hub store::` → fail.
- [ ] **Step 3: Implement** (append the migration to `MIGRATIONS`, extend `COLLECTOR_COLS` and `collector_row`; a stored fingerprint that does not parse is a conversion error).
- [ ] **Step 4: Run** `cargo test -p loghub-hub` → all pass.
- [ ] **Step 5: Commit** `feat(hub): store the dial address and peer fingerprint of collectors`.

---

### Task 6: Hub dialer and dialed ingest

**Files:**
- Create: `crates/hub/src/dialer.rs`, `crates/hub/tests/dial.rs`
- Modify: `crates/hub/src/lib.rs` (`pub mod dialer;`), `ingest/mod.rs`, `state.rs`, `crypto/tls.rs`, `main.rs`, `api/collectors.rs` (only `st.dialer.poke()` after revoke and host removal), `crates/hub/Cargo.toml`, root `Cargo.toml`

**Interfaces:**
- Consumes: Task 1 `dialer_client_config`, `PeerPin`; Task 5 store methods; Task 3 `identity`, `listen` (tests only).
- Produces:

```rust
// dialer.rs
pub const DEFAULT_PORT: u16 = 8444;
/// "host[:port]" -> "host:port". Host: IPv4, IPv6 (bare or bracketed; stored bracketed) or a DNS name
/// (ASCII letters, digits, '-', '.'; lowercased). None for anything else or port 0.
pub fn normalize_addr(raw: &str) -> Option<String>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)] #[serde(rename_all = "snake_case")]
pub enum LinkState { Connecting, Connected, Unreachable, HandshakeFailed, CertChanged, Rejected }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkStatus { pub state: LinkState, pub detail: String, pub since_ms: i64 }
pub struct Dialer { /* statuses, wake-up */ }
impl Dialer { pub fn new() -> Dialer; pub fn poke(&self); pub fn status(&self, id: &CollectorId) -> Option<LinkStatus>; }
/// Supervisor: one dial task per collector with a dial_addr. Returns at once when `state.server_tls` is None.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()>;

// ingest/mod.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialPhase { Waiting, Rejected(&'static str), Session, Done }
#[derive(Clone)]
pub struct Dialed { pub collector: CollectorId, pub peer: Fingerprint, pub phase: Arc<tokio::sync::watch::Sender<DialPhase>> }
/// Only `GET /ingest/v1`, for one connection the hub dialed.
pub fn dialed_router(st: AppState, dialed: Dialed) -> Router;

// state.rs
pub dialer: Arc<Dialer>,     // also in for_tests
// crypto/tls.rs
impl ServerTls { pub fn dial_config(&self, strength: Strength, peer: PeerPin) -> Result<Arc<rustls::ClientConfig>, rustls::Error>; }
```

Fixed texts (shown in the dashboard): rejection reasons `no token sent`, `unknown token`, `token belongs to another collector`, `certificate changed`; `HandshakeFailed` detail when the connection ends in `Waiting`: `closed before any request; check the hub fingerprint and allow_from in the collector's config`; `CertChanged` detail: `the collector's certificate changed; use Forget certificate if you reinstalled it`; connect timeout detail: `timed out`.

- [ ] **Step 1: Write the failing tests.** Unit tests in `dialer.rs`:

```rust
normalize_addr_rules:
  "192.0.2.50" -> "192.0.2.50:8444"; "192.0.2.50:9000" -> same; "Collector.Lan" -> "collector.lan:8444";
  "2001:db8::5" -> "[2001:db8::5]:8444"; "[2001:db8::5]:9000" -> same
  None for "", "a b", "host:0", "host:70000", "host:abc", "http://x", "x/y", "a;b", "$(id)", a 300-char name
```

Integration tests in `tests/dial.rs`. Harness: hub state with a real certificate, `server_tls = Some(..)`, `dialer::spawn`; helper `Listener` running the real `listen::accept_loop` + `session_loop` on `127.0.0.1:0` with a given hub pin, identity and token; `common::wait_until`.

```rust
hub_dials_and_lines_are_stored:   line pushed to the collector's outbox is in the store; registry.online(id); status Connected
first_session_pins_the_collector_certificate: row.peer_fingerprint == Some(identity.fingerprint)
changed_collector_certificate_is_refused: stored pin = another fingerprint -> status CertChanged, no session; after set_collector_link(addr, None) + poke -> Connected
collector_with_wrong_hub_pin_is_handshake_failed: status HandshakeFailed with the Waiting detail; nothing stored
token_of_another_collector_is_rejected: A and B both point at A's listener -> B is Rejected("token belongs to another collector"); A is Connected and stays so
unreachable_address_is_reported_then_recovers: closed port -> Unreachable; start the listener on that port -> Connected
unresolvable_name_is_unreachable: "nonexistent.invalid:8444" -> Unreachable; the supervisor keeps serving other collectors
inbound_connection_with_a_listen_mode_token_gets_403: ws_connect_pinned to /ingest/v1 -> HTTP 403, body {"error":"listen_mode"}
dialed_connection_serves_only_ingest: a test TLS server accepts the dial and sends "GET /api/v1/collectors HTTP/1.1" -> status 404
deleting_the_collector_stops_dialing: delete + kick + poke -> the listener's session ends, no new connection within 2 s, dialer.status(id) == None
```

- [ ] **Step 2: Run** `cargo test -p loghub-hub` → fail.
- [ ] **Step 3: Implement the ingest side.** `ingest` takes `dialed: Option<Extension<Dialed>>`. Inbound (`None`): a row with `dial_addr` → `403 listen_mode`. Dialed: missing bearer / unknown token / `row.id != dialed.collector` → set `Rejected(reason)`, answer 401 (403 for the last); then `pin_collector_peer(&row.id, &dialed.peer)`, `false` → `Rejected("certificate changed")`, 403; otherwise set `Session`, upgrade, and set `Done` when `Connection::run` returns. `Connection` and everything below it stay unchanged.
- [ ] **Step 4: Implement the dialer.**
  - Supervisor: on start, on `poke` and every 30 s, list collectors; start a task for each new `dial_addr`, restart on a changed address, abort tasks (and drop statuses) of rows that are gone or back in dial mode.
  - Dial task loop: re-read the row; `api::settings::stored_strength`; `server_tls.dial_config(strength, Pinned(fp) | FirstUse)`; `TcpStream::connect(addr)` (10 s; failure → `Unreachable`); `tokio_rustls::TlsConnector` (10 s; error containing `loghub_tls::MISMATCH_TEXT` → `CertChanged`, any other → `HandshakeFailed`); peer fingerprint from `peer_certificates()`; then `hyper::server::conn::http1::Builder::new().keep_alive(false).timer(TokioTimer::new()).header_read_timeout(10 s).serve_connection(TokioIo::new(tls), TowerToHyperService::new(dialed_router(..))).with_upgrades()`. That future completes at the upgrade, not at session end: watch `phase` for `Session` (→ `Connected`) and wait for `Done`. Ended in `Waiting` → `HandshakeFailed`; `Rejected(r)` → `Rejected`. Then sleep the retry delay. While waiting, the task holds only the `watch::Receiver`; a closed channel (every `Dialed` clone dropped) counts as `Done`, so an upgrade that fails after the 101 answer cannot hang the task.
  - `main.rs`: `let dialer = loghub_hub::dialer::spawn(state.clone());`, aborted with the other background tasks.
- [ ] **Step 5: Run** `cargo test -p loghub-hub` → all pass, including the untouched `strength_change_kicks_collectors`.
- [ ] **Step 6: Commit** `feat(hub): dial listen-mode collectors and serve ingest on the dialed link`.

---

### Task 7: Hub API

**Files:**
- Modify: `crates/hub/src/api/collectors.rs`
- Create: `deploy/collector/compose.listen.yaml`
- Test: unit tests in `collectors.rs`; API tests in `crates/hub/tests/ingest.rs`

**Interfaces:**
- Consumes: Task 5 store methods; Task 6 `normalize_addr`, `Dialer::{poke,status}`, `LinkStatus`.
- Produces (JSON, used by Task 8):
  - `POST /api/v1/collectors` body adds `address?: string`, `peer_fingerprint?: string`. Errors `422 bad_address`, `422 bad_fingerprint`, `409 address_in_use`. Response adds `mode: "dial" | "listen"`, `address: string | null`, `allow_from: string | null`.
  - `GET /api/v1/collectors` items add `mode`, `address`, `peer_fingerprint`, `link: { state, detail, since_ms } | null` (`null` in dial mode; `connecting` before the first attempt).
  - `PATCH /api/v1/collectors/{id}` body `{ address?: string | null, forget_fingerprint?: true }` → `204`. `address: null` switches to dial mode. Errors `404 not_found`, `422 bad_address`, `409 address_in_use`. Afterwards `registry.kick(&id)` and `dialer.poke()`.

Listen-mode commands (port = port of the normalized address; `--allow-from` only when `allow_from` is not null):

```
systemd:  sudo ./install.sh --listen 0.0.0.0:<port> --allow-from <ip> --token <token> --fingerprint <fp>
openrc:   ./install.sh --init openrc --listen 0.0.0.0:<port> --allow-from <ip> --token <token> --fingerprint <fp>
```

`allow_from` is the host of the resolved hub URL when that host is an IP literal (IPv6 without brackets), else `null`. `compose.listen.yaml` is `compose.yaml` with `LOGHUB_HUB_URL` replaced by `LOGHUB_MODE: "listen"`, `LOGHUB_LISTEN: "0.0.0.0:8444"`, `LOGHUB_ALLOW_FROM: "192.0.2.10"`, plus `ports: - "8444:8444"` and a comment: rootless engines hide the caller's address, so leave `LOGHUB_ALLOW_FROM` empty there or use host networking.

- [ ] **Step 1: Write the failing tests.**

```rust
// unit
compose_listen_snippet_matches_the_deploy_file   (same method as compose_snippet_matches_the_deploy_file)
allow_from_rules: "wss://192.0.2.10:8443" -> Some("192.0.2.10"); "wss://[2001:db8::1]:8443" -> Some("2001:db8::1"); "wss://hub.lan:8443" -> None
// API (Host header 192.0.2.10:8443)
enrol_listen_mode_returns_listen_commands: {new_host_name:"n", address:"192.0.2.50"} -> 201, mode "listen", address "192.0.2.50:8444", allow_from "192.0.2.10",
    commands.systemd == "sudo ./install.sh --listen 0.0.0.0:8444 --allow-from 192.0.2.10 --token <token> --fingerprint <fp>"; the row has dial_addr
enrol_rejects_bad_address: "a b" -> 422 bad_address; no host and no collector were created
enrol_rejects_a_used_address: second collector, same address -> 409 address_in_use
enrol_with_peer_fingerprint_stores_it; a malformed one -> 422 bad_fingerprint
enrol_without_address_is_unchanged: mode "dial", address null, the three commands byte-identical to today's
list_shows_mode_address_and_link
patch_changes_the_address: 204; row updated; pin kept
patch_null_address_switches_to_dial: dial_addr None
patch_forget_fingerprint_clears_the_pin
patch_errors: unknown id 404; "a b" 422; used address 409
patch_needs_session_and_csrf: no cookie -> 401; cookie without the CSRF header -> 403; nothing changed
```

- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement.** The PATCH route goes into `collectors::router()` (session-protected group). Enrol validates the address and fingerprint before the store closure, and checks "address in use" inside the existing `store::blocking` closure before it creates a host or collector. The unique index is the backstop: if `set_collector_link` still returns `AlreadyExists` there, delete the collector this request created and answer 409. PATCH maps `AlreadyExists` to 409.
- [ ] **Step 4: Run** `cargo test -p loghub-hub` → pass.
- [ ] **Step 5: Commit** `feat(hub): listen-mode enrolment, link status and address editing`.

---

### Task 8: Dashboard

**Files:**
- Modify: `web/src/lib/types.ts`, `web/src/lib/format.ts`, `web/src/views/AddCollectorDialog.svelte`, `web/src/views/SourcesSettings.svelte`
- Test: `web/src/lib/format.test.ts`, `web/src/views/SourcesSettings.test.ts`, `web/src/views/AddCollectorDialog.test.ts` (create)

**Interfaces:**
- Consumes: Task 7 JSON.
- Produces:

```ts
export type LinkState = 'connecting' | 'connected' | 'unreachable' | 'handshake_failed' | 'cert_changed' | 'rejected';
// CollectorRow adds: mode: 'dial' | 'listen'; address: string | null; peer_fingerprint: string | null;
//                    link: { state: LinkState; detail: string; since_ms: number } | null
// EnrolResponse adds: mode: 'dial' | 'listen'; address: string | null; allow_from: string | null
export function connectionText(c: Pick<CollectorRow, 'mode' | 'address'>): string; // 'collector → hub' | `hub → ${address}`
export function linkText(c: Pick<CollectorRow, 'online' | 'link'>): string;
```

`linkText`: no link → `online`/`offline`; `connected` → `online`; `connecting` → `connecting…`; `unreachable` → `unreachable: <detail>`; `handshake_failed` → `handshake failed: <detail>`; `cert_changed` → `certificate changed`; `rejected` → `refused: <detail>`. New `errorText` entries: `bad_address` → `Enter an IP address or host name, with an optional port (for example 192.0.2.50:8444).`; `address_in_use` → `Another collector already uses this address.`

Dialog copy (exact): legend `Connection`; radio `Collector connects to the hub (default)`; radio `Hub connects to the collector` with help `For networks that must not reach the hub. The collector listens on a port; this hub must be able to reach it.`; label `Collector address`, help `Port 8444 if you give none.`; label `Collector certificate fingerprint (optional)`, help `Leave empty to trust the certificate of the first connection that presents this token.` Result, listen mode: `The hub starts connecting to <address> now. The collector appears under Settings → Sources once it answers.` and, when `allow_from` is null: `Add --allow-from <this hub's IP> so that only the hub may connect.`

Collectors table columns: `Host | Connection | Status | Version | Cipher | Last seen | actions`. Actions: `Address…`, `Forget certificate` (only when `link?.state === 'cert_changed'`), `Remove`. `Address…` is on every row (it also moves a dial-mode collector to listen mode) and edits in place, with no browser `prompt`: the Connection cell becomes a text input (aria-label `Collector address`, prefilled) with `Save` and `Cancel`. Save with a value sends PATCH `{ address }`; an error shows its `apiErrorText` under the input and keeps the editor open. Save with an empty value asks `confirm('Switch <host> to "collector connects to the hub"? The hub stops connecting to it.')`, then sends `{ address: null }`. All PATCH calls use `postJson(path, body, 'PATCH')`.

- [ ] **Step 1: Write the failing tests.**

```ts
// format.test.ts: one case per linkText/connectionText line above, plus the two error texts
// AddCollectorDialog.test.ts
'dial mode posts no address':          body deep-equals { new_host_name: 'n' }
'listen mode requires the address':    address input has required; submit posts { new_host_name: 'n', address: '192.0.2.50' }
'an empty fingerprint is not sent';    'a filled one is sent as peer_fingerprint'
'listen result shows the connect note'; 'a null allow_from shows the --allow-from hint'
// SourcesSettings.test.ts
'listen row shows direction and status': text 'hub → 192.0.2.50:8444' and 'unreachable: connection refused'
'Forget certificate only when the certificate changed': PATCH body { forget_fingerprint: true }, then the list reloads
'Address… patches the new address':    PATCH body { address: '192.0.2.51:8444' }
'Address… shows the error and stays open': 409 address_in_use -> text 'Another collector already uses this address.', input still shown
'an empty address switches to dial after confirm': confirm true -> PATCH body { address: null }; confirm false -> no request
```

- [ ] **Step 2: Run** `npm test` in `web/` → fail. **Step 3: Implement** with the project's existing form, table and button classes; text interpolation only.
- [ ] **Step 4: Run** `npm test`, `npm run check`, `grep -rn "{@html" web/src` (no output) → pass. Run `npm run test:visual`; where a snapshot differs only by the new column, look at the new image with Read in both looks, then update the snapshot.
- [ ] **Step 5: Commit** `feat(web): choose the connection direction and see the link status`.

---

### Task 9: Installers

**Files:**
- Modify: `deploy/collector/install.sh`, `deploy/collector/openrc-collector.sh`, `deploy/collector/systemd-collector.sh`, comments in `loghub-collector.service` and `loghub-collector.initd` (exit 3 is dial mode only), comment in `deploy/collector/compose.yaml` (points at `compose.listen.yaml`)

**Interfaces:**
- Consumes: Task 4 config keys and the `fingerprint` command.
- Produces: `install.sh --listen HOST:PORT [--allow-from IP]...`

`install.sh` rules: exactly one of `--hub-url` and `--listen` (`use --hub-url or --listen, not both`; `--hub-url or --listen is required`); `--listen` must be `HOST:PORT` from `[0-9A-Fa-f.:\[\]]` with a numeric port 1–65535; each `--allow-from` from `[0-9A-Fa-f.:]`; `--allow-from` without `--listen` is an error. Listen-mode config file: `mode = "listen"`, `listen = "…"`, `allow_from = [..]`, `token`, `fingerprint`, `allow`; no `hub_url`. Plan output replaces the `hub_url:` line by `listen:` and `allow_from:` (`any address (not recommended)` when empty). Dial-mode output and file stay byte-identical.

Wizard (same body in both scripts; the init-specific block stays the only difference). New first question:

```
How should this host and the hub connect?
  1) This host connects to the hub (default)
  2) The hub connects to this host (for networks that must not reach the hub)
Choose [1]:
```

Option 2 asks `Port to listen on` [8444] and `Hub IP address (only this address may connect)` (required, IP characters only), then token and fingerprint as today. Summary shows `mode: the hub connects to this host`, `listen: 0.0.0.0:<port>`, `allowed from: <ip>`. On an existing install the defaults come from the config (`mode`, port of `listen`, first `allow_from` entry). After a started listen-mode install: `Done. The hub connects to this host within about half a minute.` and `Collector certificate: <fp>  (the hub shows the same value under Settings -> Sources)`, read with `loghub-collector fingerprint --config /etc/loghub/collector.toml`, tried once a second for up to 5 s; if it is not there yet, print that command instead.

- [ ] **Step 1: Capture today's output** for the dial-mode dry run (`sh deploy/collector/install.sh --dry-run --init systemd --hub-url wss://192.0.2.10:8443 --token lhc_x --fingerprint sha256:<64 zeros>`) into the scratchpad.
- [ ] **Step 2: Implement `install.sh`**, then verify:

```
dial dry run                                   -> byte-identical to step 1
--dry-run --init systemd --listen 0.0.0.0:8444 --allow-from 192.0.2.10 --token lhc_x --fingerprint sha256:<64 zeros>
                                               -> exit 0; has 'listen:' with 0.0.0.0:8444 and 'allow_from:' with "192.0.2.10"; no 'hub_url'
both --hub-url and --listen                    -> exit 2, 'not both'
neither                                        -> exit 2, 'is required'
--listen nope / --listen 0.0.0.0:0 / --allow-from 'a;b' / --allow-from without --listen  -> exit 2
sh -n deploy/collector/install.sh              -> exit 0
```

- [ ] **Step 3: Implement the wizard** in `openrc-collector.sh`, apply the same change to `systemd-collector.sh`, then verify: `sh -n` on both; `diff deploy/collector/openrc-collector.sh deploy/collector/systemd-collector.sh | grep -c '^[<>]'` prints `24` (the same 12 lines per side as before); `podman run --rm -v ./deploy/collector:/d:ro,Z docker.io/library/alpine:3 sh -n /d/openrc-collector.sh` exits 0 (BusyBox).
- [ ] **Step 4: Commit** `feat(deploy): listen mode in install.sh and the one-line installers`.

---

### Task 10: Docs, owner checklist, version

**Files:**
- Modify: `README.md`, `Cargo.toml` (`version = "0.2.0"`), `Cargo.lock`, `web/package.json`, `web/package-lock.json`
- Create: `docs/checklists/listen-mode.md`

- [ ] **Step 1: README.** State these facts, in the README's existing style:
  - Status list: a collector can connect to the hub (default) or be connected to by the hub.
  - New subsection under "2. Collector", after the one-line install: when to use it (the network must not reach the hub; the hub can reach the network); the three steps (Add collector → "Hub connects to the collector" with the address; run the one-liner and choose option 2; the hub connects within about half a minute); port 8444; `allow_from`; `loghub-collector fingerprint`; fixed address or DNS name needed, changeable under Settings → Sources; `compose.listen.yaml` for the container.
  - Exit-code paragraph: exit 3 only in dial mode; in listen mode a refused token is shown on the hub.
  - Security notes: the five layers of spec section 5.1 in two or three sentences; the firewall rule "only the hub may reach the collector port" is still recommended; first-use pinning and "Forget certificate".
- [ ] **Step 2: `docs/checklists/listen-mode.md`**, in the form of `docs/checklists/phase-4.md`, with `192.0.2.x` examples. Boxes: update the hub; pick ONE restricted network and one host first; from that host `curl -k --max-time 5 https://<hub>:8443` must fail (proves the direction is blocked); add the collector in listen mode; run the wizard, option 2; the host appears and logs flow; the fingerprint printed by the wizard equals the one in Settings → Sources; from another host in that network `openssl s_client -connect <collector>:8444` gets no certificate; restart the hub → back within a minute; reboot the collector host → back within a minute; only then repeat for the other networks.
- [ ] **Step 3: Main design spec.** In `docs/superpowers/specs/2026-11-21-loghub-design.md`, where the collector link is described, add one sentence pointing at the listen-mode spec.
- [ ] **Step 3b: Version 0.2.0** (`cargo build` refreshes `Cargo.lock`; `npm version 0.2.0 --no-git-tag-version` in `web/`).
- [ ] **Step 4: Run** `cargo test --workspace` and `npm test` → pass. **Commit** `docs: listen mode; chore: version 0.2.0`.

---

### Task 11: Acceptance run and reviews

No new features. Fix what this finds, with a test where one is possible, and commit each fix.

- [ ] **Step 1: Full gates.** `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test --workspace`; `npm test`; `npm run check`; `npm run build`; a release build of both binaries; both `cargo tree` checks.
- [ ] **Step 2: Container run.** Isolated podman store (`podman --root <scratch>/store --runroot <scratch>/run`), never the host's containers. Hub image built from this branch, data on a named volume with `:U`; collector hosts: `docker.io/library/alpine:3` with `openrc` installed, `docker.io/library/debian:stable` with `systemd` installed (run with `--systemd=always`), and the container collector from `compose.listen.yaml`; serve the installer files through `LOGHUB_RELEASE_URL`. Every scenario must pass:

| # | Scenario | Pass when |
|---|---|---|
| a | Wizard option 2 on Debian | status `connected`; a demo container's line is stored; wizard fingerprint == `peer_fingerprint` in the API |
| b | Wizard option 2 on Alpine | same |
| c | Container collector, `compose.listen.yaml` | same |
| d | Collector host drops its own outbound SYNs to the hub (`--cap-add NET_ADMIN`, an `iptables`/`nft` OUTPUT rule) | still `connected`; lines flow |
| e | A third container connects to the collector port | with `allow_from`: no TLS server hello; without it: handshake refused, no HTTP bytes |
| f | Wrong hub fingerprint on the collector | status `handshake_failed`; wizard "Update" with the right one → `connected` |
| g | Restart the hub | `connected` again within 60 s, collector not restarted |
| h | Restart the collector service | `connected` again within 60 s |
| i | Purge and reinstall the collector with the same token | `cert_changed`; "Forget certificate" → `connected` |
| j | Change the address in the dashboard to a second host | old session closed; new host `connected` |
| k | Wizard option 1 (dial) on both distros | works as in 0.1.4 |
| l | Wizard "Update" on a listen-mode install; then uninstall | settings prefilled; port closed after uninstall |

- [ ] **Step 3: Reviews.** `security-auditor` on `git diff main...listen-mode` (focus: code reachable before authentication on the collector port, the dialed HTTP surface on the hub, token and key handling, address validation), then `cavecrew-reviewer` on the same diff. Fix confirmed findings.
- [ ] **Step 4: Report** to the owner: scenario table with results, findings fixed, anything left open. Then stop.

---

## After the plan (owner's word needed)

Not part of execution. When the owner says to release: merge `listen-mode` into `main`, push, build and push the `0.2.0` and `latest` images, create GitHub release `v0.2.0` with the same seven assets as v0.1.4, update both Docker Hub pages, and follow `docs/checklists/listen-mode.md` on one network before the others. Secrets handling follows the session's standing rules.
