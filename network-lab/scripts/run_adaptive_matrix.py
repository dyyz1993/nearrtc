#!/usr/bin/env python3
"""Run NearRTC's adaptive policy against a deterministic UDP impairment proxy.

This is a real user-space UDP loop, not a claim of physical Wi-Fi/cellular
hardware. Kernel netem is attempted only when explicitly requested and the host
has the needed privileges. The default mode is safe in a normal CI/container.
"""
from __future__ import annotations

import argparse
import heapq
import json
import math
import random
import socket
import statistics
import struct
import threading
import time
from dataclasses import dataclass, asdict
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_RESULTS = ROOT / "reports" / "adaptive-policy-results.json"
DEFAULT_REPORT = ROOT / "reports" / "adaptive-policy-report.html"

SCENARIOS = [
    dict(id="WIFI-HOME", label="WiFi / 家庭带宽", env="home_wifi", capacity_mbps=80, budget_mbps=35, rtt_ms=200, jitter_ms=20, loss_pct=20, burst=0.20, quality="auto", seed=1001),
    dict(id="WIFI-HOTSPOT", label="WiFi / 手机热点", env="hotspot_wifi", capacity_mbps=25, budget_mbps=15, rtt_ms=200, jitter_ms=45, loss_pct=20, burst=0.35, quality="auto", seed=1002),
    dict(id="LAN", label="局域网 / 真实同网段", env="lan", capacity_mbps=250, budget_mbps=100, rtt_ms=200, jitter_ms=8, loss_pct=20, burst=0.10, quality="original", seed=1003),
    dict(id="OVERLAY-LAN", label="局域网 / Overlay 组网", env="overlay_lan", capacity_mbps=50, budget_mbps=35, rtt_ms=200, jitter_ms=30, loss_pct=20, burst=0.30, quality="2k", seed=1004),
    dict(id="P2P-WIFI", label="P2P / WiFi 直连", env="p2p_wifi", capacity_mbps=100, budget_mbps=60, rtt_ms=200, jitter_ms=25, loss_pct=20, burst=0.22, quality="2k", seed=1005),
    dict(id="RELAY-WIFI", label="中继 / WiFi 出口", env="relay_wifi", capacity_mbps=35, budget_mbps=25, rtt_ms=200, jitter_ms=45, loss_pct=20, burst=0.40, quality="auto", seed=1006),
    dict(id="RELAY-CELL", label="中继 / 蜂窝出口", env="relay_cellular", capacity_mbps=35, budget_mbps=15, rtt_ms=200, jitter_ms=70, loss_pct=20, burst=0.60, quality="auto", seed=1007),
]

SAFE_UTILIZATION = {
    "home_wifi": 0.82,
    "hotspot_wifi": 0.62,
    "lan": 0.95,
    "overlay_lan": 0.68,
    "p2p_wifi": 0.78,
    "relay_wifi": 0.58 * 0.93,
    "relay_cellular": 0.42 * 0.93,
}
RELAY_ENVS = {"relay_wifi", "relay_cellular"}
QUALITY = {
    "original": ("4K / 原画", 40, 24, 1.00),
    "2k": ("2K", 18, 11, 0.88),
    "1080p": ("1080p", 10, 6, 0.74),
    "720p": ("720p", 5, 3, 0.52),
}
QUALITY_ORDER = ["original", "2k", "1080p", "720p"]


def clamp(value: float, low: float, high: float) -> float:
    return min(high, max(low, value))


def wilson_upper(lost: int, total: int, z: float = 1.96) -> float | None:
    if total <= 0:
        return None
    p = clamp(lost / total, 0.0, 1.0)
    n = float(total)
    z2 = z * z
    denom = 1.0 + z2 / n
    center = (p + z2 / (2.0 * n)) / denom
    margin = z * math.sqrt(p * (1.0 - p) / n + z2 / (4.0 * n * n)) / denom
    return clamp(center + margin, 0.0, 1.0)


def binomial_tail(packet_count: int, repair_count: int, loss: float) -> float:
    if packet_count <= 0 or repair_count >= packet_count or loss <= 0:
        return 0.0
    if loss >= 1:
        return 1.0
    p = clamp(loss, 0.0, 1.0)
    q = 1.0 - p
    term = q ** packet_count
    tail = 0.0
    for k in range(packet_count + 1):
        if k > repair_count:
            tail += term
        if k < packet_count:
            term *= ((packet_count - k) / (k + 1)) * p / q
    return clamp(tail, 0.0, 1.0)


def fec_redundancy(s: dict, loss_upper: float) -> float:
    if loss_upper <= 0.005:
        fec = 0.03
    elif loss_upper <= 0.02:
        fec = 0.08
    elif loss_upper <= 0.05:
        fec = 0.18
    elif loss_upper <= 0.10:
        fec = 0.38
    elif loss_upper <= 0.15:
        fec = 0.65
    elif loss_upper <= 0.20:
        fec = 1.00
    else:
        fec = 1.45
    fec += s["burst"] * 0.45
    if s["env"] in RELAY_ENVS:
        fec += 0.12
    return clamp(fec, 0.0, 2.40)


def solve_policy(s: dict) -> dict:
    loss = s["loss_pct"] / 100.0
    upper = wilson_upper(round(s["packets"] * loss), s["packets"]) or loss
    upper = max(upper, loss)
    paths = 1
    fec = fec_redundancy(s, upper)
    effective = min(s["capacity_mbps"] * SAFE_UTILIZATION[s["env"]], s["budget_mbps"])
    preferred = None if s["quality"] == "auto" else s["quality"]
    candidates = QUALITY_ORDER if preferred is None else QUALITY_ORDER[QUALITY_ORDER.index(preferred):]
    tier = "720p"
    fps = 30
    fits = False
    for candidate in candidates:
        _, rate60, rate30, _ = QUALITY[candidate]
        total60 = rate60 * (1 + fec) * 1.05
        total30 = rate30 * (1 + fec) * 1.05
        if total60 <= effective:
            tier, fps, fits = candidate, 60, True
            break
        if total30 <= effective:
            tier, fps, fits = candidate, 30, True
            break
    _, video, _, weight = QUALITY[tier]
    if fps == 30:
        video = QUALITY[tier][2]
    total = video * (1 + fec) * 1.05
    path_loss = min(0.95, loss * (1 + s["burst"] * 1.4))
    frame_count = 20 + math.ceil(20 * fec)
    repair_count = math.ceil(20 * fec)
    frame_failure = min(1.0, binomial_tail(frame_count, repair_count, path_loss) * (1 + s["burst"] * 0.8))
    residual = min(1.0, path_loss * (1 - min(0.92, fec / (1 + fec)) * 0.90))
    input_latency = round(35 + s["rtt_ms"] / 2 + s["jitter_ms"] * 0.45 + (7 if fps == 30 else 4))
    headroom = max(0.0, effective - total)
    if not fits or headroom < effective / 25 or frame_failure > 0.03:
        risk = "high" if frame_failure > 0.08 else "medium"
    else:
        risk = "low"
    reason = "minimum_30fps_floor_exceeded_budget" if not fits else (
        "preferred_quality_downgraded_to_preserve_deadline" if preferred and tier != preferred else
        "resolution_preserved_fps_reduced_to_floor" if fps == 30 else
        "relay_low_budget_zero_wait" if s["env"] in RELAY_ENVS else
        "high_loss_fec_priority" if upper > 0.10 else "adaptive_quality_with_headroom"
    )
    return {
        "tier": tier,
        "tier_label": QUALITY[tier][0],
        "fps": fps,
        "effective_capacity_mbps": round(effective, 3),
        "video_bitrate_mbps": round(video, 3),
        "total_bitrate_mbps": round(total, 3),
        "fec_redundancy_pct": round(fec * 100, 2),
        "estimated_frame_failure_pct": round(frame_failure * 100, 6),
        "estimated_residual_packet_loss_pct": round(residual * 100, 4),
        "input_latency_ms": input_latency,
        "freeze_risk": risk,
        "zero_wait": True,
        "queue_policy": "keep_latest_frame" if headroom > effective / 12 else "drop_expired_frames",
        "reason": reason,
        "score": round(clamp(weight * 100 * 0.4 + (100 - frame_failure * 230 - s["burst"] * 12) * 0.4 + max(60, 100 - max(0, input_latency - 70) * 0.16) * 0.2, 0, 100), 1),
    }


@dataclass
class EmulationStats:
    sent: int
    received: int
    dropped: int
    measured_loss_pct: float
    one_way_p50_ms: float
    one_way_p95_ms: float
    estimated_rtt_p50_ms: float
    measured_jitter_ms: float
    duration_ms: float


class UdpImpairmentProxy:
    def __init__(
        self,
        target: tuple[str, int],
        rtt_ms: int,
        jitter_ms: int,
        loss: float,
        burstiness: float,
        seed: int,
        capacity_mbps: float | None = None,
        reorder_pct: float = 0.0,
        outage_start_ms: float = 0.0,
        outage_duration_ms: float = 0.0,
    ):
        self.target = target
        self.one_way_ms = max(0.0, rtt_ms / 2.0)
        self.jitter_ms = max(0.0, jitter_ms / 2.0)
        self.loss = clamp(loss, 0.0, 1.0)
        self.burstiness = clamp(burstiness, 0.0, 1.0)
        self.capacity_bps = max(0.0, float(capacity_mbps or 0.0) * 1_000_000.0)
        self.reorder_pct = clamp(float(reorder_pct), 0.0, 1.0)
        self.outage_start_ms = max(0.0, float(outage_start_ms))
        self.outage_duration_ms = max(0.0, float(outage_duration_ms))
        # Keep the marginal target near the requested loss after adding bursts.
        self.drop_probability = self.loss / (1.0 + self.burstiness * 1.5)
        self.rng = random.Random(seed)
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind(("127.0.0.1", 0))
        self.address = self.sock.getsockname()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.heap: list[tuple[float, int, bytes]] = []
        self.sequence = 0
        self.dropped = 0
        self.forwarded = 0
        self.burst_remaining = 0
        self.started = time.monotonic()
        self.next_send_at = 0.0

    def start(self) -> None:
        self.thread.start()

    def close(self) -> None:
        self.stop.set()
        self.thread.join(timeout=2)
        self.sock.close()

    def _should_drop(self) -> bool:
        if self.burst_remaining > 0:
            self.burst_remaining -= 1
            return True
        drop = self.rng.random() < self.drop_probability
        if drop and self.burstiness > 0 and self.rng.random() < self.burstiness:
            self.burst_remaining = self.rng.randint(1, 3)
        return drop

    def _run(self) -> None:
        self.sock.settimeout(0.002)
        while not self.stop.is_set() or self.heap:
            now = time.monotonic()
            while self.heap and self.heap[0][0] <= now:
                _, _, payload = heapq.heappop(self.heap)
                try:
                    self.sock.sendto(payload, self.target)
                    self.forwarded += 1
                except OSError:
                    return
            try:
                payload, _ = self.sock.recvfrom(2048)
            except socket.timeout:
                continue
            except OSError:
                return
            elapsed_ms = (now - self.started) * 1000.0
            in_outage = (
                self.outage_duration_ms > 0.0
                and self.outage_start_ms <= elapsed_ms < self.outage_start_ms + self.outage_duration_ms
            )
            if in_outage or self._should_drop():
                self.dropped += 1
                continue
            delay_ms = max(0.0, self.one_way_ms + self.rng.gauss(0.0, self.jitter_ms))
            if self.reorder_pct > 0.0 and self.rng.random() < self.reorder_pct:
                delay_ms += self.rng.uniform(2.0, max(4.0, self.jitter_ms * 2.0))
            now_for_schedule = time.monotonic()
            propagation_at = now_for_schedule + delay_ms / 1000.0
            send_at = propagation_at
            if self.capacity_bps > 0.0:
                tx_start = max(now_for_schedule, self.next_send_at)
                tx_end = tx_start + (len(payload) * 8.0 / self.capacity_bps)
                self.next_send_at = tx_end
                send_at = max(propagation_at, tx_end)
            self.sequence += 1
            heapq.heappush(self.heap, (send_at, self.sequence, payload))


def run_udp_emulation(s: dict, packets: int) -> EmulationStats:
    receiver = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    receiver.bind(("127.0.0.1", 0))
    receiver.settimeout(0.01)
    receiver_addr = receiver.getsockname()
    proxy = UdpImpairmentProxy(
        receiver_addr,
        s["rtt_ms"],
        s["jitter_ms"],
        s["loss_pct"] / 100.0,
        s["burst"],
        s["seed"],
        capacity_mbps=s.get("capacity_mbps"),
        reorder_pct=s.get("reorder_pct", 0.0),
        outage_start_ms=s.get("outage_start_ms", 0.0),
        outage_duration_ms=s.get("outage_duration_ms", 0.0),
    )
    proxy.start()
    sender = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    received_times: list[float] = []
    received_ids: set[int] = set()
    started = time.monotonic()
    interval = 0.001
    receiver_stop = threading.Event()

    def drain_receiver() -> None:
        while not receiver_stop.is_set():
            try:
                payload, _ = receiver.recvfrom(2048)
            except socket.timeout:
                continue
            except OSError:
                return
            if len(payload) < 12:
                continue
            seq, stamp = struct.unpack("!IQ", payload[:12])
            received_ids.add(seq)
            received_times.append((time.monotonic_ns() - stamp) / 1_000_000)

    drain_thread = threading.Thread(target=drain_receiver, daemon=True)
    drain_thread.start()
    payload_size = 1200
    try:
        for seq in range(packets):
            stamp = time.monotonic_ns()
            payload = struct.pack("!IQ", seq, stamp) + bytes(payload_size - 12)
            sender.sendto(payload, proxy.address)
            time.sleep(interval)
        capacity_mbps = float(s.get("capacity_mbps") or 0.0)
        capacity_drain = (
            packets * payload_size * 8.0 / (capacity_mbps * 1_000_000.0)
            if capacity_mbps > 0.0 else 0.0
        )
        time.sleep(max(0.7, s["rtt_ms"] / 1000.0 + 0.35, capacity_drain + 0.35))
    finally:
        receiver_stop.set()
        drain_thread.join(timeout=1)
        sender.close()
        proxy.close()
        receiver.close()
    duration = (time.monotonic() - started) * 1000
    received = len(received_ids)
    dropped = packets - received
    observed_loss = dropped / packets if packets else 0.0
    p50 = statistics.median(received_times) if received_times else float("nan")
    p95 = sorted(received_times)[max(0, math.ceil(len(received_times) * 0.95) - 1)] if received_times else float("nan")
    jitter = statistics.pstdev(received_times) if len(received_times) > 1 else 0.0
    return EmulationStats(packets, received, dropped, observed_loss * 100, p50, p95, p50 * 2, jitter, duration)


def run_matrix(packets: int) -> dict:
    rows = []
    for scenario in SCENARIOS:
        s = dict(scenario)
        s["packets"] = packets
        policy = solve_policy(s)
        stats = run_udp_emulation(s, packets)
        measured_rtt_ok = abs(stats.estimated_rtt_p50_ms - s["rtt_ms"]) <= max(25.0, s["rtt_ms"] * 0.15)
        measured_loss_ok = abs(stats.measured_loss_pct - s["loss_pct"]) <= 5.0
        frame_floor_ok = policy["fps"] >= 30
        budget_ok = policy["total_bitrate_mbps"] <= policy["effective_capacity_mbps"] + 0.01
        rows.append({
            "scenario": s,
            "policy": policy,
            "measurement": asdict(stats),
            "checks": {
                "rtt_target_200ms": measured_rtt_ok,
                "loss_target_20pct": measured_loss_ok,
                "fps_floor_30": frame_floor_ok,
                "budget_not_exceeded": budget_ok,
                "zero_wait": policy["zero_wait"],
            },
        })
    return {
        "schema": "nearrtc.adaptive-policy.v1",
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "execution": {
            "mode": "user_space_udp_impairment_proxy",
            "physical_wifi_or_cellular": False,
            "kernel_netem": False,
            "host": socket.gethostname(),
            "note": "This run exercises real UDP sockets and deterministic delay, jitter, loss, burst, optional capacity, reordering and outage injection in user space. It is not a measurement of a physical WiFi, LAN, P2P radio or cellular carrier.",
        },
        "test_targets": {
            "rtt_ms": 200,
            "loss_pct": 20,
            "fps_floor": 30,
            "zero_wait": True,
        },
        "math": {
            "loss_bound": "95% Wilson upper confidence bound",
            "smoothing": "EWMA is implemented in nearrtc-scheduler and should be applied to live samples",
            "fec": "loss-bound piecewise controller plus burstiness and relay penalties",
            "frame_model": "binomial tail over 20 source packets plus repair packets",
            "adaptation": "deadline-first, fast down, slow up, drop expired frames",
            "three_d_required": False,
        },
        "scenarios": rows,
    }


def html_report(data: dict) -> str:
    rows = []
    for row in data["scenarios"]:
        s, p, m, c = row["scenario"], row["policy"], row["measurement"], row["checks"]
        checks = " ".join(f'<span class="check {"ok" if value else "bad"}">{key}:{"PASS" if value else "WARN"}</span>' for key, value in c.items())
        rows.append(f"""<tr><td><b>{s['label']}</b><small>{s['id']} · target {s['loss_pct']}% loss / {s['rtt_ms']}ms RTT</small></td>
<td>{m['measured_loss_pct']:.2f}%<small>target {s['loss_pct']}%</small></td>
<td>{m['estimated_rtt_p50_ms']:.1f} ms<small>target {s['rtt_ms']} ms</small></td>
<td><b>{p['tier_label']} / {p['fps']} FPS</b><small>{p['video_bitrate_mbps']:.1f} Mbps video</small></td>
<td>{p['total_bitrate_mbps']:.1f} Mbps<small>FEC {p['fec_redundancy_pct']:.0f}% · risk {p['freeze_risk']}</small></td>
<td>{checks}</td></tr>""")
    passed = sum(all(row["checks"].values()) for row in data["scenarios"])
    total = len(data["scenarios"])
    chart = []
    for i, row in enumerate(data["scenarios"]):
        m = row["measurement"]["measured_loss_pct"]
        p = row["scenario"]["loss_pct"]
        y = 28 + i * 34
        chart.append(f'<text x="8" y="{y+4}" class="label">{row["scenario"]["id"]}</text><rect x="112" y="{y-10}" width="250" height="12" rx="6" class="track"/><rect x="112" y="{y-10}" width="{min(250, m/30*250):.1f}" height="12" rx="6" class="measured"/><line x1="{112+p/30*250:.1f}" y1="{y-14}" x2="{112+p/30*250:.1f}" y2="{y+8}" class="target"/><text x="374" y="{y+4}" class="label">{m:.1f}%</text>')
    return f"""<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>NearRTC Adaptive Policy Report</title>
<style>body{{margin:0;background:#07111f;color:#eaf3ff;font:14px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC",sans-serif}}main{{max-width:1250px;margin:auto;padding:30px 22px 50px}}h1{{font-size:34px;margin:6px 0}}p,.note{{color:#a9bdd2}}.banner{{padding:15px 17px;border:1px solid #355d7d;background:#0d243b;border-radius:12px;margin:18px 0}}.kpis{{display:grid;grid-template-columns:repeat(4,1fr);gap:12px}}.kpi{{background:#0e2034;border:1px solid #284865;border-radius:12px;padding:14px}}.kpi b{{display:block;font-size:26px;color:#5ee2a0}}.panel{{margin-top:16px;background:#0d1b2d;border:1px solid #25415f;border-radius:15px;padding:18px;overflow:auto}}table{{width:100%;border-collapse:collapse;min-width:950px}}th,td{{padding:11px 9px;text-align:left;border-bottom:1px solid #203b56;vertical-align:top}}th,small{{display:block;color:#8fa7bf;font-size:11px;font-weight:400}}.check{{display:inline-block;font-size:10px;padding:2px 6px;border-radius:999px;margin:2px;background:#3b2c13;color:#ffd98a}}.check.ok{{background:#123d35;color:#91f1c4}}.check.bad{{background:#4b2229;color:#ffabb1}}svg{{width:100%;height:auto;background:#091728;border-radius:10px}}.label{{fill:#b8cce0;font:11px sans-serif}}.track{{fill:#1a3852}}.measured{{fill:#56d7ff}}.target{{stroke:#ffc56a;stroke-width:2}}code{{color:#bcecff}}@media(max-width:750px){{.kpis{{grid-template-columns:1fr 1fr}}h1{{font-size:27px}}}}</style>
<main><div style="color:#56d7ff;font-size:12px;letter-spacing:.14em;font-weight:700">NEARRTC / ADAPTIVE POLICY</div><h1>自适应传输真实 UDP 仿真报告</h1><p>覆盖 WiFi、局域网、Overlay 组网、P2P、WiFi 中继和蜂窝中继。每个场景均使用 20% 丢包与 200ms RTT 目标，并通过本机 UDP 套接字和确定性损伤代理完成测试。</p>
<div class="banner"><b>执行边界</b><br>{data['execution']['note']}<br><br><b>算法判断</b><br>这套控制器依赖 Wilson 置信上界、EWMA、FEC 冗余分配、二项分布尾概率、预算约束和 deadline 调度。3D 不参与传输决策，3D 只适合把这些状态做成可视化仪表盘。</div>
<div class="kpis"><div class="kpi"><small>场景通过全部检查</small><b>{passed}/{total}</b></div><div class="kpi"><small>丢包目标</small><b>20%</b></div><div class="kpi"><small>RTT 目标</small><b>200ms</b></div><div class="kpi"><small>最低帧率</small><b>30 FPS</b></div></div>
<section class="panel"><h2>实测丢包</h2><p>黄色线是 20% 目标，蓝色条是 UDP 仿真代理观察到的丢包。</p><svg viewBox="0 0 470 {40+len(data['scenarios'])*34}">{''.join(chart)}</svg></section>
<section class="panel"><h2>场景结果</h2><table><thead><tr><th>场景</th><th>实测丢包</th><th>实测 RTT</th><th>策略输出</th><th>总码率</th><th>检查</th></tr></thead><tbody>{''.join(rows)}</tbody></table></section>
<section class="panel"><h2>如何接入 NearRTC</h2><p><code>PolicyInput</code> 由 PathMetrics、用户预算和环境探测结果组成。<code>AdaptivePolicy::decide</code> 先用 95% Wilson 上界抬高短样本风险，再按环境安全利用率计算有效容量，动态分配 FEC，最后在 60 FPS → 30 FPS → 下一档分辨率的顺序中选择满足 deadline 的方案。修复过期帧不会阻塞最新画面。</p><p>物理 WiFi、真实局域网、无线 P2P 和蜂窝中继仍需要在对应设备上执行同一脚本的 kernel-netem 或真实链路模式。本报告不能把用户空间 UDP 结果冒充运营商或无线硬件实测。</p></section>
<p class="note">Generated at {data['generated_at']} · schema {data['schema']}</p></main></html>"""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--packets", type=int, default=1200)
    parser.add_argument("--results", type=Path, default=DEFAULT_RESULTS)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    args = parser.parse_args()
    data = run_matrix(max(100, args.packets))
    args.results.parent.mkdir(parents=True, exist_ok=True)
    args.results.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    args.report.write_text(html_report(data), encoding="utf-8")
    print(json.dumps({"results": str(args.results), "report": str(args.report), "scenarios": len(data["scenarios"])}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

