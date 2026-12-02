# Phase 1 owner checklist (real lab)

Do these on your own Proxmox host and guests. Tick each box when it works.
Examples use `192.0.2.10` for the hub and `pve1` for the Proxmox node; replace
them with your own.

## 1. Start the hub

- [ ] Run the hub (binary or image, see the README). Note the two lines it
      prints on first start: `loghub: tls fingerprint: sha256:...` and
      `loghub: setup code: XXXX-XXXX`.
- [ ] Open `https://192.0.2.10:8443`. Before entering anything, open the
      browser's certificate details for the page and compare its SHA-256
      fingerprint with the printed `loghub: tls fingerprint:` line. Only if
      they match, accept the warning, enter the setup code and choose an
      admin password.

## 2. Proxmox API token (read-only)

Commands checked against the official `pveum` manual
(https://pve.proxmox.com/pve-docs/pveum.1.html: `pveum user add`,
`pveum user token add`, `pveum acl modify`, and its `PVEAuditor` examples).
Run them in a shell on the Proxmox node:

```sh
pveum user add loghub@pve --comment "Loghub read-only"
pveum user token add loghub@pve hub --privsep 1
pveum acl modify / --users loghub@pve --roles PVEAuditor
pveum acl modify / --tokens 'loghub@pve!hub' --roles PVEAuditor
```

- [ ] The `user token add` output shows the secret **once**; copy it now.
- [ ] Why two `acl modify` lines: with privilege separation (`--privsep 1`,
      the default) a token gets only the ACLs granted to the token itself, so
      the token needs `PVEAuditor` as well as the user. With `--privsep 0` the
      token inherits the user's rights and the last line is not needed.
- [ ] `PVEAuditor` is read-only; Loghub never needs more.
- [ ] The manual's own examples use the older single-dash spelling
      (`-user`, `-role`, `-token`); both work. Run `pveum help acl modify` on
      your version if a flag is rejected.

## 3. Add Proxmox to Loghub and trust its fingerprint

- [ ] Settings -> Sources -> Proxmox: base URL `https://pve1:8006` (or its IP),
      Token ID `loghub@pve!hub`, the token secret.
- [ ] Press **Test**. The result shows the certificate fingerprint of the
      Proxmox node.
- [ ] Compare that fingerprint with the one in the Proxmox web UI (Node ->
      System -> Certificates), then press **Trust this certificate** and
      **Save**. (Save is refused until a fingerprint is pinned.)
- [ ] Within a minute the form shows "Last poll OK at ..." and the dashboard
      lists your guests with CPU and RAM. A failure shows "Last poll failed:"
      with the reason.

## 4. Enrol one guest in systemd mode

- [ ] Settings -> Sources -> **Add collector**: pick the guest (or a new
      standalone host) and copy the systemd command.
- [ ] On the guest: copy the `loghub-collector` binary and
      `deploy/collector/install.sh` (plus `loghub-collector.service`) into one
      directory, then run the command from the dialog, for example
      `sudo ./install.sh --hub-url wss://192.0.2.10:8443 --token <token> --fingerprint <fp>`.
- [ ] The script ends with a passing `loghub-collector check` and
      `systemctl status loghub-collector` shows `active (running)`.
- [ ] The collector shows **online** in Settings -> Sources -> Collectors.

## 4b. Enrol one guest in OpenRC mode (Alpine, Gentoo)

- [ ] Add another collector and copy the OpenRC command.
- [ ] On the guest, as root: put `loghub-collector` (copied out of the image,
      see the README), `install.sh` and `loghub-collector.initd` in one
      directory and run the command, for example
      `./install.sh --init openrc --hub-url wss://192.0.2.10:8443 --token <token> --fingerprint <fp>`.
- [ ] `rc-service loghub-collector status` shows `started` and the collector
      shows **online**. On a guest without Docker, `check` printed a `warn`
      line for Docker and the dashboard shows the guest's CPU and RAM only.
- [ ] Reboot the guest: the collector comes back online by itself.

## 5. Enrol one guest in Docker mode

- [ ] Add another collector and copy the Docker Compose snippet.
- [ ] On the Docker guest, pull or build `docker.io/randomsi/loghub-collector:latest`
      (`deploy/collector/Dockerfile`), save the snippet as `compose.yaml`, and
      replace `<DOCKER_GID>` under `group_add` with the Docker socket's group
      id: `getent group docker | cut -d: -f3`.
- [ ] `docker compose up -d`; the collector shows **online** and the
      dashboard lists that guest's containers as sources.
- [ ] Open a container: its log lines appear live.

## 6. Compare CPU and RAM with `docker stats`

- [ ] On the Docker guest run `docker stats --no-stream`.
- [ ] RAM: Loghub's container memory matches the `MEM USAGE` column within a
      few percent.
- [ ] CPU: Docker reports CPU as a share of **one** core (it can exceed 100%).
      Divide Docker's `CPU %` by the guest's CPU count and compare with
      Loghub's percentage.
- [ ] Guest totals from Proxmox and from the collector are in the same range.

## 7. Check masking

- [ ] On a Docker guest start a test container that prints the line in a
      loop, for example
      `docker run -d --name loghub-check alpine sh -c 'while true; do echo "password=hunter2 ERROR test"; sleep 1; done'`.
- [ ] The log view shows `password=•••••• ERROR test`.
- [ ] Search the hub data for the secret: `sudo grep -r hunter2 <data-dir>`
      finds nothing (database, WAL and all). Then `docker rm -f loghub-check`.

## 8. Revoke a collector

- [ ] Settings -> Sources -> Collectors -> **Remove** on one collector.
- [ ] systemd mode: `journalctl -u loghub-collector` shows the hub rejected
      it, and `systemctl status loghub-collector` shows `status=3`; the unit
      does not restart it.
- [ ] OpenRC mode: `/var/log/loghub-collector.log` shows `hub rejected this
      collector`; after about 30 s `rc-service loghub-collector status` shows
      `stopped`.
- [ ] Docker mode: `docker logs loghub-collector` shows the rejection. With
      `restart: unless-stopped` Docker retries it about once a minute;
      `docker ps -a` shows `Restarting (3)`.

## 9. Look and security settings

- [ ] Settings -> Security -> **Encryption strength**: pick one (Auto is the
      default). Save; collectors reconnect on their own and the Collectors
      table shows the new cipher.
- [ ] Settings -> Appearance -> **Style**: switch between **Papercraft** and
      **Minimal**; the dashboard changes at once and the choice survives a
      reload.

## 10. Storage

- [ ] The hub's data lives in `<data-dir>/loghub.db` (plus `-wal` and
      `-shm`). Note its size with `du -h <data-dir>`.
- [ ] The database grows with your logs. Phase 1 deletes log lines older
      than 7 days, once an hour; there is no size cap yet (it arrives in
      phase 2). Check `du -h` again after a few days.

## Done

All boxes ticked means phase 1 holds up on real hardware. Note any surprise
(wrong numbers, a collector that stayed offline) as an issue before phase 2.
