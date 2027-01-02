# Windows 宿主与观看端（进行中）

目标：NearRTC 视频在 Windows 两端都能用、都量过——「封板给 macOS 和 Windows」里最大的空白。状态（2027-01-02 14:14–14:38，舰队 nearo-win-3 + nearrtc-1）：**宿主和观看端在 Windows 真机上跑通并量过**——回环 1080p60 最长空档 32 ms、真采屏 63 ms、跨机 DERP 路（往返 88–360 ms）两臂最长 170–185 ms、≥200 ms 空档 0 次；跨机第一遍暴露并修掉一个冷启动 bug（§5 第 4 行）。回环冒烟进了 CI（Linux / Windows 都跑）。仍是**实验室级**：软件编码、实验室观看端，不是产品级（§3、§4）。

## 1. 已经有的（实测）

| 层 | Windows 上现状 | 来源 |
|---|---|---|
| 传输库（Rust `nearrtc-netlab`） | CI `windows-latest` 上 `cargo test --workspace` 全过、`neartc-video.exe` 作为产物上传 | `ci.yml` |
| 监督进程（Python `resumption.py`） | P4 轮在 nearo-win-3 真机跑过：配对、三阶段重启、两进程回环 1080p30（753 帧 / 25 s） | `VIDEO_P4_PLATFORMS_ZH.md` §2 |
| 宿主（采屏 → 编码 → 记录） | **新**：`apps/windows/host.py`——ffmpeg `gdigrab` 采屏（或 stdin 原始 I420、或合成源）→ PyAV libx264（和实验室 `video.py` 同一档参数）→ `!IB` 记录喂给监督进程的 `--avcc`；监督进程要关键帧（`K`）下一帧就是关键帧，`B <kbps>` 改码率；每 2 秒一行 `host-stats`。不需要 Xcode，哪个平台有 PyAV 就能跑 | 本文 |
| 观看端 | 实验室现成的 `resumption.py viewer`（解密、门、按序交付）+ `frame_clock.py`（解码完成时刻）/ `bench_viewer.py`（pygame 上屏）；原生 D3D11 + Media Foundation 的观看端**还没做** | `multihost/` |
| 回环测试 | **新**：`apps/windows/loopback.py`——目录 + 宿主（合成源）+ 观看端同机，经 `--shape delay=120,loss=3`，断言「观看端拿到 ≥80% 编码帧、首条是关键帧、每条都解得开」；本机 macOS 实测 8 秒 242 帧 → 228（94%）、8 张关键帧、4 次 ≥150 ms 的停顿（每次修复一个来回）；CI 的 Linux / Windows 都跑 | 本文 |

## 2. 怎么跑

```bash
# 一次性：Python 3.12+，pip install av numpy cryptography；worker 从 CI 拿
#   （gh run download -n neartc-video-windows-x86_64 → crates/target/release/neartc-video.exe）
python -B apps/windows/loopback.py --seconds 10 --shape delay=120,loss=3     # 回环冒烟

# 宿主（采屏；配对密钥走环境变量 NEARRTC_PAIR_KEY 或 --key-file，不上命令行）
python -B apps/windows/host.py --directory <目录IP>:45780 --local <本机IP>:45782 \
    --size 1920x1080 --fps 60 --kbps 8000 --arm replay [--shape delay=120,loss=3] [--rate-control 8000]
#   其他源：--source raw（stdin 原始 I420，例如 ffmpeg 任何输入转 rawvideo 管进来）、--source synthetic

# 观看端（实验室现成）：记录模式给 frame_clock / bench_viewer
python -B network-lab/video/resumption.py viewer <目录IP>:45780 --local 0.0.0.0:45781 --records | python -B network-lab/video/frame_clock.py
```

## 3. 已知的坑与边界

- `gdigrab` 只在**有桌面的会话**里采得到画面：Windows 的 OpenSSH 会话（session 0）没有桌面，实测报 `Failed to capture image (error 5)`、一帧都没有。真机采屏要在登录着的控制台 / RDP 会话里起——这次是舰队在控制台会话（session 1）里代跑 `win-run.ps1` 拿到的。（macOS 宿主用的 ScreenCaptureKit 没有这个问题。）
- libx264 是软件编码（`ultrafast` / `zerolatency`，1080p60 在 4 vCPU 的虚拟机上约占 1–2 核）。硬件编码已接（`--encoder h264_mf` / `h264_nvenc` / `h264_qsv` / `h264_amf`，macOS 上还有 `h264_videotoolbox`；`--encoder list` 打印这台机器的 PyAV 有哪些、能不能打开），访问单元照样交给 `--avcc`；每个编码器各自守住实验室的三条约定（一张图一个包、每 `keyint` 张或 `K` 来了出关键帧、码率是自己守的目标）。边界：硬件编码器**不跟 `B` 改码率**（只有 libx264 跟），`--rate-control` 在硬件编码器上不起作用；Windows 的数见 §6。
- 观看端先用实验室的 pygame 上屏（软解软绘）；它量得出传输和「解码完成」，上屏节奏只能当参考。原生观看端另起一轮。
- Windows OpenSSH 的会话结束会连带杀掉 `Start-Process` 脱离启动的进程（P4 §2）：长跑要在会话前台跑，或用 fleet 的保活方式。
- 定时器：P4 已加 `timeBeginPeriod(1)`，对推流里 ~160 ms 的周期性小卡顿没有效果（46 → 46），那条卡顿的原因还没查清。

## 4. 下一步

1. rd-bench 两张榜用 Windows 当观看端（录制观看端窗口，分析器原样）；Windows 当宿主给红米 / Mac 观看端过两张榜。
2. 硬件编码已在代码里（§3、§6）；下一步是在有硬件的 Windows 机器上量（舰队 win-3 是 Server 2022 虚拟机、没有 GPU，只能量 Media Foundation 的软件编码器；NVENC / Quick Sync / AMF 要真有那张卡的机器），以及原生观看端（D3D11 + Media Foundation）。
3. 冷启动修法（62da03d）已回到红米上复测：连入的头几秒一次冻结都没有（`VIDEO_RDBENCH_ZH.md` §10.6）。

## 5. 真机结果（2027-01-02 14:14–14:38，nearo-win-3：Windows Server 2022、4 vCPU、控制台会话 Docker 用户的桌面 1024×768；全部实测）

| 步骤 | 结果 |
|---|---|
| 回环冒烟 `loopback.py`（合成源 960×540@30，经 `delay=120,loss=3`） | 编 301 帧 → 观看端拿到 292（97%）、10 张关键帧、首帧 0.8 s、≥150 ms 停顿 4 次（每次修复一个来回）→ **PASS**；同一条在 GitHub CI 的 Linux / Windows runner 上也过（`ci.yml` 的 `host-viewer-loopback`，7/7 绿） |
| testsrc2 1080p60 全速（ffmpeg lavfi 不节拍）→ `host.py --source raw` → 监督进程 → 本机 viewer → `frame_clock` | 10 秒编 1800 帧 ≈ **180 fps 端到端**（libx264 ultrafast 每帧 2.4–2.8 ms）；观看端解 1734 帧，最长空档 **16 ms**，≥150 ms **0 次** |
| 同上，按 60 fps 节拍（`-re`），8 Mbps，30 秒 | 编 1800 帧（29.3 s）；观看端解 **1737 帧**（首帧 1.8 s = 配对），最长空档 **32 ms**，≥150 ms **0 次**。对比 P4 的 `--desktop-i420` 路径（1080p30，25 秒 46 次 ≥150 ms、周期性 ~160 ms 小卡）：走 `--avcc` 记录输入的宿主没有那个节奏问题 |
| **真采屏**：`host.py --source screen`（gdigrab 控制台桌面 1024×768 @60，舰队在控制台会话里代起） | 20 秒编 1195 帧（每帧 0.4–1.3 ms）；观看端解 **1082 帧**，最长空档 **63 ms**，≥150 ms **0 次**。桌面是静止的，这一行证明「能采、能编、能传、能解」，不出运动画面的数 |
| 跨机：win-3 宿主 → nearrtc-1 观看端（Tailscale/DERP，ping 88–360 ms、均值 179），testsrc2 1080p60 4 Mbps，replay 臂，修前（7526e02 的 worker） | **冷启动 bug**：观看端还没交付首帧，接收端把它当「非 replay 臂」——首张关键帧的记录每 4 条就放弃一次、一次补片都不请求（事件 `gaveup=0, 12, 18, 26, 33…`），只能等下一张完整的关键帧 |
| 同上，修后（62da03d：没有臂指示之前按 replay 臂持窗口并请求补片；CI 绿后两台换 worker） | replay 臂：解 **1716 / 1800 帧**，最长空档 **185 ms**，≥150 ms 2 次（185 / 160），≥200 ms **0 次**，1 次放弃、3 次补片请求；latest 臂：解 **1715 帧**，最长 **170 ms**，≥150 ms 2 次，≥200 ms **0 次**，1 次放弃、2 次补片 |
| 跨机配对 | 目录绑在 win-3 的 Tailscale 地址上（TCP 45780），Linux 观看端跨机配对成功（Windows 防火墙没拦 Tailscale 口）；密钥两端 sha 前缀一致 |

读法：这些是「解码完成时刻」的数（实验室 viewer → frame_clock），不是上屏时刻；Windows 原生观看端做出来之前，Windows 这一端的「上屏」没有数。跨机那两臂的 170–185 ms 是 DERP 中继的抖动（ping 最大 360 ms）里一次修复的来回。

## 6. 硬件编码接上了（2027-01-02 20:25；CI 的 Windows runner 实测；真机的数等舰队 win-3）

`host.py --encoder <名字>`：`libx264`（默认）、`h264_mf`（Media Foundation：Windows 自带，机器有硬件编码器就用硬件的，没有就用微软的软件编码器）、`h264_nvenc`（NVIDIA）、`h264_qsv`（Intel Quick Sync）、`h264_amf`（AMD），macOS 上还有 `h264_videotoolbox`（开发时在本机试硬件路径用）。`--encoder list` 打印这台机器的 PyAV 有哪些、能不能打开、打不开的原因。每个编码器各自守住实验室的三条约定：一张图一个包、每 `keyint` 张或 `K` 来了出关键帧、码率是自己守的目标。PyAV 的 Windows 轮子里这些编码器都编进去了（`--enable-mediafoundation` / `nvenc` / `amf` / `libvpl`，FFmpeg 8）。

| 在哪 | 编码器 | 结果 |
|---|---|---|
| CI，Windows Server 2022 runner（PyAV 19.2.0，FFmpeg 8） | libx264，240 ms + 3% 整形 | 301 张 = 301 包，11 个关键帧（10 个周期 + 1 个按请求），观看端拿到 95%、解 95%，**PASS** |
| 同上 | **h264_mf**（微软软件编码器，runner 没有 GPU），`--keyint 600`（整遍不到一个周期关键帧） | 241 张 = 241 包，**2 个关键帧都是按请求出的**，观看端拿到 98%、解 98%，首个关键帧 0.48 s，≥150 ms 空档 0，**PASS** |
| 同上 | h264_nvenc / h264_qsv / h264_amf | 没有显卡：`Operation not permitted` / `Invalid argument` / `Unknown error`——预期；要真有那张卡的机器才能量 |
| 本机 Mac（开发时） | h264_videotoolbox，`--keyint 600` | 241 = 241，2–3 个关键帧按请求，观看端拿到 100%，PASS；libx264 同条件同样过 |

回环测试多了一条检查：`--keyint` 设得比整遍还长时，编码器出的第二个关键帧只能是观看端连入时请求的（监督进程的 `K`）——这是硬件编码器必须守的那条路（Media Foundation 读的是帧上的 `pict_type = I`，FFmpeg 把它翻译成 `CODECAPI_AVEncVideoForceKeyFrame`）；另外要求包数等于张数（编码器不许攒帧不吐）。

中途的坑：第一遍 CI 里 `h264_mf` 报 `Invalid argument`——我给的 `quality=speed` 在 FFmpeg 8 里已经是 0–100 的整数（老的 FFmpeg 才是预设名），改成不给 `quality`、加通用的 `LOW_DELAY` 标志（FFmpeg 把它翻译成 Media Foundation 自己的 `AVLowLatencyMode`）就开了（9c70c3d）。

边界（实测 / 代码实锤）：硬件编码器**不跟 `B` 改码率**（只有 libx264 跟；`--rate-control` 在硬件编码器上不起作用，宿主启动时打一行 `live-bitrate=False` 说明）；真机上的每帧耗时、真采屏经 Media Foundation、有 GPU 的机器上 NVENC / Quick Sync / AMF 的数——都还没有，等舰队 win-3 这一轮（§6 末尾补）。
