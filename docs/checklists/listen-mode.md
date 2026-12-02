# Listen mode owner checklist (real lab)

Do these against your own hub and one restricted network. Tick each box when
it works. Examples use `192.0.2.10` for the hub and `192.0.2.50` for the
collector host; replace them with your own. Do one network and one host
first; repeat for the others only after every box is ticked.

- [ ] Update the hub to 0.2.0.
- [ ] Pick ONE restricted network and one host in it.
- [ ] From that host, `curl -k --max-time 5 https://192.0.2.10:8443` fails.
      This proves the network cannot reach the hub.
- [ ] Settings -> Sources -> Add collector -> "Hub connects to the
      collector", address `192.0.2.50` (port 8444 by default).
- [ ] On the host, run the one-line installer and choose option 2. Enter
      port 8444 and the hub's IP.
- [ ] The host appears in the dashboard and its logs flow.
- [ ] The fingerprint the wizard printed equals the one in Settings ->
      Sources.
- [ ] From another host in that network,
      `openssl s_client -connect 192.0.2.50:8444` gets no certificate.
- [ ] Restart the hub: the host is back within a minute.
- [ ] Reboot the collector host: it is back within a minute.
- [ ] Only now repeat for the other networks.
