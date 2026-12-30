# P3：换路——地址变了、链路断了、目录重启，视频能不能续上

**接手入口** · [交接单](VIDEO_HANDOFF_ZH.md) · [用法](VIDEO_USAGE_ZH.md) · [P2 结果页](VIDEO_P2_SHAPER_ZH.md) · [P4 平台](VIDEO_P4_PLATFORMS_ZH.md)

交接单 P3 要的是「Wi-Fi 与有线双向切换、UDP 端口变化、双方同时换 IP、独立路径故障 → 控制面恢复、媒体恢复和卡顿分布」。2026-12-31 在 nearrtc-1 上用 netns + veth 搭了两个会换地址的端点（[p3net.sh](../network-lab/video/multihost/p3net.sh)），所有事件都对着同一条基线比。

## 1. 结论

1. **地址变了不用重启进程，画面几乎无感**：发送端换 IP、观看端换 IP、双方同时换 IP，监督进程在下一个 200 ms 轮询里发现目录里的地址变了，换密钥重建 worker，事件后 20–660 ms 内出下一帧——和基线本身的 hold 节奏（最长 233–237 ms）一个量级。16 场全部恢复。
2. **链路断了能续上，代价 = 断流 + 0.1–0.4 s**：断 2 s，NearRTC 两臂 2.09–2.13 s 后出帧；断 10 s，10.16–10.36 s。
3. **目录重启不打断已有媒体**：目录进程重启 1.5 s 期间画面照常（跨事件的空档 166 ms = 一次 hold），重启完 26–60 ms 换回新纪元。
4. **三臂同表只有「链路断、地址不变」这一格能做**：bench 把两端地址写死在 `--local`，TailRemote 的原生 host 也只绑一次地址，所以「换地址」这几格**缺 TailRemote 对照臂**（harness 限制，不是它不能漫游——TailRemote 真机的 ICE 重连在 [QHD.md](../network-lab/video/QHD.md) 的历史数据里是 1.3–8.4 s）。能做的这一格：断 2 s 三臂都是 2.1 s；断 10 s NearRTC 10.1 s、TailRemote 10.9 s（多 0.8 s）。
5. **Tailscale 漫游没在真机测**：这里模拟的是「IP 变了、下一跳变了」，真机 Wi-Fi↔有线切换还牵涉 Tailscale 自身的重连，没做。

## 2. 搭法

```
根命名空间：nearrtc-p3br0  10.77.0.254  ← 目录在这里（稳定地址）
  ├─ netns nearrtc-p3a（发送端）：nearrtc-p3a1 10.77.0.1 （路径 1）  nearrtc-p3a2 10.77.0.11（路径 2，平时 down）
  └─ netns nearrtc-p3b（观看端）：nearrtc-p3b1 10.77.0.2 （路径 1）  nearrtc-p3b2 10.77.0.12（路径 2，平时 down）
```

每条路径是一对 veth，宿主端挂在网桥上，所以端点换了路仍能到目录和对端。`a-move` = 路径 1 down + 路径 2 up（地址跟着变，像 Wi-Fi 换有线）；`a-link down|up` = 路径 1 的链路状态，地址不变。容器里网桥 IP 包会被 FORWARD 规则丢（ARP 能过、ICMP 不能），脚本在 `up` 时把 `net.bridge.bridge-nf-call-iptables` 置 0，`down` 时恢复。

端点用 `resumption.py` 的 `--local 0.0.0.0:端口`（通告通往目录的源地址），源是 ffmpeg testsrc2 → 1080p30，`--desktop-latest` / `--desktop-replay` 两臂；观看端 `frame_clock.py` 给每帧打时间戳。事件在流开始约 10 s 后触发，之后再看 35 s。bench 那部分用 `bench.sh` 在两个命名空间里跑 60 s `moving`，约 24 s 时断链 2 s / 10 s，三臂。

## 3. 数据

### 3.1 换地址 / 换端口 / 断链 / 目录重启（NearRTC 两臂，`resumption.py`）

「事件→下一帧」= 事件时刻到事件之后第一帧解码的时刻；「跨事件空档」= 覆盖事件时刻的那次停顿有多长。基线（无事件）里控制器本身会每几帧 hold 一次，≥150 ms 空档 58–87 次、最长 233–237 ms，所以看的是「有没有超出这个量级」。

| 事件 | latest：事件→下一帧 / 跨事件空档 | replay：事件→下一帧 / 跨事件空档 | 说明 |
|---|---|---|---|
| 基线（无事件） | — / 162 ms（一次普通 hold） | — / 197 ms | 1397 / 1397 帧 |
| 发送端换 IP（`a-move`，进程不重启） | 91 ms / 265 ms | 358 ms / 433 ms | 1392 / 1388 帧，和基线一样 |
| 观看端换 IP（`b-move`） | 21 ms / 162 ms | 367 ms / 431 ms | 1390 / 1374 帧 |
| 双方同时换 IP（`ab-move`） | 20 ms / 264 ms | 93 ms / 499 ms | 1390 / 1387 帧 |
| 发送端重启换端口（`a-port`，kill + 新端口起） | 重启本身 1.53 s，起好后 3 ms / — | 1.53 s，起好后 1748 ms / 1785 ms | 1400 / 1406 帧；1.5 s 是 ffmpeg + Python 冷启动 |
| 链路断 2 s（`a-link2`） | 2127 ms / 2133 ms | 2091 ms / 2165 ms | 1395 / 1380 帧 |
| 链路断 10 s（`a-link10`） | 10159 ms / 10230 ms | 10359 ms / 10466 ms | 1385 / 1372 帧 |
| 目录重启（`dir-restart`） | 重启 1.53 s 期间媒体不断（跨事件空档 166 ms = hold），之后 26 ms | 之后 60 ms | 1432 / 1419 帧 |

16 场全部恢复；每格 1 次。

### 3.2 链路断、地址不变（三臂，bench 在命名空间里，60 s `moving`）

| 断链 | latest | replay | tail（TailRemote） |
|---|---|---|---|
| 2 s | 事件→下一帧 2110 ms（空档 2066），上屏 1738 / 1799 | 2168 ms（2133），1735 / 1798 | 2145 ms（2133），1737 / 1799 |
| 10 s | 10145 ms（10100），上屏 1492 / 1798 | 10135 ms（10116），1493 / 1799 | **10908 ms（10883）**，1473 / 1798 |

和 P2 §8 的整形器断流对照着看：那次 10 s 全断 TailRemote 没恢复，这次真把链路 down 10 s 它 0.85 s 后续上了——区别在于整形器断流时控制通道和 TURN 都还在、只有媒体包被丢，TailRemote 的 ICE 一直认为连接活着；链路 whole down 时它的保活超时后才重连。两种都是真实会发生的情形，结论写成「TailRemote 10 s 断流后恢复慢或不恢复」。

## 4. 边界

- 换地址各格只有 NearRTC 两臂：bench 写死地址、TailRemote host 只绑一次，**缺对照臂**。
- 每格 1 次，没有种子；源是 testsrc2（大面积静止），所以基线本身有 hold 节奏，不能和 bench 的 `moving` 素材比帧率。
- 目录放在根命名空间的稳定地址上；真实部署里目录必须有稳定地址，这是 [RESUMPTION.md](../network-lab/video/RESUMPTION.md) 本来就写明的前提。
- 没测 Tailscale 漫游、没测 NAT 端口重绑定（容器里没有 iptables NAT）；`a-port` 用的是「重启换端口」。

## 5. 证据

本机 `~/.agents/projects/nearrtc/video-p0-1230/A-nearrtc-1/lab/p3/`：`p3.jsonl`（`multihost/analyze_switch.py` 输出）、`p3-events.tsv`（每场的事件时刻）、`p3.tsv`（52 步的 rc / 秒数）、`p3.tgz`（每场的 `frames.txt` / `frames.txt.summary` / `viewer.err` + bench 的 JSON 两半）。复现：`p3net.sh up` → §3.1 的命令在命名空间里跑 → `p3net.sh a-move` 等 → `p3net.sh down`；bench 那部分 `bench.sh viewer-start` 在 ns b、`bench.sh sender <mode> --seconds 60` 在 ns a，中途 `p3net.sh a-link down; sleep N; p3net.sh a-link up`。
