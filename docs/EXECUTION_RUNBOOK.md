# NearRTC Adaptive Transport Execution Runbook

This is the handoff document for GLN 5.4 and GLN 5.3 Flash. It fixes the campaign manifest, random seeds, output layout and acceptance gates so repeated runs remain comparable.

## 1. Roles

| Role | Responsibility | Allowed changes |
|---|---|---|
| GLN 5.4 campaign owner/reviewer | Select campaign, verify machine and link, inspect anomalies, review thresholds, sign report | May create a new campaign version, but must use a new campaign ID |
| GLN 5.3 Flash repetition worker | Run the checked-in manifest and seeds, collect raw data, retry infrastructure failures | Must not change thresholds, scenario parameters or acceptance rules |

If GLN is an internal model or executor name, the names can be replaced. The responsibilities and file format stay the same.

## 2. Definition of done

A signed campaign must contain:

- commit SHA, NearRTC version and script SHA256
- the original campaign manifest
- host, kernel, NIC, MTU, qdisc, CPU and memory information
- metrics.jsonl, events.jsonl and summary.json
- report.html and a filled checklist.md
- an execution label on every result: model_only, user_space_udp_emulation, kernel_netem or physical_link
- a GLN 5.4 conclusion of PASS, CONDITIONAL or FAIL

Screenshots, average FPS alone, or a statement that the stream felt stable are not sufficient.

## 3. Commands

Run at the repository root.

    python3 network-lab/scripts/run_campaign.py --campaign network-lab/scenarios/adaptive-campaign.json --mode model --runs 3 --output reports/campaign/first-smoke

Engineering repetition uses the same rules.

    python3 network-lab/scripts/run_campaign.py --campaign network-lab/scenarios/adaptive-campaign.json --mode udp --runs 10 --output reports/campaign/engineering

Release candidates run on each target device.

    bash network-lab/scripts/check-host.sh
    python3 network-lab/scripts/run_campaign.py --campaign network-lab/scenarios/adaptive-campaign.json --mode udp --runs 30 --output reports/campaign/release-device-id

Model mode is deterministic and CI-safe. UDP mode uses real local UDP sockets and a user-space impairment proxy. Physical WiFi, LAN, P2P and cellular links must be run on the corresponding hardware and labeled physical_link. The script must not present user-space emulation as a physical measurement.

## 4. GLN 5.3 Flash repetition procedure

1. Check out the commit SHA specified by the PR.
2. Copy the campaign manifest without editing the original.
3. Run check-host.sh and save its output in the campaign directory.
4. Run model mode with 3 runs to validate the script and report format.
5. Run UDP mode with 10 runs for engineering tuning.
6. Run 30 runs on every real link, or use a physical-link runner that emits the same JSON schema.
7. If a run fails, rerun only infrastructure failures. Keep policy failures and their raw data.
8. Give the complete output directory to GLN 5.4. GLN 5.3 Flash does not alter thresholds or declare release readiness.

## 5. GLN 5.4 review order

1. Verify commit, manifest, script hashes and host information.
2. Verify baseline, 20 percent loss and 200 ms RTT, bandwidth transitions, path failure and recovery.
3. Check that metrics.jsonl and summary.json counts agree.
4. Check for old-frame waiting, unbounded queues or adaptation flapping.
5. Check original, user-selected lower tiers and automatic mode against their separate rules.
6. Check that relay budgets are more conservative and overlay paths are treated as Internet paths.
7. Separate physical and emulated conclusions.
8. Complete docs/ACCEPTANCE_CHECKLIST.md.

## 6. Test phases

### Phase A: clean baseline

Run all seven link classes with zero or low loss and stable bandwidth. Confirm codec, path discovery, report fields and frame-rate collection.

### Phase B: core weak network

Run all seven link classes at 20 percent loss and 200 ms RTT. Also run 15 and 10 percent to locate FEC and downgrade boundaries.

### Phase C: correlated loss and sudden changes

Add burst loss, jitter, short outages, reordering, 10 to 20 percent loss jumps and 35 to 8 Mbps bandwidth drops. Focus on fast downgrade, expired-frame dropping and stable recovery.

### Phase D: path events

Cover Direct to Relay, Relay to Direct, primary path failure, recovery dwell, shared bottleneck and asymmetric uplink/downlink. Never add shared-bottleneck capacities as if they were independent.

### Phase E: long stability

Engineering gate is at least 30 minutes. Release candidate gate is at least 3 hours. Collect CPU, memory, queue length, FEC, frame rate, freezes and path switches.

## 7. Hard acceptance gates

- Build, format and script self-check pass.
- Identical commit, manifest and seed produce reproducible policy output.
- Display frame rate stays at or above 30 FPS. If the physical link cannot provide it, the result is an explicit FAIL.
- zero_wait is true. An old-frame repair cannot block a newer frame.
- Expired frames are dropped and the queue is bounded.
- The 20 percent loss and 200 ms RTT target is within the report tolerance.
- Total bitrate does not exceed the user budget. More than 2 percent over budget is FAIL.
- On degradation, resolution or bitrate is reduced before going below 30 FPS.
- Original mode can downgrade and must recover only after a stable dwell window.
- A user-selected lower tier is not downgraded without a recorded reason.
- WiFi, real LAN and direct P2P may use capacity more aggressively. Relays stay conservative.
- Model, emulated and physical results are reported separately.

## 8. Output layout

    reports/campaign/campaign-id/
      manifest.json
      metrics.jsonl
      events.jsonl
      summary.json
      report.html
      checklist.md
      raw/
        sender.log
        receiver.log
        impairment.log
        host-check.txt

Each metrics record should include scenario_id, run_id, environment, capacity_mbps, budget_mbps, loss_pct, rtt_ms, jitter_ms, fps, resolution, video_bitrate_mbps, total_bitrate_mbps, fec_redundancy_pct, deadline_misses, freeze_count_over_100ms, queue_max_frames, path_transitions, first_motion_ms, final_restore_ms, zero_wait and execution_class.

## 9. Physical validation boundary

A user-space UDP proxy validates the controller, impairment injection, statistics and report pipeline. It cannot prove that a specific carrier, router, radio chip or relay node will produce the same result. Physical validation requires the actual device and link, or a privileged Linux tc netem namespace, with host-check, topology and raw logs retained.

Automatic detection and adaptation after a user receives the device is the product goal. It can be called release-ready only after the physical link matrix passes. CI emulation alone cannot establish that claim.


## 10. 参数扫描和容量边界

在需要一次性检查更多阈值时，先跑确定性的模型扫描：

    python3 network-lab/scripts/run_campaign.py --campaign network-lab/scenarios/adaptive-campaign.json --mode model --runs 3 --include-sweep --output reports/campaign/model-sweep

该选项会对七类链路分别扫描 0、1、5、10、15、20、30 percent loss，20、80、200、300、500 ms RTT，以及 8、35、100、200、300 Mbps capacity。它还会展开 manifest 中的 clean、degraded、recovering phase。

8 Mbps 这类低容量场景可能无法同时承载 30 FPS、目标画质和 FEC。报告会把这种结果标成 BOUNDARY，保留失败的预算检查，不把它伪装成 PASS。只有没有硬失败且没有未决边界的报告才会将 release_ready 设为 true。
