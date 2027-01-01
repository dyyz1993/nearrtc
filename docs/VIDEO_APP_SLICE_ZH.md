# NearRTC 视频：应用竖切（macOS 宿主 + 观看端）结果与用法

**给谁看**：要决定「NearRTC 视频接到真实应用里离产品还有多远」的人，以及要接着做接入的工程师。读完知道：真实采集管线现在量出来是什么样、怎么复现、哪些数字还没量到。

分支 `feature/video-app`，代码在 `apps/macos`（Swift）和 `network-lab/video/resumption.py`（新增两种记录模式）。数字全部来自 2026-12-31 在舰队 mac-2 上的同机回环实测，证据在 `~/.agents/projects/nearrtc/video-app-slice-1231/mac-2/`（日志、CPU 采样、观看端解码帧截图）。跨机与弱网的第二轮见 [VIDEO_APP_CROSS_ZH.md](VIDEO_APP_CROSS_ZH.md)。

## 1. 一句话

**真实桌面采集 → VideoToolbox 硬编 → NearRTC → 硬解 → 上屏这条链在同机回环上是通的：点击到看见中位 72 ms、p95 110 ms（n=81，无一漏掉），1920×1200 约 25 fps、2.7 Mbps，两端合计吃掉约 12% 的一个核。** 这是第一次用真实编码器（而不是实验室的 libx264 文件源）量 NearRTC，之前交接单里缺的「真实管线」这一格有了数。它仍是同机回环、仍是在虚拟机上、仍然不是产品：跨机器链路、真实键鼠注入、GPU 占用这三样这轮没量到（§4）。

## 2. 做了什么

```
宿主 NearRTCHost（macOS）                                      观看端 NearRTCViewer（macOS）
ScreenCaptureKit ─▶ VideoToolbox H.264 ─▶ resumption.py sender --avcc ─▶ neartc-video
                                                                       │ NearRTC（UDP）
键鼠：TCP 45790 ◀─ InputClient ◀─ Metal 上屏 ◀─ VideoToolbox 解码 ◀─ resumption.py viewer --records ◀─ neartc-video
```

- **监督进程**多了两种「记录模式」：`--avcc`（发送端从 stdin 吃 `!IB` 记录 = 一帧，bit0 关键帧；传输层要 IDR 时往 stdout 写一行 `K`）和 `--records`（接收端把每帧按同样格式写 stdout）。传输内核一行没动。
- **宿主**：ScreenCaptureKit 采集 → `VTCompressionSession`（RealTime、High、禁重排、每 2 s 一个关键帧）→ 喂给监督进程；收到 `K` 就强制下一帧 IDR；键鼠事件用 CGEvent 注入；一个探针靶窗（点击翻转黑白）给时延探针用。
- **观看端**：监督进程 → `VTDecompressionSession`（BGRA）→ `CAMetalLayer` 上屏；键鼠经 TCP 发回宿主；探针每秒点一次，量「点击离开观看端 → 显示翻转的那一帧真正上屏」。
- **免权限替代**：`--source synthetic` 用画出来的帧代替屏幕（不需要屏幕录制）；没有辅助功能权限时，观看端的点击到达宿主后在进程内直接翻转靶窗（不需要注入）。两者都只少一两步，其余链路完全一样。
- 本机 `swiftc -typecheck` 干净，mac-2 上 `swift build -c release` 通过；监督进程单测 8/8（含穿过真实 worker 的回环用例）。

## 3. 数字

机器：舰队 mac-2（**VM**，macOS 26.6，1280×800 点 / 采集放大到 1920×1200，编码器 `paravirtualized:com.apple.videotoolbox.videoencoder.ave.avc`，解码同样硬解）。宿主和观看端在同一台机器上回环。所有数字都是**实测**。

| 指标 | 真实采集 90 s | 真实采集 60 s（系统弹窗还盖着靶窗中心） | 合成源 30 s |
|---|---|---|---|
| 点击→上屏 样本数 / 漏掉 | 81 / 0 | 53 / 0 | 23 / 0 |
| 点击→上屏 中位 | **71.7 ms** | 78.3 ms | 89.6 ms |
| p25 / p75 | 65.5 / 84.6 ms | 64.7 / 94.3 ms | — |
| p90 / p95 | 103.5 / 110 ms | 118.6 / 158 ms | — / 173 ms |
| 最大 | 167.8 ms | 253.0 ms | 184.9 ms |
| 宿主编码出帧 | 2246 帧 / 90 s ≈ **25 fps** | 1394 / 60 ≈ 23 fps | ≈ 10 fps（见 §4） |
| 码率（目标 8000 kbps） | 2.7 Mbps | 2.8 Mbps | 20 kbps |
| 关键帧 | 38（每 2.4 s） | 24 | 按请求 |
| 解码耗时 / 帧 | 3.7 ms | 3.7 ms | 4.6 ms |
| 到达→上屏 | 13 ms | 13 ms | 3.4 ms |
| 解码 / 显示丢帧 | 显示端丢 69（累计）| 丢 1978（累计）| — |
| CPU（单核口径，`ps` 2 s 采样平均） | 宿主 App 4.3% + 观看端 App 4.0% + 监督进程 1.5% + worker 1.4% + 目录 0.8% ≈ **12%** | ≈ 10.5% | — |

怎么读点击→上屏这个数：探针在观看端记下点击发出的时刻，再看是哪一帧上屏时第一次出现翻转，两个时刻都在观看端同一个时钟上。它包含：TCP 到宿主、宿主翻转靶窗、**等下一次屏幕采集（最多 40 ms，25 fps 下平均 20 ms）**、硬编、监督进程 + worker 收发、硬解、Metal 上屏。它不包含真实 CGEvent 注入那一步（§4）。

对比实验室数据：交接单里两机干净链路上三臂（latest / replay / TailRemote）都在时钟误差内（≈80 ms），那是「文件源 → libx264 → 网络」的链路，不含采集和显示。这轮 72 ms 里传输本身只占一小部分（解码 3.7 + 上屏 13 ms 可以直接量到），大头是采集节奏。

## 4. 没量到的、不能直接下的结论

- **跨机器链路**：这轮只有同机回环。两台机器之间加上 RTT（实验室 DERP 路径 160 ms）后是什么样，要再做一轮。
- **真实 CGEvent 注入**：宿主进程没有辅助功能权限（TCC 把 ssh 拉起的进程算在 `bash` 头上，加「+」要管理员密码、安全键盘态下合成键入被丢弃），所以点击是宿主收到 TCP 事件后在进程内直接翻转靶窗。少的是「窗口服务器把点击派发给窗口」这一步，**推断**在同机上是一两毫秒量级，未实测。
- **GPU 占用**：VM 的 `ioreg` 不给 `Device Utilization`，没法量。编码是硬编（`UsingHardwareAcceleratedVideoEncoder = true`）这一点是实测。
- **呈现时刻的精度**：这台 VM 的 `CAMetalDrawable.presentedTime` 恒为 0，呈现时刻改用 Metal 呈现回调被调用的时刻。真机上回调时刻和 `presentedTime` 的差距**推断**在一帧以内，未实测。
- **合成源的 10 fps**：VM 上用 CoreGraphics 画一帧 720p 要约 90 ms，合成源自己成了瓶颈，编码器没丢帧（`silent=0`、`encdropped=0`）。所以合成源的 90 ms 只能当「免权限跑通」的证据，不能和真实采集的 72 ms 比大小。
- **屏幕录制授权**：第 0 步发现 ssh 直接拉起的裸二进制在这台机器上就能采到整屏（采到的帧里有系统设置、Dock），但桌面同时挂着「“bash” 请求绕过系统私有窗口选取器」的弹窗，由舰队代答 Allow。别的机器上不能假设如此；`apps/macos/README.md` 给了 App 壳 + `open -a` 的正规路径。
- **fps 没到 30**：采集配置是 30 fps、编码器没报丢帧、宿主 `skipped=2`，但出帧只有 25 fps。瓶颈在采集侧（ScreenCaptureKit 在 VM 里的投递节奏）还是编码回调延迟，这轮没分离。

## 5. 用法

详细的参数说明在 [`apps/macos/README.md`](../apps/macos/README.md)，这里给最短路径。

### 5.1 构建（macOS 13+）

```bash
cargo build --locked --release --manifest-path crates/Cargo.toml --bin neartc-video
python3.12 -m venv ~/.venvs/nearrtc-video && ~/.venvs/nearrtc-video/bin/pip install cryptography   # 监督进程只需要这个
cd apps/macos && swift build -c release
cd ../../network-lab/video && ~/.venvs/nearrtc-video/bin/python -B -m unittest test_resumption      # 10 个用例，含真实 worker 回环和门的 --conceal 开关
```

两端共用一个配对密钥文件（64 个十六进制字符，mode 600）：`openssl rand -hex 32 > ~/.nearrtc-pair.key && chmod 600 ~/.nearrtc-pair.key`。两台机器时先 `shasum -a 256` 对指纹。

### 5.2 不需要任何权限：合成源回环（一台机器）

```bash
B=apps/macos/.build/release; L=network-lab/video; P=~/.venvs/nearrtc-video/bin/python
$B/NearRTCHost   --lab $L --python $P --key-file ~/.nearrtc-pair.key --source synthetic --width 1280 --height 720 \
                 --directory 127.0.0.1:45780 --local 127.0.0.1:45782 --input-port 45790 --run-seconds 60 --log-file /tmp/host.log &
$B/NearRTCViewer --lab $L --python $P --key-file ~/.nearrtc-pair.key --directory-here --directory 127.0.0.1:45780 \
                 --local 127.0.0.1:45781 --input-host 127.0.0.1:45790 --probe 1 --run-seconds 60 --width 640 --window-corner br \
                 --snapshot-dir /tmp/frames --log-file /tmp/viewer.log
```

### 5.3 真实采集（同机；两台机器就把 `--directory` 指到观看端、`--input-host` 指到宿主）

```bash
$B/NearRTCHost   --lab $L --python $P --key-file ~/.nearrtc-pair.key --directory 127.0.0.1:45780 --local 127.0.0.1:45782 \
                 --input-port 45790 --kbps 8000 --fps 30 --width 1920 --exclude-app NearRTCViewer --animate --run-seconds 90 --log-file /tmp/host.log &
$B/NearRTCViewer …同 5.2…
```

看日志不看系统 API：

- 宿主 `capture … encoder=hardware`、`capture-luma 0.6x`（接近 0 说明没真采到）、`accessibility trusted=true/false`、`host-stats frames= keys= kbps= skipped= encdropped=`；
- 观看端 `viewer-stats decoded= presented= dropped= unpresented= decode_ms= present_ms=`，每次点击一行 `probe {"id":..,"ms":..}`，退出时 `viewer-summary {"n","median_ms","p95_ms","max_ms","missed"}`；
- `--snapshot-dir` 把前 90 帧里的 7 帧存成 PNG，直接看观看端到底显示了什么。

### 5.4 权限

宿主需要**屏幕录制**（采集）和**辅助功能**（注入）。权限跟着「负责的进程」走：从 ssh 或 Terminal 里跑裸二进制，权限算在 `bash` / Terminal 头上。正规路径是包一个最小 App 壳再用 `open -a` 拉起：

```bash
apps/macos/make-app-shell.sh apps/macos/.build/release ~/Applications host
open -a ~/Applications/NearRTCHost.app --args --lab … --key-file … --log-file /tmp/host.log …
```

然后在系统设置里给 `NearRTCHost` 打开两项（ad-hoc 签名，重新构建后要重新授权）。没有辅助功能时探针照常工作（进程内翻转靶窗），只是量的不是真实注入。

## 6. 这轮踩的坑（都已修，记在提交里）

| 现象 | 原因 | 修法 |
|---|---|---|
| mac-2 编译失败，本机 typecheck 却干净 | 本机扁平化 typecheck 把 `import NearRTCWires` 删掉了，两个文件本来就漏写；Swift 6.4 把 `Data.withUnsafeBytes { raw in … }` 选成泛型重载 | 补 import；闭包参数标明 `UnsafeRawBufferPointer` |
| 单测 8/8 但回环用例一直 skip | 本机没有 worker 二进制；上机才跑出 `receive` 被我从 `async def` 改成了普通函数，`--records` 第一帧就崩 | 恢复 `async def`；回环用例改成按实时节奏喂帧、等最后一帧 |
| 观看端全部 `rejected` | `Wire.parseRecord` 把 `!IB` 的第 2 个字节（长度）当成了标志字节 | 取第 5 个字节 |
| 硬编起来就 `-12900` | macOS 26 的硬编拒绝 `MaxFrameDelayCount` | 可选设置，拒绝就记日志 |
| 一直请求关键帧 | `MaxKeyFrameInterval = 0` 等于除首帧外不出关键帧，观看端配对晚就永远等不到 | 每 2 s 一个关键帧 |
| 显示全部 `dropped` | 窗口被挡时呈现回调永远不来，忙标志卡死 | 150 ms 看门狗 + 窗口浮动置顶 |
| 探针值 −7800 万 ms | VM 的 `presentedTime` 恒为 0 | 回调时刻兜底 |
| 探针 n=0 | `NSWindow.center()` 按可见区域居中，靶窗偏了一百多点，取样点落到后面的白窗口 | 按整个显示器 frame 摆窗 |
| 探针靶窗中心被盖住 | 「bash」屏幕录制弹窗 | 舰队代答；第二轮 90 s 在弹窗消失后重跑 |

## 7. 下一步要拍板的

1. **跨机器再量一轮**（mac → Linux / mac → mac，含 DERP 路径）：看采集 + 显示加到传输上以后，弱网矩阵（1% 丢包、限速）下还是不是「replay 100% 到达」。
2. **接入 Nearo 产品**：把这套宿主/观看端做成 Nearo 的第二条视频路径（iOS / Android / macOS 端解码显示已有，缺 Windows 端），涉及产品仓和 2026-12-17「不换传输内核」的决定，需要你拍板。
3. **真实注入那一步**：要量的话需要在 mac-2 桌面上亲手输一次管理员密码把 `bash` 或 App 壳加进辅助功能。
