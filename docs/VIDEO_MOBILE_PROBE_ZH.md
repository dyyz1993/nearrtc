# NearRTC 视频：手机探针观看端——同一套 Rust 接收端跑进安卓和 iOS（第二轮：红米真机量到了，并抓到一个让安卓多等 130 ms 的流头问题）

**给谁看**：要知道「NearRTC 在手机上到底有多快」这件事现在走到哪、哪些数能信、哪些还不能信的人。读完知道四件事：传输库怎么进了手机（§2）；安卓真机（红米 Note 7）上点击→上屏中位 **104 ms**，拆开看传输只占 38 ms、剩下是手机解码和上屏，其中 130 ms 是流的 SPS 少了一句声明、安卓解码器按规范多等了 4 帧——发送侧补上就好了（§4）；iOS 模拟器通了但那个数不是 iPhone 性能（§3）；离「能封板的手机数据」还差什么（§6）。

## 1. 一句话

**Mac 观看端用的那套 Rust 接收端现在原样跑进了手机进程**（安卓 JNI、iOS C 接口），解码上屏后跑和 Mac 一模一样的点击探针。**安卓真机（红米 Note 7，Android 10）实测：点击→上屏中位 104–106 ms、p95 125–128 ms、54 次点击漏 0（两场）**；拆开是「离开传输 38–42 ms + 解码 57–59 ms + 上屏采样 7 ms」。途中抓到并修掉两件事：① 我自己的探针 App 在这台不给渲染回执的手机上每帧傻等 50 ms，把数字做成了 2.6 秒；② **Mac 宿主（VideoToolbox）发出来的 H.264 流 SPS 里没有 VUI bitstream_restriction，安卓硬解按规范缓冲 4 帧（≈130 ms）**——监督进程在加密前现在会补上（Mac/Windows 宿主共用这条路），红米上实测 204 → 106 ms。**模拟器上的 75 ms 不是 iPhone 的性能**（§3）；苹果自家解码器不等这个缓冲，所以这个问题只在安卓端出现。**第三轮（§7）：华为平板上 30 fps 的真基线是 88.9 ms，换成 60 fps 就是 58.0 ms（p95 67.7），进 Mac 观看端的区间；剩下解码器扣的一帧（17 ms）开关和组件都拿不掉，下一步试宿主每帧编两次。** **第四、五步（§7.1–7.2）：每帧编两次在 30 fps 下确实让解码器早放手（解码段 41 → 29）；但换到两台手机上（红米 Note 7、小米 8，安卓 10 的 OMX 解码器），60 fps 下解码器反而攒帧，延迟 108 → 280–410 ms，守 30 fps 的 105–108 ms 才是它们的底——帧率要按设备的解码器选。** 照 TailRemote 作者的公开横评 rd-bench 跑的两张榜在 `VIDEO_RDBENCH_ZH.md`。

## 2. 做了什么

| 层 | 之前 | 现在 |
|---|---|---|
| 传输 worker `neartc-video` | 收流路径全在二进制里，stdout 写帧、stdin 读 hold | 收流路径抽成库 `nearrtc_netlab::video`（`crates/nearrtc-netlab/src/video/`）；二进制只剩 argv ↔ stdio 的接线，`cargo test --workspace` 全绿，行为不变 |
| 发送端 SPS | 监督进程原样加密、转发 VideoToolbox 的 SPS（无 VUI） | `network-lab/video/sps.py`：按位解析 SPS，补 VUI bitstream_restriction（`num_reorder_frames=0`、`max_dec_frame_buffering=1`）；已有 VUI 或带 scaling matrix 的 SPS 不动；`resumption.py send()` 在**加密前**对关键帧调用（worker 只见密文，改在那里没用——场 10 实测）；7 个单测进 CI 的 lab-python，其中一个向量就是红米上抓到的那条 SPS |
| 观看端监督进程（Python） | 目录配对（HMAC 挑战）、起 worker、解密、关键帧门、hold 回写、200 ms 轮询换会话 | 移植成 Rust crate `nearrtc-probe`：`pairing` / `record` / `supervisor`；测试向量由 Python `hmac` 与 `cryptography` 生成；一个进程内模拟目录的单测盯着配对交换 |
| 安卓 App | 无 | `apps/android`：Java，MediaCodec 解码直接上 SurfaceView，PixelCopy 异步读探针 patch 的亮度（**不挡解码线程**），`Probe` 是 `Probe.swift` 的逐行移植，另外多记两个时间戳（离开传输、解码完成）把一次点击拆成三段；**不用 Gradle**：`javac → d8 → aapt2 → zipalign → apksigner` |
| iOS App | 无 | `apps/ios/NearRTCProbe`：直接复用 Mac 观看端的 `Decoder.swift` / `Probe.swift` / `InputClient.swift` / `Wires.swift`，`FrameView` 换成 UIView + CAMetalLayer；Rust 以静态库链进去；不用 Xcode 工程，`swiftc` 直接对 SDK 编 |
| 宿主 | 云 Mac 之间跑 | 合成画面源（`--source synthetic`，CoreGraphics 画帧 + 硬件编码）在本机就能起，不要屏幕录制和辅助功能权限 |

三处平台差异要记住：

- **iOS 的 `CAMetalDrawable` 没有 `addPresentedHandler`，也没有 `presentedTime`**。呈现时刻取 `present()` 之后第一个 display-link 节拍，和真实上屏差在一个刷新周期以内。
- **安卓的呈现时刻**：MediaCodec 的 `OnFrameRenderedListener` 时间戳优先；**红米 Note 7（Android 10）一次都不给**（9 场 0 次），这时取 PixelCopy 完成时刻——它读的是合成器正在显示的内容，比真实上屏晚一个刷新周期以内。HUD 里分开计数。
- **安卓硬解会按 SPS 的声明缓冲帧**：没有 VUI bitstream_restriction 时，H.264 规范允许解码器缓冲到 DPB 容量（1080p Level 4.0 是 4 帧）再出帧。Apple 的编码器不写这段、Apple 的解码器不等；高通/安卓的解码器等。所以这是「Mac 宿主 → 安卓观看端」这条组合特有的 130 ms，修在发送端一次解决（§4）。

## 3. iOS 模拟器：通了，但数不能当手机性能

条件：mac-5（Apple M5 Pro 虚拟机，6 核 / 10 GB），iPhone 27.2 模拟器，宿主和目录在同一台虚拟机上（合成画面 1920×1080、30 fps 目标、8 Mbps 目标），点击间隔 0.7 s，运行 40 s。

| 指标 | 实测 | 说明 |
|---|---|---|
| 配对 / 收流 | 1 个会话，`media_started` 一次，无换会话 | Rust 配对、解密、关键帧门在 iOS 上端到端成立 |
| 点击 → 上屏 | **n=60，中位 75.1 ms，p95 175.8 ms，最大 176.2 ms，漏配 0** | 双峰：宿主在虚拟机被模拟器拖到 6–17 fps，一帧间隔 ~100 ms，所以 p95 卡在 176 |
| 解码 | VideoToolbox，`hw_decode=no`（模拟器走宿主的软解） | 不是 iPhone 的硬解 |
| 呈现 | `present-base presented=0` → 回退到回调时刻；每 2 s 窗口 `dropped` 21–22 | 虚拟机 GPU 没有 present 时间戳，渲染 3 fps |

**结论**：这是「手机端能收、能解、能上屏、探针能配对」的功能证明，不是性能数。真 iPhone 的数要真机（签名另议）。

- 录屏（53 s，模拟器画面，合成画面源）：https://oss.docker.19930810.xyz:8443/7eeb6c8105937ef8b07d04fb8cbab0c7/nearrtc/mobile-probe-2026-01-01/683cffc8.mp4
- 截图（白底黑块 + 橙色扫条 = 合成画面的一帧，信箱式铺满）：https://oss.docker.19930810.xyz:8443/7eeb6c8105937ef8b07d04fb8cbab0c7/nearrtc/mobile-probe-2026-01-01/c01d7ed9.png

## 4. 安卓真机：红米 Note 7（Android 10，MIUI 11，骁龙 660）

条件：宿主和目录在本机 Mac（合成画面 1920×1080、30 fps、硬件编码），红米走家里 WiFi，点击间隔 0.7 s，每场 40 s，n=54。华为平板（DBY2-W00，EMUI 14）装了同一包，但用户在用、没量。

**怎么读这张表**：`ms` 是点击→上屏（和 Mac 观看端同一个口径）；`arr` 是点击→这帧离开传输层（NearRTC 交到 App 手里）；`dec` 是点击→解码器吐出这帧；三个数都在手机自己的时钟上，差值就是每一段花的时间。

| 场 | 改了什么 | 中位 ms | p95 | 最小 / 最大 | 漏配 | 离开传输 | 解码 | 上屏采样 | 备注 |
|---|---|---|---|---|---|---|---|---|---|
| 2 | 格式修对（AVCC→AnnexB），采样还挡着解码 | 2623 | 2957 | 2344 / 2979 | 27 / 51 | — | — | — | **作废**：440 帧全部「没有渲染回执」，每帧傻等 50 ms，消费 15 fps 追不上 30 fps，积压 2.6 s、`dropped 14`。是测量代码的瓶颈，不是传输 |
| 3 | 采样改异步，不挡解码 | 220.0 | 240.7 | 140.6 / 259.1 | 1 | — | — | — | 855 shown / 847 copies / 0 dropped，管线不再堆 |
| 4 | + 离开传输时间戳 | 212.5 | 243.0 | 120.6 / 252.7 | 0 | 41.2 | 171（解码+上屏合计） | | |
| 5 | + 解码完成时间戳 | 215.2 | 250.4 | — / 297.4 | 0 | 41.0 | 168 | 6 | |
| 6 | 解码器低延迟开关（operating-rate 给到 Short.MAX_VALUE） | — | — | — | — | — | — | — | 解码器拒绝配置（`OMX.qcom.video.decoder.avc` err 0x80001000），没有画面；改成阶梯尝试后不再发生 |
| 7 | 低延迟开关被接受（qti-low-latency + priority + operating-rate 60） | 215.7 | 231.8 | 150.6 / 239.6 | 0 | 42.4 | 163 | 10 | **没用**：解码段纹丝不动 |
| 8 | + 解码线程取帧等 15 ms（`drainwait=15`） | 204.4 | 226.0 | 144.9 / 233.8 | 0 | 36.8 | 160 | 8 | 省了约 10 ms：解码器刚吐出的帧不用等到下一帧才被取走 |
| 9 | + App 侧把 SPS 补上 bitstream_restriction（`spsvui=true`，验证假设） | **104.4** | **125.2** | **68.6 / 142.5** | 0 | 38.4 | **59** | 7 | 解码段 160 → 59 ms，就是 4 帧的等待没了 |
| 10 | 把改写做进 Rust worker 的 `send()` | 202.0 | 227.1 | 157.9 / 250.1 | 0 | 39.5 | 156 | 7 | **放错层**：监督进程在加密之后才把记录交给 worker，worker 只见密文，SPS 改写形同虚设；撤回 |
| 11 | **发送侧**：监督进程 `resumption.py send()` 加密前补 SPS（`sps.py`），App 侧重写关掉 | **105.7** | **127.5** | **80.2 / 135.2** | 0 | 41.9 | **57** | 7 | 和场 9 一致；红米收到的 SPS 14 字节带 bitstream_restriction；Mac 观看端用 VideoToolbox 硬解同一流 264/264 帧 0 失败 |

**结论（实测）**：
1. 这台 2019 年的手机上，NearRTC 传输（含 Mac 宿主合成、编码、WiFi、手机上的 Rust 接收端）**中位 38 ms**，和 Mac 观看端同机整体（48–62 ms，含解码上屏）是一个量级；点击→上屏的大头在手机自己的解码和上屏。
2. 解码段的 160 ms 里，**130 ms 是流的 SPS 没有 VUI bitstream_restriction 造成的**（H.264 规范允许解码器在无声明时按 DPB 容量缓冲，1080p Level 4.0 = 4 帧 = 133 ms @30fps；补上声明后实测少 100 ms）。高通解码器的低延迟开关对此无效。**修复在监督进程 `resumption.py send()`（加密前，`sps.py`）**，Mac/Windows 宿主共用，所有观看端都受益；红米上靠发送侧复测（场 11）和 App 侧改写（场 9）结果一致；Mac 观看端用 VideoToolbox 硬解同一条流 264/264 帧、0 失败（本机实测，VideoToolbox 对这段声明不敏感）。
3. 剩下的 ~59 ms 解码 + ~7 ms 上屏采样是这台手机的本底（2 帧左右），和 iOS 模拟器那次的 ~75 ms 是不同口径，不能互相替代。
4. 上屏时刻的量法：这台手机不给 MediaCodec 渲染回执，用 PixelCopy 完成时刻代替，比真实上屏晚一个刷新周期以内（60 Hz 下 ≤17 ms）；所以 104 ms 若有偏差是**偏保守**（真实值可能更小）。

**录屏 / 截图**（scrcpy 录红米屏幕；HUD 在底部，黑底白块 / 白底黑块是合成画面的两种状态，橙色是探针翻转块）：
- 场 11 录屏（发送侧修复，60 s）：https://oss.docker.19930810.xyz:8443/7eeb6c8105937ef8b07d04fb8cbab0c7/nearrtc/mobile-probe-2026-01-01/8ddc8d16.mp4
- 场 11 截图（30 s 处的 HUD：`0 with a render stamp`、`0 sps rewritten`、`delivered 767 / dropped 0`）：https://oss.docker.19930810.xyz:8443/7eeb6c8105937ef8b07d04fb8cbab0c7/nearrtc/mobile-probe-2026-01-01/85a470a0.png

**中途踩到、已修的坑**（都记在项目账本）：红米不给渲染回执（上面）；MIUI 对新包弹「USB 安装提示」要用 `miui-adb-install.sh`；push 进沙盒的配对密钥带了换行（65 字节）导致一直配不上对，Config 现在会 trim；`adb logcat -c` 走 WiFi 会卡，每次 adb 都套了超时；manifest 的 `screenOrientation="landscape"` 在这台 MIUI 上不生效（画面竖屏，SurfaceView 1075×605 居中）——探针读的是 SurfaceView 自己的缓冲，不影响数字。

## 5. 和 Mac 观看端怎么对

同一宿主、同一探针逻辑、同一百分位算法，差的只是解码/上屏那一层：

| 端 | 解码 | 上屏 | 呈现时刻 | 条件 | 中位 / p95 |
|---|---|---|---|---|---|
| Mac 观看端（第四轮，真实采集，latest 臂，1% 丢包 10 场） | VideoToolbox 硬解 | Metal → CAMetalLayer | `drawable.presentedTime`（虚拟机上回退回调时刻） | 同机 | 48.3–61.9 / 85.9–187.7 ms |
| iOS 模拟器（合成画面，虚拟机 6–17 fps） | VideoToolbox 软解 | Metal → CAMetalLayer | display-link 节拍 | 同机（虚拟机） | 75.1 / 175.8 ms（n=60） |
| 安卓红米 Note 7（本轮，合成画面，WiFi） | MediaCodec 硬解（高通 OMX） | SurfaceView | PixelCopy 完成时刻（设备不给渲染回执） | 跨机、WiFi | SPS 修复前 204–216 / 226–250 ms（4 场）；**修复后 104.4 / 125.2 与 105.7 / 127.5 ms**（场 9、11，n=54） |

要可比还得把宿主条件对齐（真实采集 vs 合成画面、帧率、臂）；本轮只对齐了探针和画面尺寸。

## 6. 离「手机上的数能信」还差什么

1. **宿主条件对齐**：用和 Mac 第四轮同样的真实采集 + 臂（latest）跑红米，表 5 才是同一张表；本轮是合成画面（静止画面 + 翻转块，码率极低，`kbps≈29`），不考验传输。
2. **2 Mbps 限速场**（`--shape`）在手机上各跑一组，看完整率。
3. **iOS 真机**：要用固定签名身份装到 iPhone（见 `~/.agents/docs/ios-dev-account.md`），模拟器的软解和虚拟机 GPU 都不能代表手机。苹果解码器不等 SPS 的缓冲声明（本机 VideoToolbox 实测通过），预期不会碰到安卓这 130 ms，但要实测。
4. 华为平板（EMUI 14，麒麟）同一包可以再量一组，看另一家安卓解码器是否同样吃这个 SPS 声明。
5. 真机上的上屏时刻仍是 PixelCopy 完成时刻（设备不给渲染回执），比真实上屏晚一个刷新周期以内；要更准得换一台给回执的设备（Mi 8 待试）。

## 7. 第三轮（2027-01-01 10:4x–11:2x）：点击延迟——换 60 fps 省 31 ms，解码器扣的那一帧拿不掉

用户看完 §1 的 104–106 ms 说「这个不行吧，这个还是要优化」。这轮在**华为平板 DBY2-W00（Android 12，高通 `c2.qti` 解码器）**上跑点击探针（合成画面 1080p、Wi-Fi、0.7 s 一次点击、40 s、不录屏；期间 Nearo App 在后台占 30–45% CPU，所有配置同条件）。探针自己修了两处才拿到真数：平板的渲染回执用的是另一个时钟（差了 10 天），现在离 PixelCopy 超过 1 s 的回执一律不信、改用 PixelCopy 完成时刻；取解码结果的等待改成可配。

**基线**：30 fps 合成源 **88.9 ms（p95 102.2，最小 66.0）** = 点击→离开传输 43.4 + 解码段 40.8 + 上屏 4.7。

| 配置（60 fps 除非注明） | n | 中位 ms | p95 | 点击→离开传输 | 解码段 | 上屏 |
|---|---:|---:|---:|---:|---:|---:|
| 30 fps，原样 | 48 | 88.9 | 102.2 | 43.4 | 40.8 | 4.7 |
| **60 fps，取帧等 45 ms** | 50 | **58.0** | **67.7** | 29.9 | 22.1 | 6.0 |
| 30 fps，取帧等 45 / 100 ms | — | — | — | 37.8 / 49.7 | 41.6 / 39.6 | — |
| 30 fps + `KEY_LOW_LATENCY` | — | — | — | 42.5 | 38.9 | — |
| 60 fps + `KEY_LOW_LATENCY` | — | — | — | 31.1 | 22.9 | — |
| 60 fps + 高通 vendor 低延迟键 | 53 | 59.2 | 83.0 | 32.8 | 21.9 | 4.5 |
| 60 fps + 解码回调模式（`async`） | 4 | 62.1 | 63.1 | 34.5 | 22.6 | 5.0 |
| 60 fps + 按名字选 `c2.qti.avc.decoder.low_latency` | 53 | 59.2 | 66.1 | 30.0 | 24.2 | 5.0 |
| 同上，取帧等 15 ms | 27 | 59.2 | 65.7 | 32.0 | 22.2 | 5.0 |
| 60 fps + `OMX.qcom.video.decoder.avc.low_latency` | 25 | 57.6 | 166.6 | 29.4 | 23.5 | 4.7 |
| 60 fps + 软解 `c2.android.avc.decoder` | 29 | 2617 | 2925 | 2528（积压） | 83.9 | — |
| 每帧后塞一个 AUD 分隔符（`nudge`） | 0 | 解码器一帧都不出 | — | — | — | — |
| `low_latency` 组件 + vendor 键 | 0 | 一帧都不出 | — | — | — | — |

读法：

- **解码段 = 一个帧间隔 + 7 ms**：30 fps 时 41 ms，60 fps 时 22 ms。高通这颗解码器要等**下一帧送进去**才吐上一帧，和等它多久、开关怎么设无关——`KEY_LOW_LATENCY`、vendor 键、系统里单独装的 `.low_latency` 组件、回调模式，全都一样。AUD 分隔符它不出画；软解 1080p60 跟不上（落后 2.5 s）。
- **60 fps 是这轮最大的收益**：88.9 → 58.0 ms（−31 ms），已经进 Mac 观看端 48–62 ms 的区间；不改一行业务代码，只是之前点击测试用的是 30 fps 合成源。
- 剩下能动的只有「扣一帧」那 17 ms：下一步试宿主 `--duplicate`（每帧编两次隔半帧，第二次几乎不花码率，让解码器半帧后就有「下一帧」），要云编宿主再量。
- 红米那 105 ms 是 30 fps + 开着录屏 + 骁龙 660 量出来的，换 60 fps 还没在红米上量（设备被占）。
- 表里 n 偏小的几场（回调模式 n=4、`OMX…low_latency` n=25）是宿主半路崩了，崩的原因见 7.1。

### 7.1 第四步（11:3x 起）：让解码器早放手——宿主每帧编两次

思路：解码器要等「下一帧进来」才吐上一帧，那就让宿主把每张画面编两次（`--duplicate`：同一张图紧接着再送一次编码器，时间戳隔半帧；第二次几乎全是跳过块，不花码率）。第一批（宿主 689a31a、探针 v23）：

| 配置 | n | 中位 | p95 | 点击→离开传输 | 解码段 | 上屏 | 读法 |
|---|---:|---:|---:|---:|---:|---:|---|
| 30 fps + 每帧编两次 | 55 | 109.8 | 166.5 | 76.4 | **28.8** | 4.6 | 解码段 40.8 → 28.8，思路成立；但传输段 43 → 76：解码线程是「喂一帧、等它出帧、再取下一帧」，帧一翻倍，它等出帧的时候新帧在排队，离开传输的时刻被拖后 1–4 个帧间隔 |
| 60 fps + 每帧编两次 | 20 | 2534 | 2878 | 2512（积压） | 16.8 | 4.9 | 每秒 120 帧喂不进去，越积越多，26 秒积到 2.5 秒 |
| 60 fps 对照（新二进制、不复制） | 11 | 62.0 | 62.7 | 33.2 | 23.2 | 5.6 | 宿主 12 秒时崩了（见下） |

两个 bug，都不在产品代码里：

1. **宿主的合成画面源会半路崩**：它在后台线程用 AppKit 画字（帧号、标题），CoreText 偶发撞到一个空颜色就抛异常退出——今天 4 场崩 3 场；回头看，之前「120 fps 合成源崩溃」和几场样本只有 4–11 个的，全是它。修法：字只在启动时在主线程画一次存成图，每帧只贴图（61e9620）。屏幕采集和视频源不画字，产品不受影响。
2. **探针的解码线程顺序不对**：先等解码器出帧、再去取下一帧；解码器又偏要下一帧进来才吐上一帧。修法：传输里有帧等着就先喂，喂完再等出帧（探针 v24）——v24 只喂不取，输出换个地方等，v25 改成每帧先无等待取走已解完的（见 7.2）。

### 7.2 第五步（12:3x–13:1x）：换到两台手机上量——老机器上 60 fps 反而更慢

平板用户在用，改在红米 Note 7（骁龙 660，安卓 10，`OMX.qcom` 硬解）和小米 8（骁龙 845，安卓 10，`OMX.qcom` 硬解——系统默认选的就是它）上量：同一宿主、同一探针（v25–v27）、Wi-Fi、0.7 s 点击、40 s、不录屏。平板的数列在旁边作对照。

| 配置 | 红米 Note 7 中位 / p95 | 小米 8 中位 / p95 | 华为平板 中位 / p95 |
|---|---:|---:|---:|
| 30 fps | **107.6 / 128.0** | **108.2 / 191.2** | 88.9 / 102.2 |
| 60 fps | 409 / 449 | 278 / 319 | **58.0 / 67.7** |
| 30 fps + 宿主每帧编两次 | 157 / 193 | 338 / 342 | 109.8 / 166（第一批） |
| 60 fps + 宿主每帧编两次 | 2493 / 2968 | 2525 / 2730 | 2534 / 2878（第一批） |
| 60 fps + 回调模式 | 192 / 223 | — | 62.1（n=4） |
| 60 fps + 低延迟提示（实时优先级、60 fps 工作率、高通开关） | 403 / 434 | 341 / 378 | 59.2 / 83.0（平板是 vendor 键） |
| 720p 60 fps | 110.7 / 137 | — | — |
| 720p 30 fps | 104.6 / 2299 | — | — |

三段拆开（中位，ms）：红米 30 fps = 42.0 + 59.4 + 6.2，60 fps = 135.7 + 268.9 + 4.4，回调模式 60 fps = 33.8 + 152.0 + 6.0；小米 8 30 fps = 46.8 + 54.7 + 6.7，60 fps = 172.8 + 99.1 + 6.6。

读法：

- **两台手机在 60 fps 下解码器会在内部攒帧**：回调模式里输入一到就喂，传输段 33.8 ms 正常，解码段却有 152 ms——帧照样 60 张/秒往外吐（不带点击探针时 `shown` 每两秒 120 张，两台都是），只是每张在解码器里待了约 150 ms 才出来；30 fps 下只待一帧 + 解码时间（约 59 ms）。所以不是吞吐不够，是延迟：这两颗安卓 10 的 OMX 解码器一收到 60 fps 就攒着，平板的 Codec2 解码器不这样（60 fps 下 22 ms）。
- **于是 60 fps、每帧编两次、回调模式、低延迟提示、降分辨率，在两台手机上全部更慢或持平**。这两台机器的底就是 30 fps 的 105–108 ms：传输 42–47 + 解码 55–59 + 上屏 6。
- 「每帧编两次」要多解一遍，解码器攒得更凶，只在有余力的设备上有意义（平板 30 fps 下解码段 41 → 29 已验证；平板 60 fps 下用修好的探针还没复测——平板用户在用）。
- 对产品的意思：**帧率要按设备的解码器选**——像平板这类（Codec2，60 fps 下解码段 22 ms）跑 60 fps 省 31 ms；像两台手机这类（OMX，60 fps 下解码段 150+ ms）守 30 fps。判据探针里现成：60 fps 下解码段是否远大于「一个帧间隔 + 10 ms」。

这一步顺手修掉的：

- 探针 v25：解码线程每帧「先无等待取走已解完的，再喂等待中的，再等出帧」。
- 探针 v26：画面不比窗口高。手机横躺时按屏宽铺的 16:9 画面比窗口高、被裁掉一截，探针读块的位置就偏了——小米 8 读到亮度 0.44 / 0.56（正常是 0 / 1），一半点击配错、配出的还是 800 ms 的假数；早上平板横过来的两场只剩 5 个样本也是它。
- 探针 v27：把实际用的解码器名字打进日志（排除「小米 8 默认是软解」的怀疑——不是，就是 `OMX.qcom.video.decoder.avc`）。
- 两个观看端同时活着（上一场跑完的探针留在后台配对）会让目录每 0.2 s 在两者之间翻转：宿主 45 s 重启 210 次会话，接收端绑不上自己的端口，一帧不到——现在每场结束就 force-stop。

### 7.3 产品规则（2026-01-01 定稿，待排进产品）：帧率跟着设备的解码器走

**一句话：开头按 60 fps 跑，看解码器每张画放在手里多久；不到「一个帧间隔 + 10 ms」就留 60 fps，超过了就叫宿主降到 30 fps。**

| 档 | 判据（实测可算） | 设备（已量） | 点击→上屏 | 动作 |
|---|---|---|---|---|
| 跟手 | 60 fps 下解码段中位 ≤ 27 ms | 华为平板（Codec2，22 ms） | 58 ms | 留 60 fps |
| 顺但不跟手 | 60 fps 下解码段中位 > 27 ms | 红米 / 小米 8（OMX，安卓 10，150–270 ms） | 278–409 ms | 降 30 fps → 105–108 ms |
| 30 fps 仍不达标 | 30 fps 下解码段中位 > 43 ms | （未遇到） | — | 依次试 `reorder`、`drainwait`、低延迟提示；都不行就是这个设备的底 |

怎么量（观看端自己做，不需要新消息）：会话开头的前 60 张送进解码器的画面，每张记「喂进去 → 吐出来」的时间，取中位；超过判据就通过输入通道（现在走点击的那条）给宿主发一个「最高 30 fps」的提示，宿主改编码器的帧时长并发一张新关键帧；之后每 10 s 复量一次，连续两次达标可以升回 60。代价是开头一次切换（约一张关键帧的时间）。

为什么不用解码器名字查表：解码器的名字跟着安卓版本和厂商固件变（平板是 Codec2 `c2.qti`、两台手机是 `OMX.qcom`，同一个名字在不同固件上攒不攒帧也可能不同），表会过时；量出来的数不会。

探针里现成的对照数：§7.2 表（两台手机 30 fps 105–108 ms 是底）、§7 表（平板 60 fps 58 ms）。

## 8. 怎么跑

```bash
# Rust 库 + 手机端 crate（Linux / macOS 均可）
cargo test --manifest-path crates/Cargo.toml --workspace --locked
# 监督进程的纯标准库部分，含 SPS 改写的向量测试（CI 的 lab-python 跑的就是这一行）
cd network-lab/video && python -B -m unittest test_bench_shaper test_bench_merge test_bench_channel test_refine test_sps
# 安卓 APK（需要 JDK、Android SDK build-tools/platform、NDK；不用 Gradle）
SDK=~/Android/Sdk apps/android/build.sh apps/android/build
# 只改了 Java 时复用上次的 .so，几秒出包。.so 不必本机交叉编：CI 的
# android-aarch64 任务每次推送都把它当产物上传（libnearrtc_probe-aarch64-linux-android）
gh run download -n libnearrtc_probe-aarch64-linux-android -D /tmp/probe-so
LIB=/tmp/probe-so/libnearrtc_probe.so apps/android/build.sh apps/android/build
# iOS 模拟器包（需要 rustup 的 aarch64-apple-ios-sim 和 Xcode）
apps/ios/NearRTCProbe/build.sh apps/ios/NearRTCProbe/build sim
# iOS 模拟器对同机合成宿主跑一场（目录、宿主、录屏、日志都由脚本起停）
OUT=/tmp/nearrtc-mobile/ios SECONDS=40 apps/ios/NearRTCProbe/run-sim.sh
```

安卓探针的 `files/probe.properties`：`directory`、`local`、`input`、`width`、`height`、`probe`（点击间隔秒）、`lowlatency`（解码器 vendor 低延迟键，默认 false）、`lowlatencykey`（Android 11+ 的 `KEY_LOW_LATENCY`，默认 false）、`codec`（按名字选解码器，空=默认 AVC）、`async`（解码器回调模式，默认 false）、`nudge`（每帧后塞 AUD，默认 false；高通上会不出画）、`drainwait`（解码线程取帧等待毫秒，默认 0）、`spsvui`（App 侧补 SPS 声明，默认 false；发送端已补）、`hud`（默认 true；录屏时 false，画面顶到屏幕最上，计数器每 2 s 进日志）、`play`（本地播放文件名，量录屏器门槛）、`pace` / `pacelag`（按流帧间隔排队上屏 / 刷新前多少毫秒交，默认 0 关；见 `VIDEO_RDBENCH_ZH.md`）、`conceal`（丢帧后继续解：门放开让缺口后面的帧进解码器、解码器用上一帧遮住缺口、缺的那帧只等 120 ms 就放弃，默认 false；桌面观看端是 `resumption.py --conceal`，见 `VIDEO_RDBENCH_ZH.md` §9.3）。配对密钥只走文件（安卓 `files/pair.key`、iOS `Documents/probe.json`、宿主 `--key-file`、目录 `NEARRTC_PAIR_KEY`），不上命令行。

点击延迟一场：`zsh ~/Project/temporary/nearrtc-mobile-local/lat-run.sh <name> <fps> <drainwait> <lowlatencykey> [pace] [pacelag] [nudge] [lowlatency] [async] [codec] [reorder]`（自己起目录和合成宿主、等宿主的输入端口、收日志、每场结束 force-stop 探针，打印 `LAT` 行：中位 / p95 / 三段，和 `HOST` 行：宿主活了几窗、最坏编码时间、崩没崩、会话重启次数）。环境变量：`S` 设备序列号；`FORCE=1` 不等设备空闲；`HOST` / `HOSTFLAGS` 宿主二进制与旗标（如 `--duplicate`）；`WH` 画面尺寸（默认 `1920x1080`）；`LP` 接收端口；`PROBE` 点击间隔秒（0 = 不点、不做 PixelCopy，只看解码吐帧）。同一时间只能有一个观看端在线。

## 9. 嵌进别的 App：两边的库接口（2026-01-01 晚，提交 807c8f3 起）

NearRTC 的两边现在都是一个 `.so` / 静态库里的 C 函数；发送端不再需要实验室的 worker 程序，观看端就是探针 iOS 嵌的那套。头文件 `apps/ios/NearRTCProbe/include/CNearRTCProbe.h`。约定：返回值 0 是成功，负数是错误；字符串由调用方给缓冲区、函数返回长度（-2 = 缓冲区太小）；直连模式下两边的密钥是同一个 32 字节「媒体密钥」（64 个十六进制字符）：发送端用它给每一帧加密（和实验室监督进程给 worker 做的一样），观看端用它解开，路径签名密钥也由它导出；怎么在两端之间交换是 App 自己的信令的事。安卓那个 `.so` 是另一个编译开关（`--features android`），走 JNI、不含这组 C 函数。

**观看端**（探针 iOS / 安卓就是这么嵌的）：

| 函数 | 做什么 |
|---|---|
| `nearrtc_probe_start(pair_key_hex, directory, local)` | 走实验室的配对目录起接收（探针用的）；`directory` 是配对目录地址，`local` 是本机绑定地址 |
| `nearrtc_probe_start_direct(media_key_hex, host, local)` | **不走配对**：拿媒体密钥 + 宿主地址直接起接收，会话不轮换；`local` 要给非零端口 |
| `nearrtc_probe_set_conceal(on)` | 丢帧后继续解（默认关） |
| `nearrtc_probe_poll(buffer, capacity, timeout_ms)` | 取下一帧（`index u32 ‖ flags u8 ‖ access unit`），解码器从这里喂 |
| `nearrtc_probe_stats` / `nearrtc_probe_status` | 统计 JSON（含 `srtt_ms`、`requests`、`concealed`）/ 状态文本 |
| `nearrtc_probe_stop()` | 停 |

**发送端**（宿主 App 的编码循环里调用）：

| 函数 | 做什么 |
|---|---|
| `nearrtc_sender_start(local, peer, media_key_hex, mode)` | 起发送路径；`local` 是发送端口（`ip:0` 自选），`peer` 是观看端地址，`media_key_hex` 是和观看端 `start_direct` 相同的媒体密钥；`mode` 三选一：`replay`（rd-bench 量的那条臂：修复尾包、重传缓存、快记录，**推荐**）、`balanced`（分片 + 校验）、`plain`（只分片） |
| `nearrtc_sender_push(flags, data, len)` | 送一帧编码输出（access unit）：库里先加密成记录、按调用顺序编号再上网络；`flags` 位 0 = 关键帧、位 1 = 发完停一下（静止画面）、位 2 = replay 臂的延迟形式；单帧最大 2 MB 减记录头 33 字节 |
| `nearrtc_sender_requests()` | 观看端至今要了几次关键帧——宿主拿它和上次比，变了就让编码器下一帧出关键帧 |
| `nearrtc_sender_link_kbps()` | 观看端量到的到达速率（kbit/s，没量到是 0）——编码器的目标码率跟着它走 |
| `nearrtc_sender_stats` / `nearrtc_sender_status` | 统计 JSON（推了几帧、每个路径发 / 错 / 跳了几个包、关键帧请求数、链路速率）/ 状态文本 |
| `nearrtc_sender_stop()` | 停：发过东西回 0，什么都没发回 1；路径线程在一个读超时（25 ms）内结束、端口随之释放 |

宿主一侧要做的事就三件：编码出帧就 `push`、看 `requests` 决定何时出关键帧、看 `link_kbps` 调码率。等待时间、重传、校验片这些都在库里，按往返和码率自适应（`VIDEO_RDBENCH_ZH.md` §10.4）。

**没做的**：直连模式（`start_direct` + 发送端）只有本机回环的端到端单元测试（同一进程里宿主推一帧、观看端收到并解开），还没在两台机器 / 真机之间走过，也没有 Android 的 JNI 版发送端；库还叫 `libnearrtc_probe`（CI 产物名同），改名要动 CI、iOS / 安卓打包脚本，放到下一轮；Windows 侧只有 CI 编出来的 worker（`neartc-video-windows-x86_64`），没有 Windows 上的宿主 App 或观看端 App 用这套接口；`replay` 臂之外的两个模式（`balanced`、`plain`）没有在真机上量过；发送端接口还没在真机上从一个宿主 App 走过。
