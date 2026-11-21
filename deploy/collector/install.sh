#!/usr/bin/env bash
# Install (or remove) the Loghub collector as a systemd service.
#
#   sudo ./install.sh --hub-url wss://192.0.2.10:8443 --token lhc_... \
#        --fingerprint sha256:<64 hex> [--binary PATH] [--allow DIR]...
#   ./install.sh --dry-run ...        print the plan, change nothing
#   sudo ./install.sh --uninstall [--purge]
#
# Copy the `loghub-collector` binary next to this script (or pass --binary).
# Exit codes: 0 ok, 1 runtime failure or a failed `loghub-collector check`
# (including a rejected token or fingerprint), 2 usage error.
set -euo pipefail

readonly SVC_USER="loghub-collector"
readonly BIN_DST="/usr/local/bin/loghub-collector"
readonly CONF_DIR="/etc/loghub"
readonly CONF="$CONF_DIR/collector.toml"
readonly UNIT_DST="/etc/systemd/system/loghub-collector.service"
readonly STATE_DIR="/var/lib/loghub-collector"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR

binary="$SCRIPT_DIR/loghub-collector"
hub_url="" token="" fingerprint=""
allow=()
dry_run=0 uninstall=0 purge=0

usage() {
  cat <<'USAGE'
Usage: install.sh --hub-url URL --token TOKEN --fingerprint FP [options]
       install.sh --uninstall [--purge]

Required for install:
  --hub-url URL        wss://HOST:PORT of the hub
  --token TOKEN        collector token from the hub
  --fingerprint FP     hub certificate fingerprint, sha256:<64 hex>

Options:
  --binary PATH        collector binary [default: ./loghub-collector next to this script]
  --allow DIR          directory the collector may read (repeatable) [default: /var/log]
  --dry-run            print the plan, change nothing (no root needed)
  --uninstall          stop and remove service, binary and config (keeps state)
  --purge              with --uninstall: also delete the state directory
  -h, --help           show this help
USAGE
}

die() { echo "install.sh: $*" >&2; exit "${2:-2}"; }
log() { echo "install.sh: $*" >&2; }

need_val() { [ "$#" -ge 2 ] || die "$1 needs a value"; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --binary) need_val "$@"; binary="$2"; shift 2 ;;
    --hub-url) need_val "$@"; hub_url="$2"; shift 2 ;;
    --token) need_val "$@"; token="$2"; shift 2 ;;
    --fingerprint) need_val "$@"; fingerprint="$2"; shift 2 ;;
    --allow) need_val "$@"; allow+=("$2"); shift 2 ;;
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
    echo "would run: $*"
  else
    "$@"
  fi
}

require_root() {
  if [ "$dry_run" -eq 0 ] && [ "$(id -u)" -ne 0 ]; then
    die "must run as root (try: sudo ./install.sh ...)"
  fi
}

group_exists() { getent group "$1" >/dev/null 2>&1; }

do_uninstall() {
  require_root
  echo "plan: uninstall loghub-collector"
  run systemctl disable --now loghub-collector.service || true
  run rm -f "$UNIT_DST" "$BIN_DST" "$CONF"
  run rmdir --ignore-fail-on-non-empty "$CONF_DIR"
  run systemctl daemon-reload
  if [ "$purge" -eq 1 ]; then
    run rm -rf "$STATE_DIR"
    if id "$SVC_USER" >/dev/null 2>&1; then run userdel "$SVC_USER"; fi
  else
    echo "kept: $STATE_DIR and user $SVC_USER (use --purge to delete)"
  fi
}

if [ "$uninstall" -eq 1 ]; then
  do_uninstall
  exit 0
fi

# ---- validate -------------------------------------------------------------
[ -n "$hub_url" ] || die "--hub-url is required"
[ -n "$token" ] || die "--token is required"
[ -n "$fingerprint" ] || die "--fingerprint is required"
case "$hub_url" in
  wss://?*) ;;
  *) die "--hub-url must start with wss://" ;;
esac
if ! [[ "$fingerprint" =~ ^sha256:[0-9a-fA-F]{64}$ ]]; then
  die "--fingerprint must be sha256: followed by 64 hex characters"
fi
# Values land inside TOML strings: refuse anything that could break out.
for v in "$hub_url" "$token" "$fingerprint" "${allow[@]+"${allow[@]}"}"; do
  case "$v" in
    *[\"\\]*|*$'\n'*|*$'\r'*) die "values must not contain quotes, backslashes or newlines" ;;
  esac
done
for d in "${allow[@]+"${allow[@]}"}"; do
  case "$d" in /*) ;; *) die "--allow needs an absolute path: $d" ;; esac
done
[ "${#allow[@]}" -gt 0 ] || allow=("/var/log")

unit_src="$SCRIPT_DIR/loghub-collector.service"
if [ "$dry_run" -eq 0 ]; then
  [ -f "$binary" ] || die "binary not found: $binary (copy loghub-collector next to install.sh or use --binary)"
  [ -x "$binary" ] || die "binary is not executable: $binary"
  [ -f "$unit_src" ] || die "unit file not found: $unit_src"
fi
require_root

groups=()
for g in systemd-journal docker; do
  if group_exists "$g"; then
    groups+=("$g")
  elif [ "$g" = docker ]; then
    log "warning: group 'docker' not found; Docker mode will not work until it exists (re-run to add it)"
  fi
done

allow_toml=""
for d in "${allow[@]}"; do allow_toml+="\"$d\", "; done
allow_toml="[${allow_toml%, }]"

# ---- plan -----------------------------------------------------------------
echo "plan: install loghub-collector"
echo "  binary:      $binary -> $BIN_DST"
echo "  unit:        $unit_src -> $UNIT_DST"
echo "  config:      $CONF (0640 root:$SVC_USER)"
echo "    hub_url:     $hub_url"
echo "    token:       ********"
echo "    fingerprint: $fingerprint"
echo "    allow:       $allow_toml"
echo "  user:        $SVC_USER (extra groups: ${groups[*]:-none})"
echo "  state dir:   $STATE_DIR (managed by systemd)"

# ---- apply ----------------------------------------------------------------
if ! id "$SVC_USER" >/dev/null 2>&1; then
  run useradd --system --user-group --no-create-home --home-dir "$STATE_DIR" \
    --shell /usr/sbin/nologin "$SVC_USER"
fi
for g in "${groups[@]+"${groups[@]}"}"; do
  run usermod -aG "$g" "$SVC_USER"
done

run install -m 0755 -o root -g root "$binary" "$BIN_DST"
run install -d -m 0755 -o root -g root "$CONF_DIR"

# Atomic config write: temp file in the same directory, final mode and owner
# set before the rename, so the token is never readable by others.
if [ "$dry_run" -eq 1 ]; then
  echo "would write: $CONF"
else
  tmp="$(mktemp "$CONF_DIR/.collector.toml.XXXXXX")"
  trap 'rm -f "$tmp"' EXIT
  chmod 0640 "$tmp"
  chown "root:$SVC_USER" "$tmp"
  cat >"$tmp" <<TOML
# Written by install.sh. Contains the collector token: keep mode 0640.
hub_url = "$hub_url"
token = "$token"
fingerprint = "$fingerprint"
allow = $allow_toml
TOML
  mv -f "$tmp" "$CONF"
  trap - EXIT
fi

run install -m 0644 -o root -g root "$unit_src" "$UNIT_DST"
run systemctl daemon-reload
run systemctl enable loghub-collector.service

if [ "$dry_run" -eq 1 ]; then
  echo "would run: loghub-collector check as $SVC_USER"
  echo "would run: systemctl restart loghub-collector.service"
  exit 0
fi

# `check` runs with the service user's groups, like the service itself.
set +e
if command -v setpriv >/dev/null 2>&1; then
  setpriv --reuid "$SVC_USER" --regid "$SVC_USER" --init-groups \
    "$BIN_DST" check --config "$CONF"
else
  runuser -u "$SVC_USER" -- "$BIN_DST" check --config "$CONF"
fi
rc=$?
set -e
if [ "$rc" -ne 0 ]; then
  log "check failed (exit $rc); the service is installed but not started"
  exit "$rc"
fi
systemctl restart loghub-collector.service
log "loghub-collector is running; logs: journalctl -u loghub-collector"
