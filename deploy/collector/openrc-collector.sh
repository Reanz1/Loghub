#!/bin/sh
# Interactive installer for the Loghub collector on OpenRC hosts (Alpine, Gentoo).
#
#   wget -qO- https://github.com/Reanz1/Loghub/releases/latest/download/openrc-collector.sh | sh
#
# Run it as root (su or doas; Alpine has no sudo by default). It asks for the
# hub address, port, collector token and fingerprint (or, when the hub connects
# to this host, the port to listen on and the hub's IP address), downloads the collector
# from the latest GitHub release, checks its SHA-256 and runs install.sh.
# Run it again to update the collector, change its settings or uninstall it.
#
# The same body is in systemd-collector.sh; only the block below differs.
# For unattended installs use install.sh with flags instead.
# Exit codes: 0 ok, 1 failure, 2 wrong host or usage.
set -eu

# ---- init-specific --------------------------------------------------------
INIT=openrc
OTHER_SCRIPT=systemd-collector.sh
ROOT_HINT="run it as root: su -c 'sh openrc-collector.sh', or pipe the download into 'doas sh'"
SVC_FILE=loghub-collector.initd
init_present() { [ -x /sbin/openrc-run ] || command -v openrc-run >/dev/null 2>&1; }
boot_enabled() { [ -e /etc/runlevels/default/loghub-collector ]; }
svc_running() { rc-service loghub-collector status >/dev/null 2>&1; }
LOGS_HINT="tail -f /var/log/loghub-collector.log"
# ---- end of init-specific -------------------------------------------------

BASE="${LOGHUB_RELEASE_URL:-https://github.com/Reanz1/Loghub/releases/latest/download}"
CONF=/etc/loghub/collector.toml
ASSET=loghub-collector-linux-x86_64

die() { printf '\nerror: %s\n' "$1" >&2; exit "${2:-1}"; }
say() { printf '%s\n' "$*" >&2; }

# Answers come from the terminal (fd 3), so this works when piped into sh.
# Each one leaves the answer in $ans.
ask() { # ask "Question" [default]
  if [ -n "${2:-}" ]; then printf '%s [%s]: ' "$1" "$2" >&2; else printf '%s: ' "$1" >&2; fi
  IFS= read -r ans <&3 || die "no answer (input closed)"
  [ -n "$ans" ] || ans="${2:-}"
}
ask_secret() { # ask_secret "Question"
  printf '%s: ' "$1" >&2
  stty -echo 2>/dev/null <&3 || true
  IFS= read -r ans <&3 || { stty echo 2>/dev/null <&3; die "no answer (input closed)"; }
  stty echo 2>/dev/null <&3 || true
  printf '\n' >&2
}
yes_no() { # yes_no "Question" y|n -> exit status
  while :; do
    ask "$1 (y/n)" "$2"
    case "$ans" in
      y|Y|yes|YES|Yes) return 0 ;;
      n|N|no|NO|No) return 1 ;;
      *) say "  please answer y or n" ;;
    esac
  done
}

fetch() { # fetch URL FILE
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 --connect-timeout 15 --max-time 300 -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -T 60 -O "$2" "$1"
  else
    die "neither curl nor wget is installed"
  fi
}

# Downloads the named release files into $tmp and checks them against SHA256SUMS.
download() {
  say "Downloading from $BASE ..."
  fetch "$BASE/SHA256SUMS" "$tmp/SHA256SUMS" || die "cannot download SHA256SUMS from $BASE"
  : >"$tmp/want.sums"
  for f in "$@"; do
    fetch "$BASE/$f" "$tmp/$f" || die "cannot download $f"
    grep "  $f\$" "$tmp/SHA256SUMS" >>"$tmp/want.sums" || die "$f is not listed in SHA256SUMS"
  done
  (cd "$tmp" && sha256sum -c want.sums >/dev/null 2>&1) || die "SHA-256 check failed: the download is damaged or was changed"
  say "Download verified (SHA-256)."
}

# Reads `key = "value"` from the current config, for the defaults.
conf_get() { sed -n "s/^$1 = \"\\(.*\\)\"\$/\\1/p" "$CONF" 2>/dev/null | head -n 1; }

# Hostname, IPv4 or IPv6 (without brackets).
valid_host() {
  case "$1" in
    ''|*[!A-Za-z0-9.:_-]*) return 1 ;;
  esac
}
# IPv4 or IPv6 characters only.
valid_ip() {
  case "$1" in
    ''|*[!0-9A-Fa-f.:]*) return 1 ;;
  esac
}
valid_port() {
  case "$1" in ''|*[!0-9]*) return 1 ;; esac
  [ "${#1}" -le 5 ] && [ "$1" -ge 1 ] && [ "$1" -le 65535 ]
}

# Accepts sha256:<hex>, bare hex, or colon-separated pairs; prints sha256:<hex>.
norm_fp() {
  _h="${1#sha256:}"; _h="${_h#SHA256:}"
  _h="$(printf '%s' "$_h" | tr -d ': ' | tr 'ABCDEF' 'abcdef')"
  case "$_h" in *[!0-9a-f]*) return 1 ;; esac
  [ "${#_h}" -eq 64 ] || return 1
  printf 'sha256:%s' "$_h"
}

do_uninstall() {
  purge=""
  if yes_no "Also delete the collector's state, log and service user?" n; then purge=--purge; fi
  download install.sh
  sh "$tmp/install.sh" --init "$INIT" --uninstall $purge </dev/null
  say "Loghub collector removed."
}

# The service creates its certificate on first start: try once a second for up to 5 s.
show_cert_fingerprint() {
  _cmd="/usr/local/bin/loghub-collector fingerprint --config $CONF"
  _n=0 _cert=""
  while :; do
    _cert="$(/usr/local/bin/loghub-collector fingerprint --config "$CONF" 2>/dev/null)" && [ -n "$_cert" ] && break
    _cert=""
    _n=$((_n + 1))
    [ "$_n" -le 5 ] || break
    sleep 1
  done
  if [ -n "$_cert" ]; then
    say "Collector certificate: $_cert  (the hub shows the same value under Settings -> Sources)"
  else
    say "The collector certificate is not there yet. Show it later with:"
    say "  $_cmd"
  fi
}

do_install() {
  old_url="$(conf_get hub_url)"
  old_fp="$(conf_get fingerprint)"
  old_token="$(conf_get token)"
  old_mode="$(conf_get mode)"
  old_listen="$(conf_get listen)"
  # The whole allow_from list, space-separated; dropped if it holds anything but IPs.
  old_allow="$(sed -n 's/^allow_from = \[\(.*\)\]$/\1/p' "$CONF" 2>/dev/null | head -n 1 | tr -d '",' | tr -s ' ')"
  old_allow="${old_allow# }"; old_allow="${old_allow% }"
  case "$(printf '%s' "$old_allow" | tr -d ' ')" in *[!0-9A-Fa-f.:]*) old_allow="" ;; esac
  old_hub_ip="${old_allow%% *}"
  def_host="" def_port=8443 def_dir=1 def_lport=8444 old_lhost=""
  if [ "$old_mode" = listen ]; then
    def_dir=2
    case "${old_listen##*:}" in ''|*[!0-9]*) ;; *) def_lport="${old_listen##*:}" ;; esac
    old_lhost="${old_listen%:*}"
  fi
  if [ -n "$old_url" ]; then
    _hp="${old_url#wss://}"; _hp="${_hp%%/*}"
    def_host="${_hp%:*}"; def_port="${_hp##*:}"
    def_host="${def_host#[}"; def_host="${def_host%]}"
  fi

  say ""
  say "How should this host and the hub connect?"
  say "  1) This host connects to the hub (default)"
  say "  2) The hub connects to this host (for networks that must not reach the hub)"
  while :; do
    ask "Choose" "$def_dir"
    case "$ans" in
      1) listen_mode=0; break ;;
      2) listen_mode=1; break ;;
      *) say "  enter 1 or 2" ;;
    esac
  done

  say ""
  say "You find the token and fingerprint in the hub: Settings -> Sources -> Add collector."
  say ""
  if [ "$listen_mode" -eq 1 ]; then
    while :; do
      ask "Port to listen on" "$def_lport"
      port="$ans"
      valid_port "$port" && break
      say "  enter a number from 1 to 65535"
    done
    case "$old_allow" in
      *' '*) say "  allowed now: $old_allow (Enter keeps all of them; a new IP replaces them)" ;;
    esac
    while :; do
      ask "Hub IP address (only this address may connect)" "$old_hub_ip"
      hub_ip="${ans#[}"; hub_ip="${hub_ip%]}"
      valid_ip "$hub_ip" && break
      say "  enter an IP address, for example 192.0.2.10 or 2001:db8::10"
    done
    # Update: Enter keeps the whole allow_from list and the listen address.
    if [ -n "$old_hub_ip" ] && [ "$hub_ip" = "$old_hub_ip" ]; then
      allow_list="$old_allow" allow_kept=1
    else
      allow_list="$hub_ip" allow_kept=0
    fi
    lhost="$old_lhost" listen_kept=1
    case "$hub_ip" in *:*) hub_v6=1 ;; *) hub_v6=0 ;; esac
    if [ -z "$lhost" ] || { [ "$hub_v6" -eq 1 ] && [ "$lhost" = 0.0.0.0 ]; }; then
      listen_kept=0
      if [ "$hub_v6" -eq 1 ]; then lhost='[::]'; else lhost=0.0.0.0; fi
    fi
    listen="$lhost:$port"
  else
    while :; do
      ask "Hub address: IP or hostname (a wss://host:port URL works too)" "$def_host"
      host="$ans"
      # A pasted wss://host:port URL is fine too.
      case "$host" in
        wss://*|https://*)
          _hp="${host#*://}"; _hp="${_hp%%/*}"
          case "$_hp" in
            \[*\]:*|[!\[]*:*) host="${_hp%:*}"; def_port="${_hp##*:}" ;;
            *) host="$_hp" ;;
          esac ;;
      esac
      host="${host#[}"; host="${host%]}"
      valid_host "$host" && break
      say "  enter an IP address or hostname, for example 192.168.1.10 or hub.lan"
    done
    while :; do
      ask "Hub port" "$def_port"
      port="$ans"
      valid_port "$port" && break
      say "  enter a number from 1 to 65535"
    done
  fi
  while :; do
    prompt="Collector token, lhc_... (input hidden)"
    [ -z "$old_token" ] || prompt="Collector token (input hidden; Enter keeps the current one)"
    ask_secret "$prompt"
    token="${ans:-$old_token}"
    case "$token" in
      lhc_*[!A-Za-z0-9_-]*) ;;
      lhc_*) break ;;
    esac
    say "  the token starts with lhc_ and has only letters, digits, - and _"
  done
  while :; do
    ask "Hub fingerprint (sha256:...)" "$old_fp"
    fp="$(norm_fp "$ans")" && break
    say "  expected sha256: followed by 64 hex characters"
  done
  def_boot=y
  if [ -f "$CONF" ]; then
    boot_enabled || def_boot=n
  fi
  if yes_no "Start the collector at boot?" "$def_boot"; then boot=1; else boot=0; fi
  if yes_no "Start the collector now?" y; then start=1; else start=0; fi

  if [ "$listen_mode" -eq 0 ]; then
    case "$host" in
      *:*) hub_url="wss://[$host]:$port" ;;
      *) hub_url="wss://$host:$port" ;;
    esac
  fi
  has_docker=yes
  grep -q '^docker:' /etc/group 2>/dev/null || has_docker="no: only host CPU/RAM is sent; re-run this script after installing Docker"

  say ""
  say "Summary"
  if [ "$listen_mode" -eq 1 ]; then
    say "  mode:         the hub connects to this host"
    kept=" (kept from the current config)"
    say "  listen:       $listen$([ "$listen_kept" -eq 1 ] && printf '%s' "$kept")"
    say "  allowed from: $allow_list$([ "$allow_kept" -eq 1 ] && printf '%s' "$kept")"
  else
    say "  hub:          $hub_url"
  fi
  say "  token:        (hidden, ${#token} characters)"
  say "  fingerprint:  $fp"
  say "  at boot:      $([ "$boot" -eq 1 ] && echo yes || echo no)"
  say "  start now:    $([ "$start" -eq 1 ] && echo yes || echo no)"
  say "  docker:       $has_docker"
  say ""
  if ! yes_no "Install with these settings?" y; then
    say "Cancelled; nothing was changed."
    exit 0
  fi

  download "$ASSET" install.sh "$SVC_FILE"
  mv "$tmp/$ASSET" "$tmp/loghub-collector"
  chmod 0755 "$tmp/loghub-collector"
  (umask 077 && printf '%s\n' "$token" >"$tmp/token")
  set -- --init "$INIT" --binary "$tmp/loghub-collector" --token-file "$tmp/token" --fingerprint "$fp"
  if [ "$listen_mode" -eq 1 ]; then
    set -- "$@" --listen "$listen"
    for ip in $allow_list; do set -- "$@" --allow-from "$ip"; done
  else
    set -- "$@" --hub-url "$hub_url"
  fi
  [ "$boot" -eq 1 ] || set -- "$@" --no-enable
  [ "$start" -eq 1 ] || set -- "$@" --no-start
  say ""
  if ! sh "$tmp/install.sh" "$@" </dev/null; then
    say ""
    say "Setup failed (see the lines above). The service is installed but not running."
    say "If the hub was not reached: check the address and port, that the fingerprint"
    say "matches the hub, and that the token is new and not revoked."
    say "Then run this script again, or choose Uninstall to remove it."
    exit 1
  fi
  say ""
  if [ "$start" -eq 1 ] && [ "$listen_mode" -eq 1 ]; then
    say "Done. The hub connects to this host within about half a minute."
    say "Check that Settings -> Sources shows this collector as \"hub -> <address>\"."
    show_cert_fingerprint
    say "Logs: $LOGS_HINT"
  elif [ "$start" -eq 1 ]; then
    say "Done. The host shows up on the hub's dashboard within a few seconds."
    say "Logs: $LOGS_HINT"
  else
    say "Done. The collector is installed but not running; run this script again to start it."
  fi
}

main() {
  [ "$(id -u)" -eq 0 ] || die "$ROOT_HINT" 2
  init_present || die "this host does not use $INIT; use $OTHER_SCRIPT instead" 2
  case "$(uname -m)" in
    x86_64|amd64) ;;
    *) die "only x86_64 builds are published; $(uname -m) needs a build from source (see the README)" 2 ;;
  esac
  # A failed `exec` redirection would end the shell, so test in a subshell first.
  (: </dev/tty) 2>/dev/null || die "needs a terminal to ask questions; for unattended installs use install.sh" 2
  exec 3</dev/tty
  command -v sha256sum >/dev/null 2>&1 || die "sha256sum is missing"

  tmp="$(mktemp -d)"
  trap 'stty echo 2>/dev/null <&3; rm -rf "$tmp"' EXIT
  trap 'exit 130' INT TERM HUP

  say "Loghub collector setup ($INIT)"
  if [ -f "$CONF" ]; then
    state=stopped
    svc_running && state=running
    say "The collector is already installed here ($state)."
    say "  1) Update it to the latest release (keep or change its settings)"
    say "  2) Uninstall it"
    say "  3) Quit"
    while :; do
      ask "Choose" 1
      case "$ans" in
        1) do_install; break ;;
        2) do_uninstall; break ;;
        3) exit 0 ;;
        *) say "  enter 1, 2 or 3" ;;
      esac
    done
  else
    do_install
  fi
}

# Everything runs from here, so a cut-off download cannot run half a script.
main "$@"
