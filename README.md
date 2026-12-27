# Loghub

Loghub is a small self-hosted hub for the logs and CPU/RAM figures of a
homelab. A Rust hub stores everything in SQLite and serves a Svelte dashboard;
a tiny static Rust collector on each Docker host (or Proxmox guest) streams
container logs and stats to it over a certificate-pinned WebSocket. Secrets
such as `password=...` are masked before anything is stored or shown.

## Status: phase 1

Working now:

- Hub with first-run setup, login, TLS with a pinned fingerprint, the dashboard
  and a live log view.
- Proxmox guest list with CPU and RAM through a read-only API token.
- Collector for Docker containers (logs, CPU, RAM), installable with systemd,
  OpenRC or as a container. It connects to the hub (default), or the hub
  connects to it (listen mode, for networks that must not reach the hub). On a host without Docker it sends host CPU and
  RAM only.
- OS update logs: each `/var/log/<os>-updates.log` (for example from a cron
  job running `apk upgrade >> /var/log/alpine-updates.log 2>&1`) gets its own
  box, always first on its host. apt's `E:` and `W:` lines count as errors and
  warnings.
- Masking of secrets before storage; selectable encryption strength.
- Push notifications to your own ntfy or Gotify server about updates on any
  host (Settings -> Notifications), each kind with its own switch:
  - one message per OS update run, with the line count, the error count and
    the last five lines, masked as stored;
  - one message per host for containers that now run another image, however
    they were updated (Watchtower, `docker compose pull && up -d`, Dockge,
    Coolify, a `docker run` recreate). It lists each container with its old
    and new version label, or short image id. Needs collector 0.2.5 or newer;
    the first report from a collector only records the current images. A hub with
    this feature upgrades the database, so an older hub can't open it
    afterwards.

  A run ends, and a host's container updates are sent, after a quiet time
  (60 s by default) or after 15 minutes. More than three runs, or three hosts,
  ending together share one message, and at most ten messages go out per ten
  minutes. A container update still waiting to be sent survives a hub restart
  (for up to an hour), so updating the hub itself is reported too. Per host, at
  most 50 image changes are listed per 15 minutes and the rest only
  counted, and at most two container messages go out per ten minutes. A
  failed send is tried again after one and two minutes, then given up; a container changing again within a minute is not a new update.
  Switching a host between Docker and Podman can report same-named containers
  as updated once.
- Papercraft and Minimal looks.

Not in phase 1 yet: journal and file logs, log search, alerts, integrations
(Pi-hole, NPM, ...), API tokens and a public API, themes beyond the two looks.

## Quick start

### 1. Hub

Binary (build the UI first, the hub embeds it at compile time):

```sh
(cd web && npm ci && npm run build)
cargo build --release -p loghub-hub
./target/release/loghub-hub --data-dir ./data
```

Or as an image:

```sh
podman build -t docker.io/randomsi/loghub-hub:latest -f deploy/hub/Dockerfile .   # optional: compose pulls it otherwise
podman compose -f deploy/hub/compose.yaml up -d      # docker compose works the same
podman logs loghub-hub                                 # fingerprint and setup code
```

On first start the hub prints `loghub: tls fingerprint: sha256:...` and
`loghub: setup code: XXXX-XXXX`. Open `https://<hub>:8443`. Before you enter
the setup code, open the browser's certificate details for the page and check
that its SHA-256 fingerprint matches the printed `loghub: tls fingerprint:`
line; otherwise someone else may be answering. Then finish setup.
Options: `--listen ADDR` (default `0.0.0.0:8443`), `--data-dir DIR`
(`LOGHUB_DATA_DIR`, default `/var/lib/loghub`), `--public-url URL`.

Everything is stored in `<data-dir>/loghub.db` (SQLite, with `-wal` and
`-shm` files beside it). The database grows with your logs: in phase 1 log
lines older than 7 days are deleted every hour (setting `log_retention_days`),
and there is no size limit yet. Size-based limits arrive in phase 2.

### 2. Collector

In the dashboard open Settings -> Sources -> Add collector. It creates a
token and shows the hub's fingerprint; keep it open for the next step.

**One-line install.** Run on the guest or host. The script asks for the hub
address and port, the token, the fingerprint, and whether to start at boot
and now. It then downloads the collector from the latest release, checks its
SHA-256 and installs the service.

systemd (Debian, Ubuntu, Fedora, ...):

```sh
curl -fsSL https://github.com/Reanz1/Loghub/releases/latest/download/systemd-collector.sh | sudo sh
```

OpenRC (Alpine, Gentoo), as root:

```sh
wget -qO- https://github.com/Reanz1/Loghub/releases/latest/download/openrc-collector.sh | sh
```

Run the same line again to update the collector, change its settings or
uninstall it. Without `curl`, use `wget -qO-` in its place (and the other way
round). Builds are x86_64 only. Prefer to read a script before running it?
Download it, read it, then run `sudo sh systemd-collector.sh`.

**Manual install.** The dialog also shows a full `install.sh` command for
your token, for unattended setups or other architectures.

systemd (guest or host with Docker):

```sh
cargo build --release -p loghub-collector
cp target/release/loghub-collector deploy/collector/
cd deploy/collector
sudo ./install.sh --hub-url wss://192.0.2.10:8443 --token <token> --fingerprint sha256:<64 hex>
```

`install.sh --dry-run ...` prints the plan without changing anything;
`sudo ./install.sh --uninstall [--purge]` removes it.

OpenRC (Alpine, Gentoo): the same `install.sh`. It is plain `sh`, so it runs
under BusyBox without bash, and it picks OpenRC by itself (`--init openrc`
forces it). Run it as root (`su` or `doas`); Alpine has no `sudo` by default.
The collector binary is static, so the one inside the image runs on any
x86_64 Linux. Copy it out on a machine with Docker or Podman:

```sh
id=$(docker create docker.io/randomsi/loghub-collector:latest)
docker cp "$id":/loghub-collector ./loghub-collector && docker rm "$id"
```

Put it next to `install.sh` and `loghub-collector.initd` from
`deploy/collector`, copy the three files to the host, then:

```sh
./install.sh --init openrc --hub-url wss://192.0.2.10:8443 --token <token> --fingerprint sha256:<64 hex>
rc-service loghub-collector status
tail -f /var/log/loghub-collector.log
```

The service runs under `supervise-daemon` in the default runlevel, so it
starts at boot and restarts 5 s after a crash. Without Docker on the host,
`check` warns instead of failing and the collector sends host CPU and RAM;
after installing Docker, re-run `install.sh` to add the `docker` group.
The log file is not rotated; it stays small (connects, reconnects, warnings),
but add a `logrotate` rule with `copytruncate` if you keep hosts for years.

Update logs: the collector follows every `/var/log/*-updates.log` (checked
every 30 s, read every 2 s; rotated copies like `.log.1` are skipped). The
file must be readable by the `loghub-collector` user; a file written by a root
cron job with `>>` usually is (mode 0644). If not, the box says "permission
denied". The container collector reads them through its `/var/log` mount.

Docker:

```sh
podman build -t docker.io/randomsi/loghub-collector:latest -f deploy/collector/Dockerfile .   # optional
# edit the LOGHUB_* values in deploy/collector/compose.yaml and replace
# <DOCKER_GID> with the output of: getent group docker | cut -d: -f3
docker compose -f deploy/collector/compose.yaml up -d
```

The dialog's Docker Compose snippet is the same file with your values filled
in.

**Listen mode (the hub connects to the collector).** Use it when a network
must never reach the hub but the hub can reach that network. The collector
then opens a port instead of dialing out. Needs a fixed address or DNS name
for the collector host.

1. In the dashboard: Settings -> Sources -> Add collector -> "Hub connects to
   the collector". Enter the collector's address (port `8444` if you give
   none) and, if you have it, its fingerprint.
2. On the host, run the one-line install and choose option 2 ("hub connects
   to this host"). It asks for the port and the hub's IP address, and prints
   the collector's fingerprint.
3. The hub connects within about half a minute.

Settings -> Sources -> Collectors shows the connection ("hub -> address"),
the link status and "Address..." to change the address later.

Manual install:

```sh
sudo ./install.sh --listen 0.0.0.0:8444 --allow-from 192.0.2.10 --token <token> --fingerprint sha256:<64 hex>
```

In `/etc/loghub/collector.toml`: `mode = "listen"`, `listen = "0.0.0.0:8444"`
(default), `allow_from = ["192.0.2.10"]`; environment `LOGHUB_MODE`,
`LOGHUB_LISTEN`, `LOGHUB_ALLOW_FROM`. `loghub-collector fingerprint [--config
PATH]` prints the collector's certificate fingerprint; in the container run
`docker exec loghub-collector loghub-collector fingerprint`. In a container
use `deploy/collector/compose.listen.yaml`; it publishes 8444. Rootless
engines hide the hub's source IP, so leave `LOGHUB_ALLOW_FROM` empty there or
use host networking.

Check a config without running: `loghub-collector check [--config PATH]`.
Exit codes: 0 clean, 1 runtime failure, 2 bad usage or config, 3 hub rejected
the token (dial mode only; in listen mode a refused token shows on the hub's
dashboard and the collector keeps running). In listen mode `check` reports the
listen address, `allow_from` and the certificate. The systemd unit does not
restart on 2 or 3. OpenRC restarts any exit, but stops after 5 restarts within
60 s, so a rejected token ends as a stopped service with the reason in the
log. The container uses
`restart: unless-stopped`, so it comes back after a reboot or Docker restart;
a rejected collector is retried about once a minute until you stop it.

## Forgot your password?

Click "Forgot password?" on the sign-in page. The hub writes a temporary
password to its log. Read it on the hub machine:

```sh
docker logs loghub-hub        # or: docker compose logs loghub-hub
```

Sign in with your username and that password, then choose a new one. Nothing
in your data is touched.

The temporary password works once, for 15 minutes, and a restart of the hub
forgets it. After signing in with it you have 15 minutes to choose the new one.
Your current password keeps working until then, and signing in with it cancels
the temporary one. While a temporary password is pending, asking again writes
no new one, only when the pending one was issued: use that earlier line.
Otherwise one is written at most once a minute, and at most 5 per 15 minutes per
address; this is separate from the sign-in limit. The line is logged at `WARN`,
so `RUST_LOG=error` hides it.

Changing the password, here or under Settings -> Security, signs out every
other browser. API tokens keep working; revoke them on the API page if someone
else may have had access.

Two things to keep in mind:

- The log line is a working credential for 15 minutes. It stays readable in
  `docker logs` and in any log driver or log shipper that keeps the raw output.
  Loghub's own log view shows it as `••••••`.
- Once upgraded to 0.2.4, the database can't be opened by an older hub. Back up
  the data volume before upgrading if you might roll back.

## API

A token-protected read API serves guest and container summaries, metrics
history, stored (masked) logs, a live event stream and a Prometheus endpoint.
Make tokens on the hub's API page. See [docs/api.md](docs/api.md) for the
endpoints, scopes, CORS, the self-signed certificate, and ready-made configs
for Home Assistant, Homepage, Glance, Dashy/Homarr, Prometheus/Grafana and
curl.

## Development

`scripts/dev-stack.sh up` starts a Proxmox stand-in, a hub, a collector and a
few `loghub-demo-*` Podman containers (info, warning, error and a fake
`password=` line) so the dashboard has data; `scripts/dev-stack.sh down`
stops and removes them. Run `scripts/dev-stack.sh` without arguments for its
usage.

```sh
cargo test --workspace
(cd web && npm test)
# end-to-end with a container engine (Podman socket shown):
LOGHUB_TEST_DOCKER=1 DOCKER_HOST=unix:///run/user/$(id -u)/podman/podman.sock \
  cargo test -p loghub-hub --test e2e_docker
```

The real-lab acceptance steps are in [docs/checklists/phase-1.md](docs/checklists/phase-1.md).

## Security notes

- The collector link and the dashboard use TLS with a certificate generated by
  the hub; collectors pin its SHA-256 fingerprint instead of trusting a CA.
- Listen mode opens a port on the collector. Five layers guard it: it is off
  unless `mode = "listen"`; `allow_from` is checked before any TLS byte; at
  most 8 connections may wait for TLS (2 per address) and at most 2 hub
  connections run at a time; TLS 1.3 with the hub's own certificate required
  (its fingerprint must match); only then is the token sent. Still add a
  firewall rule so only the hub may reach the collector port. With Docker, a
  published port bypasses the host's INPUT firewall rules: filter it in the
  `DOCKER-USER` chain, or publish it on the collector's own IP only. A port
  below 1024 needs root and is not supported by the systemd unit. The hub
  pins the collector's certificate at first use; after a reinstall use
  "Forget certificate" in Settings -> Sources.
- Secrets are masked twice: in the collector, before a line leaves the guest,
  and again in the hub before storage. A masked secret is not in the
  database, its WAL, the API or the live socket.
- Masking is pattern based (`password=`, `token=`, `Authorization:`, URL
  credentials, private keys and similar). A secret printed in a form no
  pattern matches gets through.
- Mounting the Docker socket `:ro` does not make the Docker API read-only:
  anything that can reach the socket can control Docker. What keeps the
  collector read-only is its code, which only lists containers and reads
  their logs and stats. It runs as an unprivileged user and the systemd unit
  is sandboxed (OpenRC has no such sandbox); give the socket's group only to
  this service. For defence in depth, put a socket proxy that allows only
  read endpoints in front of Docker and point the collector at it with
  `DOCKER_HOST=tcp://...`.
- The hub is meant for a trusted LAN for now. Do not expose it to the internet;
  hardening (TOTP, lockout, trusted proxy) is planned.

## Licence

MIT, see [LICENSE](LICENSE).
