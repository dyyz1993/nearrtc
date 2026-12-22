# 需求记录：自建 TURN / 中继服务与网络条件控制

本文件记录用户提出的要求，避免遗忘。凡是与这些要求冲突的实现，以本文件为准。

## 背景

V0.1 验收里有一项「Relay 回退互通场景」（`docs/ISSUES.md` 第 15 项）。这一项需要真实的 TURN 服务才能验证：浏览器之间的 WebRTC 在直连失败时必须能通过中继建立连接。之前把它标为「需要外部 TURN 服务」，用户明确指出这个判断不成立——应当自己搭建。

## 用户要求（原话要点）

1. **自己搭一个中继服务**，不要依赖外部现成的 TURN 提供方。
2. **通过局域网方式提供服务**：服务在本机或局域网内可访问，不要求公网。
3. **在服务过程中加入 VPN 或其他手段来控制网络实际情况**，用来制造真实的网络条件（延迟、丢包、抖动、带宽限制、直连失败等），而不是只在模拟器里假想。
4. 这些要求要**写进文档**，避免后续忘记。

## 解读与落地方案

- 中继服务：在本机安装 `coturn`，监听局域网地址，提供 TURN over UDP/TCP。
- 网络条件控制：优先用 Linux network namespace 加 `veth` 配对，把 TURN 服务放在独立命名空间里，用用户态损伤代理或可用的 qdisc 控制该链路的延迟、丢包、抖动、带宽。
- 已知限制：本机内核未编译 `sch_netem` 等 qdisc 模块（`tc qdisc add ... netem` 返回 `Specified qdisc kind is unsupported`）。因此网络条件控制需要退化为：
  - 用户态代理做延迟/丢包/抖动/带宽整形（已有 `network-lab/scripts/run_adaptive_matrix.py` 的做法）；
  - 或用 namespace + `veth` 拓扑限制连通性，制造「直连不可达、必须走中继」的场景。
- VPN 作为可选手段：若本机允许创建 `tun` 设备，可以用 WireGuard 或类似方案在命名空间之间建立隧道并施加策略；若不允许，用 `veth` + 路由规则达成同样的连通性控制目标。

## 已验证的环境能力（2026-12-22 实测）

在本机逐项验证过，结果如下：

| 能力 | 结果 | 说明 |
|---|---|---|
| `coturn` 安装与启动 | 可用 | 4.6.1，UDP 3478 正常监听 |
| TURN 分配与转发 | 可用 | `turnutils_uclient` 8 个包全部收发，0 丢包 |
| 浏览器经 TURN 中继 | 可用 | headless Chrome 强制 `iceTransportPolicy: relay`，DataChannel 打开，候选对类型为 `relay` |
| `ip netns` | 可用 | 已创建 `nrtc-a` / `nrtc-b` 两个命名空间 |
| `veth` 配对 | 可用 | 两个命名空间之间 ping 通，0% 丢包 |
| `tun` 设备 | 可用 | `ip tuntap add` 成功 |
| WireGuard | 可用 | 已装 `wireguard-tools`，两个命名空间之间建立 `wg0` 隧道，ping 通，握手正常 |
| `tc` qdisc（netem / tbf / htb） | **不可用** | 内核未编译任何 qdisc 模块，`tc qdisc add` 一律报 `Specified qdisc kind is unknown`，`/lib/modules` 下无 `kernel/net/sched` |
| 用户态 UDP 损伤代理 | 可用 | 已在 `network-lab/scripts/run_adaptive_matrix.py` 中实现延迟、抖动、随机/突发丢包、令牌桶限速、重排、短时中断 |

## 落地方案（基于实测）

1. **中继服务**：本机 `coturn`，绑定回环或局域网地址，启用长期凭证认证。已验证浏览器能通过它建立 relay 候选。
2. **连通性控制**：`ip netns` + `veth` 把两端隔离，用路由/防火墙规则阻断直连，强制走中继。这可以在没有 qdisc 的情况下制造「直连不可达」。
3. **网络条件控制**：因为 qdisc 不可用，改为在真实 socket 路径上跑用户态损伤代理。延迟、丢包、抖动、限速都作用在真实收发的数据包上，测量值来自实际往返，不是模拟器常数。
4. **VPN 手段**：WireGuard 已实测可用。可以把它作为命名空间之间的隧道，再在隧道两端部署用户态损伤代理，形成「隧道 + 真实损伤」的组合。注意 WireGuard 本身不提供延迟/丢包能力，它只解决连通与封装，损伤仍需用户态代理或 qdisc。

## 验收标准

- 浏览器在直连被阻断时，能通过自建 TURN 中继完成 ICE 连接，DataChannel 可通。
- 能明确区分「直连成功」和「中继回退」两条路径，并在结果里记录所选候选对的类型（host / srflx / relay）。
- 网络条件（延迟、丢包等）在自建链路上真实生效，有测量数据佐证，不是模拟器数值。
- 全过程可复现：脚本化、参数化、可重复运行。

落地入口：`network-lab/turn/relay-fallback.sh`。直连探测要求候选对为 `host`；中继探测强制 `iceTransportPolicy=relay` 并要求候选对为 `relay`；没有 TURN 时中继探测必须失败。延迟在用户态 UDP 代理上实测。WireGuard 隧道由 `wg-path.sh` 提供，需要 root。

## 相关文件

- `docs/ISSUES.md` 第 15 项
- `ROADMAP.md` V0.1「Relay/TURN leg and cross-host negotiation」
- `web-rtc/` 现有互通基线
- `network-lab/` 网络实验室脚本
