# Loghub API

Read API for dashboards, Home Assistant, Prometheus and scripts. Everything is under `/api/v1`. The same description, machine readable, is at `GET /api/v1/openapi.json`. The hub UI has an API page with these examples filled in with your hub URL.

Examples below use hub URL `https://192.0.2.10:8443` and token `YOUR_TOKEN`.

## Authentication

Send `Authorization: Bearer <token>` on every request.

- Format: `lht_` followed by 43 base64url characters.
- Make tokens on the API page (or `POST /api/v1/tokens`). The secret is shown once. The hub stores only its SHA-256 and never returns a token or credential again.
- A token has a name, an optional expiry (1 to 3650 days), a last-used time, and can be revoked.
- A browser session (cookie plus CSRF header) works on the same routes and has every scope, but only from the hub's own pages: a session request gets `401 unauthorized` when its `Origin` names another host or port than `Host`, or its `Sec-Fetch-Site` is not `same-origin` or `none`. Pages on other origins must use a token. Token management takes a session or a token with the `admin` scope. `/api/v1/settings/api` takes a session only: a bearer token, even `admin`, gets `401 unauthorized`.

### Scopes

| Scope | Gives |
| --- | --- |
| `read:metrics` | summary, guests, containers, metrics history, Prometheus, `/stream` (without `lines`) |
| `read:logs` | stored lines of a source, log search, `lines` events on `/stream` |
| `read:integrations` | reserved for integrations; no route needs it yet |
| `admin` | implies every other scope; token management |

A valid token without the needed scope gets `403`.

### Errors

Errors are JSON: `{"error": "unauthorized"}`.

- `401 unauthorized`: missing, unknown, expired or revoked token.
- `403 {"error":"scope","needed":"<scope>"}`: token lacks the scope (for example `read:logs`).
- `429 rate_limited` with `Retry-After`: only guessed bearer tokens count (`401` for an unknown or malformed token). The limit is 5 failures per 15 minutes per IP. A limited IP gets `429` even with a valid token. A revoked or expired token still gets `401` but does not count, so a forgotten widget does not lock out its IP. Requests with a valid token never count.
- `400`: bad query. `404`: unknown id, or `{"error":"disabled"}` from `/api/v1/metrics` when Prometheus is switched off.

The stored lines are the already masked ones; the API never serves raw text.

## Endpoints

### Tokens (scope `admin`, session allowed, no CORS)

- `GET /api/v1/tokens` lists tokens without secrets.
- `POST /api/v1/tokens` body `{"name": "ha", "scopes": ["read:metrics"], "expires_in_days": 90}` returns `201`.
- `DELETE /api/v1/tokens/{id}` revokes.

```json
{"token": "lht_...43 chars...", "info": {"id": 1, "name": "ha", "scopes": ["read:metrics"], "created_ms": 1795354442256, "expires_ms": null, "last_used_ms": null, "revoked": false}}
```

`GET` returns `{"tokens": [ {info}, ... ]}`.

### `GET /api/v1/summary` (read:metrics)

```json
{"guests":{"total":1,"running":1,"stopped":0,"removed":0},"containers":{"total":1,"running":1,"down":0},"collectors":{"online":0,"offline":0},"cpu_max":{"pct":5.0,"name":"vm-a"},"mem_max":{"pct":60.0,"name":"vm-a"},"errors_1h":1,"down":[],"ts_ms":1795354442259}
```

- `guests` counts Proxmox guests only. Standalone hosts are not in it, but they are in `/guests`.
- `containers.down` counts containers that are `exited` or `restarting`.
- `errors_1h` counts stored lines with level `error` in the last hour.
- `cpu_max` and `mem_max` are `null` while no host reports fresh figures. Show that as unavailable, not 0.

### `GET /api/v1/guests`, `GET /api/v1/guests/{id}` (read:metrics)

```json
{"guests":[{"id":"b850dddb-37ec-4af6-805a-56d5d772a722","kind":"qemu","name":"vm-a","node":"pve1","vmid":101,"status":"running","removed":false,"collector":null,"metrics":{"cpu_pct":5.0,"mem_pct":60.0,"origin":"proxmox","stale":false,"ts_ms":1795354441710},"sources":[]},{"id":"b3fea950-a543-45c5-a3b9-1f0d8d893eb9","kind":"standalone","name":"docker-main","node":null,"vmid":null,"status":null,"removed":false,"collector":null,"metrics":null,"sources":[{"id":1,"name":"api","stack":"web","state":"running","logs_available":true,"errors_1h":1,"metrics":null}]}]}
```

`kind` is `qemu`, `lxc` or `standalone`. Standalone hosts have no `node`, `vmid` or `status`. `GET /guests/{id}` returns one guest object; unknown id gives `404`.

### `GET /api/v1/containers` (read:metrics)

```json
{"containers":[{"id":1,"name":"api","stack":"web","state":"running","guest":"docker-main","guest_id":"b3fea950-a543-45c5-a3b9-1f0d8d893eb9","logs_available":true,"errors_1h":1,"metrics":null}]}
```

### `GET /api/v1/metrics/history?guest=<id>|source=<id>&minutes=<1..60>` (read:metrics)

Give exactly one of `guest` and `source`. `minutes` defaults to 60.

```json
{"points":[{"ts_ms":1795354440000,"cpu_pct":5.0,"mem_pct":60.0}],"origin":"collector"}
```

An unknown id gives `{"points":[],"origin":...}`, not an error.

### `GET /api/v1/sources/{id}/logs` (read:logs)

Query: `since`, `until` (ms since epoch), `q` (at most 256 characters), `level` (minimum: `error`, `warn`, `info`, `debug`), `before` (line id, scroll-back cursor), `limit` (1 to 1000, default 200). Lines come oldest first.

```json
{"lines":[{"id":1,"ts_ms":1795354381710,"level":"error","stream":"stdout","text":"boom"}]}
```

### `GET /api/v1/logs/search` (read:logs)

Same filters across sources, plus `source=1,2` (at most 100 ids). Each line names its source and guest. A longer `q` or source list gets `400 bad_request`.

```json
{"lines":[{"id":1,"ts_ms":1795354381710,"level":"error","stream":"stdout","text":"boom","source":"api","source_id":1,"guest":"docker-main"}]}
```

`q` is a SQL `LIKE` substring match. It is case-insensitive for ASCII only, and not indexed, so a search on a large store scans. Full-text search is planned for phase 2.

### `GET /api/v1/stream` (read:metrics; `lines` also read:logs)

Server-sent events (`text/event-stream`). Query: `events` (comma list of `summary`, `metrics`, `inventory`, `lines`; default `summary,metrics,inventory`), `sources` (source ids that filter `lines`).

| Event | Data |
| --- | --- |
| `summary` | the `/summary` body; on connect, then at most every 5 s while something changed |
| `metrics` | one host's new sample, as samples arrive (shape below) |
| `inventory` | `{}`: hosts or sources changed, refetch `/guests` |
| `lines` | `{"source_id", "lines":[...]}`, only when requested |
| `resync` | `{}`: events were lost, refetch everything |

```
event: summary
data: {"guests":{"total":1,...},"ts_ms":1795354442267}

: ping
```

A `metrics` event, exactly as sent (`origin` is `collector` or `proxmox`; a Proxmox sample is not sent while the host has a fresh collector one; `stale` is always `false` here; `sources` is empty for Proxmox samples):

```json
{"guest_id":"b3fea950-a543-45c5-a3b9-1f0d8d893eb9","metrics":{"cpu_pct":12.5,"mem_pct":40.0,"origin":"collector","ts_ms":1795354442267,"stale":false},"sources":[{"id":7,"metrics":{"cpu_pct":1.5,"cpu_docker_pct":1.0,"mem_pct":20.0,"ts_ms":1795354442267,"stale":false}}]}
```

- `: ping` is a comment line that keeps the connection alive. The hub sends it after 15 s in which it wrote nothing.
- At most 4 streams per token and 64 in all (browser sessions included) are open at once. One more gets `429 {"error":"too_many_streams"}`; a slot frees when a stream closes.
- In a browser, `EventSource` cannot send an `Authorization` header. Read the stream with `fetch` and `res.body.getReader()` instead.
- Separately, a timer re-checks the credential every 15 s from connect, busy stream or not. A revoked or expired token ends the stream at the next check, so within 15 s.
- No `Last-Event-ID` replay: reconnect and refetch.

### `GET /api/v1/metrics` (read:metrics)

Prometheus text exposition, version 0.0.4. Stale samples are omitted. Returns `404` when switched off (setting `prometheus_enabled`, default on).

Families, all gauges, with their labels:

| Family | Labels |
| --- | --- |
| `loghub_guest_up` (Proxmox guests only), `loghub_guest_cpu_percent`, `loghub_guest_memory_percent` | `guest`, `kind`, `node`, `vmid` |
| `loghub_container_up`, `loghub_container_cpu_percent`, `loghub_container_memory_percent` | `guest`, `node`, `container`, `stack` |
| `loghub_container_log_errors_last_hour` | `guest`, `node`, `container` |
| `loghub_collector_online` | `guest`, `node` |

`kind` is `qemu`, `lxc` or `standalone`. `node`, `vmid` and `stack` are empty strings when unknown (standalone hosts have no node or vmid). Values are escaped as the text format requires (`\\`, `\"`, `\n`).

```
# HELP loghub_guest_up 1 when the guest is running, else 0.
# TYPE loghub_guest_up gauge
loghub_guest_up{guest="vm-a",kind="qemu",node="pve1",vmid="101"} 1
loghub_guest_cpu_percent{guest="vm-a",kind="qemu",node="pve1",vmid="101"} 5
loghub_container_up{guest="docker-main",node="",container="api",stack="web"} 1
loghub_container_log_errors_last_hour{guest="docker-main",node="",container="api"} 1
loghub_collector_online{guest="docker-main",node=""} 1
```

### `GET /api/v1/openapi.json`

The OpenAPI document. Inside CORS like the other public routes.

### `GET` / `PUT /api/v1/settings/api` (session only)

```json
{"prometheus_enabled": true, "allowed_origins": ["https://dash.example:3000"]}
```

`PUT` replaces both fields. Origins must be `scheme://host[:port]`; at most 32.

## CORS

A browser page may call the public routes only from an origin listed in `allowed_origins` (default: none). A listed origin gets `Access-Control-Allow-Origin` for that origin, `Vary: Origin`, and preflight answers (`GET`, header `Authorization`, max age 600 s). CORS never sends credentials: there is no `Access-Control-Allow-Credentials`, so the token goes in the header, not a cookie. Server-side tools (Home Assistant, Homepage, Glance, Dashy with `useProxy`, Prometheus, curl) need no origin. Token and settings routes have no CORS.

## The self-signed certificate

The hub makes a self-signed certificate on first start. Clients either skip verification or trust the certificate.

Save it, then give the file to the client (`ca_file`, `NODE_EXTRA_CA_CERTS`, `curl --cacert`, or your OS store):

```sh
openssl s_client -connect 192.0.2.10:8443 </dev/null 2>/dev/null | openssl x509 > loghub.crt
```

The certificate names `localhost` and the hub's host name, not its IP, so a client that checks names needs one of those names. Better: reach the hub through a reverse proxy with a trusted certificate.

## Integration examples

Every example needs a token with scope `read:metrics`. Use a token with that scope only, not `admin`.

### Home Assistant

Five sensors from one request every 30 seconds: running guests, containers down, highest CPU and RAM, errors in the last hour. Restart Home Assistant after adding them. `verify_ssl: false` accepts the self-signed certificate; better, put the hub behind a reverse proxy with a trusted certificate. The peak sensors have an `availability` template, so they show unavailable instead of 0 when `cpu_max` or `mem_max` is `null`.

configuration.yaml:

```yaml
# configuration.yaml: Loghub sensors (RESTful integration).
# Token scope: read:metrics. The Authorization value comes from secrets.yaml.
# verify_ssl: false accepts the hub's self-signed certificate. Better: reach
# the hub through a reverse proxy with a trusted certificate and drop it.
rest:
  - resource: "https://192.0.2.10:8443/api/v1/summary"
    headers:
      Authorization: !secret loghub_auth
    verify_ssl: false
    scan_interval: 30
    timeout: 10
    sensor:
      - name: "Loghub running guests"
        unique_id: loghub_guests_running
        value_template: "{{ value_json.guests.running }}"
        state_class: measurement
      - name: "Loghub containers down"
        unique_id: loghub_containers_down
        value_template: "{{ value_json.containers.down }}"
        state_class: measurement
      - name: "Loghub highest CPU"
        unique_id: loghub_cpu_max
        availability: "{{ value_json.cpu_max is not none }}"
        value_template: "{{ value_json.cpu_max.pct }}"
        unit_of_measurement: "%"
        state_class: measurement
      - name: "Loghub highest RAM"
        unique_id: loghub_mem_max
        availability: "{{ value_json.mem_max is not none }}"
        value_template: "{{ value_json.mem_max.pct }}"
        unit_of_measurement: "%"
        state_class: measurement
      - name: "Loghub errors last hour"
        unique_id: loghub_errors_1h
        value_template: "{{ value_json.errors_1h }}"
        state_class: measurement
```

secrets.yaml:

```yaml
# secrets.yaml, next to configuration.yaml. Token scope: read:metrics.
loghub_auth: "Bearer YOUR_TOKEN"
```

### Homepage

A tile with the same five figures, refreshed every 30 seconds. Homepage calls the hub from its own server and does not check certificates, so the self-signed one works as is; keep both on a trusted network. Peaks use `format: text`, a `%` suffix and `remap` of `null` to `-`, because `format: percent` would show `NaN%`.

services.yaml:

```yaml
# services.yaml: a Loghub tile with five figures (customapi widget).
# Token scope: read:metrics. To keep it out of this file, set HOMEPAGE_VAR_LOGHUB_TOKEN
# and write the header as: Bearer {{HOMEPAGE_VAR_LOGHUB_TOKEN}}
# Homepage calls the hub from its server and does not check certificates, so
# the hub's self-signed one works as is: keep both on a network you trust.
# display: list shows all five; the default block view shows only four.
- Monitoring:
    - Loghub:
        href: https://192.0.2.10:8443
        description: Logs, guests and containers
        widget:
          type: customapi
          url: https://192.0.2.10:8443/api/v1/summary
          refreshInterval: 30000
          headers:
            Authorization: Bearer YOUR_TOKEN
          display: list
          mappings:
            - field: guests.running
              label: Running guests
              format: number
            - field: containers.down
              label: Containers down
              format: number
            - field: cpu_max.pct
              label: Highest CPU
              format: text
              suffix: "%"
              remap:
                - value: null
                  to: "-"
            - field: mem_max.pct
              label: Highest RAM
              format: text
              suffix: "%"
              remap:
                - value: null
                  to: "-"
            - field: errors_1h
              label: Errors last hour
              format: number
```

### Glance

A widget with the five figures; containers down turn red. `allow-insecure: true` accepts the self-signed certificate.

glance.yml:

```yaml
# glance.yml: a Loghub widget for a column (custom-api widget).
# Token scope: read:metrics. To keep it out of this file, set LOGHUB_TOKEN in Glance's
# environment and write the header as: Bearer \${LOGHUB_TOKEN} (no backslash).
# allow-insecure: true accepts the hub's self-signed certificate. Better: reach
# the hub through a reverse proxy with a trusted certificate and drop it.
- type: custom-api
  title: Loghub
  title-url: https://192.0.2.10:8443
  cache: 1m
  url: https://192.0.2.10:8443/api/v1/summary
  allow-insecure: true
  headers:
    Authorization: Bearer YOUR_TOKEN
    Accept: application/json
  template: |
    <div class="flex justify-between text-center">
      <div>
        <div class="color-highlight size-h3">{{ .JSON.Int "guests.running" }}</div>
        <div class="size-h6">RUNNING</div>
      </div>
      <div>
        <div class="{{ if gt (.JSON.Int "containers.down") 0 }}color-negative {{ end }}size-h3">{{ .JSON.Int "containers.down" }}</div>
        <div class="size-h6">DOWN</div>
      </div>
      <div>
        <div class="color-highlight size-h3">{{ if .JSON.Exists "cpu_max.pct" }}{{ .JSON.Float "cpu_max.pct" | printf "%.0f" }}%{{ else }}-{{ end }}</div>
        <div class="size-h6">TOP CPU</div>
      </div>
      <div>
        <div class="color-highlight size-h3">{{ if .JSON.Exists "mem_max.pct" }}{{ .JSON.Float "mem_max.pct" | printf "%.0f" }}%{{ else }}-{{ end }}</div>
        <div class="size-h6">TOP RAM</div>
      </div>
      <div>
        <div class="size-h3">{{ .JSON.Int "errors_1h" }}</div>
        <div class="size-h6">ERRORS 1H</div>
      </div>
    </div>
```

### Dashy and Homarr

Dashy has a `customapi` widget that its server fetches (`useProxy`, so no allowed origin is needed). Homarr has no widget for a JSON API: show a page of your own in its iFrame widget using the fetch below, and add that page's origin to the allowed origins. A browser must trust the hub certificate itself.

Dashy conf.yml:

```yaml
# conf.yml: a Loghub widget in Dashy (customapi widget).
# Token scope: read:metrics.
# useProxy: Dashy's server makes the call, so no allowed origin is needed.
# allowInsecure: true accepts the hub's self-signed certificate (only with
# useProxy). Better: give Dashy the hub's certificate with NODE_EXTRA_CA_CERTS
# and drop allowInsecure.
sections:
  - name: Loghub
    widgets:
      - type: customapi
        useProxy: true
        allowInsecure: true
        options:
          url: https://192.0.2.10:8443/api/v1/summary
          refreshInterval: 30000
          headers:
            Authorization: Bearer YOUR_TOKEN
          mappings:
            - field: guests.running
              label: Running guests
              format: number
            - field: containers.down
              label: Containers down
              format: number
            - field: cpu_max.pct
              label: Highest CPU
              format: text
              suffix: "%"
              remap:
                - value: null
                  to: "-"
            - field: mem_max.pct
              label: Highest RAM
              format: text
              suffix: "%"
              remap:
                - value: null
                  to: "-"
            - field: errors_1h
              label: Errors last hour
              format: number
```

Browser fetch:

```js
// From a web page of your own, e.g. one shown in a Homarr iFrame widget.
// Token scope: read:metrics. Anyone who can open the page can read the token.
// 1. Add the page's origin (such as https://dash.example:3000) under
//    "Allowed widget origins" on this page.
// 2. The browser must trust the hub's certificate: install loghub.crt, or open
//    https://192.0.2.10:8443 once and accept the warning.
const res = await fetch('https://192.0.2.10:8443/api/v1/summary', {
  headers: { Authorization: 'Bearer YOUR_TOKEN' },
});
if (!res.ok) throw new Error(`Loghub: ${res.status}`);
const summary = await res.json();
console.log(summary.guests.running, summary.containers.down, summary.errors_1h);
```

### Prometheus and Grafana

A scrape job for `/api/v1/metrics`. In Grafana, add that Prometheus as a data source and chart `loghub_guest_cpu_percent`, `loghub_guest_memory_percent`, `loghub_guest_up`, `loghub_container_up` and `loghub_container_log_errors_last_hour`. `insecure_skip_verify` accepts the self-signed certificate; better, trust the saved certificate.

prometheus.yml:

```yaml
# prometheus.yml: scrape Loghub (add the job under scrape_configs).
# Token scope: read:metrics. Needs the Prometheus endpoint switched on (above).
# Or keep the token in a file: credentials_file: /etc/prometheus/loghub.token
# insecure_skip_verify: true accepts the hub's self-signed certificate.
# Better: save the hub's certificate and trust that file instead:
#   openssl s_client -connect 192.0.2.10:8443 </dev/null 2>/dev/null | openssl x509 > loghub.crt
#   tls_config: { ca_file: loghub.crt, server_name: <a name in it> }
# (the certificate names localhost and the hub's host name, not its IP).
scrape_configs:
  - job_name: loghub
    scheme: https
    metrics_path: /api/v1/metrics
    scrape_interval: 30s
    authorization:
      type: Bearer
      credentials: "YOUR_TOKEN"
    tls_config:
      insecure_skip_verify: true
    static_configs:
      - targets: ["192.0.2.10:8443"]
```

### KDE Plasma, curl and SSE

curl for the summary, a guest's history and the live stream (`curl -N` keeps the SSE connection open). Any Plasma widget that shows a command's output can run these. `-k` accepts the self-signed certificate; better, pin the key with `--pinnedpubkey`.

shell:

```shell
# Loghub from a shell, a cron job or a Plasma widget that shows a
# command's output. Token scope: read:metrics.
# -k accepts the hub's self-signed certificate. Better: pin its key. Print
# the pin once, then add --pinnedpubkey "sha256//<pin>" next to -k:
#   openssl s_client -connect 192.0.2.10:8443 </dev/null 2>/dev/null | openssl x509 -pubkey -noout |
#     openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64
HUB='https://192.0.2.10:8443'
TOKEN='YOUR_TOKEN'

# Counts, highest CPU and RAM, errors in the last hour (JSON).
curl -fsS -k -H "Authorization: Bearer $TOKEN" "$HUB/api/v1/summary"

# One number for a panel (needs jq): running guests.
curl -fsS -k -H "Authorization: Bearer $TOKEN" "$HUB/api/v1/summary" | jq '.guests.running'

# A guest's CPU and RAM over the last 30 minutes (ids from /api/v1/guests).
curl -fsS -k -H "Authorization: Bearer $TOKEN" "$HUB/api/v1/metrics/history?guest=GUEST_ID&minutes=30"

# Live events (server-sent events) until Ctrl+C.
curl -N -sS -k -H "Authorization: Bearer $TOKEN" "$HUB/api/v1/stream?events=summary,inventory"
```
