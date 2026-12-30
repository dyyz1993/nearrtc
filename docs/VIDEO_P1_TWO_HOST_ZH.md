# P1 两机逐帧时间线：实现与回环验证

[设计](plans/2026-12-30-p1-two-host-timeline-design.md) · [脚本](../network-lab/video/multihost/README.md) · [交接单](VIDEO_HANDOFF_ZH.md)

2026-12-30。交接单 §6 的 P1：把 Chromium 显示统计接到远端接收器，接入同源 TailRemote 对照，每帧保留采集 ID、编码完成、完整收包、解码、跳过、实际显示与像素变化时间。本文记录实现、同一台机器上两个进程的回环验证结果，以及跨机状态。

## 1. 结论

1. **测量链路打通。** `bench_viewer.py`（B：目录、TURN、rx worker、Chromium）与 `bench_sender.py`（A：`settle_bench` 编码循环、tx worker 或 TailRemote host）经一条 JSON 行控制通道协商一轮试验；合并结果与单机 trial JSON 同 schema，`analyze_gaps.py` 直接可读。三个模式各跑一轮，每帧六类时间戳齐全。
2. **钟差探测在已知真值下正确。** 同机两进程的 θ 真值为 0；实测 latest / replay / tail 三轮 θ = 0.022 / −0.001 / 0.015 ms，漂移 −0.05 / 0.16 / −0.7 ppm，误差上界 0.32 / 0.22 / 0.31 ms（minRTT 0.15–0.16 ms）。交接单要求的「先记录钟差、漂移与误差范围」在单机这一层成立。
3. **回程仍走 TURN/TCP 最后一跳。** 接收端 worker 的回包经本机转发口、TURN/TCP 客户端、turnserver 送到发送端；目录对 viewer 的应答改写成转发口地址（角色编码：1 = 发送端，0 = 接收端）。前 6 次运行中该改写条件写反，回包曾直连发送端（tx 日志出现 `peer_validated`），第 7 次起修正。
4. **跨机尚未验证。** 分配的 B 端 nearo-webrtc-1 在时段内一直不可达（Tailscale 控制面对该节点不同步，舰队确认），到 19:30 仍未恢复；跨机数字留待补测，见第 5 节。

## 2. 回环数据（一台机器、两个进程，`moving` 时间表 20 s，seed 91）

| 模式 | 发送 | 收包 | 解码 | 上屏 | 变化 | θ ms | 漂移 ppm | minRTT | 误差 | 编码→收包 p50/p95 | 收包→解码 | 解码→上屏 | 编码→上屏 | 最旧画面 | ≥150 ms 空档 | NACK | 文字 SSIM |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|---|---|---:|---:|---:|---:|
| latest | 598 | 599 | 599 | 599 | 597 | 0.022 | −0.05 | 0.163 | 0.317 | 0.3 / 1.6 | 3.0 / 11.8 | 22.7 / 30.6 | 26.3 / 39.4 | 106 | 0 | 0 | 0.9623 |
| replay | 597 | 598 | 598 | 598 | 596 | −0.001 | 0.16 | 0.145 | 0.219 | 0.3 / 0.5 | 3.0 / 5.2 | 27.4 / 28.8 | 30.9 / 33.1 | 111 | 0 | 1 | 0.9635 |
| tail | 598 | — | — | 598 | 592 | 0.015 | −0.7 | 0.149 | 0.311 | — | — | — | 3.7 / 19.4 | 44 | 0 | — | 0.5735 |

单位：时间戳段为 ms，RTT / 误差为 ms。「发送」不含第 0 帧，收包 / 解码 / 上屏含第 0 帧，所以多 1；逐帧核对收包集合与发送集合完全相同。每个模式开头编码器都跳过了第 2 帧（首个 IDR 占时；replay 还跳过第 6 帧），与单机一致。TailRemote 没有 Python 侧的收包 / 解码时间戳，只有页面读到的上屏时间。replay 唯一的 NACK 发生在第 20.04 s，是末帧之后接收端按空档计时发出的请求（单机 smoke 末尾同样有），不是丢包修复。

解读：

- 三轮都没有 ≥150 ms 的解码或上屏空档，最长上屏间隔 67–133 ms；回环路径没有丢包，这不是性能结论，只证明链路各段都有数、数量对得上（发送 = 收包 = 解码 = 上屏，差 1 帧为上述跳过）。
- NearRTC 的解码→上屏 23–27 ms 是 `paced` 显示模式按显示刷新节拍写帧的固定代价，与单机基线相同；TailRemote 走 WebRTC 低延迟路径，编码→上屏 p50 仅 3.7 ms，但文字 SSIM 0.57（历史基线 0.55）。
- 页面 `dropped=1`（Chromium 丢弃一帧）和 `invalid=1`（一次无效 VideoFrame 读取）三轮都有，来自 Chromium 侧，单机基线同样存在。

## 3. 实现要点与踩到的坑

- **控制通道**（`bench_channel.py`）：请求 / 应答 / 通知共用一条 TCP；处理器以任务运行，否则 viewer 的 `hello` 在等 TailRemote offer 应答时会把自己的读循环占死（应答要等 hello 超时后才被读到，表现为「offer 总在 hello 失败瞬间应答」）。远端处理器失败时 `request()` 抛 `ChannelError`，不再静默返回。读行上限 64 MiB：`stop` 的应答带整轮数据（约 70 KB），默认 64 KiB 会把通道关掉。
- **钟差**（`merge_bench.py`）：`start` 前 1 s 起每 200 ms 一次四时间戳探测；取 RTT ≤ minRTT + max(1 ms, minRTT/10) 的样本最小二乘拟合 θ(t)；`error_ms = minRTT/2 + 极差/2`。合成样本单测：LAN 型路径（RTT 0.3 ms、单边不对称 0.18 ms）θ 误差 < 0.3 ms、漂移误差 < 1 ppm；DERP 型路径（RTT 84 ms、抖动 3 ms、单边 10 ms）θ 误差 < 1.5 ms、误差上界 ≥ 40 ms。
- **目录改写**：`Forwarder(Directory)` 只在 viewer（role 0）注册时把 host 条目的地址改成转发口；host 注册时拿到的是 viewer 的 TURN 中继地址，媒体由此经 turnserver 到达 rx worker。
- **TailRemote 跨机**：offer 经控制通道送到 A 的 `Host.answer`，候选地址改写成 A 的地址；`mobility_tail.c` 读 `TAILRTC_BIND` 决定 host 绑定地址（未设置时仍是 127.0.0.1，单机 harness 行为不变）。
- **路径默认值**：`bench.sh` 的素材 / 上游仓库默认指向 `smoke.sh` 的实际布局 `$WORK_DIR/lab/...`。

## 4. 与单机 harness 的差异（读数时要知道）

- 没有整形器：`injected` 为空、`lost` / `transport` 为 null、`overflow` 为 0；`--network moving` 只套用源时间表（20 s 运动、断流窗口写进 `desktop.windows`），**不模拟断流**。`score_replay.py` 会拒绝这些文件，这是有意的。
- `wire` 来自 A 上接口计数器差值减空闲速率（`--iface`），回环未指定时为 `[0, 0]`；它统计的是接口字节，与单机 `Link` 的「载荷 + 28 字节」口径不同，只能同轮相对比较。
- viewer 的 `PauseTrial` 只用于页面旗标（`install()`）和参考帧，不编码；TailRemote 模式下用 `settle` 臂的旗标（参考帧 + 保留末帧），与单机 tail 一致。

## 5. 跨机状态

分配的 B 端 nearo-webrtc-1（100.74.205.8，到 nearrtc-1 走 DERP）从 17:29 起一直 SOCKS 不可达；舰队 17:39 核查为 Tailscale 控制面对该节点不同步（双方进程都活着，互相看不见），舰队没有合格的第二台 Linux（其余候选内存可用仅 4 GB 或为生产验收机）。跨机一轮（latest / replay / tail 各一次，记录 θ、漂移、误差）待 B 恢复后补：命令已就位（`p1setup.sh viewer` / `p1host.sh viewer|sender`），DERP 路径上误差上界预计约 RTT/2 ≈ 40 ms，小于该值的跨机差值按交接单标为「无法区分」。

## 6. 证据

本机 `~/.agents/projects/nearrtc/video-p0-1230/A-nearrtc-1/lab/p1/loop8/`：三轮合并 JSON、原始两半（`raw/`）、viewer 追踪日志、`analyze_gaps.py` 输出、各步 rc。同机单机 smoke 对照（seed 103，latest / replay / tail）在本分支上通过，说明单机 harness 行为未变。
