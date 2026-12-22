#!/usr/bin/env python3
"""Measure N00-N04 and N06 on a real userspace UDP path.

The kernel on this host has no sch_netem, so delay, jitter and loss are
applied by network-lab/turn/udp-impair-proxy.py. Each profile's target RTT
is the echo delay. The report records measured median RTT and loss, not
simulator constants.
"""
from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PROXY = ROOT / "network-lab" / "turn" / "udp-impair-proxy.py"
MEASURE = ROOT / "network-lab" / "turn" / "measure-impair.py"

PROFILES = [
    {"id": "N00", "rtt_ms": 20, "jitter_ms": 0, "loss": 0.00},
    {"id": "N01", "rtt_ms": 50, "jitter_ms": 10, "loss": 0.01},
    {"id": "N02", "rtt_ms": 100, "jitter_ms": 20, "loss": 0.05},
    {"id": "N03", "rtt_ms": 200, "jitter_ms": 50, "loss": 0.15},
    {"id": "N04", "rtt_ms": 400, "jitter_ms": 100, "loss": 0.20},
    {"id": "N06", "rtt_ms": 200, "jitter_ms": 50, "loss": 0.10},
]


def run_profile(profile: dict, port: int, count: int) -> dict:
    proc = subprocess.Popen(
        [
            sys.executable,
            str(PROXY),
            "--listen",
            f"127.0.0.1:{port}",
            "--echo",
            "--delay-ms",
            str(profile["rtt_ms"]),
            "--jitter-ms",
            str(profile["jitter_ms"]),
            "--loss",
            str(profile["loss"]),
            "--seed",
            "7",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        time.sleep(0.15)
        measured = subprocess.check_output(
            [
                sys.executable,
                str(MEASURE),
                "--target",
                f"127.0.0.1:{port}",
                "--count",
                str(count),
                "--timeout",
                "2.0",
            ],
            text=True,
        )
        report = json.loads(measured)
    finally:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.kill()
    median = report["rtt_ms"]["median"]
    loss_pct = 100.0 * report["lost"] / max(1, report["sent"])
    # Delay is applied once on the echo path, so measured RTT should land
    # near the profile target, within jitter plus scheduling slack.
    slack = profile["jitter_ms"] + 25
    rtt_ok = median is not None and abs(median - profile["rtt_ms"]) <= slack
    return {
        "id": profile["id"],
        "target_rtt_ms": profile["rtt_ms"],
        "target_loss_pct": profile["loss"] * 100.0,
        "measured_median_rtt_ms": median,
        "measured_loss_pct": loss_pct,
        "samples": report["rtt_ms"]["samples"],
        "rtt_within_tolerance": rtt_ok,
        "execution": "userspace_udp",
        "sch_netem": False,
    }


def write_html(rows: list[dict], path: Path) -> None:
    cells = []
    for row in rows:
        cells.append(
            "<tr>"
            f"<td>{row['id']}</td>"
            f"<td>{row['target_rtt_ms']}</td>"
            f"<td>{row['measured_median_rtt_ms']}</td>"
            f"<td>{row['measured_loss_pct']:.1f}</td>"
            f"<td>{'yes' if row['rtt_within_tolerance'] else 'no'}</td>"
            "</tr>"
        )
    path.write_text(
        "<!DOCTYPE html><html><head><meta charset='utf-8'>"
        "<title>Measured userspace profiles</title></head><body>"
        "<h1>Measured userspace profiles</h1>"
        "<p>Values come from real UDP echoes through the impairment proxy. "
        "sch_netem is not available on this kernel.</p>"
        "<table border='1'><tr><th>Profile</th><th>Target RTT ms</th>"
        "<th>Measured median RTT ms</th><th>Measured loss %</th>"
        "<th>Within tolerance</th></tr>"
        + "".join(cells)
        + "</table></body></html>\n",
        encoding="utf-8",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", default=str(ROOT / "reports" / "measured"))
    parser.add_argument("--count", type=int, default=12)
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    rows = []
    for index, profile in enumerate(PROFILES):
        rows.append(run_profile(profile, 34800 + index, args.count))
    summary = {
        "schema": "neartc-measured-profiles/1",
        "execution": "userspace_udp",
        "sch_netem": False,
        "profiles": rows,
    }
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    write_html(rows, out / "report.html")
    failed = [row["id"] for row in rows if not row["rtt_within_tolerance"]]
    print(json.dumps({"wrote": str(out), "failed": failed}))
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
