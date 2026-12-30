# NearRTC 视频实验 · 本地接手第一轮结果

[返回交接单](VIDEO_HANDOFF_ZH.md) · [脚本与用法](../network-lab/video/multihost/README.md) · [本轮 smoke CSV](video-round1-smoke.csv) · [两机到达时间戳指标](video-round1-p0-metrics.txt)

2026-12-30，按交接单 §3–§5 在两台 Linux 云容器上执行。代码为提交 `7383a56`（代码基线 `50bd91c`，两者代码相同）。**结论：§3 自检两台全绿，§4 两机单路视频通过，§5 单机三方对照复现了交接作者的复跑；交接单的两个优先问题在真机上重现，未排查。**

## 1. 环境与路径

| 角色 | 机器 | 规格 | 位置 |
|---|---|---|---|
| A 发送端，兼 §5 单机 | 4 核 / 15 GiB / 83 GB 空闲，Ubuntu 24.04 容器 | Cursor 云主机 | 美国西海岸附近 |
| B 接收端 + 目录 | 4 核 / 15 GiB / 94 GB 空闲，Ubuntu 24.04 容器 | Cursor 云主机 | 同上 |

两台相同：rustc / cargo 1.101.0（`RUSTUP_TOOLCHAIN=stable`，未改 rustup 默认）、ffmpeg 6.1.1、Python 3.12.3、gcc 13.3。§5 另有 Chromium 151.0.7922.34（Playwright 1.62 自带，经 `chromium` shim 供脚本调用）、TailRemote `aeb64bb`、remote-desktop-benchmark `b6200ee`、coturn 与 tesseract 5（apt）。

两台之间只有 Tailscale 覆盖网可达，**实测走 DERP 中继（iad，约 84 ms；同日另一时段为 sea，73 ms），直连未建立**，两端都是对称 NAT。媒体 UDP 实际套在 DERP 的 TCP 里，所以：§4 的收发与重连结论有效；**丢包 / 带宽类结论不能在这条路径上下**，P2 仍按交接单用单机 netem 模拟。首个数据报往返 357 ms 是中继路径预热，之后 `tailscale ping` 稳定在 84 ms。

跨机时钟未校准。下文停顿时长全部由 B 本机单调时钟测得；「重启命令到首个数据块」跨机器，含两台容器的时钟偏差，量级未量。

环境上两处与交接单不同：Ubuntu 24.04 容器的 `python3.12 -m venv` 缺 ensurepip，需 `sudo apt-get install -y python3.12-venv`；rustup 没装任何工具链且没设默认，脚本用 `RUSTUP_TOOLCHAIN=stable` 按命令指定，不动共享账号的默认配置。

## 2. §3 自检

两台各步退出码均为 0。Rust 测试 **333 passed / 0 failed**，Python **68 tests OK**，与交接单基线一致。`check_desktop.py` 10 种模式（750 / auto UHD / 550 settle / 300 lean / 265 eco / auto / quick-135 / quick-36 / replay / latest）全部解码 6 帧；`check_restarts.py` 三次启动的亮度 48 / 108 / 168 各自验证；`check_failover.py` 路径 0 恢复，三段完整帧 20/20、35/35、15/15。release 编译 10–19 秒。

## 3. §4 两机第一轮

参数照交接单：目录 TCP 45780（B），viewer UDP 45781（B），sender UDP 45782（A）`--desktop-i420 --desktop-latest`，输入 `testsrc2 1280x720@30` 放大到 3840×2160；协商结果 245 kbps、1080p。viewer 输出经 `tslog.py` 送给 `ffmpeg -f null -`，每个到达块记一行时间。配对密钥经 scp 文件注入 `NEARRTC_PAIR_KEY`，未打印。

| 场景 | 实测 |
|---|---|
| 启动 | 首个数据块在 sender 启动后约 1 s |
| 稳态，重启前 80 s | 29.40 块/s；间隔 p50 35.9 / p95 71.7 / p99 77.6 / 最大 84 ms；**≥100 ms 的间隔 0 次** |
| ① 重启发送端 | 停顿 **2781 ms**（含脚本里 `sleep 1` 和进程启动）；接收端自己打出第 2 个 `media_started`，新块在 sender 启动后 +0.81 s |
| 稳态，发送端重启后 78 s | 30.07 块/s；一次 127 ms，其余 <100 ms |
| ② 重启接收端和解码管道 | 首块 **+0.29 s**；6.4 s 内解出 173 帧 |
| 稳态，接收端重启后 116 s | 29.63 块/s；≥100 ms 的间隔 2 次，均发生在下两行的媒体重建时刻 |
| ③ 重启目录 | 目录缺席 4 s 流不断（跨越停 / 起瞬间的间隔 18 / 56 ms）；恢复 0.7 s 后一次 **301 ms** 重建，与 [RESUMPTION.md](../network-lab/video/RESUMPTION.md) 所述「lease 过期后下一次注册触发额外媒体重启」一致 |
| ④ 杀传输进程 | 监督进程 3 s 内拉起新 worker；停顿 **446 ms**（新 worker 等首个关键帧） |

两个接收端会话合计 8723 块，约 295 s 稳态内没有 ≥100 ms 的间隔。按交接单的提醒，这里的 FFmpeg **只证明视频能解码**；Latest 的显示延迟要在 `mobility.html` 的 WebCodecs 回调之后测，本轮没做。

## 4. §5 单机三方对照

命令照交接单 §5，`--start 13` 即种子 **103**，与 [交接时的复跑](video-handoff-smoke.csv) 同种子。`desk.i420` sha256 `4ca52d39…92bf53`；[本轮 CSV](video-round1-smoke.csv) sha256 `1669c834…7e567`，含表头 4 行；`report.html` 2.24 MB，离线可开。

| 方案 | 双向 kbps | 变化 FPS | 及时 FPS | 静态文字 SSIM | 最长停顿 | 瞬断 1 / 2 恢复 | ≥200 / 300 / 400 ms | 显示 / 发送 |
|---|---:|---:|---:|---:|---:|---|---|---|
| NearRTC Latest | 405.9 | 28.00 | 25.99 | 0.9624 | 400 ms | 427.8 / 475.2 ms | 5 / 1 / 0 | 559 / 597 |
| NearRTC Replay | 363.2 | 29.90 | 27.25 | 0.9638 | 337 ms | 464.6 / 481.1 ms | 2 / 2 / 0 | 597 / 598 |
| TailRemote | 385.5 | 21.99 | 19.88 | 0.5735 | 484 ms | 461.1 / 477.8 ms | 23 / 6 / 3 | 439 / 599 |
| *交接复跑* Latest | 404.7 | 28.35 | 27.60 | 0.9616 | 283 ms | 441.7 / 508.2 ms | 4 / 0 / 0 | 566 / 597 |
| *交接复跑* Replay | 370.4 | 29.85 | 26.59 | 0.9631 | 417 ms | 419.2 / 437.6 ms | 3 / 3 / 1 | 596 / 597 |
| *交接复跑* TailRemote | 383.7 | 20.98 | 19.93 | 0.5501 | 468 ms | 460.9 / 460.6 ms | 23 / 7 / 1 | 419 / 598 |

- 流量匹配：Latest 比 TailRemote **+5.3%**，Replay −5.8%，都在 ±10% 内；三方 `matched` / `replay_matched` 为 True。
- Latest 比 TailRemote 变化 FPS **+6.0**，文字 SSIM 0.96 对 0.57，方向与交接单第 5 节的历史表一致。
- 与同种子的交接复跑相比，帧率、SSIM、流量差 ≤2%；停顿和瞬断恢复的单次值有波动，属于交接单所说的「相同随机种子不保证打中相同数据包」。
- 本组只验证流程和结果波动，不并入历史统计。
- `source.py` 渲染耗时 522 s：第 1023 帧后进入 WebGL 贴图场景，无头软件渲染在 2560×1440 下约 1 帧/s，不是卡死。

## 5. 两个优先问题在本轮的状态

- **Latest 的 200–300 ms 停顿比 Replay 多**：本轮 Latest ≥200 ms 间隔 5 次、Replay 2 次，方向重现；单次 400 ms 的最长停顿在 Replay 之上。
- **Latest 未显示满 599 次**：559 / 597，`unseen=38`、`skipped=2`，变化 FPS 28.0。

两者随后在同机用种子 109–112 做了逐帧对账，见[停顿归因页](VIDEO_LATEST_STALLS_ZH.md)：停顿全部是缺失记录修复期间的解码输出空档，没有一个是跳帧策略造成的；未显示满 599 是停顿后突发解码被裁的直接后果。

## 6. 没做

- P1（跨机浏览器显示统计、同源 TailRemote 对照）：现有 `qhd.py` 和 `settle_bench.py` 共用本机时钟，不能直接拿不同机器的单调时钟相减。
- P2–P4：P2 需单机 netem；P4 需 macOS 硬编解码与 Windows。
- 截图只有 trials 目录里的 PNG 帧（无头，没有显示端截图）；本轮没有失败样本。
