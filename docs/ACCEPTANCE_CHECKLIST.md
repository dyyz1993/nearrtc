# NearRTC Adaptive Transport Acceptance Checklist

Owner:
Date:
Commit SHA:
Campaign ID:
Executor: GLN 5.3 Flash / GLN 5.4
Conclusion: PASS / CONDITIONAL / FAIL

## A. Identity and reproducibility

- [ ] commit SHA matches the PR version
- [ ] original campaign manifest is archived
- [ ] script SHA256, Python version and dependencies are archived
- [ ] host, kernel, NIC, MTU, qdisc, CPU and memory are archived
- [ ] fixed-seed reruns are explainable and failed infrastructure runs do not overwrite originals
- [ ] metrics.jsonl, events.jsonl and summary.json counts agree

## B. Link coverage

Run baseline and extreme for each item.

- [ ] home WiFi
- [ ] phone hotspot WiFi
- [ ] real LAN
- [ ] overlay LAN
- [ ] WiFi P2P direct
- [ ] WiFi relay
- [ ] cellular relay
- [ ] Direct to Relay transition
- [ ] Relay to Direct recovery
- [ ] primary path failure and backup takeover
- [ ] multipath shared bottleneck
- [ ] asymmetric uplink and downlink

## C. Impairment coverage

- [ ] 0, 1, 5, 10, 15, 20 and 30 percent loss
- [ ] 20, 80, 200, 300 and 500 ms RTT
- [ ] 8, 35, 100, 200 and 300 Mbps caps
- [ ] 35 to 8 Mbps drop
- [ ] 8 to 35 Mbps recovery
- [ ] 100 to 8 Mbps drop
- [ ] linear bandwidth ramp
- [ ] burst or correlated loss
- [ ] jitter
- [ ] reordering
- [ ] short outage
- [ ] asymmetric uplink and downlink impairment

## D. Policy behavior

- [ ] 20 percent loss and 200 ms RTT keeps the 30 FPS floor target
- [ ] degradation first reduces resolution or bitrate
- [ ] original mode may downgrade and records the reason
- [ ] selected 2K, 1080p or 720p is not downgraded without a reason
- [ ] 60 FPS is preferred when the budget allows it
- [ ] physical inability to reach 30 FPS is an explicit FAIL
- [ ] FEC changes with the Wilson upper bound, EWMA, burstiness and relay cost
- [ ] FEC does not grow without a cap and create congestion
- [ ] relay uses conservative effective capacity and budget
- [ ] overlay is handled as an Internet path
- [ ] provider name is evidence, not a hard-coded quality verdict
- [ ] old-frame recovery never blocks a new frame
- [ ] zero_wait is true
- [ ] queue is bounded and expired frames are dropped
- [ ] recovery uses a dwell window and does not flap
- [ ] shared bottleneck capacity is not simply added
- [ ] path failure reaches an available path

## E. Picture and interaction

- [ ] display FPS, encoder FPS and sender FPS are recorded separately
- [ ] freeze count over 100 ms is recorded
- [ ] first_motion is recorded
- [ ] final_restore is recorded
- [ ] input has priority over bulk video
- [ ] high RTT has local cursor prediction or local feedback
- [ ] quality recovery does not wait for old frames
- [ ] damaged regions can be refreshed later

## F. Report quality

- [ ] report distinguishes model, user-space UDP, kernel-netem and physical
- [ ] HTML values match JSON values
- [ ] every failure has raw logs and a reproduction command
- [ ] report contains mean, P50, P95, maximum and confidence bounds
- [ ] report contains FEC, bitrate, queue, CPU, memory and switch counts
- [ ] report contains total bandwidth and budget utilization
- [ ] report does not treat a 3D graphic as algorithm evidence
- [ ] GLN 5.4 reviewed all failures and boundary cases

## G. Release sign-off

- [ ] all hard gates pass
- [ ] physical link matrix is complete
- [ ] 20 percent loss has acceptable visual continuity
- [ ] zero stalls caused by waiting for old-frame repair
- [ ] report is archived and can be rerun by GLN 5.3 Flash
- [ ] GLN 5.4 signed release-ready

Notes:

Signature:

