# Listen mode: the hub connects to the collector

Date: 2026-12-02. Target release: 0.2.0. Status: approved for planning.

## 1. Intent

Some networks must never open a connection to the hub. A typical homelab
firewall lets the hub's address reach those networks (and lets replies come
back), but blocks the other direction. Today the collector always dials the
hub, so those networks cannot be collected.

Listen mode turns the TCP direction around for collectors that choose it:
the collector waits on a port and the hub connects to it. Everything else
stays as it is.

## 2. Decisions and who made them

Owner:

- Restricted networks must not reach the hub on any port, not even an
  ingest-only one. Only hub -> collector is allowed.
- The hub host already has an allow-any rule into those networks on a
  stateful firewall. No new firewall rule may be required.
- Collector addresses are expected to be fixed. Their number is unknown and
  will grow, so adding, editing and removing collectors must work at any
  time from the dashboard, with no fixed list and no limit.

Two review trials (jury of 12 each; the second approved 11-1) set these
conditions, all binding:

- Listen mode is opt-in. `dial` stays the default and nothing (installer,
  wizard, upgrade) switches a collector to listen mode unless the user
  chooses it.
- The listening port is protected in the collector itself, in layers, and
  not only by a line in the docs (section 5).
- The session code is shared by both modes. Only the code that opens or
  accepts the connection differs.
- Roll out to one network first, then the rest.

Designer (this document):

- HTTP roles do not change (section 4). The token stays in the
  `Authorization` header and `PROTOCOL_VERSION` stays 1.
- The hub pins the collector's certificate on first authenticated use
  (section 5.3). A fingerprint can still be entered by hand.
- In listen mode nothing the remote side does ends the collector process
  (section 6).

## 3. Non-goals

- No discovery: the hub does not scan networks for collectors.
- No relay component, no separate ingest port on the hub.
- No change for dial-mode collectors, the wire messages or the stored data.
- The Home Assistant add-on (parked) is not updated here.

## 4. Architecture

Dial mode (unchanged):

    collector --TCP--> hub:8443     TLS: hub is server, collector pins hub cert
    collector --HTTP Upgrade (Authorization: Bearer lhc_...)--> hub /ingest/v1
    collector --Hello, Sources, Logs, Metrics--> hub

Listen mode:

    hub --TCP--> collector:8444     TLS: collector is server, both sides present a cert
    collector --HTTP Upgrade (Authorization: Bearer lhc_...)--> hub /ingest/v1
    collector --Hello, Sources, Logs, Metrics--> hub

Only the first line differs. After the TLS handshake the collector is still
the WebSocket client and the hub is still the HTTP server: the hub serves its
existing `/ingest/v1` route on the connection it opened, and the collector
runs the WebSocket client handshake on the connection it accepted. So:

- the hub's ingest handler, limits, masking, registry and storage run
  unchanged for both modes;
- the collector's send loop runs unchanged over either stream;
- the bearer token is checked before the upgrade, exactly as today.

On a dialed connection the hub serves only `/ingest/v1`. The dashboard, the
API and static files are not reachable through it.

## 5. Security

### 5.1 Layers on the collector's port (in this order)

1. Off by default: no port is opened unless `mode = "listen"`.
2. Source address: with `allow_from` set, a peer whose address is not listed
   is closed right after `accept`, before any TLS byte is read. IPv4-mapped
   IPv6 addresses are compared in canonical form. An empty `allow_from`
   accepts any source and `check` warns about it.
3. At most 2 connections at a time (one live session plus one being set up).
   Further connections are closed at once.
4. TLS 1.3 with a mandatory client certificate. The collector accepts
   exactly one certificate: the one whose SHA-256 fingerprint equals the hub
   `fingerprint` already in its config. Handshake signatures are verified, so
   a copied certificate without its key is refused. Handshake time limit 10 s.
5. Only then does the collector send anything: the HTTP upgrade with its
   token. A peer that fails step 4 never sees the token.

The firewall rule "only the hub may reach the collector port" is still
recommended as one more layer.

### 5.2 What the hub checks

- The token must belong to the collector the hub dialed. A valid token of a
  different collector is refused ("token belongs to another collector").
- A collector in listen mode is refused on the hub's normal inbound endpoint
  (`403 listen_mode`): one mode per collector.

### 5.3 Collector certificate

The collector creates a self-signed certificate and key on its first start
in listen mode (`listen-cert.der`, `listen-key.der` in the state directory,
mode 0600). `loghub-collector fingerprint` prints its fingerprint.

The hub stores one fingerprint per collector (`peer_fingerprint`):

- If one is stored, the hub's TLS client accepts only that certificate.
- If none is stored, the hub accepts any certificate for the handshake, then
  stores its fingerprint the moment the collector presents the right token.

Why first use is safe: the collector reveals its token only to a peer that
proved it holds the hub's private key (5.1 step 4). Someone in the middle
cannot obtain the token from the real collector, so cannot pass the hub's
token check. After the first session a changed certificate is refused and
shown as "certificate changed"; the owner clears it with "Forget
certificate" (for example after a purge and reinstall).

### 5.4 Hub identity

The hub uses its existing certificate and key as the TLS client
certificate. The cipher strength setting applies: the hub offers the suites
of that setting; with `auto` the collector picks by its own CPU.

## 6. Behaviour

Collector, listen mode:

- Config: `mode` (`dial` default, or `listen`), `listen` (default
  `0.0.0.0:8444`), `allow_from` (list of IP addresses). Environment:
  `LOGHUB_MODE`, `LOGHUB_LISTEN`, `LOGHUB_ALLOW_FROM` (comma-separated).
  `hub_url` is required only in dial mode. `token` and `fingerprint` are
  required in both.
- A newer connection that reaches `Welcome` replaces the current session
  (the hub restarted, or the old link is dead). The switch happens between
  sends; a batch in flight is not cancelled.
- Nothing the remote side does ends the process: a wrong token (HTTP
  401/403), a protocol error or a closed socket is logged and the collector
  keeps listening. Reason: a wrong address typed in the dashboard for
  another collector must not stop this one. Exit 3 therefore happens only
  in dial mode.
- Local failures end the process with exit 1: the port cannot be bound, the
  certificate files are unreadable or incomplete.
- The offline buffer (50 MiB) works as today while no hub is connected.
- `check` in listen mode does not contact the hub. It reports the listen
  address (a port already in use is a warning, since the running service
  holds it), the allow-list and the certificate fingerprint.

Hub:

- `collectors` gains `dial_addr` (`host:port`, host is an IPv4 address, a
  bracketed IPv6 address or a DNS name; default port 8444) and
  `peer_fingerprint`. A collector with `dial_addr` is in listen mode.
- One dial task per listen-mode collector: connect (10 s), TLS (10 s), wait
  for the request (10 s), then serve the session until it ends. Retry delay
  1 s doubling to 30 s with +/-20 % jitter, reset after a session that lasted
  30 s. A DNS name is resolved on every attempt.
- Tasks follow the database: adding, editing or deleting a collector takes
  effect at once; there is no limit on their number.
- Each task publishes a link status: `connecting`, `connected`,
  `unreachable`, `handshake_failed`, `cert_changed`, `rejected`, with a short
  detail text and the time it started.
- Two collectors cannot share an address (`409 address_in_use`, enforced
  by a unique index).

Dashboard:

- Add collector: choice "Collector connects to the hub" (default) or "Hub
  connects to the collector", with the collector address and an optional
  certificate fingerprint. The result shows listen-mode commands.
- Settings -> Sources -> Collectors: connection direction and address, link
  status with detail, "Address..." to change it, "Forget certificate" when
  the certificate changed.

Installers:

- `install.sh --listen ADDR [--allow-from IP]...` instead of `--hub-url`.
- The one-line wizards ask the direction first. For listen mode they ask
  the port and the hub's IP address, then print the collector's fingerprint.
- A second compose file for the container collector publishes the port.

## 7. How we know it works

- Unit tests for both TLS verifiers, the allow-list, the connection cap and
  the handshake time limit.
- An in-process end-to-end test: real hub dialer, real collector listener,
  lines arrive in the store; wrong hub certificate, wrong token, changed
  collector certificate and a second collector's token are each refused with
  the right status.
- Installer runs on Alpine (OpenRC) and Debian (systemd) containers in both
  modes.
- Owner checklist `docs/checklists/listen-mode.md`: one restricted network
  first, including a check that the collector host cannot open the hub.

## 8. Costs accepted

- A second way to open the link exists permanently (collector accept loop,
  hub dialer, setup UI, installer flags, docs).
- Each listen-mode host has a listening port in a process with Docker-socket
  access. The code reachable before authentication is: `accept`, the
  allow-list comparison and the TLS handshake.
- The hub must know a reachable address for every listen-mode collector.
