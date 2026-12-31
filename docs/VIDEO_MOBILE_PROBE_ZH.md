# NearRTC 视频：手机探针观看端——同一套 Rust 接收端跑进安卓和 iOS（第一轮：iOS 模拟器通、安卓包就绪待平板）

**给谁看**：要知道「NearRTC 在手机上到底有多快」这件事现在走到哪、哪些数能信、哪些还不能信的人。读完知道三件事：传输库怎么进了手机（§2）；iOS 模拟器上端到端跑通了、但那个数不是手机性能（§3）；安卓探针 App 已装到华为平板、只差平板在线就能量（§4）；要拿到真能封板的手机数据还差什么（§6）。

## 1. 一句话

**Mac 观看端用的那套 Rust 接收端（认证 UDP、分片、FEC、重放、按序交付）现在原样跑进了手机进程**——安卓（JNI）和 iOS（C 接口）各一个极简「探针观看端」，解码上屏后跑和 Mac 一模一样的点击探针。iOS 模拟器上已端到端跑通（60 次点击，漏配 0）；安卓 App 已编出、装上华为平板，但平板休眠后掉线，**本轮没量到安卓的数**。**模拟器上的 75 ms 不是 iPhone 的性能**，理由见 §3。

## 2. 做了什么

| 层 | 之前 | 现在 |
|---|---|---|
| 传输 worker `neartc-video` | 收流路径全在二进制里，stdout 写帧、stdin 读 hold | 收流路径抽成库 `nearrtc_netlab::video`（`crates/nearrtc-netlab/src/video/`）；二进制只剩 argv ↔ stdio 的接线，`cargo test --workspace` 227+65+34 全绿，行为不变 |
| 观看端监督进程（Python） | 目录配对（HMAC 挑战）、起 worker、解密、关键帧门、hold 回写、200 ms 轮询换会话 | 移植成 Rust crate `nearrtc-probe`：`pairing` / `record` / `supervisor` 三个模块；测试向量由 Python `hmac` 与 `cryptography` 生成；一个进程内模拟目录的单测盯着配对交换 |
| 安卓 App | 无 | `apps/android`：Java，MediaCodec 解码直接上 SurfaceView，每帧等 MediaCodec 的渲染回执后用 PixelCopy 读探针patch 的亮度，`Probe` 是 `Probe.swift` 的逐行移植（同样的 `id mod 10` 配对、同样的最近秩百分位）；**不用 Gradle**：`javac → d8 → aapt2 → zipalign → apksigner` |
| iOS App | 无 | `apps/ios/NearRTCProbe`：直接复用 Mac 观看端的 `Decoder.swift` / `Probe.swift` / `InputClient.swift` / `Wires.swift`，`FrameView` 换成 UIView + CAMetalLayer；Rust 以静态库链进去；不用 Xcode 工程，`swiftc` 直接对 SDK 编 |
| 宿主 | 云 Mac 之间跑 | 合成画面源（`--source synthetic`，CoreGraphics 画帧 + 硬件编码）在本机就能起，不要屏幕录制和辅助功能权限 |

两处平台差异要记住：

- **iOS 的 `CAMetalDrawable` 没有 `addPresentedHandler`，也没有 `presentedTime`**。呈现时刻取 `present()` 之后第一个 display-link 节拍，和真实上屏差在一个刷新周期以内；模拟器上这是唯一能拿到的时刻。
- **安卓的呈现时刻**取 MediaCodec `OnFrameRenderedListener` 的时间戳，设备不给就退到 PixelCopy 完成时刻（HUD 里分开计数）。

## 3. iOS 模拟器：通了，但数不能当手机性能

条件：mac-5（Apple M5 Pro 虚拟机，6 核 / 10 GB），iPhone 27.2 模拟器，宿主和目录在同一台虚拟机上（合成画面 1920×1080、30 fps 目标、8 Mbps 目标），点击间隔 0.7 s，运行 40 s。

| 指标 | 实测 | 说明 |
|---|---|---|
| 配对 / 收流 | 1 个会话，`media_started` 一次，无换会话 | Rust 配对、解密、关键帧门在 iOS 上端到端成立 |
| 点击 → 上屏 | **n=60，中位 75.1 ms，p95 175.8 ms，最大 176.2 ms，漏配 0** | 双峰：宿主在虚拟机被模拟器拖到 6–17 fps，一帧间隔 ~100 ms，所以 p95 卡在 176 |
| 解码 | VideoToolbox，`hw_decode=no`（模拟器走宿主的软解） | 不是 iPhone 的硬解 |
| 呈现 | `present-base presented=0` → 回退到回调时刻；每 2 s 窗口 `dropped` 21–22 | 虚拟机 GPU 没有 present 时间戳，渲染 3 fps |

**结论**：这是「手机端能收、能解、能上屏、探针能配对」的功能证明，不是性能数。真 iPhone 的数要真机（签名另议）。

- 录屏（53 s，模拟器画面，合成画面源）：https://oss.docker.19930810.xyz:8443/7eeb6c8105937ef8b07d04fb8cbab0c7/nearrtc/mobile-probe-2027-01-01/683cffc8.mp4
- 截图（白底黑块 + 橙色扫条 = 合成画面的一帧，信箱式铺满）：https://oss.docker.19930810.xyz:8443/7eeb6c8105937ef8b07d04fb8cbab0c7/nearrtc/mobile-probe-2027-01-01/c01d7ed9.png

## 4. 安卓：包就绪，等平板在线

| 项 | 状态 |
|---|---|
| `libnearrtc_probe.so`（aarch64，含 JNI） | nearrtc-1 用 NDK 27.1 交叉编译，1.09 MB |
| `nearrtc-probe-debug.apk` | 435 KB，debug 签名（证书 SHA-256 `ee07a707…56a4d`），`minSdk 24 / target 34`，已装到华为平板（DBY2-W00，EMUI 14） |
| 配置与密钥 | 已推进沙盒 `files/probe.properties`（目录 192.168.0.4:45780、本地 0.0.0.0:45781、输入 192.168.0.4:45790、1920×1080、0.7 s）和 `files/pair.key`（mode 600，不经命令行） |
| 本机宿主 | 合成画面源 1080p30 硬编（`encoder=hardware`，`enc_ms=14`）+ 目录，都在跑 |
| 阻塞 | **平板休眠后 WiFi 断，adb / ping 都不通**；要人唤醒并解锁。一条命令即可跑：`~/Project/temporary/nearrtc-mobile-local/android-run.sh <out> 40`（scrcpy 录屏 + logcat + 样本重算） |

## 5. 和 Mac 观看端怎么对

同一宿主、同一探针逻辑、同一百分位算法，差的只是解码/上屏那一层：

| 端 | 解码 | 上屏 | 呈现时刻 | 同机中位 / p95 |
|---|---|---|---|---|
| Mac 观看端（第四轮，真实采集，latest 臂，1% 丢包 10 场） | VideoToolbox 硬解 | Metal → CAMetalLayer | `drawable.presentedTime`（虚拟机上回退回调时刻） | 48.3–61.9 / 85.9–187.7 ms |
| iOS 模拟器（本轮，合成画面，虚拟机 6–17 fps） | VideoToolbox 软解 | Metal → CAMetalLayer | display-link 节拍 | 75.1 / 175.8 ms（n=60） |
| 安卓华为平板（待量） | MediaCodec | SurfaceView | `onFrameRendered` 回执 | — |

要可比还得把宿主条件对齐（真实采集 vs 合成画面、帧率、臂）；本轮只对齐了探针和画面尺寸。

## 6. 离「手机上的数能信」还差什么

1. **安卓真机跑一场**（平板解锁即可）：中位 / p95 / 漏配，加 HUD 里的 `unrendered`（华为给不给渲染回执）和 `copy failures`。
2. **iOS 真机**：要用固定签名身份装到 iPhone（见 `~/.agents/docs/ios-dev-account.md`），模拟器的软解和虚拟机 GPU 都不能代表手机。
3. **宿主条件对齐**：用和 Mac 第四轮同样的真实采集 + 臂（latest）跑手机，表 5 才是同一张表。
4. 2 Mbps 限速场（`--shape`）在手机上各跑一组，看完整率。

## 7. 怎么跑

```bash
# Rust 库 + 手机端 crate（Linux / macOS 均可）
cargo test --workspace --manifest-path crates/Cargo.toml
# 安卓 APK（需要 JDK、Android SDK build-tools/platform、NDK；不用 Gradle）
SDK=~/Android/Sdk apps/android/build.sh apps/android/build
# iOS 模拟器包（需要 rustup 的 aarch64-apple-ios-sim 和 Xcode）
apps/ios/NearRTCProbe/build.sh apps/ios/NearRTCProbe/build sim
# iOS 模拟器对同机合成宿主跑一场（目录、宿主、录屏、日志都由脚本起停）
OUT=/tmp/nearrtc-mobile/ios SECONDS=40 apps/ios/NearRTCProbe/run-sim.sh
```

配对密钥只走文件（安卓 `files/pair.key`、iOS `Documents/probe.json`、宿主 `--key-file`、目录 `NEARRTC_PAIR_KEY`），不上命令行。
