# Loghub Phase 4 (API) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A public, token-protected, documented read API that KDE widgets, Home Assistant, Prometheus/Grafana, dashboard apps (Homepage, Glance, Homarr, Dashy) and the owner's scripts can use, plus an API page in the sidebar to manage tokens, read the docs, try calls and copy ready-made configs.

**Architecture:** API tokens (`lht_…`, stored as SHA-256) carry scopes. One auth layer accepts either the browser session (UI) or a bearer token (everything else) and checks the route's scope. Read endpoints reuse the dashboard's host/source assembly. A live Server-Sent Events stream feeds widgets; an in-memory ring buffer serves one hour of CPU/RAM history; a Prometheus text endpoint can be switched off. An OpenAPI document (utoipa) drives the interactive docs on the new API page.

**Tech Stack:** Rust (axum 0.8, rusqlite, tokio, utoipa 5 + utoipa-axum), Svelte 5 runes, Vite 8, TypeScript, vitest, Playwright.

**Spec:** `docs/superpowers/specs/2026-11-21-loghub-design.md` (§7.4 API, §9 Settings "API" row, §8 phase 4).

## Global Constraints

- Everything from the phase 1 plan's Global Constraints still holds (single `rustls`, ring provider, no OpenSSL, `rusqlite` bundled, tracing to stderr, public-repo hygiene with node `pve1` and `192.0.2.0/24`, no `{@html` in web/src, the UI fetches nothing from other origins, CSP unchanged except where a task says so).
- Branch `phase-4-api`. Local commits only, never push. Commit trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Versioned under `/api/v1`. Web UI uses the session cookie with CSRF; everything else uses `Authorization: Bearer <token>`.
- Token scopes exactly: `read:metrics`, `read:logs`, `read:integrations`, `admin`. `admin` implies all others. `read:integrations` is accepted and stored now; its endpoints arrive in phase 5.
- Tokens have a name, optional expiry, a last-used time, and can be revoked. Stored hashed (SHA-256, like collector tokens) and shown once. The API never returns a token or any credential after creation.
- API token format: `lht_` + 43 base64url chars.
- The Prometheus endpoint can be switched off in Settings (default on). Allowed widget origins (CORS) is a setting (default empty list = no CORS headers).
- Mask marker `••••••`: the API serves stored (already masked) lines only; no endpoint returns unmasked text.
- New Rust dependencies allowed: `utoipa` and `utoipa-axum` (latest stable compatible with axum 0.8; verify against docs.rs before adding). No other new Rust or npm dependencies.

## Review Focus

1. A leaked widget token (only `read:metrics`) calls a logs endpoint or the stream asking for lines → `403 {"error":"scope"}` / no line events, never a line.
2. A revoked or expired token, or a session cookie sent cross-origin to a bearer-only route → `401`; a burst of bad bearer tokens from one IP hits the existing login limiter (`429`), not the database each time.
3. `q` containing `%`, `_` or `\` in log search matches those characters literally (LIKE escaping), and `limit=0`, `limit=100000`, `since>until` give a clamp or `400`, never a panic or full-table dump.
4. An SSE client that reads slowly (or a widget left open for days) never grows hub memory without bound: lagged subscribers get `event: resync`, and a 15 s keep-alive comment keeps proxies from closing idle streams.
5. A browser dashboard (Homarr/Dashy) on another origin works only when its origin is in the allowed list, never with credentials (`Access-Control-Allow-Credentials` is never sent), and a preflight from an unlisted origin gets no CORS headers.

---

### Task 1: API tokens in the store

**Files:**
- Create: `crates/hub/src/store/migrations/003_api_tokens.sql`
- Modify: `crates/hub/src/store/mod.rs`, `crates/hub/src/store/sqlite.rs`, `crates/hub/src/store/tests.rs`, `crates/hub/src/crypto/tokens.rs`
- Create: `crates/hub/src/auth/scope.rs` (and `pub mod scope;` in `auth/mod.rs`)

**Interfaces:**
- Produces:
  - `pub enum Scope { ReadMetrics, ReadLogs, ReadIntegrations, Admin }` with `as_str()`, `FromStr` (exact strings above), serde as those strings, `fn allows(granted: &[Scope], needed: Scope) -> bool` (Admin allows all).
  - `pub struct ApiTokenRow { id: i64, name: String, scopes: Vec<Scope>, created_ms: i64, expires_ms: Option<i64>, last_used_ms: Option<i64>, revoked: bool }` (no hash field exposed in Debug).
  - `Store` methods: `create_api_token(&self, name: &str, hash: &[u8;32], scopes: &[Scope], expires_ms: Option<i64>, now_ms: i64) -> Result<i64>`, `api_token_by_hash(&self, hash: &[u8;32]) -> Result<Option<ApiTokenRow>>`, `list_api_tokens(&self) -> Result<Vec<ApiTokenRow>>`, `revoke_api_token(&self, id: i64) -> Result<bool>`, `touch_api_token(&self, id: i64, ts_ms: i64) -> Result<()>`.
  - `crypto::tokens::new_api_token() -> (String, [u8; 32])`.

- [ ] **Step 1: Write failing tests** in `store/tests.rs`: `api_token_roundtrip` (create → by_hash returns name, scopes in given order, expires; list contains it), `api_token_revoke` (revoke returns true once, then `revoked: true`; revoking unknown id returns false), `api_token_touch` (last_used_ms set). In `tokens.rs`: `api_token_shape` (prefix `lht_`, len 47, hash matches). In `scope.rs`: parse/round-trip all four, reject `"read:everything"`, `allows(&[Admin], ReadLogs)` true, `allows(&[ReadMetrics], ReadLogs)` false.
- [ ] **Step 2: Run** `cargo test -p loghub-hub api_token scope` → FAIL (not defined).
- [ ] **Step 3: Implement.** Migration 003: table `api_tokens(id INTEGER PRIMARY KEY, name TEXT NOT NULL, token_hash BLOB NOT NULL UNIQUE, scopes TEXT NOT NULL, created_ms INTEGER NOT NULL, expires_ms INTEGER, last_used_ms INTEGER, revoked INTEGER NOT NULL DEFAULT 0)`; scopes stored as space-separated strings. Bump `user_version` to 3 following the existing migration runner.
- [ ] **Step 4: Run** `cargo test -p loghub-hub` → all pass.
- [ ] **Step 5: Commit** `feat(hub): store scoped API tokens`.

### Task 2: Bearer-or-session auth and token management endpoints

**Files:**
- Create: `crates/hub/src/auth/api_auth.rs`, `crates/hub/src/api/tokens.rs`
- Modify: `crates/hub/src/auth/mod.rs`, `crates/hub/src/api/mod.rs`
- Test: `crates/hub/tests/api_tokens.rs` (uses `tests/common/mod.rs` helpers for setup/login)

**Interfaces:**
- Consumes: Task 1 store methods, `Scope`, existing `auth::session::lookup`, `csrf_ok`, `LoginLimiter`, `auth::error`.
- Produces:
  - `pub enum Principal { Session(SessionRow), Token { id: i64, scopes: Vec<Scope> } }` inserted as a request extension.
  - `pub async fn require_api(State, req, next)` middleware: `Authorization: Bearer lht_…` → token path; else session path (CSRF on unsafe methods as today). Invalid/revoked/expired token → `401 {"error":"unauthorized"}` and the failure counts against the caller IP in `LoginLimiter` (limited → `429`). `touch_api_token` at most once per 60 s per token (in-memory map of last touch).
  - `pub fn need(scope: Scope) -> impl Layer` (or an extractor `RequireScope<const S>`, implementer's choice) giving `403 {"error":"scope","needed":"read:logs"}` when a token lacks it. Sessions have every scope.
  - Endpoints (scope `admin`; sessions allowed): `GET /api/v1/tokens` → `{"tokens":[{id,name,scopes,created_ms,expires_ms,last_used_ms,revoked}]}`; `POST /api/v1/tokens {name, scopes, expires_in_days?: 1..=3650}` → `201 {"token":"lht_…", "info":{…}}` (only time the secret appears); `DELETE /api/v1/tokens/{id}` → `204` / `404`. Name 1–64 chars after trim; at least one scope; unknown scope → `400 {"error":"invalid_scope"}`.

- [ ] **Step 1: Write failing tests** in `tests/api_tokens.rs`: `session_creates_lists_revokes_token`; `token_secret_only_returned_once` (list JSON contains no `lht_`); `bearer_without_scope_gets_403` (metrics token → `GET /api/v1/tokens` 403 `scope`); `revoked_and_expired_tokens_get_401` (expiry forced by creating with store directly with `expires_ms` in the past); `bad_bearer_burst_is_rate_limited` (after the limiter's threshold, `429`); `bearer_needs_no_csrf_but_session_post_does`.
- [ ] **Step 2: Run** `cargo test -p loghub-hub --test api_tokens` → FAIL.
- [ ] **Step 3: Implement** the middleware and handlers. Existing UI routes keep `require_session` unchanged; only routes added in this phase use `require_api`.
- [ ] **Step 4: Run** `cargo test -p loghub-hub` → all pass; clippy clean.
- [ ] **Step 5: Commit** `feat(hub): bearer token auth with scopes and token management API`.

### Task 3: Summary, guests and containers

**Files:**
- Create: `crates/hub/src/api/public.rs`
- Modify: `crates/hub/src/api/dashboard.rs` (extract the host/source assembly into `pub(crate) fn snapshot(st: &AppState, now: i64) -> Result<Vec<HostView>, StoreError>` used by both), `crates/hub/src/api/mod.rs`
- Test: `crates/hub/tests/api_public.rs`

**Interfaces:**
- Consumes: Task 2 `require_api`, `need(Scope::ReadMetrics)`; existing `pick_host_sample`, `is_stale`, metrics JSON helpers.
- Produces typed views (serde + `utoipa::ToSchema`): `HostView { id, name, kind: "vm"|"lxc"|"host", node: Option, vmid: Option<u32>, status, removed: bool, metrics: Option<MetricsView>, collector: Option<CollectorView>, sources: Vec<SourceView> }`, `MetricsView { cpu_pct, mem_pct, origin, ts_ms, stale }`, `SourceView { id, name, stack: Option, state, logs_available, metrics: Option<MetricsView>, errors_1h: u32 }`. `/api/v1/dashboard` output must stay byte-compatible for the web UI (its tests stay green).
- Endpoints (scope `read:metrics`):
  - `GET /api/v1/summary` → `{"guests":{"total","running","stopped","removed"},"containers":{"total","running","down"},"collectors":{"online","offline"},"cpu_max":{"pct","name"},"mem_max":{"pct","name"},"errors_1h": n,"down":[names…],"ts_ms"}`. Numbers are plain JSON numbers (Home Assistant `value_template` friendly); `pct` rounded to 1 decimal; `cpu_max`/`mem_max` are `null` when no figures.
  - `GET /api/v1/guests` → `{"guests":[HostView…]}`; `GET /api/v1/guests/{id}` → `HostView` or `404`; `GET /api/v1/containers` → `{"containers":[SourceView + "guest": name, "guest_id"]}`.
  - `errors_1h`: count of lines with level `error` or worse in the last hour; add `Store::error_counts_since(since_ms: i64) -> Result<HashMap<SourceId, u32>>` (one grouped query using `idx_log_lines_ts`).

- [ ] **Step 1: Write failing tests**: `summary_counts_and_maxima` (fixture: 3 guests one stopped, 2 containers one exited, one error line 10 min ago and one 2 h ago → `errors_1h == 1`, `down` lists the exited container and stopped guest), `summary_empty_hub_has_nulls`, `guests_and_guest_by_id` (404 for unknown), `containers_flat_list_has_guest_name`, `metrics_token_ok_logs_token_403_on_summary` (a `read:logs`-only token gets 403), `dashboard_unchanged` (existing dashboard JSON keys still present).
- [ ] **Step 2: Run** `cargo test -p loghub-hub --test api_public` → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** full hub tests and `cd web && npx vitest run` → pass.
- [ ] **Step 5: Commit** `feat(hub): summary, guests and containers API`.

### Task 4: Logs query and search

**Files:**
- Modify: `crates/hub/src/api/logs.rs`, `crates/hub/src/store/mod.rs`, `crates/hub/src/store/sqlite.rs`, `crates/hub/src/store/tests.rs`
- Test: `crates/hub/tests/api_public.rs` (logs section)

**Interfaces:**
- Produces:
  - `pub struct LogQuery { sources: Option<Vec<SourceId>>, since_ms: Option<i64>, until_ms: Option<i64>, q: Option<String>, min_level: Option<Level>, before_id: Option<i64>, limit: u32 }`; `Store::query_logs(&self, q: &LogQuery) -> Result<Vec<(SourceId, StoredLine)>>` newest-limit then returned oldest first. `q` is a case-insensitive substring via `LIKE ? ESCAPE '\'` with `%`, `_`, `\` escaped (FTS arrives in phase 2).
  - Level order for `min_level`: `trace < debug < info < warn < error < fatal`; `unknown` lines are included only when no `level` filter is given.
  - `GET /api/v1/sources/{id}/logs` gains `since`, `until` (ms epoch), `q`, `level`; existing `before`/`limit` unchanged (UI keeps working). Scope `read:logs` for tokens; session as today.
  - `GET /api/v1/logs/search?q=&level=&since=&until=&source=1,2&limit=` → `{"lines":[{source_id, source, guest, id, ts_ms, level, stream, text}]}`. `limit` default 200, max 1000 (clamped); `since > until` → `400 {"error":"invalid_range"}`; non-numeric → `400`.

- [ ] **Step 1: Write failing tests**: store `query_logs_filters` (time window, level ≥ warn, q literal `50%_done\` matches only the literal line), `query_logs_limit_takes_newest_returns_oldest_first`; API `search_across_sources_with_guest_names`, `search_bad_range_400`, `search_limit_clamped`, `metrics_token_gets_403_on_logs_and_search`, `ui_before_limit_still_works`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** full hub tests → pass.
- [ ] **Step 5: Commit** `feat(hub): log query filters and cross-source search API`.

### Task 5: One hour of CPU/RAM history

**Files:**
- Create: `crates/hub/src/history.rs` (and wire in `lib.rs`, `state.rs`, `main.rs`)
- Modify: `crates/hub/src/api/public.rs`
- Test: unit tests in `history.rs`, endpoint test in `tests/api_public.rs`

**Interfaces:**
- Produces: `pub struct History` (in `AppState` as `Arc<History>`), `fn record(&self, key: SeriesKey, origin: Origin, ts_ms: i64, cpu: f32, mem: f32)`, `fn series(&self, key: &SeriesKey, since_ms: i64, now: i64) -> Vec<Point>` where `SeriesKey = Host(HostId) | Source(SourceId)` and `Point { ts_ms, cpu_pct, mem_pct }`. Resolution 10 s buckets (latest sample in a bucket wins), 360 buckets (1 h) per key and origin, fixed-size ring (no growth). Series choice follows the dashboard rule: collector points when the newest collector point is fresher than `COLLECTOR_FRESH_MS`, otherwise Proxmox. Keys of hosts/sources no longer in inventory are dropped on `InventoryChanged`.
- A task subscribes to `AppState::live` and records every `LiveEvent::Metrics` (host and each source).
- `GET /api/v1/metrics/history?guest=<id>|source=<id>&minutes=1..=60` (default 60) → `{"points":[{ts_ms,cpu_pct,mem_pct}],"origin":"collector"|"proxmox"}`. Exactly one of `guest`/`source` else `400`. Scope `read:metrics`.

- [ ] **Step 1: Write failing tests**: `ring_keeps_last_hour_only` (400 samples 10 s apart → 360 points), `bucket_latest_wins`, `prefers_fresh_collector_else_proxmox`, endpoint `history_requires_exactly_one_target`, `history_minutes_window`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement.** **Step 4: Run** → pass.
- [ ] **Step 5: Commit** `feat(hub): one hour of CPU and RAM history for widgets`.

### Task 6: Live stream for widgets (Server-Sent Events)

**Files:**
- Create: `crates/hub/src/api/stream.rs`
- Test: `crates/hub/tests/api_stream.rs`

**Interfaces:**
- Consumes: `AppState::live`, Task 3 `snapshot`/summary builder (expose `pub(crate) fn summary(st, now) -> SummaryView`), Task 2 principal and scopes.
- Produces: `GET /api/v1/stream?events=summary,metrics,inventory,lines&sources=1,2` (default `summary,metrics,inventory`). Scope `read:metrics`; `lines` additionally needs `read:logs` (else `403 {"error":"scope","needed":"read:logs"}`). Events (each `data:` is one JSON object):
  - `event: summary` — the `/summary` body; sent on connect and then at most every 5 s while anything changed.
  - `event: metrics` — `{guest_id, metrics, sources:[{id, metrics}]}` per `LiveEvent::Metrics` (picked per the dashboard rule).
  - `event: inventory` — `{}` on `InventoryChanged` (clients refetch `/guests`).
  - `event: lines` — `{source_id, lines:[LineView]}`, filtered by `sources` when given.
  - `event: resync` — on broadcast lag; client should refetch.
  - Keep-alive comment `: ping` every 15 s. Response headers `Cache-Control: no-store`, `X-Accel-Buffering: no`.
- Use axum's `Sse` + `KeepAlive`.

- [ ] **Step 1: Write failing tests**: `stream_sends_summary_first`, `metrics_event_after_ingest_publish`, `lines_need_read_logs_scope`, `lines_filtered_by_sources`, `lag_yields_resync` (publish > `LIVE_CAPACITY` events without reading), `keepalive_ping` (tokio time paused).
- [ ] **Step 2–4:** run → FAIL, implement, run → pass.
- [ ] **Step 5: Commit** `feat(hub): server-sent events stream for widgets`.

### Task 7: Prometheus endpoint, API settings and CORS

**Files:**
- Create: `crates/hub/src/api/prometheus.rs`, `crates/hub/src/api/cors.rs`
- Modify: `crates/hub/src/api/settings.rs`, `crates/hub/src/api/mod.rs`
- Test: `crates/hub/tests/api_public.rs` (prometheus + cors sections)

**Interfaces:**
- `GET /api/v1/metrics` (scope `read:metrics`), `Content-Type: text/plain; version=0.0.4`. Families (all with `# HELP` and `# TYPE gauge`): `loghub_guest_up{guest,kind,node}` (1 running/0), `loghub_guest_cpu_percent{guest,kind,node}`, `loghub_guest_memory_percent{…}`, `loghub_container_up{guest,container,stack}`, `loghub_container_cpu_percent{…}`, `loghub_container_memory_percent{…}`, `loghub_collector_online{guest}`, `loghub_container_log_errors_last_hour{guest,container}`. Label values escaped per the exposition format (`\\`, `\"`, `\n`). When setting `api.prometheus_enabled` is false → `404 {"error":"disabled"}`.
- Settings (session only, CSRF): `GET/PUT /api/v1/settings/api` with `{"prometheus_enabled": bool, "allowed_origins": [string]}`. Each origin must parse as `scheme://host[:port]` with scheme http/https and no path; max 32 entries; else `400 {"error":"invalid_origin"}`. Defaults `true` and `[]`.
- CORS layer on public token routes only (summary, guests, containers, metrics/history, logs, search, stream, metrics, openapi.json): if `Origin` is in the allowed list → `Access-Control-Allow-Origin: <origin>`, `Vary: Origin`; preflight `OPTIONS` answers `204` with `Access-Control-Allow-Methods: GET`, `Access-Control-Allow-Headers: Authorization`, `Access-Control-Max-Age: 600`. Never `Access-Control-Allow-Credentials`. Unlisted origin → no CORS headers. Settings and token routes never get CORS.

- [ ] **Step 1: Write failing tests**: `prometheus_text_parses` (every non-comment line matches `^[a-z_]+\{[^}]*\} [0-9.eE+-]+$`; a guest named `we"ird\name` is escaped), `prometheus_can_be_disabled`, `api_settings_validate_origins`, `cors_allowed_origin_gets_headers`, `cors_unlisted_origin_gets_none`, `cors_never_sends_credentials`, `cors_not_on_settings_routes`.
- [ ] **Step 2–4:** run → FAIL, implement, run → pass.
- [ ] **Step 5: Commit** `feat(hub): Prometheus endpoint, API settings and widget CORS`.

### Task 8: OpenAPI document

**Files:**
- Create: `crates/hub/src/api/openapi.rs`
- Modify: every public handler from Tasks 2–7 (utoipa `#[utoipa::path]` annotations), `crates/hub/Cargo.toml`, workspace `Cargo.toml`
- Test: `crates/hub/tests/api_openapi.rs`

**Interfaces:**
- `GET /api/v1/openapi.json` (no auth; it contains no data). OpenAPI 3.1, info title `Loghub API`, version from `CARGO_PKG_VERSION`, a `bearerAuth` HTTP bearer security scheme, each operation tagged (`summary`, `guests`, `logs`, `history`, `stream`, `prometheus`, `tokens`, `settings`) and listing its required scope in `x-scope` and in the description. Schemas come from the Task 3–6 view types.

- [ ] **Step 1: Write failing tests**: `openapi_lists_every_public_route` (the test holds the list of public paths and methods; each must appear), `openapi_operations_declare_scope`, `openapi_is_valid_json_with_bearer_scheme`.
- [ ] **Step 2–4:** run → FAIL, implement, run → pass; `cargo tree -d` still shows one `rustls`.
- [ ] **Step 5: Commit** `feat(hub): OpenAPI document for the public API`.

### Task 9: API page — tokens and settings (web)

**Files:**
- Create: `web/src/views/ApiPage.svelte`, `web/src/components/api/TokenList.svelte`, `web/src/components/api/NewTokenDialog.svelte`, `web/src/lib/apiTokens.ts` (+ `.test.ts`)
- Modify: `web/src/lib/router.svelte.ts`, `web/src/lib/slide.ts` (+ test), `web/src/views/Shell.svelte`, styles in `web/src/styles/papercraft.css` and `minimal.css`

**Interfaces:**
- Route `/connect`, sidebar item labelled **API**, its own item below Security (not under Settings), last in `PAGE_ORDER`, so page slides include it.
- Tokens: list (name, scopes as tags, created, expires, last used as relative time, Revoke with confirm); New token dialog (name, scope checkboxes with one-line plain explanation each — e.g. "read:metrics — counts, CPU and RAM; safe for widgets", "read:logs — log lines; keep private", "admin — everything, including tokens"; expiry: never / 30 / 90 / 365 days). After create: the secret shown once in a "torn ticket" panel with Copy and a clear "you will not see this again"; closing clears it from memory/state.
- Settings block: Prometheus endpoint on/off; allowed widget origins (add/remove list, validation messages from the API).
- Papercraft look (my call): tokens are manila luggage tags strung on the board (hole reinforcement ring, scope tags as rubber stamps, revoked ones get a red VOID stamp and grey out); Minimal: plain table. Uses existing tokens/textures; no `{@html`.

- [ ] **Step 1: Write failing vitest tests** for `apiTokens.ts` (scope descriptions, expiry option → `expires_in_days`, relative time text) and `slide.ts` order now ending in `/connect`.
- [ ] **Step 2–4:** run → FAIL, implement, run → pass; `npm run check` clean.
- [ ] **Step 5: Commit** `feat(web): API page with token management and API settings`.

### Task 10: API page — interactive docs and copy-paste examples (web)

**Files:**
- Create: `web/src/components/api/ApiDocs.svelte`, `web/src/components/api/Examples.svelte`, `web/src/lib/examples.ts` (+ `.test.ts`)
- Modify: `web/src/views/ApiPage.svelte`, styles
- Test: Playwright `web/tests/visual.spec.ts` new test `api page: tokens, docs, try it, examples`

**Interfaces:**
- Docs: fetched from `/api/v1/openapi.json`, grouped by tag; each operation shows method, path, scope, parameters, and a **Try it** button for GET operations that runs it with the current session and shows status + pretty JSON (text interpolation only) — for `/stream` it shows the first 3 events then stops.
- Examples (`examples.ts` pure functions taking `{ hubUrl, token? }` and returning text; the token placeholder is `YOUR_TOKEN` unless the user just created one in this page visit). Tabs, each with a Copy button:
  - **Home Assistant** — `configuration.yaml` `rest:` block reading `/api/v1/summary` with sensors: running guests, containers down, highest CPU, highest RAM, errors last hour (`value_template`, `unit_of_measurement: "%"` where relevant, `verify_ssl: false` note for the self-signed cert).
  - **Homepage** — `services.yaml` `customapi` widget with `mappings` for the same five fields.
  - **Glance** — `custom-api` widget with a small template.
  - **Homarr / Dashy** — the allowed-origin note plus a fetch URL and header.
  - **Prometheus / Grafana** — `scrape_configs` job with `authorization: credentials`, `scheme: https`, `tls_config: insecure_skip_verify` note.
  - **KDE Plasma widget / scripts** — `curl` for summary, history and the SSE stream (`curl -N`), and a note that the dedicated Plasma widget comes in phase 9.
- Each example says which scope its token needs (`read:metrics` for all of these).

- [ ] **Step 1: Write failing vitest tests**: `examples.ts` snapshots of each example for `hubUrl = "https://192.0.2.10:8443"` and the placeholder token; YAML examples parse (use a tiny indentation check, no new dependency) and contain the five field paths.
- [ ] **Step 2–4:** run → FAIL, implement, run → pass.
- [ ] **Step 5: Playwright test**: log in, open API via sidebar (slide), create a `read:metrics` token, copy shows it once, the token works from `page.request` with `Authorization` on `/api/v1/summary` and is refused on `/api/v1/logs/search` (403), Try it on `/summary` renders JSON, each example tab renders, revoke → token gets 401. Screenshots `api-*.png` (papercraft and minimal). Full `visual.spec.ts` passes twice.
- [ ] **Step 6: Commit** `feat(web): interactive API docs and ready-made widget configs`.

### Task 11: End-to-end proof and docs

**Files:**
- Create: `crates/hub/tests/e2e_api.rs`, `docs/api.md`
- Modify: `README.md` (API section linking `docs/api.md`), `docs/checklists/` add `phase-4.md`

**Interfaces:** none new.

- [ ] **Step 1: e2e test** against a real TLS hub (as `e2e_docker.rs` starts one, but without Docker): admin setup → create tokens of each scope → summary/guests/history/prometheus with metrics token; search with logs token; SSE receives `summary` within 2 s; revoked token 401; CORS preflight from an allowed origin.
- [ ] **Step 2: Run** `cargo test -p loghub-hub --test e2e_api` → pass.
- [ ] **Step 3: Docs**: `docs/api.md` — auth and scopes, every endpoint with one example response, stream events, Prometheus families, CORS, and the same integration examples as the API page (Home Assistant, Homepage, Glance, Homarr/Dashy, Prometheus/Grafana, KDE/curl). `phase-4.md` checklist for the owner's real lab (HA sensor shows values, Homepage widget, Prometheus scrape, token revoke).
- [ ] **Step 4: Run** all Rust tests, vitest, Playwright, clippy, rustfmt check.
- [ ] **Step 5: Commit** `test(hub): end-to-end API proof` and `docs: API guide and phase 4 checklist`.
