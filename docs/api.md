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

Live CPU and RAM of every guest and its Docker containers, from `GET /api/v1/guests` (or `GET /api/v1/guests/{id}`), as Glance `custom-api` widgets. There are three layouts. The API page lets you choose one, fills in the hub address (and a `read:metrics` token made there), and for "One per guest" lists your guests to pick from. Paste the result under a column's `widgets:` list in glance.yml. Tested on Glance v0.8.8.

| Layout | What it shows | When to use it |
| --- | --- | --- |
| A, All guests | One widget: every guest with CPU and RAM bars, its containers listed beneath (down ones first, then by RAM). | The full picture in one place. Fits a small or a full column. |
| B, One per guest | One widget for each guest, its containers in the row style of Glance's docker-containers widget. | To spread guests over columns or pages, or to show only some of them. |
| C, Compact | One line per guest, then its containers that are down and the top three by RAM. | A narrow (small) column, or many guests at a glance. |

All three:

- **Certificate.** Each widget has `allow-insecure: true`, which skips certificate checks for that widget only, because the hub's certificate is self-signed. Better: give the hub a certificate Glance trusts (your own CA mounted into the Glance container, or a reverse proxy with a real one), then delete that line.
- **Cache.** `cache: 15s`: Glance reuses the hub's answer for 15 seconds before asking again.
- **The token.** Better than a literal token: an environment variable or a Docker secret (Glance docs, "Environment variables"). Glance expands `${NAME}` everywhere in glance.yml, YAML comments included, so never write `${...}` in a comment: an unset name there stops Glance loading the file.
- **Guest ids** (layout B). List them with:

  ```sh
  curl -sk -H "Authorization: Bearer $TOKEN" https://192.0.2.10:8443/api/v1/guests | jq -r '.guests[] | "\(.id)  \(.name)"'
  ```

  Layout B's first item carries the shared settings under the YAML anchor `&loghub-guest`; every further guest is a short `<<: *loghub-guest` item with its own title and URL. Anchors only work inside one file: if you split glance.yml with `$include`, keep the anchor item and its copies together, or repeat the full item.

#### A, All guests

glance.yml:

```yaml
# Loghub for Glance, variant A: one widget, all guests.
# Every guest with CPU and RAM bars (the look of Glance's server-stats widget)
# and its Docker containers listed beneath it with CPU % and RAM %.
# Works in a small or a full column. Tested on Glance v0.8.8.
#
# Paste this item under a column's `widgets:` list.
# Token scope: read:metrics. Replace YOUR_TOKEN with a Loghub API token that
# has only that scope (API page, New token).
# Better: keep the token out of glance.yml with an environment variable or a
# Docker secret (Glance docs, "Environment variables"). Do not write that
# syntax inside a comment here: Glance expands it in comments too.
#
# Order: running guests first, then stopped ones, each group by name.
# Containers under a guest: the ones that are down first (so they are never
# hidden behind SHOW MORE), then running ones by RAM, highest first.
# Guests removed from Proxmox are not shown.
- type: custom-api
  title: Loghub
  title-url: https://192.0.2.10:8443/
  cache: 15s
  url: https://192.0.2.10:8443/api/v1/guests
  headers:
    Authorization: Bearer YOUR_TOKEN
    Accept: application/json
  # Loghub ships a self-signed certificate. This skips verification for this
  # widget only. Better: give the hub a certificate Glance trusts (your own CA
  # mounted into the Glance container, or a reverse proxy with a real one),
  # then delete this line.
  allow-insecure: true
  options:
    high-pct: 85          # CPU or RAM at or above this turns red
    collapse-after: 6     # containers shown per guest before "SHOW MORE"
  template: |
    {{- define "pct" -}}
      {{- if lt . 9.95 }}{{ printf "%.1f" . }}{{ else }}{{ printf "%.0f" . }}{{ end -}}
    {{- end -}}

    {{- $high := .Options.FloatOr "high-pct" 85.0 -}}
    {{- $collapse := .Options.IntOr "collapse-after" 6 -}}

    {{- if ne .Response.StatusCode 200 }}
      <p class="color-negative">
        {{- if eq .Response.StatusCode 401 }}Loghub rejected the token (401). Create a token with the read:metrics scope in Loghub and put it in this widget's Authorization header.
        {{- else if eq .Response.StatusCode 403 }}This token cannot read metrics (403). Give it the read:metrics scope.
        {{- else }}Loghub answered {{ .Response.Status }}.{{ end -}}
      </p>
    {{- else if eq (len (.JSON.Array "guests")) 0 }}
      <p>No guests yet. Add a Proxmox node or a standalone collector in Loghub.</p>
    {{- else }}
    <ul class="list list-gap-24 list-with-separator">
      {{- range $pass := 2 }}
      {{- range sortByString "name" "asc" ($.JSON.Array "guests") }}
      {{- $running := eq (.String "status") "running" }}
      {{- if and (not (.Bool "removed")) (eq $running (eq $pass 0)) }}
      {{- $has := .Exists "metrics.cpu_pct" }}
      {{- $stale := .Bool "metrics.stale" }}
      {{- $cpu := .Float "metrics.cpu_pct" }}
      {{- $mem := .Float "metrics.mem_pct" }}
      {{- $collector := .Exists "collector.id" }}
      <li>
        <div class="server">
          <div class="server-info">
            <div class="server-details">
              <div class="color-highlight size-h3 text-truncate">{{ .String "name" }}</div>
              <ul class="list-horizontal-text">
                {{- $kind := .String "kind" }}
                <li>{{ if eq $kind "qemu" }}VM {{ .Int "vmid" }}{{ else if eq $kind "lxc" }}LXC {{ .Int "vmid" }}{{ else }}host{{ end }}</li>
                {{- if .String "node" }}<li>{{ .String "node" }}</li>{{ end }}
                {{- if not $running }}<li>{{ .String "status" }}</li>
                {{- else if not $has }}<li>no data yet</li>
                {{- else if $stale }}<li class="color-negative">stale, <span {{ printf "%d" (div (.Int "metrics.ts_ms") 1000) | parseTime "unix" | toRelativeTime }}></span> old</li>{{ end }}
                {{- if and $collector (not (.Bool "collector.online")) }}<li class="color-negative">collector offline</li>{{ end }}
              </ul>
            </div>
          </div>
          <div class="server-stats">
            {{- range $i := 2 }}
            {{- $v := $cpu }}{{ if eq $i 1 }}{{ $v = $mem }}{{ end }}
            {{- $isHigh := and $has (not $stale) (ge $v $high) }}
            <div class="flex-1{{ if or (not $has) $stale }} server-stat-unavailable{{ end }}">
              <div class="flex justify-between items-end size-h5">
                <div>{{ if eq $i 0 }}CPU{{ else }}RAM{{ end }}</div>
                <div class="{{ if $isHigh }}color-negative{{ else }}color-highlight{{ end }} text-very-compact">{{ if $has }}{{ template "pct" $v }} <span class="color-base">%</span>{{ else }}n/a{{ end }}</div>
              </div>
              <div class="progress-bar">
                {{- if $has }}<div class="progress-value{{ if $isHigh }} progress-value-notice{{ end }}" style="--percent: {{ $v }}"></div>{{ end }}
              </div>
            </div>
            {{- end }}
          </div>
        </div>

        {{- $sources := .Array "sources" }}
        {{- if and $running (not $collector) }}
        <p class="size-h5 margin-top-10">No collector: Proxmox figures only.</p>
        {{- else if $sources }}
        {{- $down := 0 }}
        {{- range $sources }}{{ if ne (.String "state") "running" }}{{ $down = add $down 1 }}{{ end }}{{ end }}
        <div class="flex gap-5 size-h6 uppercase color-subdue margin-top-15">
          <div class="grow">{{ len $sources }} container{{ if ne (len $sources) 1 }}s{{ end }}{{ if $down }}, <span class="color-negative">{{ $down }} down</span>{{ end }}</div>
          <div class="shrink-0 text-right" style="width: 6ch">CPU</div>
          <div class="shrink-0 text-right" style="width: 6ch">RAM</div>
        </div>
        <ul class="list list-gap-4 margin-top-5 collapsible-container" data-collapse-after="{{ $collapse }}">
          {{- range $cpass := 2 }}
          {{- range sortByFloat "metrics.mem_pct" "desc" $sources }}
          {{- $state := .String "state" }}
          {{- if eq (eq $state "running") (eq $cpass 1) }}
          {{- $chas := .Exists "metrics.cpu_pct" }}
          {{- $cstale := .Bool "metrics.stale" }}
          <li class="flex gap-5">
            <div class="min-width-0 text-truncate {{ if eq $state "running" }}color-highlight{{ else }}color-base{{ end }}">{{ .String "name" }}</div>
            <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
            {{- if ne $state "running" }}
            <div class="shrink-0 text-right {{ if or (eq $state "exited") (eq $state "restarting") }}color-negative{{ else }}color-subdue{{ end }}">{{ $state }}</div>
            {{- else if not $chas }}
            <div class="shrink-0 text-right color-subdue">no data</div>
            {{- else }}
            {{- $c := .Float "metrics.cpu_pct" }}{{ $m := .Float "metrics.mem_pct" }}
            <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $c $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $c }} <span class="color-subdue">%</span></div>
            <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $m $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $m }} <span class="color-subdue">%</span></div>
            {{- end }}
          </li>
          {{- end }}
          {{- end }}
          {{- end }}
        </ul>
        {{- else if $running }}
        <p class="size-h5 margin-top-10">No containers on this guest.</p>
        {{- end }}
      </li>
      {{- end }}
      {{- end }}
      {{- end }}
    </ul>
    {{- end }}
```

#### B, One per guest

For the two guests of the `GET /api/v1/guests` example above, `vm-a` and `docker-main`. glance.yml:

```yaml
# Loghub for Glance, variant B: one widget per guest.
# Each widget shows one guest's CPU and RAM bars and its Docker containers in
# the row style of Glance's own docker-containers widget. Place each guest in
# whichever column you like. Works in a small or a full column (containers
# spread into 2-3 columns when the widget is wide). Tested on Glance v0.8.8.
#
# Paste these items under a column's `widgets:` list. The first item carries the
# shared settings under the `&loghub-guest` anchor; every further guest is a
# short `<<: *loghub-guest` item with its own title and URL. YAML anchors only
# work inside one file: if you split glance.yml with $include, keep the anchor
# item and its copies in the same file, or repeat the full item.
#
# Token scope: read:metrics. Replace YOUR_TOKEN with a Loghub API token that
# has only that scope (API page, New token).
# Better: keep the token out of glance.yml with an environment variable or a
# Docker secret (Glance docs, "Environment variables"). Do not write that
# syntax inside a comment here: Glance expands it in comments too.
#
# For another guest, add a short item with that guest's id. List the ids with:
#   curl -sk -H "Authorization: Bearer $TOKEN" https://192.0.2.10:8443/api/v1/guests | jq -r '.guests[] | "\(.id)  \(.name)"'
#
# Order of containers: the ones that are down first, then running ones by RAM,
# highest first.
- &loghub-guest
  type: custom-api
  title: vm-a
  cache: 15s
  url: https://192.0.2.10:8443/api/v1/guests/b850dddb-37ec-4af6-805a-56d5d772a722
  headers:
    Authorization: Bearer YOUR_TOKEN
    Accept: application/json
  # Loghub ships a self-signed certificate. This skips verification for this
  # widget only. Better: give the hub a certificate Glance trusts (your own CA
  # mounted into the Glance container, or a reverse proxy with a real one),
  # then delete this line.
  allow-insecure: true
  options:
    high-pct: 85          # CPU or RAM at or above this turns red
  template: |
    {{- define "pct" -}}
      {{- if lt . 9.95 }}{{ printf "%.1f" . }}{{ else }}{{ printf "%.0f" . }}{{ end -}}
    {{- end -}}

    {{- $high := .Options.FloatOr "high-pct" 85.0 -}}

    {{- if ne .Response.StatusCode 200 }}
      <p class="color-negative">
        {{- if eq .Response.StatusCode 401 }}Loghub rejected the token (401). Create a token with the read:metrics scope in Loghub and put it in this widget's Authorization header.
        {{- else if eq .Response.StatusCode 403 }}This token cannot read metrics (403). Give it the read:metrics scope.
        {{- else if eq .Response.StatusCode 404 }}Loghub has no guest with this id (404). Copy the id from /api/v1/guests into this widget's URL.
        {{- else }}Loghub answered {{ .Response.Status }}.{{ end -}}
      </p>
    {{- else }}
    {{- $g := .JSON }}
    {{- $running := eq ($g.String "status") "running" }}
    {{- $has := $g.Exists "metrics.cpu_pct" }}
    {{- $stale := $g.Bool "metrics.stale" }}
    {{- $cpu := $g.Float "metrics.cpu_pct" }}
    {{- $mem := $g.Float "metrics.mem_pct" }}
    {{- $collector := $g.Exists "collector.id" }}
    {{- $kind := $g.String "kind" }}
    <div class="server">
      <div class="server-info">
        <div class="server-details">
          <div class="color-highlight size-h4 text-truncate">
            {{- if eq $kind "qemu" }}VM {{ $g.Int "vmid" }}{{ else if eq $kind "lxc" }}LXC {{ $g.Int "vmid" }}{{ else }}Standalone host{{ end }}
            {{- if $g.String "node" }} on {{ $g.String "node" }}{{ end -}}
          </div>
          <ul class="list-horizontal-text">
            {{- if $g.Bool "removed" }}<li class="color-negative">removed from Proxmox</li>
            {{- else if not $running }}<li>{{ $g.String "status" }}</li>
            {{- else if not $has }}<li>running, no data yet</li>
            {{- else if $stale }}<li class="color-negative">stale, <span {{ printf "%d" (div ($g.Int "metrics.ts_ms") 1000) | parseTime "unix" | toRelativeTime }}></span> old</li>
            {{- else }}<li>running</li>{{ end }}
            {{- if not $collector }}<li>no collector</li>
            {{- else if not ($g.Bool "collector.online") }}<li class="color-negative">collector offline</li>{{ end }}
          </ul>
        </div>
      </div>
      <div class="server-stats">
        {{- range $i := 2 }}
        {{- $v := $cpu }}{{ if eq $i 1 }}{{ $v = $mem }}{{ end }}
        {{- $isHigh := and $has (not $stale) (ge $v $high) }}
        <div class="flex-1{{ if or (not $has) $stale }} server-stat-unavailable{{ end }}">
          <div class="flex justify-between items-end size-h5">
            <div>{{ if eq $i 0 }}CPU{{ else }}RAM{{ end }}</div>
            <div class="{{ if $isHigh }}color-negative{{ else }}color-highlight{{ end }} text-very-compact">{{ if $has }}{{ template "pct" $v }} <span class="color-base">%</span>{{ else }}n/a{{ end }}</div>
          </div>
          <div class="progress-bar">
            {{- if $has }}<div class="progress-value{{ if $isHigh }} progress-value-notice{{ end }}" style="--percent: {{ $v }}"></div>{{ end }}
          </div>
        </div>
        {{- end }}
      </div>
    </div>

    {{- $sources := $g.Array "sources" }}
    {{- if and $running (not $collector) }}
    <p class="size-h5 margin-top-15">Proxmox figures only. Install the Loghub collector on this guest to see its containers.</p>
    {{- else if $sources }}
    {{- $down := 0 }}
    {{- range $sources }}{{ if ne (.String "state") "running" }}{{ $down = add $down 1 }}{{ end }}{{ end }}
    <div class="size-h6 uppercase color-subdue margin-top-20 margin-bottom-10">
      {{- len $sources }} container{{ if ne (len $sources) 1 }}s{{ end }}{{ if $down }}, <span class="color-negative">{{ $down }} down</span>{{ end -}}
    </div>
    <ul class="dynamic-columns list-gap-20 list-with-separator">
      {{- range $pass := 2 }}
      {{- range sortByFloat "metrics.mem_pct" "desc" $sources }}
      {{- $state := .String "state" }}
      {{- if eq (eq $state "running") (eq $pass 1) }}
      {{- $chas := .Exists "metrics.cpu_pct" }}
      {{- $cstale := .Bool "metrics.stale" }}
      {{- $c := .Float "metrics.cpu_pct" }}{{ $m := .Float "metrics.mem_pct" }}
      {{- $bad := or (eq $state "exited") (eq $state "restarting") }}
      {{- $hot := and $chas (not $cstale) (or (ge $c $high) (ge $m $high)) }}
      <li class="flex items-center gap-15">
        <div class="min-width-0 grow">
          <div class="color-highlight text-truncate size-title-dynamic">{{ .String "name" }}</div>
          {{- if ne $state "running" }}
          <div class="{{ if $bad }}color-negative{{ else }}color-subdue{{ end }}">{{ $state }}</div>
          {{- else if not $chas }}
          <div class="color-subdue">running, no data yet</div>
          {{- else }}
          <ul class="list-horizontal-text text-very-compact{{ if $cstale }} color-subdue{{ end }}">
            <li{{ if and (not $cstale) (ge $c $high) }} class="color-negative"{{ end }}>CPU {{ template "pct" $c }} %</li>
            <li{{ if and (not $cstale) (ge $m $high) }} class="color-negative"{{ end }}>RAM {{ template "pct" $m }} %</li>
            {{- if $cstale }}<li>stale</li>{{ end }}
          </ul>
          {{- end }}
        </div>
        <div class="shrink-0" title="{{ $state }}" aria-label="{{ $state }}">
          {{- if or $bad $hot }}
          <svg class="docker-container-status-icon" fill="var(--color-negative)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M8.485 2.495c.673-1.167 2.357-1.167 3.03 0l6.28 10.875c.673 1.167-.17 2.625-1.516 2.625H3.72c-1.347 0-2.189-1.458-1.515-2.625L8.485 2.495ZM10 5a.75.75 0 0 1 .75.75v3.5a.75.75 0 0 1-1.5 0v-3.5A.75.75 0 0 1 10 5Zm0 9a1 1 0 1 0 0-2 1 1 0 0 0 0 2Z" clip-rule="evenodd" /></svg>
          {{- else if eq $state "running" }}
          <svg class="docker-container-status-icon" fill="var(--color-positive)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M10 18a8 8 0 1 0 0-16 8 8 0 0 0 0 16Zm3.857-9.809a.75.75 0 0 0-1.214-.882l-3.483 4.79-1.88-1.88a.75.75 0 1 0-1.06 1.061l2.5 2.5a.75.75 0 0 0 1.137-.089l4-5.5Z" clip-rule="evenodd" /></svg>
          {{- else if eq $state "paused" }}
          <svg class="docker-container-status-icon" fill="var(--color-text-base)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M2 10a8 8 0 1 1 16 0 8 8 0 0 1-16 0Zm5-2.25A.75.75 0 0 1 7.75 7h.5a.75.75 0 0 1 .75.75v4.5a.75.75 0 0 1-.75.75h-.5a.75.75 0 0 1-.75-.75v-4.5Zm4 0a.75.75 0 0 1 .75-.75h.5a.75.75 0 0 1 .75.75v4.5a.75.75 0 0 1-.75.75h-.5a.75.75 0 0 1-.75-.75v-4.5Z" clip-rule="evenodd" /></svg>
          {{- else }}
          <svg class="docker-container-status-icon" fill="var(--color-text-base)" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" aria-hidden="true"><path fill-rule="evenodd" d="M18 10a8 8 0 1 1-16 0 8 8 0 0 1 16 0ZM8.94 6.94a.75.75 0 1 1-1.061-1.061 3 3 0 1 1 2.871 5.026v.345a.75.75 0 0 1-1.5 0v-.5c0-.72.57-1.172 1.081-1.287A1.5 1.5 0 1 0 8.94 6.94ZM10 15a1 1 0 1 0 0-2 1 1 0 0 0 0 2Z" clip-rule="evenodd" /></svg>
          {{- end }}
        </div>
      </li>
      {{- end }}
      {{- end }}
      {{- end }}
    </ul>
    {{- else if $running }}
    <p class="size-h5 margin-top-15">No containers on this guest.</p>
    {{- end }}
    {{- end }}

- <<: *loghub-guest
  title: docker-main
  url: https://192.0.2.10:8443/api/v1/guests/b3fea950-a543-45c5-a3b9-1f0d8d893eb9
```

#### C, Compact

glance.yml:

```yaml
# Loghub for Glance, variant C: compact.
# One line per guest with CPU % and RAM %, then, indented beneath it, every
# container that is down and the top containers by RAM in the same two
# columns, with "+N more" for the rest. Built for a small (300 px) column; also reads in
# a full one. Tested on Glance v0.8.8.
#
# Paste this item under a column's `widgets:` list.
# Token scope: read:metrics. Replace YOUR_TOKEN with a Loghub API token that
# has only that scope (API page, New token).
# Better: keep the token out of glance.yml with an environment variable or a
# Docker secret (Glance docs, "Environment variables"). Do not write that
# syntax inside a comment here: Glance expands it in comments too.
#
# Order: running guests first, then stopped ones, each group by name.
# Containers: every one that is down, then the top N running ones by RAM,
# highest first. Guests removed from Proxmox are not shown.
- type: custom-api
  title: Loghub
  title-url: https://192.0.2.10:8443/
  cache: 15s
  url: https://192.0.2.10:8443/api/v1/guests
  headers:
    Authorization: Bearer YOUR_TOKEN
    Accept: application/json
  # Loghub ships a self-signed certificate. This skips verification for this
  # widget only. Better: give the hub a certificate Glance trusts (your own CA
  # mounted into the Glance container, or a reverse proxy with a real one),
  # then delete this line.
  allow-insecure: true
  options:
    high-pct: 85          # CPU or RAM at or above this turns red
    top: 3                # containers shown per guest, by RAM
  template: |
    {{- define "pct" -}}
      {{- if lt . 9.95 }}{{ printf "%.1f" . }}{{ else }}{{ printf "%.0f" . }}{{ end -}}
    {{- end -}}

    {{- $high := .Options.FloatOr "high-pct" 85.0 -}}
    {{- $top := .Options.IntOr "top" 3 -}}

    {{- if ne .Response.StatusCode 200 }}
      <p class="color-negative">
        {{- if eq .Response.StatusCode 401 }}Loghub rejected the token (401). Create a token with the read:metrics scope in Loghub and put it in this widget's Authorization header.
        {{- else if eq .Response.StatusCode 403 }}This token cannot read metrics (403). Give it the read:metrics scope.
        {{- else }}Loghub answered {{ .Response.Status }}.{{ end -}}
      </p>
    {{- else if eq (len (.JSON.Array "guests")) 0 }}
      <p>No guests yet. Add a Proxmox node or a standalone collector in Loghub.</p>
    {{- else }}
    <div class="flex gap-5 size-h6 uppercase color-subdue margin-bottom-7">
      <div class="grow">Guest</div>
      <div class="shrink-0 text-right" style="width: 6ch">CPU</div>
      <div class="shrink-0 text-right" style="width: 6ch">RAM</div>
    </div>
    <ul class="list list-gap-10 list-with-separator">
      {{- range $pass := 2 }}
      {{- range sortByString "name" "asc" ($.JSON.Array "guests") }}
      {{- $running := eq (.String "status") "running" }}
      {{- if and (not (.Bool "removed")) (eq $running (eq $pass 0)) }}
      {{- $has := .Exists "metrics.cpu_pct" }}
      {{- $stale := .Bool "metrics.stale" }}
      {{- $cpu := .Float "metrics.cpu_pct" }}
      {{- $mem := .Float "metrics.mem_pct" }}
      {{- $collector := .Exists "collector.id" }}
      <li>
        <div class="flex gap-5">
          <div class="min-width-0 text-truncate {{ if $running }}color-highlight{{ else }}color-base{{ end }}">{{ .String "name" }}</div>
          <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
          {{- if not $running }}
          <div class="shrink-0 text-right color-subdue">{{ .String "status" }}</div>
          {{- else if not $has }}
          <div class="shrink-0 text-right color-subdue">no data</div>
          {{- else }}
          <div class="shrink-0 text-right text-very-compact {{ if $stale }}color-subdue{{ else if ge $cpu $high }}color-negative{{ else }}color-highlight{{ end }}" style="width: 6ch">{{ template "pct" $cpu }} <span class="color-subdue">%</span></div>
          <div class="shrink-0 text-right text-very-compact {{ if $stale }}color-subdue{{ else if ge $mem $high }}color-negative{{ else }}color-highlight{{ end }}" style="width: 6ch">{{ template "pct" $mem }} <span class="color-subdue">%</span></div>
          {{- end }}
        </div>
        {{- if $running }}
        {{- $sources := .Array "sources" }}
        <ul class="list list-gap-2 size-h5 margin-top-3" style="padding-left: 1.2rem">
          {{- if and $has $stale }}
          <li class="color-negative">stale, <span {{ printf "%d" (div (.Int "metrics.ts_ms") 1000) | parseTime "unix" | toRelativeTime }}></span> old</li>
          {{- end }}
          {{- if not $collector }}
          <li class="color-subdue">no collector, Proxmox figures only</li>
          {{- else if not (.Bool "collector.online") }}
          <li class="color-negative">collector offline</li>
          {{- end }}
          {{- range $sources }}
          {{- $state := .String "state" }}
          {{- if ne $state "running" }}
          <li class="flex gap-5">
            <div class="min-width-0 text-truncate">{{ .String "name" }}</div>
            <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
            <div class="shrink-0 text-right {{ if or (eq $state "exited") (eq $state "restarting") }}color-negative{{ else }}color-subdue{{ end }}">{{ $state }}</div>
          </li>
          {{- end }}
          {{- end }}
          {{- $shown := 0 }}{{ $more := 0 }}
          {{- range sortByFloat "metrics.mem_pct" "desc" $sources }}
          {{- if eq (.String "state") "running" }}
          {{- if lt $shown $top }}
          {{- $shown = add $shown 1 }}
          {{- $chas := .Exists "metrics.cpu_pct" }}
          {{- $cstale := .Bool "metrics.stale" }}
          {{- $c := .Float "metrics.cpu_pct" }}{{ $m := .Float "metrics.mem_pct" }}
          <li class="flex gap-5">
            <div class="min-width-0 text-truncate">{{ .String "name" }}</div>
            <div class="value-separator" style="min-width: 0; margin-inline: 0"></div>
            {{- if not $chas }}
            <div class="shrink-0 text-right color-subdue">no data</div>
            {{- else }}
            <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $c $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $c }} <span class="color-subdue">%</span></div>
            <div class="shrink-0 text-right text-very-compact {{ if $cstale }}color-subdue{{ else if ge $m $high }}color-negative{{ else }}color-paragraph{{ end }}" style="width: 6ch">{{ template "pct" $m }} <span class="color-subdue">%</span></div>
            {{- end }}
          </li>
          {{- else }}{{ $more = add $more 1 }}{{ end }}
          {{- end }}
          {{- end }}
          {{- if $more }}
          <li class="color-subdue">+{{ $more }} more running</li>
          {{- end }}
          {{- if and $collector (eq (len $sources) 0) }}
          <li class="color-subdue">no containers</li>
          {{- end }}
        </ul>
        {{- end }}
      </li>
      {{- end }}
      {{- end }}
      {{- end }}
    </ul>
    {{- end }}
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
