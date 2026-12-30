# P1 两机逐帧时间线：实现、回环与跨机验证

[设计](plans/2026-12-30-p1-two-host-timeline-design.md) · [脚本](../network-lab/video/multihost/README.md) · [交接单](VIDEO_HANDOFF_ZH.md)

2026-12-30。交接单 §6 的 P1：把 Chromium 显示统计接到远端接收器，接入同源 TailRemote 对照，每帧保留采集 ID、编码完成、完整收包、解码、跳过、实际显示与像素变化时间。本文记录实现、同一台机器上两个进程的回环验证，以及 Linux ↔ macOS 的跨机结果。

## 1. 结论

1. **测量链路打通。** `bench_viewer.py`（B：目录、TURN、rx worker、Chromium）与 `bench_sender.py`（A：`settle_bench` 编码循环、tx worker 或 TailRemote host）经一条 JSON 行控制通道协商一轮试验；合并结果与单机 trial JSON 同 schema，`analyze_gaps.py` 直接可读。三个模式各跑一轮，每帧六类时间戳齐全。
2. **钟差探测在已知真值下正确。** 同机两进程的 θ 真值为 0；实测 latest / replay / tail 三轮 θ = 0.022 / −0.001 / 0.015 ms，漂移 −0.05 / 0.16 / −0.7 ppm，误差上界 0.32 / 0.22 / 0.31 ms（minRTT 0.15–0.16 ms）。交接单要求的「先记录钟差、漂移与误差范围」在单机这一层成立。
3. **回程仍走 TURN/TCP 最后一跳。** 接收端 worker 的回包经本机转发口、TURN/TCP 客户端、turnserver 送到发送端；目录对 viewer 的应答改写成转发口地址（角色编码：1 = 发送端，0 = 接收端）。前 6 次运行中该改写条件写反，回包曾直连发送端（tx 日志出现 `peer_validated`），第 7 次起修正。
4. **跨机跑通**（A = nearrtc-1 Linux，B = nearo-mac-2 macOS arm64，Tailscale 只能走 DERP，minRTT 153–155 ms）。Chromium 1234 两轮：latest 发 597 / 598 帧、上屏 598 / 599，没有 ≥150 ms 的上屏空档；钟差误差上界 80–82 ms ≈ RTT/2，与设计一致，小于它的跨机差值标「无法区分」。tail 上屏 552 / 566（发 597），第三轮出现一次 212 ms 空档。
5. **replay 臂在真实路径上进入「快档」。** 第三轮 replay 第 40 个 tick 控制器切到 `recovered` 阶段（容量读数 12000 kbps、码率 4500 kbps），之后 19 s 没有退回；编码载荷 9.41 MB（3.77 Mbps），回环和单机都只有 0.57 MB。上屏 599/599，不比 latest 好。跨机 harness 没有整形器；切档（日志实锤）之前的两次重传突发让接收端采样冲过 1500 kbps 是推断。比较三臂带宽前要先给发送端加 pacing 或上 netem（P2）。
6. **控制通道的大回包在 DERP 上会丢。** `stop` 的应答约 70 KB（Mac → Linux），第三轮三次都没到，第二轮丢了 replay 那次；小消息双向正常，原因未定位。现在两端各写自己那一半原始数据，`merge_bench.py` 离线合并，丢回包只损失自动合并。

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
- **两端各写一半**：`stop` 回包在 DERP 上丢过三次，所以发送端先写 `raw/<name>.sender.json` 再发 `stop`，viewer 先写 `raw/<name>.viewer.json` 再应答；`merge_bench.py <sender> <viewer> <out>` 离线合并，结果与在线合并相同。
- **macOS 做 B 端**：
  - 绑在 127.0.0.1 的套接字不能往本机 Tailscale IP 发包（直接报错），rx worker 改绑回环，turnserver 的 `relay-ip` 用绑定地址。
  - VideoToolbox 解码出来是 NV12，页面探针报 `expected 1080p I420`；Chromium 加 `--disable-gpu --disable-accelerated-video-decode` 改走软解。
  - Playwright 1.62 在 macOS 把浏览器放在 `~/Library/Caches/ms-playwright/chromium-<rev>/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/`。机上若有别的条线装的更新版（这次是 chromium-1255 = Chrome 159），用 `chromium-*` 通配符做 shim 会选错：Chrome 159 那轮上屏 324 / 599、裁掉 275 帧、解码→上屏 p50 116 ms，整轮作废。shim 要写死 Playwright 装的版本号（chromium-1234）。
  - 没有 `setsid`，viewer 靠 `--trials N` 自己退出；`date` 不认 `%N`；brew 的 turnserver 不在非登录 shell 的 PATH 里（`TURN_SERVER=/opt/homebrew/bin/turnserver`）。
  - Playwright 的 `browser.close()` 会吞掉取消：`stop` 处理器先应答再拆试验，否则应答永远发不出去；viewer 退出前要等活动连接关完，否则最后一个回包被截断。
  - 系统盘只有约 14 GB 可用，4K 素材峰值要 10.3 GB：生成时挂磁盘护栏，`focus_source.py` 跑完立刻删 `in.yuv`。
  - 系统时钟是美西时间；合并只用两端互发的时间戳（页面墙钟通过 viewer 的墙钟 / 单调钟对映射），时区不影响。

## 4. 与单机 harness 的差异（读数时要知道）

- 没有整形器：`injected` 为空、`lost` / `transport` 为 null、`overflow` 为 0；`--network moving` 只套用源时间表（20 s 运动、断流窗口写进 `desktop.windows`），**不模拟断流**。`score_replay.py` 会拒绝这些文件，这是有意的。
- **「500 kbps」在跨机时只是编码器基线**，路径本身有多宽带就能发多宽。replay 臂的 `Refinement` 控制器收到两次 ≥1500 kbps 的接收端采样就切到 `recovered` 阶段、码率拉到 `min(4500, 容量 × 0.45)` kbps；单机有 500 kbps 整形器压着（推断：采样因此上不去），所以单机和回环都看不到这个阶段。跨机比较三臂的带宽占用前要先加 pacing 或 netem。
- `wire` 来自 A 上接口计数器差值减空闲速率（`--iface`），窗口是 `start` 到 `stop`（20 s 试验 + 1.5 s 排空 = 21.5 s），回环未指定时为 `[0, 0]`。它统计接口上的全部字节（含 200 ms 一次的探测和同网段的 ssh），与单机 `Link` 的「载荷 + 28 字节」口径不同，只能同轮相对比较。
- 文字 SSIM 跨平台无效：参考图由发送端平台的渲染器画出，与 macOS Chromium 的字体栅格化不同，这一列只在同平台内有意义。
- viewer 的 `PauseTrial` 只用于页面旗标（`install()`）和参考帧，不编码；TailRemote 模式下用 `settle` 臂的旗标（参考帧 + 保留末帧），与单机 tail 一致。

## 5. 跨机数据（A = nearrtc-1 Linux，B = nearo-mac-2 macOS，DERP）

同一 `moving` 时间表、seed 91、20 s；B 端 Chromium 1234（Playwright 1.62）。第 2 轮在线合并，第 3 轮 `stop` 回包丢失、离线合并。第 1 轮 B 端误用 Chrome 159，作废不计（数据保留在证据目录）。

| 模式 | 轮次 | 发送 | 收包 | 解码 | 上屏 | 变化 | 探测样本 | minRTT | 漂移 ppm | 误差 | 编码→收包 p50/p95 | 收包→解码 | 解码→上屏 | 编码→上屏 | 最旧画面 | ≥150 ms 空档 | 线上 kbps（发 / 收） |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---|---|---|---:|---:|---|
| latest | 2 | 597 | 598 | 598 | 598 | 596 | 57 | 153.3 | 25.7 | 80.4 | 78 / 87 | 3 / 4 | 43 / 64 | 124 / 145 | 221 | 0 | 358 / 0 |
| latest | 3 | 598 | 599 | 599 | 599 | 597 | 54 | 154.5 | −1.4 | 79.6 | 79 / 83 | 1 / 4 | 46 / 56 | 127 / 142 | 241 | 0 | 360 / 0 |
| replay | 3 | 598 | 599 | 599 | 599 | 598 | 54 | 154.5 | −2.2 | 82.0 | 87 / 92 | 3 / 6 | 42 / 56 | 130 / 146 | 225 | 0 | 4553 / 0 |
| tail | 2 | 597 | — | — | 552 | 543 | 55 | 153.3 | 28.1 | 80.9 | — | — | — | 127 / 144 | 156 | 0 | 315 / 3.7 |
| tail | 3 | 597 | — | — | 566 | 552 | 54 | 154.5 | −33.8 | 81.1 | — | — | — | 124 / 141 | 212 | 1（212 ms） | 313 / 3.2 |

单位同第 2 节。跨机的 θ 是两台机器单调钟的原点差（这次约 −642 896 s），本身没有物理意义，记在 `clock.offset_ms` 里只为复算；有意义的只有漂移和误差上界。漂移拟合在 23 s 窗口、80 ms 误差下只有几十 ppm 的噪声水平（第 2 轮 +26 ppm、第 3 轮 −1 到 −34 ppm），不能当结论。

解读：

- **接收端本地的时间段是精确的**（同一个钟）：收包→解码 1–6 ms；解码→上屏 p50 43–46 ms，比 Linux 的 23–27 ms 高，是 macOS 无头 Chromium 软解下 `paced` 显示的节拍代价。
- **跨机器的时间段分辨率是 80 ms**：编码→收包 p50 79 ms 与 RTT/2 = 77 ms 相符，但差值落在误差内，按交接单标「无法区分」；编码→上屏 127 ms 同理，只能说与「单程 77 ms + 本地 46 ms」不矛盾。
- **显示连续性是接收端本地结论**：latest 两轮都 598 / 599 上屏、没有 ≥150 ms 空档（最长 86 / 82 ms）；replay 599 / 599，代价是 17 倍的载荷。tail 上屏 552 / 597 和 566 / 597，第三轮有一次 212 ms 空档——回环里 tail 是 598 / 598，所以这是 150 ms 路径上 TailRemote 自己的表现，不是测量链路的问题。
- **replay 的快档**：`desktop.transitions` 记录 `[40, "recovered", 12000, 4500]`，第 0.35 s 和 0.91 s 两次 NACK（第 6、23 帧）触发重传（14 + 13 个包），之后接收端报的采样连续两次 ≥1500 kbps（切档条件，代码实锤；采样是被重传突发顶上去的属推断）；latest 同一轮没有重传，一直停在 `[0, "motion", 500, 245]`。回环 replay 和单机 5 个种子的 replay 臂也都只有 motion 一条记录。
- **`dropped`**：latest / replay 两轮 1–2，tail 2–3（单机基线 1）；跨机 DERP 路径上有零星丢包，TailRemote 丢的帧没有补回来，NearRTC 的 latest / replay 本轮没有因此掉显示。

## 6. 证据

本机 `~/.agents/projects/nearrtc/video-p0-1230/A-nearrtc-1/lab/p1/`：

- `loop8/`：回环三轮合并 JSON、原始两半（`bench/trials/raw/`）、viewer 追踪日志、`analyze_gaps.py` 输出、各步 rc。同机单机 smoke 对照（seed 103，latest / replay / tail）在本分支上通过，说明单机 harness 行为未变。
- `cross12/bench/trials-cross1/`：第 1 轮（Chrome 159，作废），`trials-cross2/`：第 2 轮合并 JSON 与原始两半；`cross12/analyze.log`。
- `cross3/`：第 3 轮 `a/*.sender.json`（发送端半边 + `a/bench-*.log`，能看到三次 `stop` 超时）、`b/*.viewer.json` 与 turnserver 日志（`b/viewer.err`），以及离线合并出的 `moving-500-r1-{latest,replay,tail}.json`。
- 单机 replay 对照：`~/.agents/projects/nearrtc/video-p0-1230/A-nearrtc-1/lab/seeds-109-112/trials/moving-500-r19…r22-replay.json`、`smoke/trials/moving-500-r13-replay.json`（`transitions` 只有 motion）。
