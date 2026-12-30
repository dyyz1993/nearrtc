# P1 设计：两机逐帧时间线（2026-12-30）

交接单 §6 P1：把现有 Chromium 显示统计接到远端接收器，接入同源 TailRemote 对照。要保留的证据是每帧的采集 ID、编码完成、完整收包、解码、跳过、实际显示与像素变化时间。本文是实施前的设计记录；结果另见结果页。

## 1. 问题

单机 harness（`qhd.py trial()`）把发送端、接收端、目录、TURN、浏览器和一个进程内的 `Link` 整形器放在同一个事件循环里，所有时间戳共用 `time.monotonic()`。两机后：

- 时间戳分属两台机器的单调时钟，直接相减没有意义；交接单要求先记录钟差、漂移与误差范围，差值小于误差时标为无法区分。
- `Link` 不存在了，媒体走真实路径；`wire` / `lost` / `injected` 这些由整形器产出的字段没有来源。
- 浏览器侧的 `/api/offer`（TailRemote）由同一进程的 Playwright 路由拦截应答；两机后 offer 要跨机送到发送端。

## 2. 方案

三个新模块放在 `network-lab/video/multihost/`，复用 `settle_bench.PauseTrial`、`resumption.Endpoint` / `Directory`、`qhd.Host` / `Socket`、`mobility.start_turn` 的思路，不改单机 harness 的行为。

| 模块 | 跑在 | 职责 |
|---|---|---|
| `bench_viewer.py` | B（接收 + Chromium） | 目录（带回环转发改写）、TURN、rx worker、浏览器页、`window.log` 采集；输出 B 原始单调时钟时间戳 |
| `bench_sender.py` | A（发送） | `PauseTrial` 编码循环、tx worker（或 TailRemote host）、钟差探测、`start`/`stop` 编排、接口计数；收 B 的结果后合并 |
| `bench_channel.py` | 两端 | 一条 TCP 上的 JSON 行控制通道：请求 / 应答 / 通知，NTP 式四时间戳钟差探测 |
| `merge_bench.py` | 任一 | 钟差拟合、把 B 侧时间戳映射到 A 时钟、输出单机同 schema 的 `<name>.json` + `clock` 节 |

### 控制通道

A 连 B 的控制端口。`hello`（试验配置）→ B 建页、起 rx → `ready` → A 等 tx 就绪 → `start` → A 跑编码循环 → `stop` → B `collect()` 后回 `result`（B 侧原始 JSON）。TailRemote 的 offer：B 的路由处理器把页面 POST 的 offer 作为 `offer` 请求转给 A，A 用 `Host.answer` 应答并把候选地址改写成 A 的地址。

### 钟差

`start` 前 1 s 起每 200 ms 一次探测：A 发 `t1`，B 回 `t2`（收到）/`t3`（发出），A 记 `t4`。偏移 θ = ((t2−t1)+(t3−t4))/2，RTT = (t4−t1)−(t3−t2)。取 RTT ≤ 最小值 + 1 ms 的样本做最小二乘拟合，得到 θ(t) 与漂移；误差上界 = minRTT/2 + 选中样本极差/2（前者是路径不对称的上界）。合并时 B 侧时间戳按 θ(t) 映射到 A 时钟，再减 A 的 `start`。`clock` 节记录样本数、minRTT、偏移、漂移、误差；文档引用跨机差值时必须带这个误差。

页面时间戳是墙钟（`performance.timeOrigin + now`），B 在 `start` 时同时记墙钟与单调钟，先把页面时间戳换成 B 单调钟再映射。

### 媒体路径（与单机一致）

- NearRTC：A 的 tx worker 直接发 UDP 到 B 的 TURN 中继地址；B 的 rx worker 把回包发到本机 `out` 转发口，由 TURN/TCP 客户端经本机 turnserver 送到 A。目录对 viewer 的应答改写成 `out` 的地址（`RelayDirectory`）。回程仍走 TURN/TCP 最后一跳，与单机基线相同；`turnserver` 的 `relay-ip` 改为 B 的地址，`allowed-peer-ip` 为 A。
- TailRemote：A 的 `Host` 进程绑定 A 的地址（`mobility_tail.c` 读 `TAILRTC_BIND`），候选地址改写成 A；B 的浏览器经本机 TURN 连 A。
- `wire` 改为 A 上接口计数器的差值（`--if`），单位仍是 bit；`lost` / `injected` / `overflow` 置为空值或零并标明来源。

## 3. 验收

1. 单元测试：已知偏移与漂移的合成探测样本能被 `fit_clock` 还原；合并后的 JSON 字段齐全且与单机 schema 一致。
2. 回环：A、B 两个进程跑在同一台机器，θ ≈ 0、误差 < 1 ms，`analyze_gaps.py` 能直接读合并结果。
3. 跨机：舰队两台 Linux，各跑 latest / replay / tail 一轮；报告每帧六类时间戳、θ、漂移、误差，以及哪些差值落在误差内。

## 4. 不做

- 不加 netem（P2），不做断流 / 重启用例（P0 已覆盖，P3 再做）。
- 不改单机 harness 的任何行为。
