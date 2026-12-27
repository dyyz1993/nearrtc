#!/usr/bin/env bash
# Authenticated relay lab: time-limited TURN REST credentials.
#
# Starts a second coturn on 127.0.0.1:3479 with use-auth-secret (the TURN
# REST API mechanism) next to the long-term credential lab on 3478, then
# exercises four credential cases with the browser probe:
#
#   1. invalid-username-401  a username that is not a "<unix expiry>"
#                            timestamp (its HMAC is correct otherwise) ->
#                            the server must answer 401 and ICE must fail
#                            within the budget
#   2. expired-credential  correct HMAC over an already-past expiry -> fail
#   3. tampered-credential correct expiry username, password HMACed with the
#                          wrong secret (wrong password) -> fail
#   4. valid-credential    username "<unix expiry>" + base64(HMAC-SHA1(
#                          secret, username)) generated with openssl ->
#                          relay candidate pair and an open DataChannel
#
# Exit codes: 0 every case had the required outcome; 1 a case went wrong or
# the server could not start; 2 usage/environment error.
#
# Artifacts land in network-lab/turn/run-auth/: case-<name>.json (raw probe
# snapshot), case-<name>.log, auth-result.json (summary verdict).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TURN_DIR="$ROOT/network-lab/turn"
RUN_DIR="${NEARTC_TURN_AUTH_RUN_DIR:-$TURN_DIR/run-auth}"
PORT="${NEARTC_TURN_AUTH_PORT:-3479}"
SECRET="${NEARTC_TURN_SECRET:-neartc-rest-secret}"
REALM="${NEARTC_TURN_REALM:-neartc.local}"
TTL_S="${NEARTC_TURN_TTL:-300}"
FAIL_BUDGET_MS="${NEARTC_TURN_FAIL_BUDGET_MS:-8000}"
POSITIVE_TIMEOUT_MS="${NEARTC_TURN_POSITIVE_TIMEOUT_MS:-20000}"
WRONG_SECRET="neartc-tampered-secret"
CONF_SRC="$TURN_DIR/turnserver-auth-secret.conf"
RESULT="$RUN_DIR/auth-result.json"
PID_FILE="$RUN_DIR/turnserver.pid"
LOG_FILE="$RUN_DIR/turnserver.log"

for var_name in SECRET REALM; do
  case "${!var_name}" in
    *'|'*|*$'\n'*) echo "error: NEARTC_TURN_${var_name} must not contain '|' or newlines" >&2; exit 2 ;;
  esac
done
command -v turnserver >/dev/null || { echo "error: turnserver not installed" >&2; exit 2; }
command -v openssl >/dev/null || { echo "error: openssl not installed" >&2; exit 2; }
command -v node >/dev/null || { echo "error: node not installed" >&2; exit 2; }

mkdir -p "$RUN_DIR"

# credential_for <username>: TURN REST API password,
# base64(HMAC-SHA1(<secret>, <username>)), via openssl only.
credential_for() {
  printf '%s' "$1" | openssl dgst -sha1 -hmac "$SECRET" -binary | openssl base64
}

port_busy() {
  ss -uln | grep -Eq ":${PORT}([[:space:]]|$)"
}

stop_server() {
  if [[ -f "$PID_FILE" ]]; then
    local pid
    pid="$(cat "$PID_FILE" 2>/dev/null || true)"
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      for _ in $(seq 1 30); do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
      done
      kill -9 "$pid" 2>/dev/null || true
    fi
    rm -f "$PID_FILE"
  fi
}
trap stop_server EXIT

# Regenerate the server config with the run's secret and a writable userdb,
# then start turnserver. A server left over from an earlier run (possibly
# with a different secret) is stopped first so credentials always match.
stop_server
if port_busy; then
  echo "error: UDP port ${PORT} is already in use by another process" >&2
  ss -ulnp | grep -E ":${PORT}([[:space:]]|$)" >&2 || true
  exit 1
fi

sed -e "s|^static-auth-secret=.*|static-auth-secret=${SECRET}|" \
    -e "s|^realm=.*|realm=${REALM}|" \
    "$CONF_SRC" > "$RUN_DIR/turnserver.conf"
printf 'userdb=%s/turndb.sqlite\n' "$RUN_DIR" >> "$RUN_DIR/turnserver.conf"

turnserver -c "$RUN_DIR/turnserver.conf" \
  --pidfile "$PID_FILE" \
  --log-file "$LOG_FILE" \
  --simple-log \
  >/dev/null 2>&1 &

for _ in $(seq 1 50); do
  if port_busy; then break; fi
  sleep 0.1
done
if ! port_busy; then
  echo "error: turnserver did not bind UDP ${PORT}" >&2
  tail -n 40 "$LOG_FILE" >&2 || true
  exit 1
fi
echo "turnserver listening on 127.0.0.1:${PORT} (use-auth-secret, realm ${REALM})"

# run_case <name> <timeout-ms> <username> <password> <pass|fail>
# Runs one browser probe and records exit code, wall time and expectation.
run_case() {
  local name="$1" timeout_ms="$2" user="$3" pass="$4" expect="$5"
  local json_file="$RUN_DIR/case-${name}.json"
  local log_file="$RUN_DIR/case-${name}.log"
  local meta_file="$RUN_DIR/case-${name}.meta"
  local started_ms finished_ms rc
  echo "== case: ${name} (expect ${expect}) =="
  started_ms="$(date +%s%3N)"
  set +e
  node "$ROOT/web-rtc/run-interop.mjs" \
    --json "$json_file" \
    --timeout "$timeout_ms" \
    --turn "127.0.0.1:${PORT}" \
    --turn-user "$user" \
    --turn-cred "$pass" \
    --ice-policy relay \
    --expect-pair relay \
    >"$log_file" 2>&1
  rc=$?
  set -e
  finished_ms="$(date +%s%3N)"
  printf '%s %s %s\n' "$rc" "$((finished_ms - started_ms))" "$expect" > "$meta_file"
  grep -E '^(PASS|FAIL|error):' "$log_file" | tail -n 2 | sed 's/^/  /' || true
}

NOW="$(date +%s)"
VALID_USER="$((NOW + TTL_S))"
EXPIRED_USER="$((NOW - 60))"
# A username that is not a "<unix expiry>" timestamp at all. The HMAC over it
# is computed correctly, so the server must reject it purely because the
# time-limited (REST API) credential form is missing: HTTP 401.
INVALID_USER="neartc"

run_case invalid-username-401 "$FAIL_BUDGET_MS" "$INVALID_USER" "$(credential_for "$INVALID_USER")" fail
run_case expired-credential "$FAIL_BUDGET_MS" "$EXPIRED_USER" "$(credential_for "$EXPIRED_USER")" fail
run_case tampered-credential "$FAIL_BUDGET_MS" "$VALID_USER" \
  "$(printf '%s' "$VALID_USER" | openssl dgst -sha1 -hmac "$WRONG_SECRET" -binary | openssl base64)" fail
run_case valid-credential "$POSITIVE_TIMEOUT_MS" "$VALID_USER" "$(credential_for "$VALID_USER")" pass

python3 - "$RESULT" "$PORT" "$REALM" "$TTL_S" "$FAIL_BUDGET_MS" <<'PY'
import datetime
import json
import pathlib
import sys

result_path = pathlib.Path(sys.argv[1])
port, realm = sys.argv[2], sys.argv[3]
ttl_s, fail_budget_ms = int(sys.argv[4]), int(sys.argv[5])
run_dir = result_path.parent

CONNECTED = ("connected", "completed")


def case(name):
    meta = {}
    meta_path = run_dir / f"case-{name}.meta"
    if meta_path.exists():
        rc, elapsed_ms, expect = meta_path.read_text(encoding="utf-8").split()
        meta = {"exit_code": int(rc), "elapsed_ms": int(elapsed_ms), "expected": expect}
    snap_path = run_dir / f"case-{name}.json"
    snap = {}
    if snap_path.exists():
        snap = json.loads(snap_path.read_text(encoding="utf-8"))
    ice_state = (snap.get("initiator") or {}).get("ice", {}).get("state")
    out = {
        "name": name,
        **meta,
        "probe_ok": snap.get("ok") is True,
        "ice_state": ice_state,
        "data_channel_state": snap.get("dataChannelState"),
        "candidate_pair_type": (snap.get("candidatePair") or {}).get("local", {}).get("type"),
        # Page-measured time from page load to done: for the rejected
        # credentials this is the honest "ICE failed within the budget"
        # number, unaffected by Chrome launch and driver teardown overhead.
        "page_duration_ms": snap.get("durationMs"),
        "reason": snap.get("reason"),
        "probe_errors": snap.get("errors") or [],
    }
    problems = []
    if "exit_code" not in out:
        problems.append("no probe result recorded")
        return out, problems
    if out["expected"] == "pass":
        if out["exit_code"] != 0:
            problems.append(f"probe exited {out['exit_code']}, expected success")
        if not out["probe_ok"]:
            problems.append("probe snapshot is not ok")
        if out["candidate_pair_type"] != "relay":
            problems.append(f"candidate pair type {out['candidate_pair_type']!r}, expected relay")
        if out["data_channel_state"] != "open":
            problems.append(f"data channel state {out['data_channel_state']!r}, expected open")
    else:
        if out["exit_code"] != 1:
            problems.append(
                f"probe exited {out['exit_code']}: 1 (ICE failure) required, "
                "0 or 2 mean the credential was accepted or the driver broke"
            )
        if out["probe_ok"]:
            problems.append("probe snapshot reports ok")
        if ice_state in CONNECTED:
            problems.append(f"ICE reached {ice_state} with a rejected credential")
        # The failure must be evidenced by the probe (an ICE candidate error
        # from the server's rejection or an explicit ICE failure), not just
        # the driver giving up.
        reason = out["reason"] or ""
        evidenced = "icecandidateerror" in reason or ice_state == "failed"
        if not evidenced:
            problems.append(
                f"no ICE failure evidence: reason={reason!r}, ice_state={ice_state!r}"
            )
        duration = out["page_duration_ms"]
        if not isinstance(duration, int):
            problems.append("probe snapshot has no page-measured durationMs")
        elif duration > fail_budget_ms:
            problems.append(
                f"ICE failed after {duration} ms (page-measured), over the "
                f"{fail_budget_ms} ms budget"
            )
    out["problems"] = problems
    return out, problems


expected_cases = ["invalid-username-401", "expired-credential", "tampered-credential", "valid-credential"]
cases = []
failed = []
for name in expected_cases:
    out, problems = case(name)
    cases.append(out)
    failed.extend(f"{name}: {p}" for p in problems)
    verdict = "PASS" if not problems else "FAIL"
    detail = out.get("ice_state") or out.get("reason") or "?"
    page_ms = out.get("page_duration_ms")
    print(
        f"  {verdict} {name}: exit={out.get('exit_code')} "
        f"ice_done_after={page_ms}ms wall={out.get('elapsed_ms')}ms ice={detail}"
    )

document = {
    "schema": "neartc-turn-auth/1",
    "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
    "server": {
        "url": f"turn:127.0.0.1:{port}?transport=udp",
        "realm": realm,
        "auth": "turn-rest-api time-limited credentials (base64 HMAC-SHA1, openssl)",
        "credential_ttl_s": ttl_s,
    },
    "fail_budget_ms": fail_budget_ms,
    "ok": not failed,
    "cases": cases,
    "failures": failed,
}
result_path.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
print(f"auth result written to {result_path}")

if failed:
    for line in failed:
        print(f"error: {line}", file=sys.stderr)
    sys.exit(1)
print("authenticated relay: PASS")
PY
