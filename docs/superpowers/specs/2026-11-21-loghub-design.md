# Loghub design

- **Date:** 2026-11-21
- **Status:** draft, awaiting owner approval
- **Working name:** Loghub (my call; rename freely)

Throughout this document, "the owner decided" marks a choice the project owner made in conversation. "My call" marks a choice the designer made that the owner has not reviewed in detail.

## 1. Intent

The owner runs a Proxmox home lab with both VMs and LXC containers. Docker runs inside several of those guests. Today, reading a log means opening a shell on the right guest or the right Dockge page.

Loghub is one self-hosted website that shows, for every guest and every Docker container, a live log and its CPU and RAM usage in percent. It also shows status widgets for a few services the owner runs, and exposes an API so external widgets and dashboards can read the same data.

It has one user: the owner, as a single administrator. It must look and behave like a finished product, not a script.

## 2. Goals

1. **Boxes, grouped by guest.** Each VM or LXC is a section with its name, status, CPU % and RAM %. Inside it sits one box per Docker container, one box for the guest's system journal, and one box per extra log file the owner lists. Each box shows a live tail of its log. Container boxes also show the container's CPU % and RAM %. Within a guest, containers are grouped by Compose stack.
2. **Full log view.** Clicking a box opens that source's log with text search, level filter, time range and live follow.
3. **Service widgets** for Pi-hole (v6), Nginx Proxy Manager, Uptime Kuma, Jellyfin and qBittorrent.
4. **Sidebar navigation** with at least Dashboard, Log search, Integrations, Alerts, API and Settings.
5. **Public API**: documented REST endpoints, a live stream, a Prometheus endpoint, and short summary endpoints shaped for dashboard apps (Homepage, Glance, Homarr, Dashy), Home Assistant REST sensors and a future KDE widget. Access is by scoped tokens.
6. **Colours**: theme presets, dark/light/auto mode, a custom accent colour, a colour tag per box, and health colouring (usage bars, box borders, log levels).
7. **Alerts** on CPU/RAM thresholds, container stopped or restart loop, guest offline, and log patterns. Channels: Discord, Telegram, ntfy, Gotify, email (SMTP), generic webhook.
8. **Settings page** covering everything in section 9. Every tunable has a default and can be changed later without data loss.
9. **Two collector install modes**: Docker container, and bare-metal systemd service.
10. **Later phase, same repository:** a KDE Plasma 6 desktop widget that reads the API.

## 3. Non-goals

- **No control actions.** The hub cannot start, stop or restart anything. The owner decided this: a break-in to the hub must not be able to change the guests.
- No Dockge or Portainer integration. Dockge has no API (confirmed from its source and the maintainer's statement in discussion #161). Stacks are discovered from Docker's own Compose labels instead.
- No Pi-hole v5 support. Its API was removed in v6.
- No multi-user accounts, roles or SSO in this version (my call; single admin only).
- No metrics beyond CPU and RAM in this version (no disk, network, temperature). My call, from the owner's request, which names only CPU and RAM.
- No hypervisor other than Proxmox. No Windows guests.
- No log analytics, anomaly detection or machine learning.

## 4. Anti-goals

These would make the project a failure even if everything else works.

- A secret that matches a masking rule is visible anywhere outside the guest that produced it: in the browser, the page source, the network tab, the API, the live stream, or the database.
- A saved credential (Pi-hole password, Proxmox token, SMTP password, bot token) can be read back through the web page or the API.
- The collector can modify the guest it runs on.
- Running Loghub requires another service (Loki, Prometheus, an external database).
- Guests must open inbound ports for the hub to reach them.

## 5. Constraints

Facts checked against official documentation or crates.io on 2026-11-21 unless marked otherwise.

- **Language:** Rust for hub and collector. The owner asked for Rust if suitable; it is.
- **Crates available and maintained:** `axum` 0.8.9 (WebSocket behind feature `ws`, SSE in `axum::response::sse`), `bollard` 0.21.1, `rusqlite` 0.43.0, `sqlx` 0.9.1, `sysinfo` 0.40.4, `utoipa` 6.0.0 with `utoipa-axum` 0.3.0 and `utoipa-scalar` 0.4.0 / `utoipa-swagger-ui` 10.0.2, `rust-embed` 8.14.0.
- **Docker logs:** `GET /containers/{id}/logs` works only with the `json-file` or `journald` log driver. A container on another driver shows CPU/RAM but its box must say that logs are unavailable and name the driver. TTY containers return a raw stream, not the 8-byte-header multiplexed stream.
- **Docker stats:** Docker's own figure is CPU % = `(cpu_delta / system_delta) * online_cpus * 100`, which exceeds 100 on multi-core guests. Memory % = `used / limit * 100`, where `used = usage - stats.cache` on cgroup v1 and `usage - stats.inactive_file` on cgroup v2.
- **CPU scale shown in Loghub** (my call): every CPU figure is 0 to 100 % of the whole guest, that is `(cpu_delta / system_delta) * 100` for a container. Bars, health colours and alert thresholds all use this scale. The Docker-style figure appears only in a tooltip.
- **Docker socket:** mounting it read-only (`:ro`) does not make the Docker API read-only. Any process that can reach the socket has root-equivalent power on that guest. The collector must therefore restrict itself (section 7.1).
- **Journal:** the `systemd` crate links the native `libsystemd` and cannot avoid it. That blocks a static, portable collector binary.
- **Pi-hole v6:** `POST /api/auth` with `{"password": ...}` returns `session.sid` and a `validity` in seconds. Send the SID in the `X-FTL-SID` header. Each request extends the session. `DELETE /api/auth` logs out. Login is rate limited (`429`). The data endpoints (`/api/stats/summary`, `/api/stats/top_domains`, `/api/stats/top_clients`, `/api/queries`) are confirmed only by community posts; the builder must check them against the owner's Pi-hole at `/api/docs`.
- **Proxmox:** header `Authorization: PVEAPIToken=USER@REALM!TOKENID=UUID`, port 8006, base `/api2/json`. Status at `/nodes/{node}/status`, `/nodes/{node}/qemu/{vmid}/status/current`, `/nodes/{node}/lxc/{vmid}/status/current`. Use GET.
- **Other services:** Nginx Proxy Manager `POST /api/tokens` then `GET /api/nginx/proxy-hosts` (token lifetime unverified; re-login on `401`). Uptime Kuma `/metrics` with basic auth, empty username, API key as password (needs 1.21.0+). Jellyfin `Authorization: MediaBrowser Token="..."`, `GET /System/Info` (`/Sessions` unverified). qBittorrent `POST /api/v2/auth/login` sets a cookie, then `GET /api/v2/transfer/info`; send a `Referer` matching the host.
- **Exposure:** the owner decided "LAN now, internet later". Internet-grade login security is built from the start.

## 6. Approaches

**A. Own hub and own collectors, all Rust, SQLite storage. Chosen by the owner.**
Two small programs. Collection, masking, storage and search are all in our code. Most work, but one product with one Settings page, low memory use, and full control over what leaves each guest.

**B. Existing tools underneath (Grafana Alloy, Loki, Prometheus), our website on top.**
Less code and proven large-scale search. Rejected: three or four extra services to run and update, several times the memory, and masking and retention would live in those tools' config files where the Settings page cannot fully control them. That works against the goal of one professional tool.

**C. No collectors; the hub reads everything over SSH.**
Dropped early. The owner chose collectors on every guest. SSH pull also means the hub holds keys for every guest, which is the worst outcome if the hub is compromised.

## 7. Architecture

```
 guest (VM or LXC)                         hub (one guest or any machine)
┌──────────────────────────┐              ┌───────────────────────────────┐
│ Docker ─┐                │   outbound   │ ingest ─► mask again ─► SQLite │
│ journal ─┼► collector ───┼─ WebSocket ─►│ Proxmox poller                 │
│ files  ─┘   (mask here)  │              │ integration pollers            │
└──────────────────────────┘              │ alert engine                   │
                                          │ REST API · live stream · /metrics
 Proxmox API ◄──── polled by hub ─────────│ embedded web UI                │
 Pi-hole, NPM, … ◄─ polled by hub ────────└───────────────────────────────┘
```

Repository layout (my call):

```
crates/hub         the hub program
crates/collector   the collector program
crates/proto       message types shared by both
web/               TypeScript web UI, built to static files and embedded in the hub
deploy/            Dockerfiles, compose examples, systemd unit, install script
widgets/plasma/    KDE Plasma 6 widget (later phase)
docs/
```

### 7.1 Collector

One program per guest. The owner decided it runs on every guest.

**Sources**
- Docker, through `bollard`: container list, the events stream (to notice start/stop/die), a followed log stream per container, and a stats stream per container. It reads the Compose labels (`com.docker.compose.project`, `com.docker.compose.service`) to report the stack.
- System journal: by running `journalctl --output=json --follow` as a child process and resuming from the saved cursor. My call, to avoid linking `libsystemd` and keep the binary static.
- Log files: the paths the owner lists for that guest in Settings. Tailing must survive log rotation.
- Guest CPU and RAM: read in-guest (for example with `sysinfo`).

**File access is limited on the guest, not by the hub** (my call). Each collector has a local allowlist of directories, set at install time, default `/var/log`. The hub may ask for any path, but the collector reads only paths that resolve inside the allowlist, after following symlinks. A request outside it is refused and shown in Settings as "not allowed on this guest", with the line to add to the collector's local configuration. This keeps both promises: the owner adds ordinary log files from Settings without touching the guest, and a compromised hub cannot make a collector read `/etc/shadow` or a key file. In systemd mode the service has read access to the allowlisted directories only as far as its unit grants it; in Docker mode the allowlist is exactly what is mounted, `/var/log` read-only by default.

**Guests without systemd** (for example Alpine LXC): the collector detects that no journal exists, skips that source and says so in its box. The systemd installer does not apply there; those guests use the Docker mode or run the binary under their own init system, which the documentation describes but this version does not automate (my call).

**Pipeline:** read → attach timestamp and detected level (error, warning, info, debug, unknown) → mask → batch → send.

**Transport:** the collector opens an outbound WebSocket to the hub and authenticates with its collector token. Guests open no inbound ports. (Opt-in exception for networks that must not reach the hub: listen mode, where the hub dials the collector; see [2026-12-02-listen-mode-design.md](2026-12-02-listen-mode-design.md).) The hub pushes that collector's configuration down the same connection (file paths, masking rules, ignore rules, sample interval), so the Settings page controls every collector without touching the guests.

**Local configuration** is only the hub address and the token. Everything else comes from the hub.

**When the hub is unreachable:** the collector keeps a bounded buffer (default 50 MB, my call), drops the oldest lines when full, and reports how many it dropped once reconnected. It reconnects with backoff. It remembers its position per source (Docker `since`, journal cursor, file offset) so a restart neither repeats nor skips lines where avoidable.

**Read-only by construction:** the collector issues only read calls to Docker and has no code path that changes a container. Because socket access is root-equivalent regardless, the documentation also offers an optional socket proxy that allows only read endpoints, and the collector accepts a TCP Docker address for that case.

**Enrolment:** in Settings → Sources the owner clicks "Add collector", picks the guest from the list Proxmox returned, and gets a ready install command with a fresh token. The token is shown once and stored hashed. Binding the token to a guest at this point is how the hub knows which collector belongs to which guest.

**Install modes** (the owner decided both must exist):
- **systemd:** a static binary, an install script, and a unit file. The service runs as a dedicated unprivileged user that belongs to the groups needed to read Docker, the journal and the listed files. The unit uses systemd's hardening options.
- **Docker:** an image plus a compose snippet. Mounts, all read-only: the Docker socket, the host's journal directories and machine id, and the directories holding listed log files. The image contains `journalctl` and points it at the mounted journal directory.

Known risk for the Docker mode: a `journalctl` inside the image that is older than the host's systemd may fail to read newer journal files. The builder must test this on current Debian and Ubuntu guests and document the outcome.

**Command line:** `--help`, stable exit codes, logs to stderr, and a `check` subcommand that reports what the collector can and cannot read on this guest without sending anything.

### 7.2 Masking

This is a hard requirement from the owner: a password in a log must not be discoverable by inspecting the web page.

- Masking runs **in the collector**, before a line leaves the guest.
- The hub applies the same rules **again on ingest**, before storage. This covers a collector that has not yet received a new rule.
- A matched value is replaced with a fixed-length marker (`••••••`), so the length of the secret does not leak. The original is never stored anywhere. Masking cannot be undone.
- Built-in rules are on by default: `password=` / `passwd` / `pwd` assignments, `token=`, `api_key=`, `secret=`, `Authorization:` headers, credentials inside URLs (`user:pass@host`), and private key blocks. The owner adds custom patterns in Settings.
- Patterns run on Rust's `regex` engine, which guarantees linear time, so a bad custom pattern cannot stall a collector.
- A new rule affects new lines only. Settings offers "delete stored logs for this source" for lines stored before the rule existed.

Stated limit, which the owner has been told: masking is pattern based. A secret printed in a form no rule matches gets through.

Log lines are untrusted input. The web UI must render them strictly as text, never as HTML.

### 7.3 Hub

One program: web server, ingest, pollers, alert engine, retention job, API, and the embedded web UI. Shipped both as a single binary and as a Docker image (my call).

**Storage:** SQLite in WAL mode, one file, with FTS5 for log search (my call). It holds guests, collectors, sources, log lines, metric samples and their roll-ups, integrations, alert rules and history, API tokens, sessions and settings. All storage access goes through an internal interface so another engine can be added later without rewriting the hub.

**Retention:** logs are deleted by age (default 7 days) and by total size (default 2 GB), whichever is hit first. Metrics keep full detail for a short window and roll-ups for 30 days.

**Size profile:** the owner decided that expected scale is a setting, default "Under 20", changeable at any time. Profiles: Under 20, 20 to 60, 60 to 200, Over 200. A profile is a bundle of defaults (batch sizes, lines shown per box, sample interval, retention). Switching profile changes behaviour from then on and deletes nothing by itself. Stated limit: SQLite is comfortable through "60 to 200"; "Over 200" with heavy logs is where the storage interface would be used to add a larger engine.

**What a "guest" is in the data model** (my call): a generic host record with an optional link to a Proxmox guest (node plus VMID). This covers a Proxmox cluster with several nodes, the Proxmox host itself, and any other Linux machine the owner later wants to add as a standalone host with a collector. The dashboard groups by host either way.

**Guest CPU and RAM source:** the collector's in-guest reading when that collector is online; the Proxmox reading otherwise (my call). Proxmox always supplies the inventory: which guests exist, their names, and whether they are running or stopped. A guest with no collector still appears, with Proxmox figures and no logs.

**Live updates:** the browser holds one live connection and subscribes only to the boxes on screen. Each box receives its last N lines and then new ones. A very chatty source is rate limited per box with a "+N more" counter, so one container cannot freeze the page.

**Secrets at rest:** the admin password is hashed with Argon2id. API tokens and collector tokens are stored hashed and shown once. Integration credentials must be recoverable by the hub, so they are encrypted with a key supplied outside the database (my call). The API never returns a credential; it reports only whether one is set.

### 7.4 API

Versioned under `/api/v1`. Sketch; the builder finalises names.

- `GET /summary`: guest and container counts, how many are down, highest CPU and RAM, error count over the last hour. This is the endpoint dashboard apps, Home Assistant and the KDE widget read.
- `GET /guests`, `GET /guests/{id}`, `GET /containers`
- `GET /sources/{id}/logs` with `since`, `until`, `q`, `level`, `limit`
- `GET /logs/search`
- `GET /metrics/history`
- `GET /integrations`, `GET /integrations/{id}`
- `GET /alerts`
- `GET /stream`: live stream
- `GET /metrics`: Prometheus format, can be switched off in Settings
- `GET /openapi.json` plus an interactive documentation page generated with `utoipa`

**Auth:** the web UI uses a session cookie with CSRF protection. Everything else uses `Authorization: Bearer <token>`.

**Token scopes** (my call): `read:metrics`, `read:logs`, `read:integrations`, `admin`. They are split so that a token placed in a desktop widget or a dashboard config file cannot read logs if it leaks. Tokens have a name, optional expiry and a last-used time, and can be revoked.

**API page in the sidebar:** token management, the interactive docs, and copy-paste examples for Homepage, Glance, Home Assistant and Prometheus.

### 7.5 Login and exposure

Built for internet exposure from the first version, because the owner will publish the hub through Nginx Proxy Manager later.

- First run: a setup step creates the admin account. It requires a one-time setup code printed in the hub's own log, so nobody else on the network can claim a fresh hub first (idea taken from Pulse's bootstrap token).
- Optional two-factor login (TOTP).
- Login attempt limiting and temporary lockout.
- List of active sessions with revoke.
- Secure cookie settings, CSRF protection, a content security policy.
- A "trusted proxy" setting so the hub reads the real client address behind Nginx Proxy Manager.
- A visible warning in the UI when the browser reaches the hub over plain HTTP, since the session would travel unencrypted.

### 7.5.1 Encrypted collector link

The owner decided the link between collector and hub is always encrypted, with a strength the owner can choose.

- The hub has built-in TLS 1.3. On first run it creates its own certificate. The install command for a collector carries that certificate's fingerprint, and the collector refuses to talk to any hub whose certificate does not match. This protects logs and the collector token on the LAN and proves to the collector that it reached the real hub. There is no unencrypted mode for collectors.
- **Encryption strength setting** (Settings → Security), applied by the hub to collector connections:

  | Choice | Cipher | Use when |
  | :--- | :--- | :--- |
  | Auto (default) | AES-256-GCM where the CPU has AES hardware support, otherwise ChaCha20-Poly1305 | always safe to leave on |
  | 256-bit AES | AES-256-GCM only | every guest CPU has AES hardware support |
  | 256-bit ChaCha20 | ChaCha20-Poly1305 only | low-end CPUs without AES hardware support |
  | 128-bit AES | AES-128-GCM only | the owner wants the lightest AES option |

- There is no 512-bit choice. The owner asked for one and has been told why: TLS has no 512-bit cipher. 256-bit is the strongest that exists for this kind of encryption, and 128-bit is already beyond practical attack.
- A change takes effect when each collector next reconnects; the hub triggers that reconnect itself. The Sources page shows the cipher each collector is currently using.
- The certificate can be regenerated from Settings. Doing so invalidates the fingerprint held by every collector, so the page says this plainly and lists the collectors that must be re-enrolled.
- The same certificate lets the browser use HTTPS straight to the hub on the LAN (with the browser's usual self-signed warning). When the hub is later published through Nginx Proxy Manager, the proxy handles the browser's encryption with a real certificate, and the strength setting keeps governing the collector link only.
- Cost on low-end CPUs is negligible at log volumes: a collector sends kilobytes per second, and even a small CPU encrypts many megabytes per second. The handshake happens once per connection, not per message.
- The builder verifies the TLS library's current API and cipher-suite names against its documentation before use; they were not part of the 2026-11-21 crate check.

### 7.6 Web UI

A TypeScript single-page app, built to static files and embedded in the hub. Framework is left to the builder (section 11).

**Dashboard**, as the owner chose from mockups:

```
┌ VM 101 · docker-main ───── CPU 34% ▓▓▓░░░  RAM 61% ▓▓▓▓░░ ┐
│ ┌ pihole ──── CPU 2% RAM 8% ┐ ┌ jellyfin ── CPU 21% RAM 30% ┐ │
│ │ 12:01 query blocked ads.x │ │ 12:01 stream started       │ │
│ │ 12:01 query ok github.com │ │ 12:02 WARN transcode slow  │ │
│ │ 12:02 query ok debian.org │ │ 12:02 ERROR ffmpeg exit 1  │ │
│ └───────────────────────────┘ └────────────────────────────┘ │
│ ┌ system journal ───────────────────────────────────────────┐ │
│ │ 12:00 sshd: Accepted publickey for root                   │ │
│ └───────────────────────────────────────────────────────────┘ │
└────────────────────────────────────────────────────────────────┘
```

- Guest sections collapse. A stopped or offline guest is shown as such, not hidden.
- Above the grid: search by name, an "errors only" filter, and sorting (my call).
- Long logs use a virtualised list so thousands of lines stay smooth.

**Visual style.** The owner decided, at design approval, on two styles, switchable in Settings → Appearance:

- **Papercraft (default).** The owner asked for an art-level look, "camera and paper style like LittleBigPlanet", explicitly not like typical AI-generated design. My interpretation of "camera": the page reads as a handmade tabletop diorama filmed by a real camera. That means real-looking materials (kraft paper, card stock, cardboard, masking tape, stitched fabric, stickers, hand-cut edges), one consistent soft light source with true shadows, shallow depth of field on the background surface only, a subtle vignette and film grain, and a slow camera drift (parallax) that follows the pointer.
  - Each guest is a cardboard tray or a sheet of paper taped to the board, with a label-maker or sticker label carrying its name, CPU % and RAM %.
  - Each log source is a **folded paper box**, as the owner specified. Folded, its front panel shows the name, CPU % and RAM %, and a small log of the last few lines.
  - **Clicking a folded box unfolds it**, as the owner specified: its panels rotate open along the crease lines, with shading that changes across each crease, into the full log view. The unfolded sheet keeps faint crease marks. Closing folds it back.
  - Health colours become materials: coloured tape and stamps for usage, a highlighter stroke for error lines.
  - Logs stay highly legible. Texture never sits behind log text at a strength that lowers contrast below WCAG AA.
  - It is inspired by the handmade craft look of games like LittleBigPlanet. It uses no characters, logos, artwork, fonts or sounds from that game or any other product. All textures are original or generated.
- **Minimal.** Flat surfaces, no textures, no 3D, no parallax, same layout and information. A box expands with a simple transition.

Rules for both styles:
- With `prefers-reduced-motion`, unfolding becomes a short fade and the camera drift is off. Settings also has a "reduce motion" switch.
- Performance: 60 frames per second with the "Under 20" profile on a mid-range laptop, with every box live. Textures are pre-rendered images or cached, never per-element live filters. Blur applies to the background layer only.
- Fonts are embedded in the hub; nothing loads from the internet.
- Theme presets and the accent colour apply inside each style (in Papercraft they choose paper stocks and tape colours).

**Colours** (the owner chose all four):
- Theme presets, each a complete palette, in dark, light and auto mode.
- A custom accent colour picker.
- A colour tag per guest, stack or box.
- Health colouring: usage bars and box borders go green, yellow, red at the same thresholds the alerts use; log lines are coloured by level. Health is never shown by colour alone; a label or icon accompanies it.
- Appearance choices are stored on the hub, so they follow the owner to another browser.

### 7.7 Integrations

Each integration is a small module with the same shape: its settings fields, a poll step, and the data its widget shows. Adding one later must not require changes elsewhere. Each has an address, credentials, a "test connection" button and an on/off switch.

| Service | Widget shows |
| :--- | :--- |
| Pi-hole v6 | total queries, blocked, percent blocked, blocking on/off, top blocked domains |
| Nginx Proxy Manager | proxy hosts and whether each is enabled |
| Uptime Kuma | monitors up and down |
| Jellyfin | server status, active streams if the endpoint is confirmed |
| qBittorrent | download and upload speed, active torrents |

The Pi-hole session is reused and extended, not re-created on every poll, because login is rate limited.

### 7.8 Distribution

The owner decided the project lives on GitHub and its images on Docker Hub. This document assumes both are public; the owner has been asked to say so if a private repository was meant.

- A release pipeline on GitHub builds the hub and the collector for `x86_64` and `aarch64` Linux (architectures are my call), attaches the binaries and their checksums to a GitHub Release, and pushes a hub image and a collector image to Docker Hub.
- The systemd install command downloads the collector from GitHub Releases and verifies its checksum before installing. The Docker mode pulls the collector image from Docker Hub.
- The update check in Settings compares the running version with the latest GitHub Release. It only reports; neither hub nor collector updates itself. Upgrading a collector means re-running the install command or pulling the new image, which the Sources page shows per collector when its version is behind.
- Hub and collector state their versions when they connect. The hub accepts a collector one minor version older and marks it "update available".
- Because the repository is public: no secrets, tokens, real hostnames or lab addresses in the code, tests, fixtures or commit history. Recorded responses used as test fixtures are scrubbed first.
- Licence: MIT proposed (my call); the owner confirms at review.
- Publishing needs a Docker Hub namespace and access token from the owner, stored as GitHub secrets. Nothing is pushed to GitHub or Docker Hub until the owner asks for it.

### 7.9 Alerts

- Rule types: CPU or RAM above a threshold for a duration (defaults: warn 80 %, critical 90 %, for 5 minutes), container stopped, container restart loop, guest offline, collector offline, log line matches a pattern.
- An alert fires once, then sends a "resolved" message when it clears. Repeats are held back by a cool-down. Quiet hours suppress non-critical alerts.
- Channels: Discord, Telegram, ntfy, Gotify, email, generic webhook. Each has a test button.
- An Alerts page lists current and past alerts.
- Alert messages contain log text only after masking.

## 8. Phases

Each phase ends in something the owner can run and look at.

1. **Core.** Hub and collector talking over the encrypted, fingerprint-checked link. Docker logs and stats. Built-in masking. Proxmox inventory. Login with setup code. Dashboard with grouped boxes. systemd and Docker install for the collector.
2. **Full logs.** System journal and file sources. Full log view with search and filters. Retention. Custom masking and ignore rules.
3. **Settings and looks.** Complete Settings page, size profiles, themes, accent colour, colour tags, backup export/import.
4. **API.** Tokens with scopes, interactive docs, summary endpoints, Prometheus endpoint, API sidebar page.
5. **Integrations**, Pi-hole first.
6. **Alerts** and all channels.
7. **Hardening for internet exposure.** Two-factor login, lockout, session list, security review.
8. **Release.** GitHub release pipeline, Docker Hub images, README and install documentation, update check. Until this phase, collectors are installed from locally built artifacts.
9. **KDE Plasma 6 widget.** Designed separately when the hub is done.

## 9. Settings

The owner reviewed this list and asked for no changes beyond the masking requirement in section 7.2.

| Section | Settings |
| :--- | :--- |
| General | Hub name, time zone, 12/24h clock, size profile (default Under 20), live refresh speed |
| Appearance | Theme preset, dark/light/auto, custom accent colour, colour tag per box, compact or roomy boxes, log font size, log lines shown per box |
| Sources | Proxmox connection (address, read-only token), collector list (add, install command, online status, remove), extra log file paths per guest, hide chosen containers, group containers by stack |
| Logs | Keep for N days (default 7), disk size cap (default 2 GB), ignore rules, masking rules |
| Metrics | Sample speed (default 5 s), history kept (default 30 days) |
| Alerts | Thresholds, rule list, quiet hours, channels, test buttons |
| Integrations | Per service: address, credentials, test button, on/off |
| API (own sidebar item) | Tokens, interactive docs, Prometheus endpoint on/off, allowed widget origins |
| Security | Admin password, two-factor login, active sessions, login attempt limit, trusted proxy, collector encryption strength (default Auto), regenerate hub certificate |
| Backup | Export and import all settings as one file |
| About | Version, update check |

A backup export must not contain credentials in readable form.

## 10. How we know it works

- A test feeds a line containing a rule-matched secret through a real collector and hub, then asserts the secret is absent from the database file, every API response, and the live stream.
- A test asserts no API response ever contains a stored credential.
- Docker collection is tested against real containers, including a TTY container, a container on an unsupported log driver, and a container that restarts.
- CPU and memory percentages are checked against `docker stats` for the same container, after dividing Docker's CPU figure by the guest's CPU count.
- **The builder has no access to the owner's lab** (my call, from how this project is being built). Proxmox, Pi-hole and the other services are developed against local stand-in servers that replay recorded responses. Docker is tested for real, locally. Every phase therefore ends with a short checklist the owner runs against the real lab, and the Pi-hole endpoint check in section 5 is one of those steps.
- Stopping the hub, generating logs, and starting it again loses no lines within the buffer limit.
- Both collector install modes are run on a current Debian or Ubuntu guest.
- A security review covers login, tokens, the collector channel and the socket handling before phase 7 closes.

## 11. Left to the builder

- Web UI framework and component approach, within: TypeScript, static build embedded in the hub, virtualised log lists.
- `rusqlite` or `sqlx`.
- WebSocket or SSE for the browser's live connection.
- Exact database schema and API paths, within the sketch above.
- The names and palettes of the theme presets.
- How the collector spools its offline buffer (memory or disk).
- Level detection rules for plain-text log lines.
- Encryption scheme for stored integration credentials and how its key is supplied.
- Whether to keep `journalctl` as a child process in the Docker image or use another reader, after testing the version risk in section 7.1.

## 12. Who decided what

**The owner decided, after the design review:** the project is on GitHub with images on Docker Hub; the collector link is always encrypted, with a selectable strength.

**My calls, after the design review:** the on-guest file allowlist; the generic host data model; CPU shown as 0 to 100 % of the whole guest; stand-in servers plus an owner-run checklist per phase; `x86_64` and `aarch64` builds; MIT licence proposal; no self-update; the four strength choices and Auto as default; certificate fingerprint pinning.

**The owner decided:** Proxmox with VMs and LXC; Docker inside several guests; a collector on every guest; journal plus listed files; scale as a setting with default Under 20; integrations (Pi-hole, Nginx Proxy Manager, Uptime Kuma, Jellyfin, qBittorrent; no Portainer); LAN now and internet later; all four colour features; API consumers (dashboard apps, Home Assistant, Prometheus/Grafana, own scripts, KDE widgets); KDE widget later in the same repository; alert channels; the settings list; masking that cannot be bypassed from the browser; grouped-by-guest layout; show only, no control; approach A; Docker and systemd install modes for the collector.

**My calls:** the name; SQLite with FTS5; TypeScript UI embedded in the hub; hub shipped as binary and Docker image; `journalctl` as a child process; masking repeated on the hub; fixed-length mask marker; in-guest CPU/RAM preferred over Proxmox figures; stacks from Compose labels in place of a Dockge integration; token scopes; setup code on first run; single admin only; CPU and RAM only; default numbers (7 days, 2 GB, 5 s, 30 days, 50 MB buffer, 80/90 % for 5 minutes); the phase order.
