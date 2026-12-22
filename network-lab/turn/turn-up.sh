#!/usr/bin/env bash
# Start the local coturn instance used by the relay-fallback lab.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TURN_DIR="$ROOT/network-lab/turn"
RUN_DIR="${NEARTC_TURN_RUN_DIR:-$TURN_DIR/run}"
CONF_SRC="$TURN_DIR/turnserver.conf"
PID_FILE="$RUN_DIR/turnserver.pid"
LOG_FILE="$RUN_DIR/turnserver.log"
LISTEN_PORT="${NEARTC_TURN_PORT:-3478}"

mkdir -p "$RUN_DIR"

if [[ -f "$PID_FILE" ]] && kill -0 "$(cat "$PID_FILE")" 2>/dev/null; then
  echo "turnserver already running (pid $(cat "$PID_FILE"))"
  exit 0
fi

port_busy() {
  ss -uln | grep -Eq ":${LISTEN_PORT}([[:space:]]|$)"
}

if port_busy; then
  echo "error: UDP port ${LISTEN_PORT} is already in use" >&2
  exit 1
fi

CONF="$RUN_DIR/turnserver.conf"
sed "s/^listening-port=.*/listening-port=${LISTEN_PORT}/" "$CONF_SRC" > "$CONF"

turnserver -c "$CONF" \
  --pidfile "$PID_FILE" \
  --log-file "$LOG_FILE" \
  --simple-log \
  >/dev/null 2>&1 &

for _ in $(seq 1 50); do
  if port_busy; then
    echo "turnserver listening on 127.0.0.1:${LISTEN_PORT} (pid $(cat "$PID_FILE" 2>/dev/null || echo '?'))"
    exit 0
  fi
  sleep 0.1
done

echo "error: turnserver did not bind UDP ${LISTEN_PORT}" >&2
tail -n 40 "$LOG_FILE" >&2 || true
exit 1
