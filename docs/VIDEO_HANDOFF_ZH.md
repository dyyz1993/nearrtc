# NearRTC 视频实验交接与真机测试

**接手入口** · [代码基线 50bd91c](https://github.com/dyyz1993/nearrtc/commit/50bd91c86f358ce3466f55ca133144807165164b) · [逐轮 CSV](../network-lab/video/latest-results.csv) · [测量方法](../network-lab/video/LATEST.md) · [视频实验索引](../network-lab/video/README.md) · [本地接手第一轮结果](VIDEO_ROUND1_ZH.md) · [Latest 停顿归因](VIDEO_LATEST_STALLS_ZH.md) · [修复建议 A/B 结果](VIDEO_REPAIR_AB_ZH.md) · [P1 两机逐帧时间线](VIDEO_P1_TWO_HOST_ZH.md) · [P2 整形器与 310 ms / 带宽矩阵](VIDEO_P2_SHAPER_ZH.md) · [P3 换路](VIDEO_P3_SWITCH_ZH.md) · [P4 平台](VIDEO_P4_PLATFORMS_ZH.md) · [用法与现状](VIDEO_USAGE_ZH.md)

当前成果在 `work` 分支。先拉取该分支，记录实际提交号。**下一步用两台 Linux 机器跑通单路视频，随后补齐跨机浏览器测量。** 没有硬件编解码也可以开工。Latest 仍是可选实验模式，保留 Replay 对照，暂不改默认策略。

2026-12-30 本地接手第一轮已按本文 §3–§5 跑完：两机单路视频跑通并复现了 §5 的 smoke，脚本在 [multihost/](../network-lab/video/multihost/README.md)，数字与未做项见[结果页](VIDEO_ROUND1_ZH.md)。第 5 节的两个优先问题已在[停顿归因页](VIDEO_LATEST_STALLS_ZH.md)定位：停顿是缺失记录修复期间的解码空档，不是跳帧策略；修复方案待验证。

## 1. 给本地接手会话的任务

把下面这段发给能访问本地仓库和测试机的开发会话即可。

> 读取 docs/VIDEO_HANDOFF_ZH.md，先确认各机提交、授权范围和网络路径。复跑本机自检与一组三方基线，再验证 A 到 B 能持续解码、断线能重连。保留独立管理通道。先打通跨机逐帧时间线和 TailRemote 对照，再调参。优先排查 Latest 的 200–300 ms 停顿和 30 FPS 缺口。交付每轮原始数据、失败样本、截图和与单机基线的差异。不要把发送、解码或重复画面算成实际变化帧。没有可用真机时只报告本机结果。

新目录用以下命令。已有仓库可运行第二段，在旁边创建独立工作树，保留当前改动。两段任选其一。

```bash
git clone --branch work https://github.com/dyyz1993/nearrtc.git nearrtc-video
cd nearrtc-video
git rev-parse HEAD
```

```bash
# 在已有 nearrtc 仓库根目录执行，目标目录需尚未使用
git fetch origin work
git worktree add --detach ../nearrtc-video FETCH_HEAD
cd ../nearrtc-video
git rev-parse HEAD
```

需要开发时从测试快照创建自己的分支。各机用同一个提交。当前云环境里的虚拟环境、临时目录、大视频和历史离线报告不会随 Git 下载，下面的步骤可以重新生成测试素材和报告。

## 2. 机器分配

| 角色 | 首轮建议 | 分工 |
| --- | --- | --- |
| A 被控端 | Linux x86_64，优先 CPU 较强的机器 | 生成 4K 测试图、软件 H.264 编码、发送视频 |
| B 控制端 | Linux x86_64，有 Chromium，最好有 60 Hz 显示器 | 先无头解码，再测浏览器实际显示、文字和卡顿 |
| C 可选 | 稳定的 Linux 主机或隔离 VM | 运行地址目录，另建隔离测试网络模拟拥塞、断网或中继 |
| D 及以后 | Mac、Windows、双网卡或不同地域 | 分别验证原生采集、硬编解码、Wi-Fi 与有线切换、跨网表现 |

只有 A、B 时，地址目录可与 B 同机。要让双方同时换 IP，目录应有独立稳定地址。没有独立的第二条路径时先做单路测试。两组 UDP 端口可能共享同一瓶颈。Tailscale 可用于管理，记录实际走直连还是 DERP，不能由此推断视频已有两条独立路由。

**分配机器时只需要以下信息**，每台一行。访问权限在本地配置，聊天和 Git 中都不要放私钥、口令、令牌或入网密钥。

```text
角色 | SSH 别名 | 系统/架构 | CPU/GPU/内存 | 可用测试网卡与私网 IPv4 | 可用时段 | 允许的操作
A    |          |           |              |                         |          |
B    |          |           |              |                         |          |
C    |          |           |              |                         |          |
```

只在获准的私网或隔离网段测试。不要对 SSH、Tailscale 管理接口或生产默认路由施加断网、限速或丢包。需要改网络时先保留独立控制通道和回滚方式。以下命令无需修改系统路由或启动常驻服务。

## 3. 每台 Linux 机器先做自检

建议使用 Python 3.12、Rust stable、C 编译器、Git、FFmpeg 和 ffprobe。以下命令使用 Bash，从仓库根目录开始。虚拟环境和结果放在仓库外。每个新终端需重新激活虚拟环境。

```bash
git status -sb
git rev-parse HEAD
uname -sm
nproc
free -h
df -h "$HOME"
rustc -V
ffmpeg -version | head -1
python3.12 -m venv "$HOME/.venvs/nearrtc-video"
source "$HOME/.venvs/nearrtc-video/bin/activate"
python -m pip install -r network-lab/video/requirements.txt zfec==1.6.0.0
export OPENBLAS_NUM_THREADS=1
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
test -x crates/target/release/neartc-video
cargo test --locked --workspace --manifest-path crates/Cargo.toml
python -B -m unittest discover -s network-lab/video
python -B network-lab/video/check_desktop.py
python -B network-lab/video/check_restarts.py
python -B network-lab/video/check_failover.py
```

基线有 333 项 Rust 测试和 68 项 Python 测试。完整 Python 测试需要额外的 zfec。桌面检查应包含 `desktop latest` 解码成功，重启检查应验证三次启动的画面内容，双路检查应看到路径断开、恢复和各段完整帧计数。若找不到二进制，检查是否把 Cargo 输出重定向到了其他目录。

## 4. 两机第一轮，只验证收发和重连

[地址目录与重启协议](../network-lab/video/RESUMPTION.md)使用一对一的 IPv4 私网连接。示例中 A 是 `10.0.0.8`，B 兼任目录，地址是 `10.0.0.9`。请替换为实际测试地址。目录接收 TCP 45780，B 使用 UDP 45781，A 使用 UDP 45782。两端 UDP 需双向可达。目录只协助发现对端，不转发媒体。

在三个终端从仓库根目录激活上面的 Python 环境。用本地密钥管理工具向三个进程注入同一个 `NEARRTC_PAIR_KEY`，取值为随机 32 字节编码成的 64 个十六进制字符。一次测试配对内重启时保持不变，新的配对重新生成。它和舰队入网密钥相互独立。不要打印变量值。

**① 在 B 或 C 上启动目录。** 使用 C 时，把三个命令中的目录地址都改为 C，B 的 `--local` 仍是 B。

```bash
python -B network-lab/video/resumption.py directory 10.0.0.9:45780
```

**② 在 B 上启动接收和解码。** 无显示器也能运行。

```bash
python -B network-lab/video/resumption.py viewer 10.0.0.9:45780 --local 10.0.0.9:45781 |
  ffmpeg -hide_banner -loglevel error -stats -f h264 -i pipe:0 -f null -
```

**③ 在 A 上发送合成画面。** 使用测试图可以避免录到真实桌面内容。此命令持续运行，测试完依次用 Ctrl+C 停止发送、接收和目录。

```bash
ffmpeg -hide_banner -loglevel error -re -f lavfi -i testsrc2=size=1280x720:rate=30 \
  -vf scale=3840:2160 -an -pix_fmt yuv420p -f rawvideo pipe:1 |
  python -B network-lab/video/resumption.py sender 10.0.0.9:45780 \
    --local 10.0.0.8:45782 --desktop-i420 --desktop-latest
```

两端出现 `media_started` 后，看 B 的 `frame=` 是否持续递增。先运行 60 秒，再分别重启发送端和接收端，检查是否能重新出图。重启接收端时要一起重启解码管道。有桌面可把 B 的 FFmpeg 换成 `ffplay -fflags nobuffer -flags low_delay -f h264 -` 目测。若一直无帧，先核对目录 TCP、配对密钥来源和两端实际绑定地址，再检查 UDP 路由与防火墙。

**这里的 FFmpeg 只证明视频能解码。** Latest 的跳帧决策在 [mobility.html](../network-lab/video/mobility.html) 的 WebCodecs 解码回调之后执行，需使用 `paced` 显示模式并启用 `latest`。普通 H.264 管道没有源帧时间线，不能据此报告 Latest 显示延迟。当前 [resumption.py](../network-lab/video/resumption.py) 每端只使用一条媒体路径。独立双路实验按 [固定对端示例](../network-lab/video/README.md#separate-hosts-untested) 另测，使用单独的 `NEARRTC_VIDEO_KEY`。

## 5. 单机三方对照与历史基线

第一次接手建议在同一台 Linux 机器上先跑一组。准备至少 20 GB 可用空间、可通过 `chromium` 调用的 Chromium、FFmpeg、libx264 动态库、OpenSSL 开发头文件、coturn 的 `turnserver`、Tesseract 英文数据、Noto Sans CJK 和 DejaVu Sans Mono 字体。保留第 3 节的环境。脚本自行启动本地 TURN 测试进程。使用私有安装时按 [QHD 配置](../network-lab/video/QHD.md#reproduce) 设置 `TURN_SERVER` 和 `TURN_LIB`。

```bash
lab="$PWD/network-lab/video"
work=$(mktemp -d "$HOME/nearrtc-lab.XXXXXXXX")
echo "$work"
export OPENBLAS_NUM_THREADS=1 OMP_THREAD_LIMIT=1
git clone https://github.com/lewisorton/tailremote.git "$work/tail"
git -C "$work/tail" switch --detach aeb64bb4d9c464598ba08d858b5579ca5a609117
git clone https://github.com/LewisOrton/remote-desktop-benchmark.git "$work/bench"
git -C "$work/bench" switch --detach b6200eeb2aa10ffc5d8b37a529b6a8e7a0971fdd
mkdir "$work/focus"
python -B "$lab/source.py" "$work/bench" "$work/in.yuv" --width 2560 --height 1440
python -B "$lab/focus_source.py" "$work/in.yuv" "$work/focus/desk.i420"
sha256sum "$work/focus/desk.i420"
```

保持两个上游仓库干净。下面的命令只跑一组三方，验证流程。每次重跑选新输出目录，避免覆盖已有样本。

```bash
dest="$work/smoke"
python -B "$lab/settle_bench.py" "$work/tail" "$work/focus/desk.i420" "$dest/trials" \
  --rates 500 --start 13 --rounds 1 --networks moving \
  --modes latest replay tail --tail-kbps 300
python -B "$lab/score_replay.py" "$dest/trials" --latest --ocr --csv "$dest/latest-results.csv"
python -B "$lab/replay_report.py" "$dest/trials" "$dest/report.html" --latest
wc -l "$dest/latest-results.csv"
```

应得到含表头的 4 行 CSV 和可离线打开的 `report.html`。完整复测从仓库根目录继续执行 [LATEST.md 最后一段命令](../network-lab/video/LATEST.md#reproduction)，共 10 组持续操作加瞬断、4 组仅随机丢包，三方共 42 条记录。多机可分配不同组，同组的三方在相同硬件和路径上轮换顺序串行跑，避免争抢资源。

### 交接时的复跑

用代码基线的干净副本、已准备好的 Python 环境和相同的 4K 素材，在本机重跑了上述一组命令。[独立复跑 CSV](video-handoff-smoke.csv) 中种子 103 的两次恢复，Latest 分别为 441.7 和 508.2 ms，TailRemote 为 460.9 和 460.6 ms。Latest 一次快、一次慢，均值慢 14.3 ms，双方流量满足匹配标准。这一组只验证流程和结果波动，单独保留，不并入下面的历史统计。接手后应先用相同种子重复多次，再用未调参的新种子验证。

### 既有数据能说明什么

以下是提交 `50bd91c` 的历史瞬断数据。条件是单机 Linux、软件 H.264、4K 输入、1080p30 输出、单向各限 500 kbps、基础 RTT 240.7 ms、前向随机丢包 1%。每轮 20 秒，在 1.45–1.57 秒和 5.95–6.07 秒前向完全断流。

| 方案 | 双向 kbps | 变化 FPS | 静态文字 SSIM | 恢复首张新画面均值 | 连续三张跟上均值 | 最长单次停顿 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| NearRTC Latest | 405.6 | 27.73 | 0.9621 | 390 ms | 515 ms | 417 ms |
| NearRTC Replay | 372.8 | 29.92 | 0.9626 | 455 ms | 672 ms | 500 ms |
| TailRemote | 381.6 | 22.43 | 0.5501 | 471 ms | 784 ms | 483 ms |

Latest 比 TailRemote 多用 6.3% 双向流量。首张新画面在 20 次中领先 19 次，连续三张领先 15 次。种子 103–110 沿用之前的 Replay 和 TailRemote 原始记录，只有 111、112 是固定配置后新增的完整三方对照。以上结果尚未在真实跨机链路、macOS 或硬编解码上验证。

**优先排查两个问题。** Latest 全部 5,985 张发送画面都完成了解码，主动跳过 436 张，10 轮均未显示满 599 次有效变化。相比 Replay，至少 400 ms 的停顿从 6 次降到 1 次，至少 200 ms 的停顿从 29 次增到 44 次。先复查种子 109 的源帧 1078–1080 和种子 112 第二次瞬断后源帧 380 附近。前者曾有 499 ms 的传输等待，后者在首张恢复后仍有约 253 ms 的解码输出间隔。相同随机种子不保证打中相同数据包。

## 6. 机器到位后的测试顺序

| 顺序 | 先做的事 | 要保留的证据 |
| --- | --- | --- |
| P0 | A、B 同网段单路，分别重启发送端、接收端、传输进程和目录 | 连续解码、首个可解码关键帧、恢复耗时、失败次数 |
| P1 | 将现有 Chromium 显示统计接到远端接收器，接入同源 TailRemote 对照 | 采集 ID、编码完成、完整收包、解码、跳过、实际显示与像素变化时间 |
| P2 | 先复现第 5 节，再分测 0.3 / 0.5 / 1 / 2 / 4 Mbps、1% / 3% / 5% 丢包、120 ms / 0.5 s / 2 s / 10 s 断流 | 分开报告静止、滚动、视频、操作停止后文字和复杂画面恢复，保留失败帧 |
| P3 | Wi-Fi 与有线双向切换、UDP 端口变化、双方同时换 IP、独立路径故障 | 切换前后路由、控制面恢复、媒体恢复和卡顿分布，区分 Tailscale 漫游与应用地址变化 |
| P4 | 充足带宽下测 1440p60，再测 4K30、Mac 硬编解码与长会话 | 1440p60 目标至少 58 变化 FPS，记录 CPU、GPU、温度、内存、硬件回退及画面异常 |

P1 是下一项开发工作。现有 [qhd.py](../network-lab/video/qhd.py) 和 [settle_bench.py](../network-lab/video/settle_bench.py) 共用本机时钟，不能直接拿不同机器的单调时钟相减。跨机先记录时钟偏差、漂移与误差范围，或用同一采集设备拍摄两端可见时间码。差值小于测时误差时标为无法区分。视频恢复和真实键鼠输入到屏幕响应分别报告。2026-12-30 已按此实现两机版（[multihost/bench.sh](../network-lab/video/multihost/README.md)）：钟差用控制通道上的四时间戳探测拟合并记录误差上界，回环验证通过；跨机（Linux ↔ macOS，Tailscale DERP，minRTT 154 ms）latest 两轮 598 / 599 上屏、无 ≥150 ms 空档，钟差误差上界约 80 ms = RTT/2，小于它的跨机差值标「无法区分」；replay 臂在没有整形器的真实路径上会切到 4500 kbps 快档，比较带宽前要先加 pacing 或 netem。见 [P1 结果页](VIDEO_P1_TWO_HOST_ZH.md)。

P2 第一轮（2026-12-30）：舰队容器内核没有 netem，整形做进了两机 bench（`SHAPE="delay=155,loss=1,rate=500"`，用户态双向转发，`multihost/shaper.py`）。单机回环矩阵实测：往返 310 ms 本身一帧不掉（latest 600 / 600、replay 599 / 599），编码→上屏 32 → 185 ms；加 1% 丢包后 latest 每次丢包付一个往返（585 / 600、3 次空档），replay 599 / 599 无空档；带宽卡在 500 kbps / 1 Mbps 时 latest 548–559 帧、8–10 次空档，replay 598–599 帧、0–1 次；上限 3 Mbps 时快档在单机复现（replay 0.73 s 切到 1360 kbps），500 kbps / 1 Mbps 下不触发。快档退回需要先宽后窄的限速，留下一轮。第二轮（同日深夜）：接收端线路速率采样不再把重传的旧帧当新数据（重传触发快档的那条路堵住了；关键帧包串触发的是原本的设计，是否加上限属产品决策）；断流 120 ms / 0.5 s / 2 s / 10 s 两臂都能续上，空档 ≈ 断流 + 0.2–0.9 s，短断流后 latest 裁 12–34 帧、replay 不裁。第三轮补上同源 TailRemote 对照，三臂同表：干净路径 TailRemote 延迟最低（编码→上屏 16 ms，NearRTC 33 ms）；310 ms + 1% 丢包下 TailRemote 上屏 423 / 597、24 次空档，NearRTC replay 599 / 598、0 次；500 kbps 上限下 TailRemote 173 / 597，replay 598 / 597；10 s 全断后 TailRemote 没有恢复（117 / 599），NearRTC 两臂 0.2 s 续上；TailRemote 载荷 354 kbps，NearRTC 222 / 227 kbps。每格 1 个种子，结论相对 TailRemote（WebRTC）这一个实现。见 [P2 结果页](VIDEO_P2_SHAPER_ZH.md)。第四轮（2026-12-31）补到每格 3–4 个种子、3% / 5% 丢包、500 kbps 下的断流、300 s 长会话（三臂都稳）和同平台文字 SSIM（NearRTC ~0.94 对 TailRemote ~0.61）；快档上限做成 `--fast-cap` / `FAST_CAP`（实测 1000 kbps 上限下 replay 恢复阶段 1000 kbps，不设时 2158）。

P3（2026-12-31）：舰队容器没有 netem，用 netns + veth + 网桥搭了两个会换地址的端点（`multihost/p3net.sh`），目录放在根命名空间的稳定地址上。16 场全部恢复：发送端 / 观看端 / 双方同时换 IP，进程不重启，事件后 20–358 ms 出下一帧（和基线 hold 一个量级）；链路断 2 s → 2.1 s 后出帧，断 10 s → 10.2–10.4 s；目录重启 1.5 s 期间媒体不断。三臂同表只有「链路断、地址不变」这一格能做（bench 和 TailRemote host 都把地址绑死）：断 2 s 三臂都 2.1 s；断 10 s NearRTC 10.1–10.4 s、TailRemote 10.9 s。Tailscale 漫游没在真机测。见 [P3 结果页](VIDEO_P3_SWITCH_ZH.md)。

P4（2026-12-31）：Windows（nearo-win-3）和 macOS（nearo-mac-2）都是 CI 绿 + 真机构建、单测、`check_restarts.py` 三阶段过；Windows 修了 worker 文件名、PyAV 对管道 `seek()` 两个只有真机才露出来的问题（PR #33）。CLI 回环推流 Windows 753 帧 / 25 s、macOS 1440p60 1386 帧 / 30 s；macOS bench 回环两臂 600 / 599 帧 0 空档，300 s 长会话 latest 1 次 163 ms 空档、replay 1 次 1.67 s。跨平台 Mac ↔ Linux（Tailscale DERP，RTT 160 ms）：Mac 当发送端两臂 6 场（干净路径 latest 594 / 599、replay 599 / 599；1% 丢包 latest 568 / 600 裁 32 帧 6 次空档、replay 600 / 600 0 次），Linux 当发送端三臂 12 场有数据（干净路径三臂延迟都在钟差误差 82 ms 之内、TailRemote 上屏 83–95%；1% 丢包 TailRemote 上屏 73–75% 14 次空档、replay 100% 0 次、latest 93% 8 次）；对照臂的原生 host 只能在 Linux 编，所以 Windows 和「Mac 当发送端」没有三臂。硬编解码在 harness 里没有路径，这一项标「未验证」。见 [P4 平台页](VIDEO_P4_PLATFORMS_ZH.md)。

### 验收与回传

- **对照公平性**。固定源素材、分辨率、编码路径和网络条件。前向与双向总流量都在同轮 TailRemote 的 ±10% 内才计入匹配结果。开销包含控制、重传和冗余。全量和匹配结果一起给出，单独列出超限、失败和未恢复次数。
- **帧率与卡顿**。按 [评分脚本](../network-lab/video/score_replay.py) 统计实际变化、及时帧、每个完整秒的帧数、最差一秒与 ≥200 / 300 / 400 / 500 ms 间隔次数。正常段和含断网全程分别报告。全程 30 FPS 尚未达成。不要用恢复后的补显掩盖前面的冻结。
- **恢复**。从链路恢复到第一张恢复后采集且有变化的画面，再计到连续三张画面都满足年龄 ≤250 ms、间隔 ≤100 ms。按场景报告中位数、P95、最大值和逐次胜负。未恢复要标为失败。
- **清晰度**。保持单路编码、4K 输入最低输出 1080p，弱网允许运动区像素化。对比静态文字 SSIM、OCR 错误率、全屏细节、绿屏与花屏。现有 OCR 只覆盖固定英文样本，中文小字需另加样本。停手后单独计时到细节恢复。
- **调优顺序**。先固定编码与传输，只改变播放器追帧策略。再固定播放器，比较选择性补包和错开纠错。每次只改一项，使用新种子复核，记录低带宽下的画质与流量代价。

每批建议保存 `提交号/场景/种子/方案/`，包括机器配置和版本、路径与时钟校准、测试参数、原始 JSON、CSV、截图和离线报告。只用合成或授权素材，分享前移除敏感地址与凭据。不要提交原始桌面录制和大体积码流。下一轮结论先写明哪些来自模拟、哪些来自真机，再决定是否把 Latest 设为默认。
