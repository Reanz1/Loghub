# Loghub Phase 1 (Core) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A running hub and collector. Collectors on Docker guests stream masked container logs and CPU/RAM over a pinned TLS 1.3 link. The hub stores them in SQLite, reads guest inventory from Proxmox, and serves a login-protected dashboard of folded-paper boxes (Papercraft) or plain boxes (Minimal).

**Architecture:** Cargo workspace with five crates (`proto`, `mask`, `tls`, `collector`, `hub`) plus a Svelte web app embedded in the hub binary. One HTTPS port carries the UI, the REST API, the browser live socket and the collector ingest socket.

**Tech Stack:** Rust 1.99 stable; tokio 1.54, axum 0.8.9 (`ws`), axum-server 0.9 (`tls-rustls`), rustls 0.23.x (`ring` provider), tokio-rustls 0.26, tokio-tungstenite 0.30, rcgen 0.14, bollard 0.21.1, rusqlite 0.43 (`bundled`), sysinfo 0.40, argon2 0.6, regex 1.13, clap 4.6, rust-embed 8.14, reqwest 0.13 (rustls, no default features), chacha20poly1305 (latest stable). Web: Svelte 5.59, Vite 8.3, TypeScript 5.9 (svelte-check peer range is `^5 || ^6`), vitest 5, Playwright with the locally cached Chromium.

**Spec:** `docs/superpowers/specs/2026-11-21-loghub-design.md`

## Global Constraints

- Stable crate releases only. `cargo tree -d` shows a single `rustls` version. rustls crypto provider is `ring` (no aws-lc-rs, so no cmake/nasm).
- No OpenSSL and no libsystemd anywhere. `ldd target/release/loghub-collector` lists only libc, libm, libgcc_s, ld-linux.
- `rusqlite` uses feature `bundled` (SQLite with FTS5 compiled in).
- Logs go to stderr through `tracing`. Machine-readable output (`check --json`) goes to stdout.
- Collector exit codes: `0` clean stop, `1` runtime failure, `2` usage or config error, `3` hub rejected this collector (token refused or fingerprint mismatch). Hub exit codes: `0`, `1`, `2`.
- Hub defaults: listen `0.0.0.0:8443`, data dir `/var/lib/loghub` (`--data-dir`, env `LOGHUB_DATA_DIR`). Data dir mode `0700`.
- Mask marker is exactly `••••••` (six U+2022).
- CPU % shown anywhere = 0 to 100 % of the whole guest. Container: `cpu_delta / system_delta * 100`. Docker-style figure (`* online_cpus`) is kept only as `cpu_docker_pct` for tooltips.
- Memory %: `used / limit * 100`; `used = usage - inactive_file` (cgroup v2) or `usage - cache` (cgroup v1), saturating at 0.
- A log line is at most 16384 bytes after masking. Longer lines are cut on a char boundary and get the suffix ` …[truncated]`. Invalid UTF-8 is replaced lossily. ANSI escape sequences are stripped.
- Collector offline buffer default 50 MiB, drop oldest, report the drop count.
- Public-repo hygiene: no secrets, real hostnames or lab addresses in code, tests, fixtures or history. Fixtures use node `pve1` and `192.0.2.0/24`.
- Svelte: log text is rendered only through text interpolation. `grep -rn "{@html" web/src` must return nothing.
- The UI fetches nothing from other origins. Fonts are self-hosted under `web/src/assets/fonts/` with their licence files.
- Git: local commits only, never push. Work on branch `phase-1-core`. Run `/simplify` before each code commit (commit points are marked; docs-only and test-only commits skip it).

## Review Focus

1. **Proxmox uses a self-signed certificate by default.** The hub must connect by pinning its fingerprint (trust on first use in the UI), never by turning verification off. Test in Task 11.
2. **Compose recreates a container with a new ID and the same name.** The same box must continue, with no duplicate. Test in Task 4.
3. **Huge, binary or colour-coded log lines** (1 MB JSON, invalid UTF-8, ANSI colours). Stored and shown as clean, truncated text; the page must not stall. Tests in Tasks 3 and 12.
4. **A container logging thousands of lines per second.** Everything is stored, the browser gets at most 20 lines/s per box plus a "+N more" count, and ingest never blocks on a slow browser. Test in Task 12.
5. **The hub restarts while browsers and collectors are connected.** Both reconnect on their own with backoff and refill without duplicates. Tests in Tasks 5 and 13.

---

## File Structure

```
Cargo.toml                         workspace, shared dependency versions
crates/proto/src/lib.rs            wire messages, protocol version
crates/mask/src/lib.rs             Masker, built-in rules, BlockState
crates/tls/src/lib.rs              Fingerprint, PinnedVerifier, Strength, suite lists, has_aes_hw
crates/collector/src/
  main.rs  cli.rs  config.rs       entry, clap, TOML + env config
  line.rs                          sanitize, truncate, docker timestamp split
  level.rs                         level detection
  stats.rs                         CPU / memory math (pure)
  positions.rs                     resume positions per source
  docker.rs                        bollard discovery, logs, stats, events
  host.rs                          guest CPU/RAM via sysinfo
  outbox.rs                        bounded offline buffer
  backoff.rs                       reconnect delays
  link.rs                          wss client, Hello/Config, batching
  check.rs                         `check` subcommand
crates/hub/src/
  main.rs  cli.rs                  entry, startup order, shutdown
  store/mod.rs                     Store trait + row types
  store/sqlite.rs  store/migrations/001_init.sql
  crypto/tls.rs                    cert create/load, ServerConfig per Strength
  crypto/secretbox.rs              sealing stored credentials
  crypto/tokens.rs                 collector tokens, session ids
  auth/{mod,setup,session,ratelimit}.rs
  ingest/{mod,registry}.rs         collector socket, enrolment, config push
  proxmox/{client,poller}.rs
  api/{mod,dashboard,logs,settings,collectors}.rs
  live.rs                          browser socket, fan-out, rate limit
  web.rs                           embedded UI, security headers
crates/hub/tests/                  integration tests, fixtures/proxmox/*.json
web/                               Svelte app (Tasks 13–14)
deploy/collector/                  systemd unit, install.sh, Dockerfile, compose.yaml
deploy/hub/                        Dockerfile, compose.yaml
docs/checklists/phase-1.md         owner-run checks on the real lab
```

---

### Task 1: Workspace and wire protocol

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `crates/proto/Cargo.toml`, `crates/proto/src/lib.rs`

**Interfaces:**
- Produces (all `Serialize + Deserialize + Debug + Clone + PartialEq`, serde `tag = "type"`, `rename_all = "snake_case"`):
  - `pub const PROTOCOL_VERSION: u32 = 1;`
  - `enum Level { Error, Warn, Info, Debug, Unknown }`, `enum Stream { Stdout, Stderr, Journal, File }`
  - `enum SourceKind { Container, Journal, File }`, `enum SourceState { Running, Exited, Restarting, Paused, Created, Unknown }`
  - `struct SourceInfo { key: String, name: String, kind: SourceKind, stack: Option<String>, logs_available: bool, unavailable_reason: Option<String>, state: SourceState }` — container key is `docker:<container name>`.
  - `struct LogLine { source: String, ts_ms: i64, level: Level, stream: Stream, text: String }`
  - `struct HostMetrics { ts_ms: i64, cpu_pct: f32, mem_pct: f32, mem_used_bytes: u64, mem_total_bytes: u64 }`
  - `struct ContainerMetrics { source: String, ts_ms: i64, cpu_pct: f32, cpu_docker_pct: f32, mem_pct: f32, mem_used_bytes: u64, mem_limit_bytes: u64 }`
  - `struct CollectorConfig { sample_interval_s: u32, custom_mask_rules: Vec<MaskRuleSpec> }` with `MaskRuleSpec { id: String, pattern: String }`; `Default` gives `5` and empty.
  - `enum CollectorMsg { Hello { protocol: u32, collector_version: String, hostname: String, cipher: String }, Sources { sources: Vec<SourceInfo> }, Logs { lines: Vec<LogLine> }, Metrics { host: HostMetrics, containers: Vec<ContainerMetrics> }, Dropped { count: u64 } }`
  - `enum HubMsg { Welcome { host_id: String }, Config { config: CollectorConfig }, Error { code: String, message: String } }`

- [ ] **Step 1: Write the failing tests** in `crates/proto/src/lib.rs`:

```rust
#[test]
fn log_line_json_shape() {
    let m = CollectorMsg::Logs { lines: vec![LogLine { source: "docker:pihole".into(), ts_ms: 1, level: Level::Error, stream: Stream::Stderr, text: "x".into() }] };
    assert_eq!(serde_json::to_string(&m).unwrap(),
        r#"{"type":"logs","lines":[{"source":"docker:pihole","ts_ms":1,"level":"error","stream":"stderr","text":"x"}]}"#);
}
#[test]
fn every_message_round_trips() { /* one value per CollectorMsg and HubMsg variant: from_str(to_string(v)) == v */ }
#[test]
fn unknown_type_is_an_error_not_a_panic() {
    assert!(serde_json::from_str::<CollectorMsg>(r#"{"type":"nope"}"#).is_err());
}
```

- [ ] **Step 2:** `cargo test -p loghub-proto` → FAIL (types missing).
- [ ] **Step 3:** Workspace `Cargo.toml` with `[workspace.dependencies]` pinning every crate version named in the header; `resolver = "3"`; `.gitignore` covers `target/`, `web/node_modules/`, `web/dist/`, `*.db*`. Implement the types.
- [ ] **Step 4:** `cargo test -p loghub-proto` → PASS.

### Task 2: Masking engine

**Files:**
- Create: `crates/mask/Cargo.toml`, `crates/mask/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub const MARKER: &str = "••••••";`
  - `pub struct Masker` with `pub fn builtin() -> Masker`, `pub fn with_custom(rules: &[loghub_proto::MaskRuleSpec]) -> Result<Masker, MaskError>`, `pub fn mask<'a>(&self, state: &mut BlockState, line: &'a str) -> Cow<'a, str>`
  - `#[derive(Default)] pub struct BlockState` (tracks being inside a private-key block; one per source)
  - `pub const MAX_LINE_BYTES: usize = 16384;` and `pub fn clamp_len(s: &str) -> Cow<'_, str>` (char-boundary cut plus ` …[truncated]`), shared by collector and hub
  - `pub enum MaskError { InvalidPattern { id: String, reason: String } }`
- Rule semantics: a rule with a named group `secret` replaces only that group; without it, the whole match. Keys are case-insensitive and word-bounded. Regexes built with `RegexBuilder::size_limit(1 << 20)`.
- Built-ins: `password|passwd|pwd|pass|secret|token|api[_-]?key|access[_-]?key|client[_-]?secret` as `key=value`, `key: value`, JSON `"key":"value"` (quoted values keep their quotes); `Authorization:` with `Bearer|Basic|Token`; URL userinfo password; JWT (`eyJ…​.…​.…`); GitHub tokens `gh[pousr]_[A-Za-z0-9]{36,}`; AWS key ids `AKIA[0-9A-Z]{16}`; PEM private-key blocks (BEGIN and END lines kept, body lines become the marker).

- [ ] **Step 1: Write the failing tests** as one table test plus focused cases:

```rust
const CASES: &[(&str, &str)] = &[
    ("login password=hunter2 ok", "login password=•••••• ok"),
    ("PASSWD: 's3cr et'", "PASSWD: '••••••'"),
    (r#"{"password":"x\"y","user":"bob"}"#, r#"{"password":"••••••","user":"bob"}"#),
    ("Authorization: Bearer abc.def.ghi", "Authorization: Bearer ••••••"),
    ("GET https://bob:pa55@example.com/x", "GET https://bob:••••••@example.com/x"),
    ("api_key=AbC123&x=1", "api_key=••••••&x=1"),
    ("AKIAIOSFODNN7EXAMPLE used", "•••••• used"),
    ("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_value-1", "jwt ••••••"),
    ("password policy updated", "password policy updated"),
    ("tokens=5 processed", "tokens=5 processed"),
    ("passwordless login enabled", "passwordless login enabled"),
];
#[test] fn builtin_cases() { /* each input masks to expected with a fresh BlockState */ }
#[test] fn github_token_masked() { /* "token ghp_" + 36×'a' → "token ••••••" */ }
#[test] fn private_key_block_spans_lines() {
    // lines: "-----BEGIN OPENSSH PRIVATE KEY-----", "b3BlbnNzaC1rZXk", "-----END OPENSSH PRIVATE KEY-----", "after"
    // expected: line 1 and 3 unchanged, line 2 == MARKER, "after" unchanged
}
#[test] fn custom_rule_with_secret_group() { /* (?P<secret>sk-[a-z0-9]{8}) : "key sk-abcdef12" → "key ••••••" */ }
#[test] fn custom_rule_without_group_masks_whole_match() {}
#[test] fn invalid_custom_rule_names_its_id() { /* pattern "(" → InvalidPattern { id: "r1", .. } */ }
#[test] fn untouched_line_is_borrowed() { /* matches!(m.mask(&mut s, "hello"), Cow::Borrowed(_)) */ }
#[test] fn clamp_len_cuts_on_char_boundary() { /* 20_000 × 'é' → valid UTF-8, ≤ MAX_LINE_BYTES + suffix, ends with " …[truncated]" */ }
```

- [ ] **Step 2:** `cargo test -p loghub-mask` → FAIL.
- [ ] **Step 3:** Implement. Use one `RegexSet` pre-check so clean lines cost one scan.
- [ ] **Step 4:** `cargo test -p loghub-mask` → PASS.
- [ ] **Step 5: Commit** (after `/simplify`): `feat: wire protocol and masking engine` (Tasks 1–2).

### Task 3: TLS helpers shared by hub and collector

**Files:**
- Create: `crates/tls/Cargo.toml`, `crates/tls/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub struct Fingerprint([u8; 32])`: `pub fn of_der(der: &[u8]) -> Fingerprint`, `FromStr` accepting `sha256:<64 hex>` and Proxmox's `AA:BB:…` (32 colon-separated pairs, any case), `Display` → `sha256:<lowercase hex>`, serde as that string.
  - `pub struct PinnedVerifier` implementing `rustls::client::danger::ServerCertVerifier`: accepts only an end-entity cert whose fingerprint equals the pin; ignores names; checks TLS 1.3 signatures with the ring provider. Mismatch error text contains `certificate fingerprint mismatch`.
  - `pub enum Strength { Auto, Aes256, ChaCha20, Aes128 }` (serde snake_case, `Default = Auto`).
  - `pub fn server_suites(s: Strength) -> Vec<rustls::SupportedCipherSuite>` — Auto: `[AES_256_GCM, CHACHA20, AES_128_GCM]`; others: the single suite.
  - `pub fn client_suites() -> Vec<SupportedCipherSuite>` — AES-256 first if `has_aes_hw()`, else ChaCha20 first; all three offered.
  - `pub fn has_aes_hw() -> bool` (x86_64 `aes` + `pclmulqdq`; aarch64 `aes`; else false).
  - `pub fn pinned_client_config(pin: Fingerprint) -> Arc<rustls::ClientConfig>` — TLS 1.3 only, `client_suites()` order, ALPN `http/1.1`.
  - `pub fn server_config(cert_der: Vec<u8>, key_der: Vec<u8>, s: Strength) -> Result<Arc<rustls::ServerConfig>, rustls::Error>` — TLS 1.3 only, `ignore_client_order = false` for Auto and irrelevant otherwise, ALPN `http/1.1`.

- [ ] **Step 1: Write the failing tests** (in-memory handshakes over `tokio::io::duplex` with an rcgen cert):

```rust
#[test] fn fingerprint_parses_both_formats() { /* same bytes from "sha256:ab12…" and "AB:12:…" */ }
#[tokio::test] async fn pinned_handshake_succeeds() {}
#[tokio::test] async fn wrong_pin_is_refused() { /* error string contains "certificate fingerprint mismatch" */ }
#[tokio::test] async fn forced_strength_wins() {
    // for (Aes256, TLS13_AES_256_GCM_SHA384), (ChaCha20, TLS13_CHACHA20_POLY1305_SHA256), (Aes128, TLS13_AES_128_GCM_SHA256):
    // client = pinned_client_config, server = server_config(.., s) → negotiated suite == expected
}
#[tokio::test] async fn auto_follows_client_preference() { /* client offering ChaCha first → ChaCha negotiated */ }
```

- [ ] **Step 2:** `cargo test -p loghub-tls` → FAIL.
- [ ] **Step 3:** Implement. Verify the rustls 0.23 names (`builder_with_provider`, `with_protocol_versions`, `dangerous().with_custom_certificate_verifier`, `crypto::verify_tls13_signature`) on docs.rs before writing.
- [ ] **Step 4:** `cargo test -p loghub-tls` → PASS.

### Task 4: Collector source pipeline (pure parts and Docker)

**Files:**
- Create: `crates/collector/Cargo.toml`, `src/lib.rs` (exposes all modules so hub tests can use `link`), `src/line.rs`, `src/level.rs`, `src/stats.rs`, `src/positions.rs`, `src/docker.rs`, `tests/docker_live.rs`

**Interfaces:**
- Produces:
  - `line::sanitize(raw: &[u8]) -> String` (strip trailing `\r\n`, ANSI, lossy UTF-8, then `loghub_mask::clamp_len`)
  - `line::split_docker_ts(line: &str) -> Option<(i64 /*ts_ns*/, &str)>` (RFC 3339 nano prefix plus one space)
  - `level::detect(text: &str) -> Level` — key forms anywhere (`"level":"error"`, `level=warn`, `lvl=…`, `severity=…`); bare tokens only in the first 64 chars (`ERROR ERR FATAL PANIC CRIT CRITICAL` → Error, `WARN WARNING` → Warn, `INFO NOTICE` → Info, `DEBUG TRACE` → Debug), case-insensitive for key forms, upper-case or bracketed (`[error]`) for bare tokens. Stream does not imply level.
  - `stats::CpuSample { total_usage: u64, system_usage: Option<u64>, online_cpus: Option<u32>, percpu_len: Option<u32> }`, `stats::cpu_percent(cur, prev) -> Option<(f32 /*guest*/, f32 /*docker*/)>` (None if a delta is 0 or missing), `stats::mem_used(usage: u64, stats: &HashMap<String, u64>) -> u64`, `stats::mem_percent(used: u64, limit: u64) -> Option<f32>`
  - `positions::Positions { load(path) -> Self, should_emit(&mut self, key: &str, ts_ns: i64) -> bool, save(&self, path) -> io::Result<()> }` — skips lines older than the saved timestamp; at an equal timestamp skips the first `count_at_ts` lines.
  - `docker::DockerSource::connect(docker_host: Option<&str>) -> Result<Self>`; `docker::DockerSource::run(self, tx: mpsc::Sender<SourceEvent>, interval: watch::Receiver<u32>, positions: Arc<Mutex<Positions>>)` where `enum SourceEvent { Sources(Vec<SourceInfo>), Line(LogLine), Metrics(Vec<ContainerMetrics>) }`.
- Behaviour: list containers (all states), follow `logs(follow, stdout, stderr, timestamps)` per running container, follow `events` filtered to container start/stop/die/destroy/rename, stats sampled every interval. Log availability is decided by trying the stream: an API error marks `logs_available = false` with `unavailable_reason = "<log driver>: <error text>"` (Docker's dual logging makes driver names alone unreliable). Lines pass through `sanitize`, `split_docker_ts`, `positions`, `level::detect`. Masking is not done here (Task 6 wires it).

- [ ] **Step 1: Write the failing unit tests:**

```rust
#[test] fn cpu_guest_and_docker_percent() { /* total Δ 200_000_000, system Δ 4_000_000_000, online 4 → (5.0, 20.0) */ }
#[test] fn cpu_none_when_no_system_delta() {}
#[test] fn mem_v2_subtracts_inactive_file() { /* usage 500Mi, inactive_file 100Mi, limit 1600Mi → used 400Mi, 25.0 */ }
#[test] fn mem_v1_subtracts_cache() { /* usage 500, cache 200, limit 1000 → 30.0 */ }
#[test] fn mem_saturates_at_zero() {}
#[test] fn levels() {
    // "2026-11-21 ERROR boom"→Error, "[warn] disk"→Warn, r#"{"level":"info","msg":"x"}"#→Info,
    // "level=debug x"→Debug, "no errors found today"→Unknown, "user error_count=0"→Unknown
}
#[test] fn sanitize_strips_ansi_and_crlf() { /* "\x1b[31mERROR\x1b[0m hi\r\n" → "ERROR hi" */ }
#[test] fn sanitize_truncates_on_char_boundary() { /* 20_000 × 'é' → len ≤ 16384 + suffix, valid UTF-8, ends with " …[truncated]" */ }
#[test] fn sanitize_invalid_utf8() { /* b"ok \xff\xfe end" → "ok \u{FFFD}\u{FFFD} end" */ }
#[test] fn docker_ts_split() { /* "2026-11-21T12:00:00.123456789Z hello" → (ns, "hello") */ }
#[test] fn positions_resume_without_dupes() { /* saved (ts=100, count=2): ts 99 → false; first two at 100 → false; third at 100 → true; 101 → true */ }
```

- [ ] **Step 2: Write the live test** `tests/docker_live.rs`, skipped unless `LOGHUB_TEST_DOCKER=1` (uses `DOCKER_HOST`, the rootless Podman socket in dev):
  - `logs_and_levels_from_real_container` — alpine container printing `ERROR boom` then `INFO ok` → two `Line` events, key `docker:<name>`, levels Error, Info.
  - `recreated_container_keeps_key` — remove and recreate with the same name → new lines arrive under the same key; `Sources` lists that key once.
  - `tty_container_logs_arrive` — `Tty: true` container output arrives.
  - `no_log_driver_marks_unavailable` — log driver `none` → `logs_available == false`, reason contains `none`.
  - `stats_in_range` — `cpu_pct` in `0.0..=100.0`, `mem_pct` in `0.0..=100.0`.
- [ ] **Step 3:** Run `cargo test -p loghub-collector` → FAIL.
- [ ] **Step 4:** Implement. Start Podman's API for the live test: `podman system service --time=0 unix://$XDG_RUNTIME_DIR/podman/podman.sock &`, then `LOGHUB_TEST_DOCKER=1 DOCKER_HOST=unix://$XDG_RUNTIME_DIR/podman/podman.sock cargo test -p loghub-collector --test docker_live`.
- [ ] **Step 5:** Both commands → PASS. Record any Podman-vs-Docker difference found in a comment at the top of `docker.rs`.

### Task 5: Collector link, buffer, host metrics

**Files:**
- Create: `crates/collector/src/outbox.rs`, `src/backoff.rs`, `src/host.rs`, `src/link.rs`

**Interfaces:**
- Consumes: Task 1 messages, Task 3 `pinned_client_config`.
- Produces:
  - `Outbox::new(max_bytes: usize)`, `push_line(LogLine)`, `set_metrics(HostMetrics, Vec<ContainerMetrics>)` (one slot, latest wins), `set_sources(Vec<SourceInfo>)` (latest wins), `drain(max_lines: usize) -> Vec<CollectorMsg>` (Sources first, then Dropped if any, then Logs, then Metrics), `dropped() -> u64`. Size = sum of `text.len()`.
  - `Backoff::new()` (1 s, ×2, cap 60 s, ±20 % jitter), `next_delay() -> Duration`, `reset()`.
  - `HostSampler::new()`, `sample() -> HostMetrics`.
  - `LinkConfig { hub_url: Url /* wss://… */, token: String, pin: Fingerprint, hostname: String }`
  - `link::run(cfg: &LinkConfig, outbox: Arc<Mutex<Outbox>>, notify: Arc<Notify>, config_tx: watch::Sender<CollectorConfig>) -> Result<(), LinkError>` — one connection lifetime; caller loops with `Backoff`.
  - `enum LinkError { Rejected(String), Transport(String) }` — HTTP 401/403 on upgrade, `HubMsg::Error{code:"protocol_unsupported"}` and pin mismatch → `Rejected`.
- Behaviour: connect to `<hub_url>/ingest/v1` with `Authorization: Bearer <token>`; send `Hello` (cipher name from the TLS session, e.g. `TLS13_CHACHA20_POLY1305_SHA256`); wait ≤10 s for `Welcome`; then send `drain(500)` every 250 ms or when notified; apply incoming `Config`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn outbox_drops_oldest_and_counts() { /* cap 10 bytes; push "aaaaa","bbbbb","ccccc" → drain has "bbbbb","ccccc"; dropped()==1; Dropped{count:1} precedes Logs */ }
#[test] fn outbox_metrics_latest_wins() {}
#[test] fn backoff_bounds() { /* 10 calls: each within ±20% of min(2^n,60) s; reset → ~1 s */ }
#[test] fn host_sample_in_range() {}
```

- [ ] **Step 2:** `cargo test -p loghub-collector` → FAIL.
- [ ] **Step 3:** Implement. `link::run` is exercised end to end in Task 10.
- [ ] **Step 4:** `cargo test -p loghub-collector` → PASS.

### Task 6: Collector CLI, config and `check`

**Files:**
- Create: `crates/collector/src/main.rs`, `src/cli.rs`, `src/config.rs`, `src/check.rs`, `tests/cli.rs`

**Interfaces:**
- Consumes: Tasks 2, 4, 5.
- Produces: binary `loghub-collector` with `run [--config PATH]`, `check [--config PATH] [--json]`, `--version`, `--help`.
- Config (`/etc/loghub/collector.toml` default): `hub_url`, `token`, `fingerprint`, `docker_host` (optional), `state_dir` (default `/var/lib/loghub-collector`), `allow` (default `["/var/log"]`, used from phase 2). Env overrides `LOGHUB_HUB_URL`, `LOGHUB_TOKEN`, `LOGHUB_FINGERPRINT`, `DOCKER_HOST`, `LOGHUB_STATE_DIR`. The Docker image uses env only.
- `run`: Docker events → `Masker` (built-in + `CollectorConfig.custom_mask_rules`, one `BlockState` per source key) → `Outbox`; host sampler on the interval; link loop with backoff; `Rejected` → exit 3 after logging the reason; SIGTERM → save positions, exit 0.
- `check`: config valid; Docker reachable (version, container count); per container whether logs are readable; hub reachable, fingerprint matches, token accepted (Hello → Welcome, then close). Text or JSON to stdout. Exit 0 all ok, 1 any failure, 2 bad config.

- [ ] **Step 1: Write the failing tests** (`tests/cli.rs`, run the built binary):

```rust
#[test] fn missing_hub_url_exits_2() { /* empty config, no env → status 2, stderr contains "config: hub_url missing" */ }
#[test] fn bad_fingerprint_exits_2() { /* "sha256:zz" → status 2, stderr contains "config: fingerprint" */ }
#[test] fn env_overrides_file() {}
#[test] fn help_lists_subcommands() { /* stdout contains "run" and "check" */ }
#[test] fn masks_before_outbox() { /* unit test in main pipeline: Line "password=hunter2" → outbox text "password=••••••" */ }
```

- [ ] **Step 2:** `cargo test -p loghub-collector` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p loghub-collector` → PASS; `cargo clippy -p loghub-collector -- -D warnings` clean.
- [ ] **Step 5: Commit** (after `/simplify`): `feat(collector): docker logs and stats over pinned link` (Tasks 3–6).

### Task 7: Hub store

**Files:**
- Create: `crates/hub/Cargo.toml` (dev-dependency on `loghub-collector` for Task 10 tests), `src/lib.rs`, `src/store/mod.rs`, `src/store/sqlite.rs`, `src/store/migrations/001_init.sql`

**Interfaces:**
- Produces: `pub trait Store: Send + Sync` (sync methods; async callers use `store::blocking(store.clone(), |s| s.method(..)).await`), implemented by `SqliteStore::open(path)` / `SqliteStore::memory()` (WAL, `foreign_keys=ON`, `busy_timeout=5000`, migrations by `PRAGMA user_version`). Methods:
  - Hosts: `upsert_proxmox_guests(&[ProxmoxGuest]) -> Result<()>`, `create_standalone_host(name: &str) -> Result<HostId>`, `list_hosts() -> Result<Vec<HostRow>>`
  - Collectors: `create_collector(host: &HostId, token_hash: &[u8; 32]) -> Result<CollectorId>`, `collector_by_token(hash: &[u8; 32]) -> Result<Option<CollectorRow>>`, `touch_collector(id, version: &str, cipher: &str, ts_ms: i64)`, `list_collectors()`, `delete_collector(id)`
  - Sources: `upsert_sources(host: &HostId, &[SourceInfo]) -> Result<Vec<(String, SourceId)>>`, `list_sources(host: &HostId)`
  - Logs: `insert_lines(&[(SourceId, LogLine)]) -> Result<Vec<i64>>` (one transaction, returns row ids), `logs_before(source: SourceId, before: Option<i64>, limit: u32) -> Result<Vec<StoredLine>>` (oldest first)
  - Metrics: `record_metrics(host: &HostId, origin: Origin, &HostMetrics, &[(SourceId, ContainerMetrics)])`, `latest_metrics() -> Result<LatestMetrics>`
  - Settings: `get_setting(key) -> Result<Option<serde_json::Value>>`, `set_setting(key, &Value)`
  - Admin and sessions: `admin() -> Result<Option<AdminRow>>`, `create_admin(username, password_hash) -> Result<(), StoreError::AlreadyExists>`, `create_session(SessionRow)`, `session(id_hash) -> Result<Option<SessionRow>>`, `touch_session(id_hash, ts_ms)`, `delete_session(id_hash)`
  - `ProxmoxGuest { node: String, vmid: u32, kind: GuestKind /* Qemu|Lxc */, name: String, status: String, cpu_pct: Option<f32>, mem_pct: Option<f32> }`; `Origin { Collector, Proxmox }`; ids are `String` newtypes (UUID v4) except `SourceId(i64)`.
- Tables: `hosts`, `collectors`, `sources (UNIQUE(host_id, key))`, `log_lines (index source_id, id)`, `metric_latest`, `metric_samples`, `settings`, `admin`, `sessions`. FTS5 arrives in phase 2.

- [ ] **Step 1: Write the failing tests** (in-memory):

```rust
#[test] fn migrations_idempotent() { /* open twice on same file → user_version == 1 */ }
#[test] fn source_ids_stable_per_key() { /* upsert same key twice → same SourceId; second host same key → different id */ }
#[test] fn logs_before_paginates_oldest_first() { /* insert 5; logs_before(None,2) → ids 4,5; logs_before(Some(4),2) → 2,3 */ }
#[test] fn second_admin_rejected() {}
#[test] fn proxmox_upsert_updates_not_duplicates() { /* same node+vmid twice with new name → one host, new name */ }
#[test] fn text_stored_verbatim() {}
```

- [ ] **Step 2:** `cargo test -p loghub-hub store` → FAIL.
- [ ] **Step 3:** Implement (`Mutex<rusqlite::Connection>`).
- [ ] **Step 4:** → PASS.

### Task 8: Hub crypto

**Files:**
- Create: `crates/hub/src/crypto/{mod,tls,secretbox,tokens}.rs`

**Interfaces:**
- Consumes: Task 3 `server_config`, `Fingerprint`, `Strength`.
- Produces:
  - `tls::CertBundle { cert_der: Vec<u8>, key_der: Vec<u8>, fingerprint: Fingerprint }`, `tls::load_or_create(data_dir: &Path) -> Result<CertBundle>` (files `tls/cert.pem`, `tls/key.pem` mode 0600, SANs: system hostname and `localhost`, validity 10 years), `tls::regenerate(data_dir) -> Result<CertBundle>`.
  - `secretbox::SecretBox::load_or_create(data_dir: &Path) -> Result<SecretBox>` (env `LOGHUB_SECRET_KEY` base64 32 bytes wins; else file `secret.key` mode 0600), `seal(&self, plain: &[u8]) -> Vec<u8>` (24-byte nonce ‖ XChaCha20-Poly1305 ciphertext), `open(&self, sealed: &[u8]) -> Result<Vec<u8>>`.
  - `tokens::new_collector_token() -> (String /* "lhc_" + 43 base64url chars */, [u8; 32])`, `tokens::new_session_id() -> (String, [u8; 32])`, `tokens::hash(s: &str) -> [u8; 32]` (SHA-256).

- [ ] **Step 1: Write the failing tests:** `cert_persists_across_loads` (same fingerprint twice), `regenerate_changes_fingerprint`, `key_file_mode_0600`, `secretbox_round_trip`, `secretbox_tamper_fails`, `env_key_overrides_file`, `token_prefix_and_hash_stable`.
- [ ] **Step 2:** `cargo test -p loghub-hub crypto` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** → PASS.

### Task 9: Hub login, setup code, sessions

**Files:**
- Create: `crates/hub/src/state.rs`, `crates/hub/src/auth/{mod,setup,session,ratelimit}.rs`, `crates/hub/tests/auth.rs`

**Interfaces:**
- Consumes: Tasks 7–8.
- Produces: `auth::router() -> Router<AppState>`, `auth::require_session` middleware layer, extractor `Session { csrf: String }`. `AppState` (in `src/state.rs`, created here): `{ store: Arc<dyn Store>, secrets: Arc<SecretBox>, setup_code: Arc<Mutex<Option<String>>>, limiter: Arc<LoginLimiter>, tls_fingerprint: Fingerprint, public_url: Option<Url> }` — later tasks add fields.
- Routes:
  - `GET /api/v1/auth/state` → `{"setup_required":bool,"logged_in":bool,"csrf":string|null}`
  - `POST /api/v1/setup {code, username, password}` → `201` + session cookie; wrong code `403 {"error":"bad_setup_code"}`; admin exists `409 {"error":"already_set_up"}`; password under 12 chars `422 {"error":"password_too_short"}`.
  - `POST /api/v1/auth/login {username, password}` → `200 {"csrf":…}` + cookie; any wrong value `401 {"error":"invalid_credentials"}`; 6th failure from one IP within 15 min → `429` with `Retry-After`.
  - `POST /api/v1/auth/logout` → `204`, cookie cleared.
- Rules: cookie `lh_session=<id>; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=604800`; stored by SHA-256; sliding 7 days, absolute 30 days. Mutating methods need header `X-CSRF-Token` equal to the session's → else `403 {"error":"csrf"}`. Setup code `XXXX-XXXX` from `ABCDEFGHJKMNPQRSTUVWXYZ23456789`, compared in constant time, regenerated on every start while no admin exists, printed to stderr as `loghub: setup code: XXXX-XXXX`. Argon2id with the crate defaults. Unknown username still runs one Argon2 verify (timing).

- [ ] **Step 1: Write the failing tests** in `tests/auth.rs` with `tower::ServiceExt::oneshot`: `setup_with_code_then_login`, `wrong_setup_code_403`, `setup_twice_409`, `short_password_422`, `login_wrong_password_401_same_body_as_unknown_user`, `sixth_failure_429_with_retry_after`, `mutation_without_csrf_403`, `cookie_flags_present`, `expired_session_401`.
- [ ] **Step 2:** `cargo test -p loghub-hub --test auth` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** → PASS.

### Task 10: Collector ingest, enrolment, config push

**Files:**
- Create: `crates/hub/src/ingest/{mod,registry}.rs`, `crates/hub/src/api/collectors.rs`, `crates/hub/tests/ingest.rs`

**Interfaces:**
- Consumes: Tasks 2, 5 (`link::run` in tests), 7–9.
- Produces:
  - `GET /ingest/v1` WebSocket. Bearer token checked before upgrade (`401`). `Hello` must arrive within 10 s; `protocol != 1` → `HubMsg::Error{code:"protocol_unsupported"}` and close. Reply `Welcome` then `Config`.
  - Per message: `Sources` → `upsert_sources`; `Logs` → hub `Masker` again (per-source `BlockState`), `loghub_mask::clamp_len` again, `insert_lines`, publish `LiveEvent::Lines { source: SourceId, lines: Vec<StoredLine> }`; `Metrics` → `record_metrics(Origin::Collector)`, publish `LiveEvent::Metrics`; `Dropped` → `tracing::warn!` and counter on the registry entry.
  - `AppState` gains `live: broadcast::Sender<LiveEvent>` (capacity 4096) and `registry: Arc<Registry>`; `Registry { connect, disconnect, push_config(&CollectorConfig), kick_all(), online(id) -> bool, info(id) -> Option<ConnInfo{version, cipher, connected_ms, dropped}> }`.
  - `POST /api/v1/collectors {host_id}` or `{new_host_name}` → `201 {collector_id, host_id, token, fingerprint, hub_url, commands:{systemd, docker_compose}}` (token shown only here). `GET /api/v1/collectors` → list with online, version, cipher, last_seen_ms. `DELETE /api/v1/collectors/{id}` → `204` and the live connection is closed.
  - `hub_url` = setting `public_url`, else `--public-url`, else `wss://<request Host>`.
- `commands.systemd`: `sudo ./install.sh --hub-url <url> --token <token> --fingerprint <fp>`. `commands.docker_compose`: a compose snippet with `LOGHUB_*` env and `/var/run/docker.sock:/var/run/docker.sock:ro`.

- [ ] **Step 1: Write the failing tests** (hub served over real TLS on `127.0.0.1:0`, collector `link::run` in-process):
  - `secret_never_stored` — outbox line `db password=hunter2 ERROR x` → `logs_before` text is `db password=•••••• ERROR x`; scanning the database file and its `-wal` for `hunter2` finds nothing.
  - `hub_masks_even_if_collector_did_not` — raw message sent with a hand-written client containing `token=abc123def` → stored masked.
  - `unknown_token_rejected` → `LinkError::Rejected`.
  - `wrong_pin_rejected` → `LinkError::Rejected` containing `certificate fingerprint mismatch`.
  - `protocol_2_rejected`.
  - `enrol_returns_token_once` — `GET /api/v1/collectors` never contains the token.
  - `revoke_closes_connection`.
- [ ] **Step 2:** `cargo test -p loghub-hub --test ingest` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** → PASS.

### Task 11: Proxmox client and poller

**Files:**
- Create: `crates/hub/src/proxmox/{mod,client,poller}.rs`, `crates/hub/src/api/settings.rs` (Proxmox part), `crates/hub/tests/proxmox.rs`, `crates/hub/tests/fixtures/proxmox/cluster_resources.json`

**Interfaces:**
- Consumes: Task 3 `PinnedVerifier`, Tasks 7–8.
- Produces:
  - `ProxmoxConfig { base_url: Url, token_id: String /* user@realm!name */, token_secret_sealed: Vec<u8>, fingerprint: Option<Fingerprint> }` in setting `proxmox`.
  - `client::ProxmoxClient::new(base_url, token_id, token_secret, pin: Option<Fingerprint>)`; `list_guests() -> Result<Vec<ProxmoxGuest>, ProxmoxError>` from `GET /api2/json/cluster/resources?type=vm` with header `Authorization: PVEAPIToken=<token_id>=<secret>`. `cpu_pct = cpu * 100`, `mem_pct = mem / maxmem * 100` (None if `maxmem == 0`). Without a pin, the client records the presented fingerprint and fails with `ProxmoxError::Untrusted { fingerprint }`.
  - `poller::spawn(state) ` every 10 s: `upsert_proxmox_guests`, `record_metrics(Origin::Proxmox)`, setting `proxmox_status {ok, last_error, last_ok_ms}`, publish `LiveEvent::InventoryChanged` when the guest set changes.
  - `GET /api/v1/settings/proxmox` → `{base_url, token_id, token_secret_set, fingerprint}`; `POST /api/v1/settings/proxmox/test {base_url, token_id, token_secret?}` → `{ok, fingerprint_seen, guests_found, error}`; `PUT /api/v1/settings/proxmox {base_url, token_id, token_secret?, fingerprint}` (omitted secret keeps the stored one).
- Field names come from the Proxmox API viewer (`/pve-docs/api-viewer/`, path `cluster/resources`); verify them there before writing the fixture. Synthetic fixture: node `pve1`; VM 101 `docker-main` running (cpu 0.34, mem 2 GiB of 4 GiB); LXC 203 `nginx-proxy` running; VM 110 `win-test` stopped.
- Metric priority (in `latest_metrics` consumer, Task 12): collector origin if its sample is under 30 s old, else Proxmox.

- [ ] **Step 1: Write the failing tests:** `parses_fixture` (3 guests; VM 101 cpu 34.0, mem 50.0), `zero_maxmem_is_none`, `poller_upserts_against_stand_in` (TLS stand-in server checks the exact `Authorization` header `PVEAPIToken=loghub@pve!hub=00000000-0000-0000-0000-000000000000`), `untrusted_cert_reports_fingerprint`, `pinned_cert_accepted`, `wrong_pin_rejected`, `get_never_returns_secret`.
- [ ] **Step 2:** `cargo test -p loghub-hub --test proxmox` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** → PASS.

### Task 12: Hub HTTP assembly, live socket, embedded UI

**Files:**
- Create: `crates/hub/src/api/{mod,dashboard,logs}.rs`, `src/live.rs`, `src/web.rs`, `src/main.rs`, `src/cli.rs`, `crates/hub/tests/http.rs`
- Modify: `crates/hub/src/api/settings.rs` (appearance and strength)

**Interfaces:**
- Consumes: Tasks 7–11.
- Produces:
  - `GET /api/v1/dashboard` → `{hosts:[{id, name, kind:"qemu"|"lxc"|"standalone", node, vmid, status, color_tag, metrics:{cpu_pct, mem_pct, origin, ts_ms}|null, collector:{id, online, version, cipher}|null, sources:[{id, key, name, kind, stack, logs_available, unavailable_reason, state, metrics:{cpu_pct, cpu_docker_pct, mem_pct, ts_ms}|null}]}]}`
  - `GET /api/v1/sources/{id}/logs?before=<id>&limit=<1..=1000, default 200>` → `{lines:[{id, ts_ms, level, stream, text}]}` oldest first.
  - `GET/PUT /api/v1/settings/appearance` → `{style:"papercraft"|"minimal", reduce_motion: bool}` (default papercraft, false).
  - `GET/PUT /api/v1/settings/security/strength` → `{strength}`; PUT reloads the server's rustls config (`axum_server::tls_rustls::RustlsConfig::reload_from_config`) and calls `registry.kick_all()`.
  - `GET /api/v1/live` WebSocket (session cookie; `Origin` host must equal `Host` → else `403`). Client sends `{"subscribe":[source ids]}` (replaces the set). Server sends `{"type":"lines","source":id,"lines":[…],"skipped":n}`, `{"type":"metrics","hosts":{id:{cpu_pct,mem_pct}},"sources":{id:{cpu_pct,cpu_docker_pct,mem_pct}}}`, `{"type":"inventory_changed"}`, `{"type":"resync"}` (sent on broadcast lag). Per client and source at most 20 lines per second; the rest only counted in `skipped`.
  - `web::router()` — rust-embed of `web/dist` (`allow_missing`; if absent `/` returns a plain page saying the UI was not built). Unknown non-`/api` paths → `index.html`. `index.html` `Cache-Control: no-cache`; hashed assets one year immutable.
  - Headers on every response: `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`.
  - `loghub-hub [--listen ADDR] [--data-dir DIR] [--public-url URL]`. Startup: data dir → store → secret box → cert → strength → poller → server. Prints `loghub: tls fingerprint: sha256:…` and the setup code when needed. SIGINT/SIGTERM → graceful shutdown.

- [ ] **Step 1: Write the failing tests:** `dashboard_shape`, `collector_metrics_preferred_when_fresh`, `proxmox_metrics_when_collector_stale`, `logs_pagination`, `logs_limit_capped_at_1000`, `live_rate_limit` (100 lines in one second for one source → ≤ 20 delivered, `skipped` sums to the rest), `live_origin_mismatch_403`, `live_requires_session`, `slow_live_client_does_not_block_ingest` (unread client, 10 000 lines ingested within 2 s), `spa_fallback_and_api_404_json`, `security_headers_present`, `strength_change_kicks_collectors`, `huge_line_stored_truncated` (1 MB line → stored ≤ 16384 bytes + suffix).
- [ ] **Step 2:** `cargo test -p loghub-hub --test http` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test --workspace` → PASS; `cargo clippy --workspace -- -D warnings` clean.
- [ ] **Step 5: Commit** (after `/simplify`): `feat(hub): ingest, proxmox, auth, live api` (Tasks 7–12).

### Task 13: Web app foundation

**Files:**
- Create: `web/package.json`, `web/vite.config.ts`, `web/tsconfig.json`, `web/svelte.config.js`, `web/index.html`, `web/src/main.ts`, `web/src/App.svelte`, `web/src/lib/api.ts`, `web/src/lib/live.ts`, `web/src/lib/router.svelte.ts`, `web/src/lib/stores/{session,dashboard,appearance}.svelte.ts`, `web/src/lib/format.ts`, `web/src/views/{Setup,Login,Shell,SourcesSettings,AppearanceSettings}.svelte`, `web/src/lib/*.test.ts`

**Interfaces:**
- Consumes: Task 9–12 HTTP contracts exactly as written there.
- Produces:
  - `apiFetch<T>(path: string, init?: RequestInit): Promise<T>` — adds `X-CSRF-Token` on non-GET, throws `ApiError { status: number; code: string }`, a `401` sends the router to `/login`.
  - `class LiveClient { constructor(url: string, handlers: LiveHandlers); subscribe(ids: number[]): void; close(): void }` — reconnect 1 s doubling to 30 s; on every open re-sends the current subscription and calls `handlers.onResync()`.
  - `dashboard` store: `hosts`, `linesBySource: Map<number, LogRow[]>` (cap 200 per source in memory), `applyLines(msg)`, `applyMetrics(msg)`, `refresh()`; `inventory_changed` and `resync` call `refresh()`.
  - `appearance` store: `style`, `reduceMotion`; sets `document.documentElement.dataset.style` and `dataset.motion` (`reduce` when the setting or `prefers-reduced-motion` is on).
  - Sidebar shows only built sections in phase 1: Dashboard, Settings (Sources, Appearance). Later sections appear in their phases.
  - Sources view: Proxmox form (Test → shows the fingerprint and a "Trust this certificate" button → Save), collector list (online, version, cipher), "Add collector" dialog showing the systemd and Docker commands once, with copy buttons and the text "This token is shown once."
- Dev: `vite` proxies `/api` and `/ingest` to `https://127.0.0.1:8443` with `secure: false`.

- [ ] **Step 1: Write the failing tests** (vitest, fake WebSocket and fake fetch): `live_reconnects_with_backoff`, `live_resubscribes_after_reconnect`, `resync_triggers_refresh`, `ring_buffer_caps_at_200`, `metrics_merge_keeps_other_hosts`, `csrf_header_on_post`, `401_routes_to_login`.
- [ ] **Step 2:** `cd web && npm test` → FAIL.
- [ ] **Step 3:** Implement with plain styling (Task 14 styles it).
- [ ] **Step 4:** `npm test` PASS; `npm run check` 0 errors; `npm run build` writes `web/dist`; `grep -rn "{@html" web/src` empty.

### Task 14: Papercraft and Minimal dashboard

**Files:**
- Create: `web/src/views/Dashboard.svelte`, `web/src/components/{Board,GuestTray,FoldedBox,UnfoldedSheet,Gauge,LogList}.svelte`, `web/src/styles/{tokens,papercraft,minimal}.css`, `web/src/lib/textures.ts`, `web/src/lib/fold.ts`, `web/src/assets/fonts/*`, `web/tests/visual.spec.ts`, `web/playwright.config.ts`

**Interfaces:**
- Consumes: Task 13 stores.
- Produces the look described in spec section 7.6, "Visual style". Before starting, load the `design-taste-frontend` and `frontend-design` skills and follow their process.
- Fixed requirements:
  - `Board`: camera stage. Background surface layer only is blurred; vignette and grain overlays; pointer parallax of at most 6 px, eased; off when `data-motion="reduce"`.
  - `GuestTray`: one per host, label shows name, kind and VMID, CPU % and RAM %, collector state; stopped or offline guests stay visible and say so.
  - `FoldedBox`: name, stack tag, CPU and RAM as gauges with the number and a text label at warn ≥ 80 % (`high`) and critical ≥ 90 % (`critical`); last 4 log lines; error lines with a highlighter stroke; "logs unavailable: <reason>" when so. Keyboard: Enter or Space opens.
  - `UnfoldedSheet`: full log with `LogList` (virtualised, follow toggle, "load older" through `before=`), Esc closes, focus is trapped and returns to the box. Faint crease marks remain.
  - `fold.ts`: `unfold(box: HTMLElement, sheet: HTMLElement): Animation[]` and `fold(...)`; lift, move to centre (FLIP), panels rotate open along creases one after another with shading per panel, settle. Total at most 900 ms. With reduced motion: 150 ms fade.
  - `textures.ts`: generates paper and grain noise once on a canvas, caches as blob URLs; no live SVG filters on boxes.
  - Minimal style: same components under `[data-style="minimal"]`, flat, simple expand.
  - Fonts: one face for labels, one monospace for logs; both OFL, self-hosted. Log text contrast WCAG AA on every paper stock.
- Verification uses the real stack (Task 15 script or manual: hub + collector + Podman containers that log at several levels).

- [ ] **Step 1: Write** `web/tests/visual.spec.ts` (Playwright, Chromium from `~/.cache/ms-playwright/chromium-1148` via `executablePath`): logs in, then saves screenshots `papercraft-folded.png`, `papercraft-unfolding.png` (mid animation), `papercraft-unfolded.png`, `minimal.png`, `reduced-motion.png`, `phone-390px.png`; asserts no console errors and `@axe-core/playwright` reports no `color-contrast` violations on the dashboard and the open sheet; asserts Esc closes the sheet and focus returns to the box.
- [ ] **Step 2:** Run → FAIL (components missing).
- [ ] **Step 3:** Implement. Review every screenshot by eye and iterate until it meets the spec's art direction and avoids generic dashboard looks.
- [ ] **Step 4:** Playwright PASS; `npm run check` and `npm run build` clean; record mean and worst frame time during unfold in the task report (not asserted; headless software rendering is not representative).
- [ ] **Step 5: Commit** (after `/simplify`): `feat(web): papercraft and minimal dashboard` (Tasks 13–14).

### Task 15: Install modes, images, end-to-end proof, owner checklist

**Files:**
- Create: `deploy/collector/loghub-collector.service`, `deploy/collector/install.sh`, `deploy/collector/Dockerfile`, `deploy/collector/compose.yaml`, `deploy/hub/Dockerfile`, `deploy/hub/compose.yaml`, `crates/hub/tests/e2e_docker.rs`, `scripts/dev-stack.sh`, `docs/checklists/phase-1.md`, `README.md`

**Interfaces:**
- Consumes: everything above.
- Produces:
  - `install.sh --binary PATH --hub-url URL --token TOKEN --fingerprint FP [--allow DIR]… [--dry-run] [--uninstall]`: creates system user `loghub-collector` (in group `docker` and `systemd-journal`), writes `/etc/loghub/collector.toml` (mode 0640, root:loghub-collector), installs `/usr/local/bin/loghub-collector`, enables the unit, runs `loghub-collector check`. `--dry-run` prints every action and changes nothing. `set -euo pipefail`; exit codes as the collector's.
  - Unit: `User=loghub-collector`, `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ProtectHome=yes`, `PrivateTmp=yes`, `PrivateDevices=yes`, `StateDirectory=loghub-collector`, `CapabilityBoundingSet=`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6`, `SystemCallFilter=@system-service`, `Restart=on-failure`, `RestartPreventExitStatus=2 3`.
  - Collector image: multi-stage, static runtime, runs as non-root with the Docker socket group via compose `group_add`; `compose.yaml` mounts `/var/run/docker.sock:/var/run/docker.sock:ro` and takes `LOGHUB_*` env.
  - Hub image: stage 1 `npm ci && npm run build`, stage 2 `cargo build --release -p loghub-hub`, runtime image with volume `/var/lib/loghub`, port 8443.
  - `scripts/dev-stack.sh up|down`: starts the Podman API socket, builds, runs the hub with a temp data dir, completes setup through the API with a generated password (printed once), enrols a standalone host, runs the collector, starts three demo containers that log info, warnings, errors and a fake `password=hunter2` line.
  - `README.md`: what it is, phase 1 status, dev-stack usage, install modes.
  - `docs/checklists/phase-1.md`: owner steps on the real lab — create a Proxmox API token with role `PVEAuditor`, test and trust its fingerprint, enrol one Docker guest in systemd mode and one in Docker mode, compare CPU/RAM against `docker stats` (divide Docker's CPU by the guest's CPU count), check the Docker-mode collector reads containers, revoke a collector and confirm it stops with exit code 3.

- [ ] **Step 1: Write the failing e2e test** `e2e_docker.rs` (gated by `LOGHUB_TEST_DOCKER=1`): in-process hub, real collector binary against Podman, container printing `password=hunter2 ERROR test` → within 15 s the logs API returns `password=•••••• ERROR test`; DB and WAL contain no `hunter2`; a live-socket client subscribed to the source never receives `hunter2`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement deploy files and scripts.
- [ ] **Step 4:** Verify: e2e PASS; `bash -n deploy/collector/install.sh`; `install.sh --dry-run …` prints the plan and exits 0; `podman build -f deploy/collector/Dockerfile .` and `podman build -f deploy/hub/Dockerfile .` succeed; `podman run --rm loghub-collector:dev check` exits 2 with `config: hub_url missing`; `scripts/dev-stack.sh up` brings up a dashboard with three demo boxes.
- [ ] **Step 5: Commit** (after `/simplify`): `feat: install modes, images and end-to-end proof`.

---

## Later phases (outline; each gets its own plan when reached)

2. **Full logs.** Journal via `journalctl --output=json --follow` with saved cursor; file tailing within the on-guest allowlist (symlinks resolved, rotation-safe); FTS5 search; log search page; retention by age and size; custom masking and ignore rules in Settings; "delete stored logs for this source"; Docker-mode journal version test.
3. **Settings and looks.** Full Settings page per spec section 9; size profiles; theme presets (paper stocks), accent colour, colour tags, compact/roomy, log font size; backup export/import without readable credentials.
4. **API.** Scoped tokens (`read:metrics`, `read:logs`, `read:integrations`, `admin`), `/api/v1/summary`, OpenAPI with utoipa and an interactive docs page, Prometheus `/metrics`, API sidebar page with Homepage, Glance, Home Assistant and Prometheus examples, allowed widget origins.
5. **Integrations.** Module shape, then Pi-hole v6 (verify endpoints at `/api/docs`), Nginx Proxy Manager, Uptime Kuma, Jellyfin, qBittorrent; widgets in both styles.
6. **Alerts.** Rules, cool-down, resolved messages, quiet hours, Discord, Telegram, ntfy, Gotify, SMTP, webhook; Alerts page.
7. **Hardening.** TOTP, lockout, session list, trusted proxy, plain-HTTP warning, security review.
8. **Release.** GitHub Actions for `x86_64` and `aarch64`, GitHub Releases with checksums, Docker Hub images, install command downloading from Releases, update check, licence.
9. **KDE Plasma 6 widget.** Own design pass.
