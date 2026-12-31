# NearRTC 视频：用法与现状

**给谁看**：要把 NearRTC 视频接进 Nearo 应用（macOS / Windows）的工程师，以及要决定「能不能封板」的人。读完知道三件事：这套东西由什么组成、怎么在两个平台上跑起来、验证到了哪一步、还差什么。数字都来自结果页，这一页只给入口和结论。

入口：[交接单](VIDEO_HANDOFF_ZH.md) · [P1 两机时间线](VIDEO_P1_TWO_HOST_ZH.md) · [P2 整形器矩阵与三臂同表](VIDEO_P2_SHAPER_ZH.md) · [P3 换路](VIDEO_P3_SWITCH_ZH.md) · [P4 平台](VIDEO_P4_PLATFORMS_ZH.md) · [应用竖切：macOS 宿主 + 观看端](VIDEO_APP_SLICE_ZH.md) · [应用竖切第二轮：跨机与弱网](VIDEO_APP_CROSS_ZH.md) · [应用竖切第三轮：码率控制与平滑发送](VIDEO_APP_CTL_ZH.md) · [应用竖切第四轮：探针、臂标志与控制器](VIDEO_APP_PROBE_ZH.md)

> 2026-12-31 新增：[应用竖切](VIDEO_APP_SLICE_ZH.md)用真实采集 + VideoToolbox 硬编/硬解跑通了同机回环（点击到上屏中位 72 ms、p95 110 ms，1920×1200 约 25 fps）；[第二轮](VIDEO_APP_CROSS_ZH.md)量了跨机（284 ms 中继）和弱网：不限速两臂健康（同机 94–95%、跨机 90–94%），一限速就崩——根因在发送侧的突发，不是传输；给编码器加瞬时码率上限后 5 Mbps 限速下从 8% 回到 94%。产品端发送侧还缺：按链路速率控码率、平滑发送。[第三轮](VIDEO_APP_CTL_ZH.md)把这两样补上（宿主 `--rate-control`）：2 Mbps 限速从解不出画面变成同机 96% / 跨机 91% 完整、点击到上屏 61 ms / 358 ms，5 Mbps 和不限速不受影响。[第四轮](VIDEO_APP_PROBE_ZH.md)查清了两件事：「卡一下之后画面恒定慢 2 秒」是观看端探针配错了对（不是传输、采集或编码），修后同机 10/10 场 48–62 ms；应用一直没把臂的标志交给传输——链路速率样本从没到过控制器、平滑发送从没启用、latest 和 replay 在应用里是同一条传输（第三轮「replay 臂在窄链路上恒定慢 1–2 s」撤回）——补上之后 2 Mbps 下两臂都是 56–57 ms，控制器容量改取 5 秒中位数并加十分之一迟滞。

## 1. 一句话

NearRTC 视频是一套**可复现的传输栈 + 实验室 harness**：Rust 写的 UDP 传输 worker、Python 写的监督进程（配对、换址后自动重建、码率控制）、Chromium 页面做解码显示。它**不是标准 WebRTC**（没有 ICE/DTLS/SRTP），和标准 WebRTC 的比较只以 TailRemote 这一个实现为对照。它能跑通单路 1080p30 / 1440p60，在弱网下比 TailRemote 稳，但**还没到产品可用的程度**——缺口见 §7。

## 2. 组成

| 块 | 在哪 | 做什么 | 语言 |
|---|---|---|---|
| 传输库 + worker `neartc-video` | `crates/nearrtc-netlab/src/video/` + `src/bin/neartc-video.rs` | UDP 收发、分片、AES-GCM 记录、帧级 hold/replay、FEC、PULSE 反馈与链路速率采样；worker 只是把库接到 argv/stdio | Rust（依赖只有 `socket2` + `ring`） |
| 手机探针观看端 | `crates/nearrtc-probe` + `apps/android` + `apps/ios/NearRTCProbe` | 同一套接收端跑进安卓 / iOS 进程：监督进程的观看端那一半（配对、解密、关键帧门、hold）移植成 Rust，解码上屏后跑同一个点击探针；见 [VIDEO_MOBILE_PROBE_ZH.md](VIDEO_MOBILE_PROBE_ZH.md) | Rust / Java / Swift |
| 监督进程 | `network-lab/video/resumption.py` | 目录配对（HMAC 挑战）、每 200 ms 轮询目录、地址变了或对端重启就自动换密钥重建 worker | Python 3.12 |
| 码率控制器 | `network-lab/video/refine.py` | 基线 / 动作 / 快档三档，空闲时补细节；`fast_cap_kbps` 限快档上限 | Python |
| 编码循环 | `network-lab/video/settle_bench.py`（`PauseTrial`） | PyAV libx264 软编、4K 输入 → 1080p30 输出、运动区像素化 | Python |
| 显示端 | `network-lab/video/mobility.html` | WebCodecs 解码、`paced` / `latest` 显示、逐帧探针与截图 | JS |
| 对照臂 | `network-lab/video/mobility_tail.c` → `lab.so` | TailRemote 的原生 host，走同一份源、同一条路 | C（POSIX 构建） |
| 工具 | `multihost/shaper.py`（用户态整形器）、`multihost/p3net.sh`（换路实验室）、`frame_clock.py`（解码帧时钟） | — | Python / Bash |

## 3. 跑起来

### 3.1 依赖

Linux x86_64 / macOS arm64 / Windows x86_64：Rust stable、Python 3.12、Git、FFmpeg（带 libx264）。两机 bench 还要 Chromium（Playwright 装的即可）、coturn 的 `turnserver`、C 编译器（对照臂）。

```bash
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
cargo test --locked --manifest-path crates/Cargo.toml --workspace
python3.12 -m venv ~/.venvs/nearrtc-video && . ~/.venvs/nearrtc-video/bin/activate
pip install -r network-lab/video/requirements.txt
```

### 3.2 单机自检（三个平台都跑这一段）

```bash
python -B network-lab/video/check_restarts.py     # 启动 → 双端硬重启 → 换地址 + 重启目录，验证解码输出
python -B -m unittest discover -s network-lab/video -p 'test_bench_*.py'
```

### 3.3 两台机器跑一条视频（无浏览器）

配对密钥是 32 字节随机数写成 64 个十六进制字符，三个进程通过**环境变量** `NEARRTC_PAIR_KEY` 拿到，不要放命令行、不要提交。B 兼任目录，地址 `10.0.0.9`；A 是 `10.0.0.8`。

```bash
# B（或稳定的第三台）：目录，TCP 45780
python -B network-lab/video/resumption.py directory 10.0.0.9:45780
# B：接收解码，UDP 45781；frame_clock 给每帧打时间戳
python -B network-lab/video/resumption.py viewer 10.0.0.9:45780 --local 0.0.0.0:45781 |
  python -B network-lab/video/frame_clock.py --out frames.txt > summary.json
# A：发送，UDP 45782（合成画面，或换成真实采集）
ffmpeg -hide_banner -loglevel error -re -f lavfi -i testsrc2=size=1280x720:rate=30 \
  -vf scale=3840:2160 -an -pix_fmt yuv420p -f rawvideo pipe:1 |
  python -B network-lab/video/resumption.py sender 10.0.0.9:45780 --local 0.0.0.0:45782 --desktop-i420 --desktop-latest
```

`--local 0.0.0.0:端口` 让监督进程**通告通往目录的源地址**，所以本机地址变了（Wi-Fi 换有线）不用重启进程，下一个 200 ms 轮询就会换密钥重建 worker；写死 IP 则绑定在那个地址上。`--desktop-latest` / `--desktop-replay` 选臂（§5）。1440p60：`--adaptive-i420 --protect`，输入 2560×1440 60 Hz。

### 3.4 两机逐帧 bench（三臂同表）

```bash
# B：目录 + TURN + rx worker + Chromium，服务 N 轮后退出
B_IP=<B> A_IP=<A> NETWORK=moving bash network-lab/video/multihost/bench.sh viewer-start 3
# A：每条命令一轮，结果合并到 $OUT/<name>.json
B_IP=<B> A_IP=<A> bash network-lab/video/multihost/bench.sh sender latest
B_IP=<B> A_IP=<A> bash network-lab/video/multihost/bench.sh sender replay
B_IP=<B> A_IP=<A> TAIL_KBPS=300 bash network-lab/video/multihost/bench.sh sender tail
```

- 整形（不需要 netem）：`SHAPE="delay=155,loss=1,rate=500"`，分段 `+at5:rate=0+at7:rate=none`（断流 2 s）。三臂走同一条整形路。
- 快档上限：`FAST_CAP=1000`（只对 latest / replay）。
- 拉长试验：`sender latest --seconds 60`（motion 循环重复）。
- 配对密钥放 `~/.nearrtc-pair.key`（mode 600），`bench.sh` 自己读。**跨机**：两台放同一份（先 `shasum -a 256` 核对指纹，不一样时观看端只会 30 s 超时、没有任何报错），`B_IP` / `A_IP` 填对方的 Tailscale 地址，A 再给 `A_LOCAL=<A 自己的地址>:45782`；对照臂只有在 A 是 Linux 时跑得起来；试验目录两端各留一半（`raw/*.sender.json` / `raw/*.viewer.json`），回包丢了用 `python -B multihost/merge_bench.py <sender> <viewer> <out>` 离线合并。
- 结果：`python -B multihost/analyze_gaps.py $OUT`；逐帧指标 `python -B multihost/analyze_metrics.py '$OUT/*.json'`，三臂表 `table.py`，换路 `analyze_switch.py`，文字 SSIM `text_ssim.py`；跨平台注意 macOS 的 `chromium` shim 和 `TURN_SERVER`，见 [multihost/README](../network-lab/video/multihost/README.md)。

### 3.5 换路实验（Linux，要 sudo）

`multihost/p3net.sh up` 搭两个会换地址的端点（netns + veth + 网桥，目录在根命名空间 `10.77.0.254`），`a-move` / `ab-move` 换址、`a-link down|up` 断链；端点用 §3.3 的命令跑在命名空间里。详见 [multihost/README](../network-lab/video/multihost/README.md) 的 Path changes 一节。

## 4. 接进 Nearo 应用要接哪几根线

| 要接的 | 接口 | 现状 |
|---|---|---|
| 传输 | `neartc-video` 的 stdin/stdout 协议：前 32 字节是会话密钥；之后每条记录 = 4 字节大端长度 + 12 字节 nonce + AES-GCM(12 字节帧头 + H.264 access unit)。发送模式 `protect-replay` / `protect-latest`，接收 `recv-managed` | 实测稳定；协议没有版本号 |
| 配对 | 目录 TCP 45780；每端一个 16 字节 boot ID；条目 5 s 过期；两端共享 `NEARRTC_PAIR_KEY` | 实验室信任模型：无前向保密、无吊销、无 NAT 穿透（见 [RESUMPTION.md](../network-lab/video/RESUMPTION.md) Limits） |
| 显示 | 页面 `window.pushNear([index, key, base64])` 喂 access unit，`window.log` 出逐帧统计；WebCodecs 软解 | 硬解被探针的 I420 要求关着（macOS VideoToolbox 出 NV12） |
| 采集 / 编码 | 本仓库只有 PyAV libx264 软编 + 合成画面 | **产品要自己做**：屏幕采集、硬编（VideoToolbox / Media Foundation）、键鼠输入都不在这里 |

## 5. 开关与默认值

| 开关 | 默认 | 说明 |
|---|---|---|
| 臂 | `--desktop-replay`（推荐） | replay 丢包下 0 空档、断流后不裁帧；latest 延迟更低但每次丢包付一个往返 |
| `--desktop-fast-cap` / `FAST_CAP` | 4500 kbps | 快档（链路采样 ≥1500 kbps 两次后切到 45% × 采样）的上限，配速跟在上限的 4/3。单条上行链路建议设成上行的 1/2；实测见 P2 结果页 |
| `--desktop-refill-kbps` | 135 | 空闲补细节的信用上限 |
| `SHAPE` | 无 | 仅实验室：时延 / 丢包 / 限速 / 断流 |

## 6. 验证到什么程度

平台：

| | Linux x86_64 | macOS arm64 | Windows x86_64 |
|---|---|---|---|
| `cargo test --workspace` + `neartc-video` 构建 | CI 绿，3 台真机 | CI 绿（macos-latest）+ 真机 VM | CI 绿（windows-latest）+ 真机 |
| Python 单测 | 过 | 过 | 过 |
| `check_restarts.py` 重启 / 换址 | 过 | 过（换址在 macOS 上退回同址新端口） | 过 |
| 两进程推流（CLI） | 过 | 过（含 1440p60） | 过 |
| 当观看端（B） | 全量矩阵 | P1 两臂 + P4 三臂（对 Linux，DERP 160 ms） | — |
| 当发送端（A） | 全量矩阵 | P4 两臂（对 Linux，DERP 160 ms） | — |
| bench 三臂 | 全量 | 观看端可以；发送端编不出对照臂 | 对照臂编不出（`lab.so` 是 Linux 构建） |
| 硬编解码 | 无 | 无（harness 里没有 VideoEncoder 路径） | 无 |

条件（Linux 单机回环 + 用户态整形器，三臂同表，数字见 [P2 结果页](VIDEO_P2_SHAPER_ZH.md)）：干净路径 TailRemote 延迟最低；一有 1% 丢包 TailRemote 丢 29% 帧、NearRTC replay 0 空档；500 kbps 上限 TailRemote 丢 71%；10 s 全断后 TailRemote 不恢复、NearRTC 0.2 s 续上；换路见 [P3](VIDEO_P3_SWITCH_ZH.md)。真实跨机路径（Linux → Mac，Tailscale DERP 160 ms）同一个方向：1% 丢包 TailRemote 上屏 73–75%、replay 100% 0 空档，见 [P4 §3](VIDEO_P4_PLATFORMS_ZH.md)。

## 7. 还差什么（封板前）

1. **产品侧**：屏幕采集、硬编、键鼠输入、安装 / 签名 / 升级——不在本仓库。
2. **Windows**：验到单机（构建、单测、重启 / 换址、回环推流）；两机 bench 和对照臂没在 Windows 上跑过；整形器配速的单测阈值按平台放宽（15.6 ms 定时器粒度）。
3. **macOS**：当发送端两臂、当观看端三臂都和 Linux 对跑过（DERP）；对照臂编不出来；换 IP 只验了换端口；硬编解码没有路径。
4. **跨平台只有一条路**：Mac ↔ Linux 经 Tailscale DERP（160 ms，中继），没有直连路径的数据；Windows 没参与两机。
5. **协议 / 安全**：预共享密钥、无 NAT 穿透、目录是单点、无协议版本号。
6. **证据的边界**：每格种子数见结果页（P2 关键格 3–4 个，跨机 1–2 个）；合成素材；真实键鼠到屏幕的延迟没测；Tailscale 漫游没在真机测（netns 模拟了地址变化）；1440p60 没在 bench 里跑。
