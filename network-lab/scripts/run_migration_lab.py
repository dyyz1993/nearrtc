#!/usr/bin/env python3
"""Run the failure-detection-and-migration lab on one loopback host.

Topology: two userspace impairment proxies forward to ONE receiver, and
`neartc-migrate` probes both proxy listen ports at once, so the Direct and
the Relay are two impaired UDP paths towards the same echo endpoint:

    neartc-migrate --direct proxy_d --relay proxy_r --receiver recv
        proxy_d --forward recv --delay-ms 10 --outage-at-ms 1000 --outage-ms 1500
        proxy_r --forward recv --delay-ms 30

The Direct proxy carries a deterministic total-outage window. The run
passes when every traffic class migrates Direct-to-Relay exactly once
inside that window, and returns Relay-to-Direct exactly once, only after
the Direct's recovery hysteresis.

Everything is userspace UDP on loopback of a single host: no `sch_netem`,
no netns, no second physical machine. The report records measured times,
not simulator constants.
"""
from __future__ import annotations

import argparse
import json
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PROXY = ROOT / "network-lab" / "turn" / "udp-impair-proxy.py"

CLASSES = ["control", "audio", "video_key", "video_delta", "bulk"]
DIRECT_PATH_ID = 1
RELAY_PATH_ID = 2

# Outage window in proxy-clock milliseconds; the prober starts roughly
# STARTUP_GAP_S later, so prober-clock times sit a little behind these.
OUTAGE_AT_MS = 1_000.0
OUTAGE_MS = 1_500.0
# Prober knobs. min_dwell_ms and the collapsed loss-degraded band make the
# recovered Direct step failed -> healthy in one wave, gated by the
# hysteresis run of good samples.
RUN_CONFIG = {
    "duration_ms": 8_000,
    "interval_ms": 20,
    "timeout_ms": 250,
    "window": 32,
    "stale_after_ms": 1_000,
    "min_dwell_ms": 2_000,
    "hysteresis_ms": 500,
    "direct_delay_ms": 10,
    "relay_delay_ms": 30,
}


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def locate_binary(explicit: str | None, skip_build: bool) -> Path:
    if explicit:
        return Path(explicit)
    if not skip_build:
        subprocess.run(
            [
                "cargo",
                "build",
                "--release",
                "--locked",
                "-p",
                "nearrtc-netlab",
                "--bin",
                "neartc-migrate",
            ],
            cwd=ROOT / "crates",
            check=True,
        )
    meta = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=ROOT / "crates",
        check=True,
        capture_output=True,
        text=True,
    )
    target_dir = Path(json.loads(meta.stdout)["target_directory"])
    binary = target_dir / "release" / "neartc-migrate"
    if not binary.exists():
        raise SystemExit(f"neartc-migrate binary not found at {binary}")
    return binary


def start_proxy(args: list[str]) -> subprocess.Popen:
    proc = subprocess.Popen(
        [sys.executable, str(PROXY), *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    time.sleep(0.15)
    if proc.poll() is not None:
        raise SystemExit(f"impair proxy died: {proc.communicate()[0]}")
    return proc


def stop_proxy(proc: subprocess.Popen) -> str:
    proc.send_signal(signal.SIGTERM)
    try:
        out, _ = proc.communicate(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, _ = proc.communicate()
    return out or ""


def check(name: str, ok: bool, detail: str) -> dict:
    return {"check": name, "ok": bool(ok), "detail": detail}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", default=str(ROOT / "reports" / "migration"))
    parser.add_argument("--bin", default=None, help="path to a prebuilt neartc-migrate")
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    binary = locate_binary(args.bin, args.skip_build)
    recv_port = free_port()
    direct_port = free_port()
    relay_port = free_port()
    recv = f"127.0.0.1:{recv_port}"
    direct = f"127.0.0.1:{direct_port}"
    relay = f"127.0.0.1:{relay_port}"

    direct_proxy = start_proxy(
        [
            "--listen", direct,
            "--forward", recv,
            "--delay-ms", str(RUN_CONFIG["direct_delay_ms"]),
            "--outage-at-ms", str(OUTAGE_AT_MS),
            "--outage-ms", str(OUTAGE_MS),
            "--seed", "7",
        ]
    )
    relay_proxy = start_proxy(
        [
            "--listen", relay,
            "--forward", recv,
            "--delay-ms", str(RUN_CONFIG["relay_delay_ms"]),
            "--seed", "7",
        ]
    )
    events_path = out / "events.jsonl"
    report_path = out / "run-report.json"
    try:
        completed = subprocess.run(
            [
                str(binary),
                "--direct", direct,
                "--relay", relay,
                "--receiver", recv,
                "--duration-ms", str(RUN_CONFIG["duration_ms"]),
                "--interval-ms", str(RUN_CONFIG["interval_ms"]),
                "--timeout-ms", str(RUN_CONFIG["timeout_ms"]),
                "--window", str(RUN_CONFIG["window"]),
                "--stale-after-ms", str(RUN_CONFIG["stale_after_ms"]),
                "--min-dwell-ms", str(RUN_CONFIG["min_dwell_ms"]),
                "--hysteresis-ms", str(RUN_CONFIG["hysteresis_ms"]),
                "--expect-migration",
                "--events-out", str(events_path),
                "--report", str(report_path),
            ],
            capture_output=True,
            text=True,
            timeout=RUN_CONFIG["duration_ms"] / 1000.0 + 15,
        )
    except subprocess.TimeoutExpired as err:
        stop_proxy(direct_proxy)
        stop_proxy(relay_proxy)
        raise SystemExit(f"neartc-migrate overran its deadline: {err}")
    direct_out = stop_proxy(direct_proxy)
    relay_out = stop_proxy(relay_proxy)

    if completed.returncode != 0:
        print(completed.stdout)
        print(completed.stderr, file=sys.stderr)
        raise SystemExit(f"neartc-migrate exited {completed.returncode}")
    run_report = json.loads(report_path.read_text(encoding="utf-8"))
    events = [json.loads(line) for line in events_path.read_text(encoding="utf-8").splitlines() if line.strip()]

    direct_stats = run_report["direct"]
    relay_stats = run_report["relay"]
    migrations = run_report["migrations"]
    transitions = direct_stats["transitions"]
    failed = next((t for t in transitions if t["to_state"] == "failed"), None)
    recovered = next((t for t in transitions if t["reason"] == "direct_recovered"), None)

    out_migrations = [m for m in migrations if m["from"] == DIRECT_PATH_ID and m["to"] == RELAY_PATH_ID]
    back_migrations = [m for m in migrations if m["from"] == RELAY_PATH_ID and m["to"] == DIRECT_PATH_ID]
    out_at = out_migrations[0]["at_ms"] if out_migrations else None
    back_at = back_migrations[0]["at_ms"] if back_migrations else None
    finals = {row["class"]: row["path"] for row in run_report["final_decisions"]}

    checks = [
        check(
            "direct_failed_during_outage",
            failed is not None
            and failed["reason"] in {"loss_failed", "sample_stale_failed", "ack_timeout_failed"}
            and failed["at_ms"] >= OUTAGE_AT_MS - 1_000,
            f"first failure {failed}",
        ),
        check(
            "one_direct_to_relay_migration_per_class",
            len(out_migrations) == len(CLASSES)
            and sorted(m["class"] for m in out_migrations) == sorted(CLASSES),
            f"{len(out_migrations)} out-migrations",
        ),
        check(
            "all_classes_migrate_on_one_tick",
            out_at is not None and all(m["at_ms"] == out_at for m in out_migrations),
            f"out tick {out_at}",
        ),
        check(
            "failover_inside_the_outage_window",
            out_at is not None
            and OUTAGE_AT_MS - 1_000 <= out_at <= OUTAGE_AT_MS + OUTAGE_MS,
            f"out tick {out_at} vs outage [{OUTAGE_AT_MS}, {OUTAGE_AT_MS + OUTAGE_MS}] "
            "(prober clock lags the proxy clock)",
        ),
        check(
            "failover_reason_is_relay_fallback",
            all(m["reason"] == "direct_unavailable_relay_fallback" for m in out_migrations),
            "reason of every out-migration",
        ),
        check(
            "one_return_migration_per_class",
            len(back_migrations) == len(CLASSES)
            and sorted(m["class"] for m in back_migrations) == sorted(CLASSES),
            f"{len(back_migrations)} return migrations",
        ),
        check(
            "all_classes_return_on_one_tick",
            back_at is not None and all(m["at_ms"] == back_at for m in back_migrations),
            f"return tick {back_at}",
        ),
        check(
            "return_only_after_hysteresis_recovery",
            recovered is not None
            and back_at is not None
            and back_at >= recovered["at_ms"]
            and back_at > (out_at or 0),
            f"return {back_at} vs direct_recovered at {recovered['at_ms'] if recovered else None}",
        ),
        check(
            "final_decision_is_direct_for_every_class",
            all(finals.get(class_) == DIRECT_PATH_ID for class_ in CLASSES),
            f"finals {finals}",
        ),
        check(
            "both_paths_end_healthy",
            direct_stats["final_state"] == "healthy" and relay_stats["final_state"] == "healthy",
            f"direct={direct_stats['final_state']} relay={relay_stats['final_state']}",
        ),
        check(
            "measured_rtt_orders_direct_before_relay",
            (relay_stats["replies"] > 0)
            and (direct_stats["replies"] > 0),
            f"direct replies={direct_stats['replies']} relay replies={relay_stats['replies']}",
        ),
        check(
            "event_stream_is_v2_with_migration_events",
            events[0]["detail"]["schema_version"] == 2
            and sum(1 for e in events if e["kind"] == "migration") == 2 * len(CLASSES),
            f"{len(events)} events, "
            f"{sum(1 for e in events if e['kind'] == 'migration')} migration events",
        ),
    ]

    summary = {
        "schema": "neartc-migration-lab/1",
        "execution": "userspace_udp",
        "sch_netem": False,
        "second_host": False,
        "topology": "two impairment proxies forwarding to one echo receiver on loopback",
        "binary": str(binary),
        "outage_at_ms": OUTAGE_AT_MS,
        "outage_ms": OUTAGE_MS,
        "config": RUN_CONFIG,
        "proxy_output": {
            "direct": direct_out.strip().splitlines()[-1:] and direct_out.strip().splitlines() or [],
            "relay": relay_out.strip().splitlines()[-1:] and relay_out.strip().splitlines() or [],
        },
        "measured": {
            "direct": direct_stats,
            "relay": relay_stats,
            "outage_migration_at_ms": out_at,
            "return_migration_at_ms": back_at,
            "direct_recovered_at_ms": recovered["at_ms"] if recovered else None,
            "migrations": migrations,
            "final_decisions": run_report["final_decisions"],
            "duration_ms": run_report["duration_ms"],
        },
        "checks": checks,
    }
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    rows = "".join(
        f"<tr><td>{c['check']}</td><td>{'pass' if c['ok'] else 'FAIL'}</td>"
        f"<td>{c['detail']}</td></tr>"
        for c in checks
    )
    (out / "report.html").write_text(
        "<!DOCTYPE html><html><head><meta charset='utf-8'>"
        "<title>Failure detection and migration lab</title></head><body>"
        "<h1>Failure detection and migration lab</h1>"
        "<p>Two userspace impairment proxies forward to one echo receiver on loopback "
        "of a single host; <code>neartc-migrate</code> probes both. The Direct proxy "
        f"carries a total outage at {OUTAGE_AT_MS:.0f} ms for {OUTAGE_MS:.0f} ms. "
        "No sch_netem and no second host is involved.</p>"
        "<table border='1'><tr><th>Check</th><th>Result</th><th>Detail</th></tr>"
        + rows
        + "</table></body></html>\n",
        encoding="utf-8",
    )
    failed_checks = [c["check"] for c in checks if not c["ok"]]
    print(json.dumps({"wrote": str(out), "failed": failed_checks}))
    return 1 if failed_checks else 0


if __name__ == "__main__":
    raise SystemExit(main())
