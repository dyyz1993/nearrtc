# P4：平台——Windows、macOS、长会话、1440p60

**接手入口** · [交接单](VIDEO_HANDOFF_ZH.md) · [用法](VIDEO_USAGE_ZH.md) · [P2 结果页](VIDEO_P2_SHAPER_ZH.md) · [P3 换路](VIDEO_P3_SWITCH_ZH.md)

交接单 P4 要的是「充足带宽下测 1440p60，再测 4K30、Mac 硬编解码与长会话」。这一页记 2026-12-31 各平台第一次真机验证到什么程度、怎么验的、还差什么。硬件编解码在这套 harness 里**没有路径**（§5），所以 P4 的「硬编解码」一项只能如实标「未验证」。

## 1. 结论

| 平台 | 构建与单测 | 重启 / 换址（`check_restarts.py`） | 两进程推流（CLI，I420） | bench 三臂 | 硬编解码 |
|---|---|---|---|---|---|
| Linux x86_64（nearrtc-1） | CI 绿 + 真机 | 过 | 过 | 全量（P2 §3–§9） | 无 |
| Windows x86_64（nearo-win-3） | CI 绿 + 真机 | **过**（三阶段） | **过**（753 帧 / 25 s） | 对照臂编不出（§4） | 无 |
| macOS arm64（nearo-mac-2） | CI 绿 + 真机 | **过**（三阶段，换址退回同址新端口） | **过**（1080p30 两臂；1440p60 1386 帧 / 30 s） | 当发送端两臂、当观看端三臂，对 nearrtc-1 跨机（§3） | 无 |

长会话（Linux 回环，三臂，300 s）：都稳，见 P2 §9；macOS 回环 300 s 两臂也稳（§3）。1440p60：Linux bench 是 1080p30 输出，1440p60 只有 CLI 路径（`--adaptive-i420`），见 §3。跨平台（Mac ↔ Linux，Tailscale DERP 160 ms）：三臂同表只在「Linux 发送 → Mac 观看」方向有（对照臂只能编在 Linux 上）；Windows 没参与两机。

## 2. Windows（nearo-win-3，2026-12-31 00:22–01:12）

机器：Windows Server 2022 DataCenter，4 vCPU Xeon 8559C，12.6 GB 空闲内存，208 GB 盘；rustc 1.101.0、Python 3.12.10、ffmpeg 9.0.2、git 2.56.1（都在机上，没装东西）。

| 步骤 | 结果 |
|---|---|
| `cargo build --locked --release --bin neartc-video` | 成功，`neartc-video.exe` 803 KB |
| `cargo test --locked --workspace` | 全过（65 + 1 项等） |
| Python 单测（shaper / merge / channel / refine / resumption） | 过 |
| `check_restarts.py`：启动 → 双端硬重启 → 换地址 + 重启目录 | `boot=1 decoded=5 verified_luma=48`、`boot=2 … 108`、`boot=3 … 168` |
| 两进程回环推流 25 s：ffmpeg testsrc2 → `sender --desktop-i420 --desktop-latest` → `viewer` → `frame_clock.py` | 解码 753 帧，首帧 359 ms，≥150 ms 空档 46 次、≥300 ms 1 次（最后一次 2.2 s 是收尾杀进程） |

修了三个只有 Windows 真机才露出来的问题（PR #33）：

1. `video.py` 找 worker 的文件名写死 `neartc-video`，Windows 上 cargo 产出 `neartc-video.exe`。
2. `resumption.py sender` 的 Annex-B 标准输入路径在 Windows 上挂住：PyAV 对给它的对象调 `seek()`，管线上报 EINVAL，`av.open` 失败或阻塞。`check_restarts.py` 靠这条路，所以第一轮挂；给一个只有 `read()` 的包装（`PipeReader`）后三阶段全过。`--desktop-i420` 原始路径不经过 PyAV 容器，一开始就是好的。
3. 定时器：先怀疑 Windows 默认 15.6 ms 定时器粒度（两条 pacer 单测按平台放宽了阈值），加了 `timeBeginPeriod(1)`；对推流里 ~160 ms 的周期性小卡顿**没有效果**（46 次 → 46 次）。然后在 nearrtc-1 用同一条命令跑基线：Linux 1397 帧 / 46 s、≥150 ms 空档 86 次（最长 272 ms）——是桌面控制器对 testsrc2「大面积静止 + 局部运动」画面的 hold 设计，两个平台一样，**不是 Windows 特有**。CLI 的 testsrc2 基线不能和 bench 的 `moving` 素材比。

Windows 上的工程坑（给下次）：Windows OpenSSH 的会话结束会连带杀掉 `Start-Process` 脱离启动的进程，要在会话前台跑；`cmd /c` 的参数整体再包一层引号，否则以引号开头的命令行会被剥掉首尾引号；PowerShell 5.1 的 `Start-Process` 不能同时给 `-NoNewWindow` 和 `-WindowStyle`。

## 3. macOS（nearo-mac-2，2026-12-31 00:18–02:35）

机器：Apple M5 Pro **虚拟机**，6 核、10 GB 内存、macOS 26.6.2，盘 105 GB 用了 90%（空 9 GB，脚本带盘空间护栏）；rustc 1.98.1、Python 3.12.16、ffmpeg 9.1、coturn、Chrome for Testing 151 都是用 brew / rustup / Playwright 现装的。

| 步骤 | 结果 |
|---|---|
| `cargo build --locked --release --bin neartc-video` + `cargo test --workspace` | 过 |
| Python 单测 | 过 |
| 两进程回环推流 1080p30（ffmpeg testsrc2 → `sender --desktop-i420 --desktop-latest` → `viewer` → `frame_clock.py`） | latest 330 帧 / 25 s，≥150 ms 空档 5 次（最长 166 ms）；replay 405 帧 / 30 s，10 次（最长 189 ms）——和 Linux / Windows 一样的 testsrc2 hold 节奏 |
| 两进程回环 1440p60（`--adaptive-i420 --protect`，输入 2560×1440 60 Hz） | 1386 帧 / 30 s（平均 46 fps），首帧 285 ms，≥150 ms 空档 0 次，最长 121 ms。**没到 58 fps 是这台 VM 的管道瓶颈**（4K 原始帧走 stdin 管道只有 ~165 MB/s），不是传输：bench 直接读文件，不受影响 |
| bench 回环 `moving`：latest / replay | 600 / 599 帧上屏，0 空档，编码→上屏 52–59 ms（和 Linux 回环一样） |
| bench 长会话 300 s：latest / replay | 都是 9000 / 9000 帧；latest 1 次 163 ms 空档；replay 1 次 1.67 s 空档（一次丢包等 replay 补回，裁 31 帧） |
| 对照臂 tail | **编不出**：`lab.so` 链的是 TailRemote 仓库的 Linux 目标文件（§4） |
| `check_restarts.py` 三阶段 | 过：`boot=1/2/3 decoded=5 verified_luma=48/108/168`。第一次跑第三阶段报 `OSError 49`——脚本换地址用 `127.0.0.2 / 127.0.0.3`，macOS 的 lo0 只有 `127.0.0.1`；改成绑不上就退回同址新端口（PR #33），所以 macOS 上验的是「换端口 + 重启目录」，换 IP 只在 Linux 上验过（P3） |
| 跨平台，Mac 当发送端 → nearrtc-1 观看（Tailscale DERP sfo，RTT 160 ms） | 下表 |

跨平台两臂（Mac 发送 → Linux 观看，60 s `moving`，每格 1 次；钟差误差上界 ~80 ms = RTT/2，小于它的差值算「无法区分」）：

| 条件 | latest：上屏 / 裁帧，编码→上屏，≥150 ms 空档 | replay：上屏 / 裁帧，编码→上屏，≥150 ms 空档 |
|---|---|---|
| 干净路径 | 594 / 599，裁 5，112 ms，1 次（167） | 599 / 599，裁 0，114 ms，0 次（最长 67） |
| 1% 丢包 | 568 / 600，裁 32，120 ms，6 次（≥200 ms 4 次，最长 283） | 600 / 600，裁 0，115 ms，0 次（最长 133） |
| 1% 丢包 + 1000 kbps 上限 | 553 / 600，裁 47，134 ms，8 次（≥200 ms 5 次，最长 284） | 600 / 600，裁 0，193 ms，2 次（1 次 367 ms） |

和 Linux 单机整形矩阵（P2 §3）同一方向：真实 DERP 路径上一有丢包 latest 就裁帧、付往返，replay 不裁；多了 80 ms 单程基线。Mac 当发送端的 bench 没有 TailRemote 对照臂，三臂跨平台表要反过来看：

| 条件（Linux 发送 → Mac 观看） | latest：上屏 / 裁帧，编码→上屏，≥150 ms 空档 | replay：上屏 / 裁帧，编码→上屏，≥150 ms 空档 | tail（TailRemote）：上屏，编码→上屏，≥150 ms 空档 |
|---|---|---|---|
| 干净路径 | 599 / 599，裁 0，131–164 ms，0 次（最长 100） | 598 / 598，裁 0，128–146 ms，0 次（最长 101） | 568 / 598 和 498 / 598（两场），133–140 / 169–202 ms，各 1 次（175 / 151） |
| 1% 丢包 | 562 / 599 和 548 / 599，裁 37 / 51，121–158 ms，8 / 7 次（最长 324 / 286） | 599 / 599，裁 0，130–149 ms，0 次（最长 98） | 437 / 598，164–180 ms，14 次（≥200 ms 4 次，最长 265） |
| 1% 丢包 + 1000 kbps 上限 | 560 / 598，裁 38，138–189 ms，7 次（最长 298） | 599 / 599，裁 0，145–196 ms，0 次和 1 次 300 ms（两场） | 449 / 598，232–250 ms，7 次（≥200 ms 3 次，最长 224） |

结论和 Linux 单机整形矩阵（P2 §3）同一个方向，只是多了一条真实的 160 ms DERP 路：干净路径三臂延迟在钟差误差（82 ms）之内，算「无法区分」；一有 1% 丢包 TailRemote 上屏掉到 73–75%、NearRTC replay 还是 100% 且 0 空档，latest 93–94%。每格 1–2 次；流量没量（跨机没指定 `--iface`）。Windows 没参与两机：对照臂编不出，Windows 当发送端的两机 bench 也没跑。

macOS 上的工程坑（给下次）：bash 3.2 没有 `/dev/tcp`，等端口要用 `nc` 或 Python；没有 `setsid`，bench 的观看端靠 `--trials N` 自己退出，但 N 只数成功的 stop，有场次在 hello 就失败时它会一直活着占着 45790，下一轮的观看端起不来、悄悄由旧的代劳（这次有 3 场就这样跑进了上一轮的目录）；loopback 套接字发不到本机 Tailscale 地址，rx worker 只跟回环转发器说话；跨机跑之前**先核对两台的配对密钥指纹**（这次 Mac 的密钥还是 P1 时生成的，7 场全部 30 s 超时才发现）；bench 进行中不要从这台机器 scp 大文件（9 场里有 2 场的 stop 回包因此迟到 60 s，两端半份都在盘上，离线合并即可，无干扰重跑也过了）。两机 bench 里带 `SHAPE=` 的对照臂第一轮全挂在 `missing public candidate`：候选地址改写只认 `127.0.0.1`，发送机绑自己地址时不命中，已修（PR #34）。

## 4. 对照臂在 Windows / macOS 上的边界

TailRemote 的原生 host（`mobility_tail.c` → `lab.so`）编的是 TailRemote 仓库里的 **Linux 源**（`cc -shared` 链它的 Linux 静态库），Windows 和 macOS 上都编不出来（Mac 上 `bench.sh sender tail` 1 s 内报 `expected TailRemote sw_x264`）。所以：三臂同表只在发送端是 Linux 时有——单机回环（Linux 对 Linux）和「Linux 发送 → Mac 观看」的跨机；Mac 当发送端、以及 Windows，只有 NearRTC 两臂。观看端不受影响：TailRemote 的流在 Chromium 里解，macOS 上实测正常（截图见证据）。

## 5. 硬编解码：harness 里没有

- **编码**：本仓库的发送端是 PyAV libx264 软编（`settle_bench.DesktopEncoder` / `focus.stream_desktop` / `motion.stream_raw`），页面里没有 `VideoEncoder`。产品要的屏幕采集 + VideoToolbox / Media Foundation 硬编不在这里。
- **解码**：bench 的 viewer 显式关掉硬解（`--disable-accelerated-video-decode`），因为逐帧探针要 I420，macOS VideoToolbox 给 NV12。要开硬解，探针得接受 NV12。
- 所以「Mac 硬编解码」这一项，这轮验的是 **软编 + Rust worker + Python 监督进程在 macOS 上的真实表现**，硬编硬解留给产品线。

## 6. 证据

本机 `~/.agents/projects/nearrtc/video-p0-1230/A-nearrtc-1/lab/p4/`：`win-3/`（win.tsv、restarts.log、stream.log、summary.json、frames.txt、cargo-test.log）；`mac-2/`：`local/`（CLI 帧时钟摘要、ps / top、p4mac*.tsv / jsonl）、`cross-mac-sender/`（Mac 发送 → Linux 观看 6 场合并后的 JSON 与 metrics）、`cross-linux-sender/`（Linux 发送 → Mac 观看：`r1/`、`r2/`、`r3/`、`diag/` 各自的两端半份 + `merged/` + `metrics.jsonl`，`tail-screen-8s-macos.png` 是 Mac 上 TailRemote 画面的截图）、`linux-side/` 和 `mac-side/`（两台机器上试验目录的原样拷贝，含槽位截图）、`mac-side/p4/check-restarts.log`。两台机器都已清场还机。
