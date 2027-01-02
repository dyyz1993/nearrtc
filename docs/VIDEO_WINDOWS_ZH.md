# Windows 宿主与观看端（进行中）

目标：NearRTC 视频在 Windows 两端都能用、都量过——「封板给 macOS 和 Windows」里最大的空白。状态（2027-01-02 上午）：宿主和观看端的脚本写好了、回环在 CI 的 Linux / Windows 上都跑；**真机上还没编、没量**（等舰队借 Windows 机器）。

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

- `gdigrab` 只在**有桌面的会话**里采得到画面：Windows 的 OpenSSH 会话（session 0）没有桌面，会采到黑屏或直接失败。真机采屏要一个登录着的控制台 / RDP 会话——借机器时要问舰队。（macOS 宿主用的 ScreenCaptureKit 没有这个问题。）
- libx264 是软件编码（`ultrafast` / `zerolatency`，1080p60 在 4 vCPU 的虚拟机上约占 1–2 核）；Windows 上的硬件编码（Media Foundation `h264_mf`、NVENC）还没接，接法和 macOS 的 VideoToolbox 一样是把访问单元交给 `--avcc`。
- 观看端先用实验室的 pygame 上屏（软解软绘）；它量得出传输和「解码完成」，上屏节奏只能当参考。原生观看端另起一轮。
- Windows OpenSSH 的会话结束会连带杀掉 `Start-Process` 脱离启动的进程（P4 §2）：长跑要在会话前台跑，或用 fleet 的保活方式。
- 定时器：P4 已加 `timeBeginPeriod(1)`，对推流里 ~160 ms 的周期性小卡顿没有效果（46 → 46），那条卡顿的原因还没查清。

## 4. 下一步

1. 舰队的 Windows 机器上：`loopback.py` → 两进程回环 1080p60 → 到 Linux / Mac 的 DERP 路 → 有桌面会话就采真屏；全部记进 §5。
2. rd-bench 两张榜用 Windows 当观看端（录制观看端窗口）。
3. 硬件编码（`h264_mf`）和原生观看端。

## 5. 真机结果

（等机器。）
