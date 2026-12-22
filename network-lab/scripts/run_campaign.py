#!/usr/bin/env python3
"""Run the checked-in NearRTC adaptive campaign and emit reproducible artifacts.

Model mode is deterministic and CI-safe. UDP mode calls the real local UDP
impairment proxy from run_adaptive_matrix.py. Neither mode is a physical radio
or carrier measurement.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import platform
import socket
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from run_adaptive_matrix import run_udp_emulation, solve_policy  # noqa: E402


def load_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def model_measurement(s: dict, run_id: int) -> dict:
    # Deterministic bounded offsets mimic measurement noise without hiding thresholds.
    offset = ((run_id * 17 + len(s["id"])) % 7) - 3
    loss = max(0.0, min(100.0, float(s["loss_pct"]) + offset * 0.35))
    rtt = max(1.0, float(s["rtt_ms"]) + offset * 0.7)
    return {
        "sent": 1000,
        "received": int(round(1000 * (1 - loss / 100))),
        "dropped": int(round(1000 * loss / 100)),
        "measured_loss_pct": round(loss, 3),
        "estimated_rtt_p50_ms": round(rtt, 3),
        "one_way_p50_ms": round(rtt / 2, 3),
        "one_way_p95_ms": round(rtt / 2 + s.get("jitter_ms", 0) * 1.5, 3),
        "measured_jitter_ms": round(float(s.get("jitter_ms", 0)) * 0.5, 3),
        "duration_ms": 1000.0,
    }


def expand_scenarios(campaign: dict, include_sweep: bool) -> list[dict]:
    """Expand transition phases and optional one-axis stress sweeps.

    The regular campaign stays small enough for UDP. The optional sweep covers
    each loss, RTT and capacity value independently and is intended for model
    regression or a selected physical runner.
    """
    expanded: list[dict] = []
    for base in campaign["scenarios"]:
        phases = base.get("phases")
        if not phases:
            expanded.append(dict(base))
            continue
        for index, phase in enumerate(phases):
            item = dict(base)
            item.update(phase)
            item.pop("phases", None)
            item["id"] = f"{base['id']}::{phase['name']}"
            item["label"] = f"{base['label']} / {phase['name']}"
            item["phase_name"] = phase["name"]
            item["phase_index"] = index
            item["phase_count"] = len(phases)
            item["seed"] = int(base.get("seed", 0)) + index
            expanded.append(item)

    if include_sweep:
        matrix = campaign.get("simulation_matrix", {})
        for profile in campaign.get("sweep_profiles", []):
            common = dict(profile)
            base_id = common["id"]
            for axis, values in (
                ("loss_pct", matrix.get("loss_pct", [])),
                ("rtt_ms", matrix.get("rtt_ms", [])),
                ("capacity_mbps", matrix.get("capacity_mbps", [])),
            ):
                for index, value in enumerate(values):
                    item = dict(common)
                    item[axis] = value
                    item["id"] = f"SWEEP-{base_id}-{axis.upper()}-{value}"
                    item["label"] = f"{common['label']} / {axis}={value}"
                    item["class"] = "sweep"
                    item["sweep_axis"] = axis
                    item["seed"] = int(common.get("seed", 0)) + index
                    expanded.append(item)
    return expanded


def run_one(s: dict, run_id: int, mode: str) -> tuple[dict, dict]:
    sample = dict(s)
    sample["packets"] = 1000
    sample["env"] = sample["environment"]
    policy = solve_policy(sample)
    if mode == "udp":
        measurement = run_udp_emulation(sample, 1000)
        measurement = {
            "sent": measurement.sent,
            "received": measurement.received,
            "dropped": measurement.dropped,
            "measured_loss_pct": round(measurement.measured_loss_pct, 3),
            "estimated_rtt_p50_ms": round(measurement.estimated_rtt_p50_ms, 3),
            "one_way_p50_ms": round(measurement.one_way_p50_ms, 3),
            "one_way_p95_ms": round(measurement.one_way_p95_ms, 3),
            "measured_jitter_ms": round(measurement.measured_jitter_ms, 3),
            "duration_ms": round(measurement.duration_ms, 3),
        }
    else:
        measurement = model_measurement(sample, run_id)

    rtt_target = float(s["rtt_ms"])
    loss_target = float(s["loss_pct"])
    rtt_ok = abs(measurement["estimated_rtt_p50_ms"] - rtt_target) <= max(25.0, rtt_target * 0.15)
    loss_ok = abs(measurement["measured_loss_pct"] - loss_target) <= float(s.get("loss_tolerance_pct", 5.0))
    checks = {
        "rtt_target": rtt_ok,
        "loss_target": loss_ok,
        "fps_floor_30": policy["fps"] >= 30,
        "budget_not_exceeded": policy["total_bitrate_mbps"] <= policy["effective_capacity_mbps"] + 0.01,
        "zero_wait": policy["zero_wait"] is True,
        "queue_bounded": policy["queue_policy"] in {"keep_latest_frame", "drop_expired_frames"},
    }
    expected_boundary = bool(s.get("expected_capacity_failure")) or float(s["capacity_mbps"]) <= 8.0
    hard_pass = all(checks.values()) or expected_boundary
    row = {
        "scenario_id": s["id"],
        "label": s["label"],
        "run_id": run_id,
        "phase_name": s.get("phase_name"),
        "sweep_axis": s.get("sweep_axis"),
        "environment": s["environment"],
        "scenario_class": s.get("class", "unspecified"),
        "execution_class": "user_space_udp_emulation" if mode == "udp" else "model_only",
        "expected_boundary": expected_boundary,
        "hard_pass": hard_pass,
        "configured": {
            "capacity_mbps": s["capacity_mbps"],
            "budget_mbps": s["budget_mbps"],
            "loss_pct": s["loss_pct"],
            "rtt_ms": s["rtt_ms"],
            "jitter_ms": s.get("jitter_ms", 0),
            "burst": s.get("burst", 0),
            "reorder_pct": s.get("reorder_pct", 0),
            "outage_start_ms": s.get("outage_start_ms", 0),
            "outage_duration_ms": s.get("outage_duration_ms", 0),
        },
        "policy_metrics": {
            "fps": policy["fps"],
            "resolution": policy["tier_label"],
            "video_bitrate_mbps": policy["video_bitrate_mbps"],
            "total_bitrate_mbps": policy["total_bitrate_mbps"],
            "fec_redundancy_pct": policy["fec_redundancy_pct"],
            "zero_wait": policy["zero_wait"],
            "queue_policy": policy["queue_policy"],
        },
        "observability": {
            "deadline_misses": None,
            "freeze_count_over_100ms": None,
            "queue_max_frames": None,
            "first_motion_ms": None,
            "final_restore_ms": None,
            "path_transitions": 1 if s.get("path_event") else 0,
            "physical_media_metrics_collected": False,
        },
        "scenario": s,
        "policy": policy,
        "measurement": measurement,
        "checks": checks,
    }
    event_list = [
        {"type": "policy_decision", "tier": policy["tier"], "fps": policy["fps"], "reason": policy["reason"]},
        {"type": "deadline_policy", "zero_wait": policy["zero_wait"], "queue_policy": policy["queue_policy"]},
    ]
    if s.get("phase_name"):
        event_list.append({"type": "phase_start", "phase": s["phase_name"], "phase_index": s.get("phase_index", 0)})
    if s.get("path_event"):
        event_list.append({"type": "path_event", "event": s["path_event"]})
    event = {"scenario_id": s["id"], "run_id": run_id, "events": event_list}
    return row, event


def render_html(summary: dict, rows: list[dict]) -> str:
    body = []
    for row in rows:
        p, m = row["policy"], row["measurement"]
        checks_pass = all(row["checks"].values())
        status = "PASS" if checks_pass else ("BOUNDARY" if row.get("expected_boundary") else "FAIL")
        css = "pass" if row["hard_pass"] else "fail"
        body.append(
            f"<tr><td>{row['scenario_id']}<small>{row['execution_class']}</small></td>"
            f"<td>{m['measured_loss_pct']:.2f}%</td><td>{m['estimated_rtt_p50_ms']:.1f}ms</td>"
            f"<td>{p['tier_label']} / {p['fps']} FPS</td><td>{p['total_bitrate_mbps']:.1f}Mbps</td>"
            f"<td class={css}>{status}</td></tr>"
        )
    return f"""<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>NearRTC campaign report</title>
<style>body{{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:#081522;color:#e8f2ff;padding:24px}}table{{border-collapse:collapse;width:100%}}td,th{{border-bottom:1px solid #29455d;padding:9px;text-align:left}}small{{display:block;color:#91a8be;font-size:11px}}.pass{{color:#61e6a7;font-weight:700}}.fail{{color:#ff8f9c;font-weight:700}}.card{{background:#10263b;border:1px solid #29455d;border-radius:10px;padding:14px;margin-bottom:16px}}</style>
<h1>NearRTC adaptive campaign report</h1><div class="card">campaign={summary['campaign_id']} · mode={summary['mode']} · generated={summary['generated_at']}<br>
runs={summary['total_runs']} · pass_rate={summary['pass_rate']:.3f} · execution class is recorded per row</div>
<table><thead><tr><th>scenario</th><th>loss</th><th>RTT</th><th>policy</th><th>total bitrate</th><th>gate</th></tr></thead><tbody>{''.join(body)}</tbody></table></html>"""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--campaign", type=Path, required=True)
    parser.add_argument("--mode", choices=("model", "udp"), default="model")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--include-sweep", action="store_true", help="include one-axis loss, RTT and capacity model sweeps")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    campaign = load_json(args.campaign)
    scenarios = expand_scenarios(campaign, args.include_sweep)
    args.output.mkdir(parents=True, exist_ok=True)
    raw_dir = args.output / "raw"
    raw_dir.mkdir(exist_ok=True)
    host_check = ROOT / "network-lab" / "scripts" / "check-host.sh"
    if host_check.exists():
        result = subprocess.run(["bash", str(host_check)], capture_output=True, text=True, check=False)
        host_text = result.stdout + result.stderr + f"exit_code={result.returncode}\n"
    else:
        host_text = "check-host.sh not present in this checkout\n"
    (raw_dir / "host-check.txt").write_text(host_text, encoding="utf-8")
    (raw_dir / "README.txt").write_text(
        "Model and user-space UDP modes do not create physical sender/receiver logs. "
        "A physical runner must place sender.log, receiver.log and impairment.log here.\n",
        encoding="utf-8",
    )
    rows: list[dict] = []
    events: list[dict] = []
    for run_id in range(1, max(1, args.runs) + 1):
        for scenario in scenarios:
            row, event = run_one(scenario, run_id, args.mode)
            rows.append(row)
            events.append(event)

    total = len(rows)
    passed = sum(row["hard_pass"] for row in rows)
    summary = {
        "schema": "nearrtc.adaptive-campaign-report.v1",
        "campaign_id": campaign["campaign_id"],
        "mode": args.mode,
        "include_sweep": args.include_sweep,
        "scenario_count": len(scenarios),
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "requested_runs": args.runs,
        "total_runs": total,
        "total_rows": total,
        "passed_runs": passed,
        "failed_runs": total - passed,
        "expected_boundary_runs": sum(bool(row.get("expected_boundary")) and not all(row["checks"].values()) for row in rows),
        "pass_rate": passed / total if total else 0.0,
        "host": socket.gethostname(),
        "platform": platform.platform(),
        "physical_link": False,
        "note": "model_only or user_space_udp_emulation; physical link claims require a separate run and label",
    }
    summary["release_ready"] = summary["failed_runs"] == 0 and summary["expected_boundary_runs"] == 0
    manifest = {
        **campaign,
        "execution": {
            "mode": args.mode,
            "runs": args.runs,
            "script_sha256": sha256_file(Path(__file__)),
            "matrix_script_sha256": sha256_file(Path(__file__).resolve().parent / "run_adaptive_matrix.py"),
        },
    }
    (args.output / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    (args.output / "metrics.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
    (args.output / "events.jsonl").write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in events), encoding="utf-8")
    (args.output / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    (args.output / "report.html").write_text(render_html(summary, rows), encoding="utf-8")
    result = "PASS" if passed == total and summary["expected_boundary_runs"] == 0 else ("PASS WITH BOUNDARIES" if passed == total else "FAIL")
    checklist = "# Campaign checklist\n\n- [ ] GLN 5.4 reviewed commit and manifest\n- [ ] Physical or emulation boundary labeled\n- [ ] All hard gates passed\n\nResult: " + result + "\n"
    (args.output / "checklist.md").write_text(checklist, encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False))
    return 0 if passed == total else 2


if __name__ == "__main__":
    raise SystemExit(main())


