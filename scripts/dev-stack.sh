#!/usr/bin/env bash
# Local Loghub stack for UI work: hub, collector, a Proxmox stand-in and a few
# demo containers on rootless Podman. Everything lives in one temp state dir.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/dev-stack.sh <command> [options]

Commands:
  up [--no-build]   Build web, hub and collector (unless --no-build), then start
                    a Proxmox stand-in, the hub on https://127.0.0.1:8443, a
                    collector and the loghub-demo-* containers. Prints the URL,
                    username and password on stdout.
  down              Stop what `up` started and remove the loghub-demo-*
                    containers. Safe to run more than once.
  status            Show which parts are running.
  state-path        Print the path of state.json (used by the Playwright tests).

Environment:
  LOGHUB_DEV_STATE        State dir (default: $XDG_RUNTIME_DIR/loghub-dev-stack, or
                          a private mktemp dir recorded in
                          ~/.cache/loghub-dev-stack.path when there is no
                          runtime dir). Only a dir holding the marker file
                          .loghub-dev-stack, which `up` creates, is ever deleted.
  LOGHUB_DEV_DOCKER_HOST  Docker API for the collector
                          (default: unix://$XDG_RUNTIME_DIR/podman/podman.sock)
  LOGHUB_DEV_PVE_PORT     Port of the Proxmox stand-in (default: 8006)

Exit codes: 0 ok, 1 failure, 2 usage error.
Only containers whose name starts with loghub-demo- are ever touched.
EOF
}

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
MARKER=.loghub-dev-stack
STATE=''
FAILED_LOGS=''
POINTER=${XDG_CACHE_HOME:-$HOME/.cache}/loghub-dev-stack.path
HUB_ADDR=127.0.0.1:8443
HUB_URL="https://$HUB_ADDR"
PVE_PORT=${LOGHUB_DEV_PVE_PORT:-8006}
RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
DOCKER_SOCK=${LOGHUB_DEV_DOCKER_HOST:-unix://$RUNTIME_DIR/podman/podman.sock}
PVE_TOKEN_ID='loghub@pve!hub'
PVE_TOKEN_SECRET='00000000-0000-0000-0000-000000000000'
DEMO_PREFIX=loghub-demo-
DEMO_IMAGE=docker.io/library/alpine:3
USERNAME=admin

log() { printf 'dev-stack: %s\n' "$*" >&2; }
die() { log "error: $*"; exit 1; }

# The state dir: explicit, else under the per-user runtime dir, else a private
# mktemp dir whose path is kept in a pointer file. Never creates anything; an
# empty STATE means "fallback mode and nothing is up" (see new_state).
resolve_state() {
  if [[ -n ${LOGHUB_DEV_STATE:-} ]]; then
    STATE=$LOGHUB_DEV_STATE
  elif [[ -n ${XDG_RUNTIME_DIR:-} && -d $XDG_RUNTIME_DIR && -O $XDG_RUNTIME_DIR ]]; then
    STATE=$XDG_RUNTIME_DIR/loghub-dev-stack
  elif [[ -f $POINTER ]]; then
    STATE=$(<"$POINTER")
  else
    STATE=''
  fi
  FAILED_LOGS=${STATE:+$STATE.failed-logs}
}

# Fallback mode only: a fresh private dir, with its marker and the pointer.
# Called after any stale clean-up, so the new dir is never mistaken for stale.
new_state() {
  mkdir -p "$(dirname "$POINTER")"
  STATE=$(mktemp -d "${TMPDIR:-/tmp}/loghub-dev-stack.XXXXXXXX")
  : >"$STATE/$MARKER"
  printf '%s\n' "$STATE" >"$POINTER"
  FAILED_LOGS=$STATE.failed-logs
}

# True when $STATE is a dir this script created (it holds the marker).
ours() {
  [[ -n $STATE && $STATE != / && -d $STATE && -f $STATE/$MARKER && ! -L $STATE ]]
}

# On a failed `up`, keeps the logs next to the state dir before teardown.
keep_logs() {
  ours || return 0
  [[ -f $FAILED_LOGS/$MARKER ]] && rm -rf -- "$FAILED_LOGS"
  mkdir -p -m 700 "$FAILED_LOGS"
  : >"$FAILED_LOGS/$MARKER"
  cp -- "$STATE"/*.log "$STATE"/*.out "$FAILED_LOGS"/ 2>/dev/null || true
  log "logs kept in $FAILED_LOGS"
}

need() {
  local c
  for c in "$@"; do command -v "$c" >/dev/null || die "missing command: $c"; done
}

# Waits up to $1 seconds for the command in the remaining args to succeed.
wait_for() {
  local secs=$1 i
  shift
  for ((i = 0; i < secs * 4; i++)); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.25
  done
  return 1
}

# Records a PID with the pattern its command line must match.
remember() { printf '%s %s\n' "$1" "$2" >>"$STATE/pids"; }

alive() { [[ -n $1 ]] && kill -0 "$1" 2>/dev/null; }

# True when PID $1 is alive and its command line contains $2.
owned() {
  alive "$1" && tr '\0' ' ' <"/proc/$1/cmdline" 2>/dev/null | grep -qF -- "$2"
}

CSRF=''
# api METHOD PATH [BODY]: JSON request to the hub; body is passed on stdin so
# secrets never show up in the process list.
api() {
  local method=$1 path=$2 body=${3:-}
  local args=(-sS -k --fail-with-body --max-time 15 -b "$STATE/cookies" -c "$STATE/cookies" -X "$method")
  # Requests that must not be sent twice (setup) run with API_RETRY=0.
  ((${API_RETRY:-1})) && args+=(--retry 3 --retry-delay 1 --retry-connrefused)
  [[ -n $CSRF ]] && args+=(-H "X-CSRF-Token: $CSRF")
  if [[ -n $body ]]; then
    printf '%s' "$body" | curl "${args[@]}" -H 'Content-Type: application/json' \
      --data-binary @- "$HUB_URL$path"
  else
    curl "${args[@]}" "$HUB_URL$path"
  fi
}

demo_names() {
  podman ps -a --format '{{.Names}}' 2>/dev/null | grep "^$DEMO_PREFIX" || true
}

start_demo() {
  local name=$1 stack=$2 tty=$3 script=$4
  local args=(run -d --name "$DEMO_PREFIX$name" --log-driver k8s-file)
  [[ -n $stack ]] && args+=(--label "com.docker.compose.project=$stack")
  [[ $tty == tty ]] && args+=(-t)
  podman "${args[@]}" "$DEMO_IMAGE" sh -c "$script" >/dev/null 2>>"$STATE/podman.log" \
    || die "could not start $DEMO_PREFIX$name (see $FAILED_LOGS/podman.log)"
}

start_demos() {
  # Chatty web service: several lines per second, mostly info.
  start_demo web web notty '
i=0
while :; do
  i=$((i+1)); r=$((RANDOM % 20)); ms=$((RANDOM % 180 + 4))
  case $r in
    0) echo "WARN upstream slow GET /api/items/$i took ${ms}0ms" ;;
    1|2) echo "DEBUG cache hit key=item:$((i % 97))" ;;
    *) echo "INFO GET /api/items/$((i % 500)) 200 ${ms}ms" ;;
  esac
  # Now and then a burst above the hub live rate (20 lines/s), so the
  # dashboard shows "+N more".
  if [ $((i % 45)) -eq 0 ]; then
    b=0; while [ $b -lt 60 ]; do b=$((b+1)); echo "DEBUG cache warm item:$b"; done
  fi
  sleep 0.$((RANDOM % 5 + 2))
done'
  # Quiet backup job: one line every 20 seconds.
  start_demo backup backup notty '
n=0
while :; do
  n=$((n+1))
  echo "INFO snapshot $n done: $((RANDOM % 40)) files changed, $((RANDOM % 900 + 100)) MB"
  sleep 20
done'
  # Media worker: warnings, an occasional ERROR and a secret to be masked.
  start_demo media media notty '
i=0
while :; do
  i=$((i+1))
  if [ $((i % 9)) -eq 0 ]; then echo "ERROR ffmpeg exited with code 1 while transcoding episode-$((RANDOM % 30)).mkv"
  elif [ $((i % 23)) -eq 0 ]; then echo "INFO connecting to db host=db user=media password=hunter2"
  elif [ $((i % 5)) -eq 0 ]; then echo "WARN transcode queue at $((RANDOM % 8 + 3)) jobs"
  else echo "INFO stream started for client 10.0.0.$((RANDOM % 200 + 2))"
  fi
  sleep $((RANDOM % 3 + 1))
done'
  # TTY container: colour codes and carriage returns like an interactive tool.
  start_demo tty '' tty '
n=0
while :; do
  n=$((n+1))
  printf "\033[32mok\033[0m health check %s passed\r\n" "$n"
  [ $((n % 6)) -eq 0 ] && printf "\033[33mwarning\033[0m disk usage at %s%%\r\n" "$((RANDOM % 20 + 70))"
  sleep 2
done'
}

print_creds() {
  jq -r '"url=\(.url)\nusername=\(.username)\npassword=\(.password)"' "$STATE/state.json"
  printf 'state=%s\n' "$STATE/state.json"
}

cmd_up() {
  local build=1
  while (($#)); do
    case $1 in
      --no-build) build=0 ;;
      -h | --help) usage; exit 0 ;;
      *) log "unknown option: $1"; usage >&2; exit 2 ;;
    esac
    shift
  done
  need curl jq openssl python3 podman cargo npm
  resolve_state

  if [[ -n $STATE && -f $STATE/state.json ]] && owned "$(jq -r .hub_pid "$STATE/state.json")" loghub-hub; then
    log "already up"
    print_creds
    return 0
  fi
  if [[ -n $STATE && -e $STATE ]]; then
    ours || die "$STATE exists but was not made by this script; remove it or set LOGHUB_DEV_STATE"
    log "stale state found, cleaning up"
    cmd_down
    resolve_state # the clean-up removed the dir and, in fallback mode, the pointer
  fi
  [[ -n $STATE ]] || new_state

  if ((build)); then
    log "building web"
    (cd "$ROOT/web" && npm ci --no-audit --no-fund >&2 && npm run build >&2)
    log "building hub and collector"
    (cd "$ROOT" && cargo build -p loghub-hub -p loghub-collector >&2)
  fi
  local hub_bin=$ROOT/target/debug/loghub-hub col_bin=$ROOT/target/debug/loghub-collector
  [[ -x $hub_bin && -x $col_bin ]] || die "binaries missing; run without --no-build"

  umask 077
  mkdir -p "$STATE"
  : >"$STATE/$MARKER"
  mkdir -p "$STATE/pve" "$STATE/hub-data" "$STATE/collector-state"
  : >"$STATE/pids"
  trap 'rc=$?; if ((rc)); then log "up failed; stopping what was started"; keep_logs; cmd_down; fi' EXIT

  log "starting Proxmox stand-in on 127.0.0.1:$PVE_PORT"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 7 \
    -subj /CN=pve1 -addext 'subjectAltName=IP:127.0.0.1,DNS:localhost' \
    -keyout "$STATE/pve/key.pem" -out "$STATE/pve/cert.pem" 2>/dev/null
  python3 -I "$ROOT/scripts/pve_cluster_resources.py" --port "$PVE_PORT" \
    --cert "$STATE/pve/cert.pem" --key "$STATE/pve/key.pem" \
    --fixture "$ROOT/scripts/fixtures/pve-cluster-resources.json" >"$STATE/pve.log" 2>&1 &
  local pve_pid=$!
  remember "$pve_pid" pve_cluster_resources.py
  wait_for 10 curl -sfk --max-time 2 -H "Authorization: PVEAPIToken=$PVE_TOKEN_ID=$PVE_TOKEN_SECRET" \
    "https://127.0.0.1:$PVE_PORT/api2/json/cluster/resources?type=vm" \
    || die "stand-in did not start (see $FAILED_LOGS/pve.log)"

  log "starting hub on $HUB_URL"
  "$hub_bin" --listen "$HUB_ADDR" --data-dir "$STATE/hub-data" >"$STATE/hub.out" 2>"$STATE/hub.log" &
  local hub_pid=$!
  remember "$hub_pid" loghub-hub
  wait_for 30 grep -q 'loghub: setup code: ' "$STATE/hub.log" \
    || die "no setup code from the hub (see $FAILED_LOGS/hub.log)"
  local code
  code=$(sed -n 's/.*loghub: setup code: \([A-Za-z0-9-]*\).*/\1/p' "$STATE/hub.log" | head -n1)
  wait_for 15 curl -sfk --max-time 2 "$HUB_URL/api/v1/auth/state" || die "hub not answering"

  log "completing setup"
  local password
  password=$(openssl rand -base64 18 | tr -d '\n/+=' | cut -c1-20)
  CSRF=$(API_RETRY=0 api POST /api/v1/setup "$(jq -n --arg c "$code" --arg u "$USERNAME" --arg p "$password" \
    '{code: $c, username: $u, password: $p}')" | jq -r .csrf)
  [[ -n $CSRF && $CSRF != null ]] || die "setup failed"

  log "configuring Proxmox"
  local pm fp
  pm=$(jq -n --arg u "https://127.0.0.1:$PVE_PORT" --arg i "$PVE_TOKEN_ID" --arg s "$PVE_TOKEN_SECRET" \
    '{base_url: $u, token_id: $i, token_secret: $s}')
  fp=$(api POST /api/v1/settings/proxmox/test "$pm" | jq -r '.fingerprint_seen // empty')
  [[ -n $fp ]] || die "Proxmox test returned no fingerprint"
  api PUT /api/v1/settings/proxmox "$(jq --arg f "$fp" '. + {fingerprint: $f}' <<<"$pm")" >/dev/null

  log "waiting for VM 101"
  local host_id=''
  for _ in $(seq 1 60); do
    host_id=$(api GET /api/v1/dashboard | jq -r '.hosts[] | select(.vmid == 101) | .id' || true)
    [[ -n $host_id ]] && break
    sleep 1
  done
  [[ -n $host_id ]] || die "VM 101 did not appear (see $FAILED_LOGS/hub.log)"

  log "starting demo containers"
  local n
  for n in $(demo_names); do podman rm -f "$n" >/dev/null 2>>"$STATE/podman.log"; done
  start_demos

  log "enrolling collector for VM 101"
  local enrol
  enrol=$(api POST /api/v1/collectors "$(jq -n --arg h "$host_id" '{host_id: $h}')")
  jq -r --arg d "$DOCKER_SOCK" --arg s "$STATE/collector-state" '
    "hub_url = \(.hub_url | @json)\ntoken = \(.token | @json)\nfingerprint = \(.fingerprint | @json)\n" +
    "docker_host = \($d | @json)\nstate_dir = \($s | @json)"' <<<"$enrol" >"$STATE/collector.toml"
  DOCKER_HOST=$DOCKER_SOCK "$col_bin" run --config "$STATE/collector.toml" >"$STATE/collector.log" 2>&1 &
  local col_pid=$!
  remember "$col_pid" loghub-collector

  jq -n --arg url "$HUB_URL" --arg u "$USERNAME" --arg p "$password" \
    --argjson hub "$hub_pid" --argjson col "$col_pid" --argjson pve "$pve_pid" \
    '{url: $url, username: $u, password: $p, hub_pid: $hub, collector_pid: $col, pve_pid: $pve}' \
    >"$STATE/state.json"
  trap - EXIT
  log "up; logs in $STATE"
  print_creds
}

stop_pid() {
  local pid=$1 pattern=$2 i
  owned "$pid" "$pattern" || return 0
  kill "$pid" 2>/dev/null || true
  for ((i = 0; i < 20; i++)); do alive "$pid" || return 0; sleep 0.25; done
  kill -KILL "$pid" 2>/dev/null || true
}

cmd_down() {
  local pid pattern n
  [[ -n ${STATE:-} ]] || resolve_state
  if ours && [[ -f $STATE/pids ]]; then
    # Collector first so it does not log reconnect noise, then hub, stand-in.
    while read -r pid pattern; do stop_pid "$pid" "$pattern"; done < <(tac "$STATE/pids")
  fi
  if command -v podman >/dev/null; then
    for n in $(demo_names); do
      [[ $n == "$DEMO_PREFIX"* ]] || continue
      podman rm -f "$n" >/dev/null 2>&1 || log "could not remove $n"
    done
  fi
  if ours; then
    rm -rf -- "$STATE"
    [[ -f $POINTER && $(<"$POINTER") == "$STATE" ]] && rm -f -- "$POINTER"
  elif [[ -n ${STATE:-} && -e $STATE ]]; then
    log "not deleting $STATE: it has no $MARKER marker"
  fi
  log "down"
}

cmd_status() {
  resolve_state
  if ! ours || [[ ! -f $STATE/pids ]]; then
    echo "down"
  else
    local pid pattern
    while read -r pid pattern; do
      if owned "$pid" "$pattern"; then echo "running $pattern ($pid)"; else echo "stopped $pattern"; fi
    done <"$STATE/pids"
  fi
  demo_names | sed 's/^/container /'
}

case ${1:-} in
  up) shift; cmd_up "$@" ;;
  down) shift; (($#)) && { usage >&2; exit 2; }; cmd_down ;;
  status) cmd_status ;;
  state-path)
    resolve_state
    ours && [[ -f $STATE/state.json ]] || die "not up"
    printf '%s\n' "$STATE/state.json"
    ;;
  -h | --help | help) usage ;;
  *) usage >&2; exit 2 ;;
esac
