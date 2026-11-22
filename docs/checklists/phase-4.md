# Phase 4 owner checklist (real lab)

Do these against your own hub and tools. Tick each box when it works.
Examples use `192.0.2.10` for the hub; replace it with your own. The configs
are in [docs/api.md](../api.md) and on the hub's API page, filled in for your
hub. Make a token with scope `read:metrics` on the API page and keep its
secret out of any shared file.

## 1. Token and basics

- [ ] On the API page, make a `read:metrics` token. Copy the secret once.
- [ ] `curl -k -H "Authorization: Bearer $TOKEN" https://192.0.2.10:8443/api/v1/summary`
      prints JSON with your real guest and container counts.
- [ ] The same call with a wrong token gives `401`, with no secret in the
      body.

## 2. Home Assistant

- [ ] Add the `rest:` block to `configuration.yaml` and the `Bearer ...` line
      to `secrets.yaml`, then restart Home Assistant.
- [ ] The five Loghub sensors show values, not `unknown`.
- [ ] Stop the collector hosts or wait until no host reports fresh figures:
      the CPU and RAM sensors show `unavailable`, not 0.

## 3. Homepage

- [ ] The `customapi` tile shows five figures with `display: list`.
- [ ] With no fresh figures, the peak rows show `-`, not `NaN%`.

## 4. Glance

- [ ] The `custom-api` widget shows the five figures; stop a container and
      the DOWN figure turns red.

## 5. Prometheus and Grafana

- [ ] Add the scrape job. The target is `UP` on the Prometheus targets page.
- [ ] In Grafana, a panel with `loghub_guest_cpu_percent` shows a line per
      guest.
- [ ] Switch the endpoint off in the API settings: the next scrape fails
      with `404`. Switch it back on.

## 6. Live stream (SSE)

- [ ] `curl -N -k -H "Authorization: Bearer $TOKEN" https://192.0.2.10:8443/api/v1/stream`
      prints an `event: summary` at once and `: ping` lines when quiet.
- [ ] Revoke that token on the API page while `curl -N` runs: the stream ends
      within 15 seconds.

## 7. Browser dashboard (CORS)

- [ ] Put your dashboard's origin (for example `https://dash.example:3000`)
      under "Allowed widget origins" and save.
- [ ] A `fetch` from that page with the token header works. From another
      origin the browser blocks it.
- [ ] Clear the origin: the page is blocked again.
