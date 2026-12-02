#!/bin/sh
# Install (or remove) the Loghub collector as a service: systemd, or OpenRC
# (Alpine, Gentoo). The init system is detected; --init picks it by hand.
#
#   sudo ./install.sh --hub-url wss://192.0.2.10:8443 --token lhc_... \
#        --fingerprint sha256:<64 hex> [--init systemd|openrc] [--binary PATH] [--allow DIR]...
#        [--token-file FILE] [--no-enable] [--no-start]
#   sudo ./install.sh --listen 0.0.0.0:8444 --allow-from 192.0.2.10 --token lhc_... \
#        --fingerprint sha256:<64 hex>      listen mode: the hub connects to this host
#   ./install.sh --dry-run ...        print the plan, change nothing
#   sudo ./install.sh --uninstall [--purge]
#
# Copy the `loghub-collector` binary next to this script (or pass --binary),
# with loghub-collector.service (systemd) or loghub-collector.initd (OpenRC).
# systemd-collector.sh and openrc-collector.sh ask for these values and run it.
# Plain POSIX sh: runs under BusyBox ash, dash and bash.
# Exit codes: 0 ok, 1 runtime failure or a failed `loghub-collector check`
# (including a rejected token or fingerprint), 2 usage error.
set -eu

readonly SVC_USER="loghub-collector"
readonly BIN_DST="/usr/local/bin/loghub-collector"
readonly CONF_DIR="/etc/loghub"
readonly CONF="$CONF_DIR/collector.toml"
readonly UNIT_DST="/etc/systemd/system/loghub-collector.service"
readonly INITD_DST="/etc/init.d/loghub-collector"
readonly STATE_DIR="/var/lib/loghub-collector"
readonly LOG_FILE="/var/log/loghub-collector.log"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
readonly SCRIPT_DIR

binary="$SCRIPT_DIR/loghub-collector"
hub_url="" listen="" allow_from_toml="" token="" token_file="" fingerprint="" init=""
allow_toml=""
dry_run=0 uninstall=0 purge=0 enable=1 start=1

usage() {
  cat <<'USAGE'
Usage: install.sh --hub-url URL --token TOKEN --fingerprint FP [options]
       install.sh --listen HOST:PORT [--allow-from IP]... --token TOKEN --fingerprint FP [options]
       install.sh --uninstall [--purge] [--init systemd|openrc]

Required for install (exactly one of --hub-url and --listen):
  --hub-url URL        wss://HOST:PORT of the hub (this host connects to the hub)
  --listen HOST:PORT   listen mode: the hub connects to this host, e.g. 0.0.0.0:8444
  --allow-from IP      with --listen: only this hub address may connect (repeatable;
                       without it any address may connect, not recommended)
  --token TOKEN        collector token from the hub
  --token-file FILE    read the token from FILE instead (keeps it out of `ps`)
  --fingerprint FP     hub certificate fingerprint, sha256:<64 hex>

Options:
  --init NAME          systemd or openrc [default: detected]
  --binary PATH        collector binary [default: ./loghub-collector next to this script]
  --allow DIR          directory the collector may read (repeatable) [default: /var/log]
  --no-enable          do not start the service at boot (disables it if enabled)
  --no-start           do not start the service now (stops it if running)
  --dry-run            print the plan, change nothing (no root needed)
  --uninstall          stop and remove service, binary and config (keeps state)
  --purge              with --uninstall: also delete the state directory and log
  -h, --help           show this help
USAGE
}

die() { printf 'install.sh: %s\n' "$1" >&2; exit "${2:-2}"; }
log() { printf 'install.sh: %s\n' "$1" >&2; }

need_val() { [ "$#" -ge 2 ] || die "$1 needs a value"; }

nl='
'
cr="$(printf '\r')"
# Values land inside TOML strings: refuse anything that could break out.
check_chars() {
  case "$1" in
    *'"'*|*'\'*|*"$nl"*|*"$cr"*|*[[:cntrl:]]*) die "values must not contain quotes, backslashes or control characters" ;;
  esac
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary) need_val "$@"; binary="$2"; shift 2 ;;
    --hub-url) need_val "$@"; hub_url="$2"; shift 2 ;;
    --listen) need_val "$@"; listen="$2"; shift 2 ;;
    --allow-from)
      need_val "$@"
      case "$2" in ''|*[!0-9A-Fa-f.:]*) die "--allow-from must be an IP address (digits, a-f, . and :): $2" ;; esac
      allow_from_toml="$allow_from_toml\"$2\", "
      shift 2 ;;
    --token) need_val "$@"; token="$2"; shift 2 ;;
    --token-file) need_val "$@"; token_file="$2"; shift 2 ;;
    --fingerprint) need_val "$@"; fingerprint="$2"; shift 2 ;;
    --init) need_val "$@"; init="$2"; shift 2 ;;
    --allow)
      need_val "$@"
      check_chars "$2"
      case "$2" in /*) ;; *) die "--allow needs an absolute path: $2" ;; esac
      allow_toml="$allow_toml\"$2\", "
      shift 2 ;;
    --no-enable) enable=0; shift ;;
    --no-start) start=0; shift ;;
    --dry-run) dry_run=1; shift ;;
    --uninstall) uninstall=1; shift ;;
    --purge) purge=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "unknown option: $1" ;;
  esac
done

if [ "$uninstall" -eq 0 ] && [ "$purge" -eq 1 ]; then
  die "--purge only works with --uninstall"
fi

# Run an action, or only print it in --dry-run.
run() {
  if [ "$dry_run" -eq 1 ]; then
    printf 'would run: %s\n' "$*"
  else
    "$@"
  fi
}

has() { command -v "$1" >/dev/null 2>&1; }

require_root() {
  if [ "$dry_run" -eq 0 ] && [ "$(id -u)" -ne 0 ]; then
    die "must run as root (use sudo, doas or su)"
  fi
}

group_exists() {
  if has getent; then
    getent group "$1" >/dev/null 2>&1
  else
    grep -q "^$1:" /etc/group
  fi
}

# ---- init system ----------------------------------------------------------
if [ -z "$init" ]; then
  if [ -d /run/systemd/system ]; then
    init=systemd
  elif [ -x /sbin/openrc-run ] || has openrc-run; then
    init=openrc
  else
    die "cannot tell the init system; pass --init systemd or --init openrc"
  fi
fi
case "$init" in
  systemd) svc_src="$SCRIPT_DIR/loghub-collector.service"; tool="systemctl"
    restart_cmd="systemctl restart loghub-collector.service"
    stop_cmd="systemctl stop loghub-collector.service"
    status_hint="systemctl status loghub-collector"
    logs_hint="journalctl -u loghub-collector" ;;
  openrc) svc_src="$SCRIPT_DIR/loghub-collector.initd"; tool="rc-service"
    restart_cmd="rc-service loghub-collector restart"
    stop_cmd="rc-service loghub-collector stop"
    status_hint="rc-service loghub-collector status"
    logs_hint="$LOG_FILE" ;;
  *) die "--init must be systemd or openrc" ;;
esac
if [ "$dry_run" -eq 0 ] && ! has "$tool"; then
  die "$tool not found: is this host really using $init?"
fi

# ---- uninstall ------------------------------------------------------------
do_uninstall() {
  require_root
  echo "plan: uninstall loghub-collector ($init)"
  if [ "$init" = systemd ]; then
    run systemctl disable --now loghub-collector.service || true
    run rm -f "$UNIT_DST" "$BIN_DST" "$CONF"
    run systemctl daemon-reload
  else
    if [ "$dry_run" -eq 1 ] || [ -e "$INITD_DST" ]; then
      run rc-service loghub-collector stop || true
      run rc-update del loghub-collector default 2>/dev/null || true
    fi
    run rm -f "$INITD_DST" "$BIN_DST" "$CONF"
  fi
  run rmdir "$CONF_DIR" 2>/dev/null || true
  if [ "$purge" -eq 1 ]; then
    run rm -rf "$STATE_DIR"
    if [ "$init" = openrc ]; then run rm -f "$LOG_FILE"; fi
    if id "$SVC_USER" >/dev/null 2>&1; then
      if has userdel; then run userdel "$SVC_USER"; else run deluser "$SVC_USER"; fi
    fi
  else
    if [ "$init" = systemd ]; then
      echo "kept: $STATE_DIR and user $SVC_USER (use --purge to delete)"
    else
      echo "kept: $STATE_DIR, $LOG_FILE and user $SVC_USER (use --purge to delete)"
    fi
  fi
}

if [ "$uninstall" -eq 1 ]; then
  do_uninstall
  exit 0
fi

# ---- validate -------------------------------------------------------------
if [ -n "$token_file" ]; then
  [ -z "$token" ] || die "use --token or --token-file, not both"
  [ -r "$token_file" ] || die "cannot read --token-file: $token_file"
  IFS= read -r token <"$token_file" || [ -n "$token" ] || die "--token-file is empty: $token_file"
  token="${token%"$cr"}"
fi
if [ -n "$hub_url" ] && [ -n "$listen" ]; then die "use --hub-url or --listen, not both"; fi
[ -n "$hub_url" ] || [ -n "$listen" ] || die "--hub-url or --listen is required"
if [ -n "$allow_from_toml" ] && [ -z "$listen" ]; then die "--allow-from only works with --listen"; fi
[ -n "$token" ] || die "--token is required"
[ -n "$fingerprint" ] || die "--fingerprint is required"
if [ -n "$hub_url" ]; then
  case "$hub_url" in
    wss://?*) ;;
    *) die "--hub-url must start with wss://" ;;
  esac
else
  case "$listen" in
    *[!]0-9A-Fa-f.:[]*|*:) die "--listen must be HOST:PORT, for example 0.0.0.0:8444" ;;
    ?*:?*) ;;
    *) die "--listen must be HOST:PORT, for example 0.0.0.0:8444" ;;
  esac
  listen_port="${listen##*:}"
  case "$listen_port" in *[!0-9]*) die "--listen port must be a number from 1 to 65535" ;; esac
  { [ "${#listen_port}" -le 5 ] && [ "$listen_port" -ge 1 ] && [ "$listen_port" -le 65535 ]; } \
    || die "--listen port must be a number from 1 to 65535"
  allow_from_toml="[${allow_from_toml%, }]"
fi
case "$fingerprint" in
  sha256:*) fp_hex="${fingerprint#sha256:}" ;;
  *) fp_hex="" ;;
esac
case "$fp_hex" in *[!0123456789abcdefABCDEF]*) fp_hex="" ;; esac
[ "${#fp_hex}" -eq 64 ] || die "--fingerprint must be sha256: followed by 64 hex characters"
for v in "$hub_url" "$listen" "$token" "$fingerprint"; do check_chars "$v"; done
[ -n "$allow_toml" ] || allow_toml='"/var/log", '
allow_toml="[${allow_toml%, }]"

if [ "$dry_run" -eq 0 ]; then
  [ -f "$binary" ] || die "binary not found: $binary (copy loghub-collector next to install.sh or use --binary)"
  [ -x "$binary" ] || die "binary is not executable: $binary"
  [ -f "$svc_src" ] || die "service file not found: $svc_src"
fi
require_root

groups=""
for g in systemd-journal docker; do
  if group_exists "$g"; then
    groups="$groups $g"
  elif [ "$g" = docker ]; then
    log "note: no 'docker' group, so only host CPU/RAM is sent; after installing Docker, re-run this script"
  fi
done
groups="${groups# }"

nologin=/bin/false
for s in /usr/sbin/nologin /sbin/nologin; do
  if [ -x "$s" ]; then nologin="$s"; break; fi
done

# ---- plan -----------------------------------------------------------------
echo "plan: install loghub-collector ($init)"
echo "  binary:      $binary -> $BIN_DST"
if [ "$init" = systemd ]; then
  echo "  unit:        $svc_src -> $UNIT_DST"
else
  echo "  service:     $svc_src -> $INITD_DST (runlevel default)"
fi
echo "  config:      $CONF (0640 root:$SVC_USER)"
if [ -n "$listen" ]; then
  echo "    listen:      $listen"
  echo "    allow_from:  $([ "$allow_from_toml" = "[]" ] && echo 'any address (not recommended)' || echo "$allow_from_toml")"
else
  echo "    hub_url:     $hub_url"
fi
echo "    token:       ********"
echo "    fingerprint: $fingerprint"
echo "    allow:       $allow_toml"
echo "  user:        $SVC_USER (extra groups: ${groups:-none})"
echo "  at boot:     $([ "$enable" -eq 1 ] && echo yes || echo no)"
echo "  start now:   $([ "$start" -eq 1 ] && echo yes || echo no)"
if [ "$init" = systemd ]; then
  echo "  state dir:   $STATE_DIR (managed by systemd)"
else
  echo "  state dir:   $STATE_DIR (made by the init script)"
  echo "  log:         $LOG_FILE"
fi

# ---- apply ----------------------------------------------------------------
if ! id "$SVC_USER" >/dev/null 2>&1; then
  if has useradd; then
    run useradd --system --user-group --no-create-home --home-dir "$STATE_DIR" \
      --shell "$nologin" "$SVC_USER"
  else
    # BusyBox: `adduser -S` alone would put the user in `nogroup`.
    group_exists "$SVC_USER" || run addgroup -S "$SVC_USER"
    run adduser -S -D -H -h "$STATE_DIR" -s "$nologin" -G "$SVC_USER" "$SVC_USER"
  fi
fi
for g in $groups; do
  if has usermod; then run usermod -aG "$g" "$SVC_USER"; else run addgroup "$SVC_USER" "$g"; fi
done

run install -m 0755 -o root -g root "$binary" "$BIN_DST"
run install -d -m 0755 -o root -g root "$CONF_DIR"
# BusyBox `install -d` keeps an existing directory's mode and owner.
run chown root:root "$CONF_DIR"
run chmod 0755 "$CONF_DIR"

# Atomic config write: temp file in the same directory, final mode and owner
# set before the rename, so the token is never readable by others.
if [ "$dry_run" -eq 1 ]; then
  echo "would write: $CONF"
else
  tmp="$(mktemp "$CONF_DIR/.collector.toml.XXXXXX")"
  trap 'rm -f "$tmp"' EXIT
  chmod 0640 "$tmp"
  chown "root:$SVC_USER" "$tmp"
  if [ -n "$listen" ]; then
    cat >"$tmp" <<TOML
# Written by install.sh. Contains the collector token: keep mode 0640.
mode = "listen"
listen = "$listen"
allow_from = $allow_from_toml
token = "$token"
fingerprint = "$fingerprint"
allow = $allow_toml
TOML
  else
    cat >"$tmp" <<TOML
# Written by install.sh. Contains the collector token: keep mode 0640.
hub_url = "$hub_url"
token = "$token"
fingerprint = "$fingerprint"
allow = $allow_toml
TOML
  fi
  mv -f "$tmp" "$CONF"
  trap - EXIT
fi

if [ "$init" = systemd ]; then
  run install -m 0644 -o root -g root "$svc_src" "$UNIT_DST"
  run systemctl daemon-reload
  if [ "$enable" -eq 1 ]; then
    run systemctl enable loghub-collector.service
  else
    run systemctl disable loghub-collector.service 2>/dev/null || true
  fi
else
  run install -m 0755 -o root -g root "$svc_src" "$INITD_DST"
  if [ "$enable" -eq 1 ]; then
    run rc-update add loghub-collector default
  else
    run rc-update del loghub-collector default 2>/dev/null || true
  fi
fi

if [ "$dry_run" -eq 1 ]; then
  echo "would run: loghub-collector check as $SVC_USER"
  if [ "$start" -eq 1 ]; then echo "would run: $restart_cmd"; else echo "would run: $stop_cmd"; fi
  exit 0
fi

# `check` runs with the service user's groups, like the service itself.
set +e
# BusyBox setpriv (Alpine's /bin/setpriv) has no --init-groups.
if has setpriv && setpriv --help 2>&1 | grep -q -- '--init-groups'; then
  setpriv --reuid "$SVC_USER" --regid "$SVC_USER" --init-groups \
    "$BIN_DST" check --config "$CONF"
elif has runuser; then
  runuser -u "$SVC_USER" -- "$BIN_DST" check --config "$CONF"
else
  # BusyBox su: as root it honours -s and sets the user's groups.
  su -s /bin/sh -c "exec $BIN_DST check --config $CONF" "$SVC_USER"
fi
rc=$?
set -e
if [ "$rc" -ne 0 ]; then
  log "check failed (exit $rc); the service is installed but not started"
  exit "$rc"
fi
if [ "$start" -eq 0 ]; then
  $stop_cmd >/dev/null 2>&1 || true
  log "loghub-collector is installed but not running; start it with: $restart_cmd"
  exit 0
fi
$restart_cmd
# A service can start and fail at once (for example a sandbox the host cannot
# set up): check for about 5 s that it stays active.
svc_active() {
  if [ "$init" = systemd ]; then
    systemctl is-active --quiet loghub-collector.service
  else
    rc-service loghub-collector status >/dev/null 2>&1
  fi
}
n=0
while [ "$n" -lt 5 ]; do
  sleep 1
  n=$((n + 1))
  if ! svc_active; then
    log "loghub-collector did not stay running; see: $status_hint, $logs_hint"
    exit 1
  fi
done
log "loghub-collector is running; logs: $logs_hint"
