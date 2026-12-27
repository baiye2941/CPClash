# cpclash M0 Spike 测试方案与低成本环境策略

> 状态：阶段 A 已完成（实测结果见 [m0-spike-report.md](./m0-spike-report.md)）；阶段 B/C 待执行。本文与 [architecture-and-performance-plan.md](./architecture-and-performance-plan.md) 及 [frontend-design-plan.md](./frontend-design-plan.md) 配套，定义 M0 前置技术探路实验（S1–S4）的具体测法、Docker/虚拟机替代方案、统一度量口径与阶段退出标准。
>
> 修订日期：2026-12-27。

## 结论摘要

- **核心目的**：在进入 M1 正式开发前，用最小化一次性实验验证 4 个最高风险假设——**CPUI 托盘与内存回收（S1）、Concord 子进程 vs `concord-embed`（S2）、认证本地 IPC 与双托管切换（S3）、TUN 事务回滚与权限底线（S4）**。
- **低成本环境策略**：不需要凑齐三台实体设备。采用 **「Linux 宿主机（S1） + Linux Docker 沙箱（S2/S3/S4） + KVM Windows VM（Windows 专项） + GitHub Actions `macos-latest`（macOS 编译与非 GUI 验证）」** 分阶段推进。
- **Docker 边界**：Docker 共享宿主机 Linux 内核，非常适合 Linux 独立 network namespace 下的 TUN 破坏性测试、资源受限性能对照和多用户 IPC 隔离；但无法模拟 Windows 内核（Wintun / Named Pipe / Windows Service）、macOS 内核（utun / launchd）及真实桌面合成器/托盘会话。
- **产出物**：所有实测数据汇总至后续的 `docs/m0-spike-report.md`，据此冻结架构决策后正式进入 M1。

## 目录

- [1. 目标、原则与边界](#1-目标原则与边界)
- [2. 测试环境矩阵与三阶段推进路线](#2-测试环境矩阵与三阶段推进路线)
- [3. 四项核心实验详细设计](#3-四项核心实验详细设计)
  - [S1：CPUI 窗口、原生托盘与 `TrayIdle` 内存回收](#s1cpui-窗口原生托盘与-trayidle-内存回收)
  - [S2：Concord 子进程 vs `concord-embed` 同场对照](#s2concord-子进程-vs-concord-embed-同场对照)
  - [S3：认证本地 IPC 与「用户态 ↔ 特权服务」切换](#s3认证本地-ipc-与用户态--特权服务切换)
  - [S4：TUN 事务、破坏性回滚与防误伤](#s4tun-事务破坏性回滚与防误伤)
- [4. 统一度量口径与报告模板](#4-统一度量口径与报告模板)
- [5. 分阶段退出标准](#5-分阶段退出标准)

---

## 1. 目标、原则与边界

### 1.1 实验原则

1. **与正式代码隔离**：实验分支从 `dev` 切出（如 `spike/m0-stage-a`），`main` 保持仅用于发版；实验代码置于独立 `spikes/` 目录，不污染 `src/`；验证完毕保留关键结论与自动化脚本，抛弃一次性原型。构建与实验任务统一通过 Rust `xtask`（`cargo xtask`）编排，不使用 `cmake`/`ninja` 手动编排（如 Concord 底层加密子 crate 源码构建涉及原生依赖，通过 `xtask` 拉取预编译资产或在容器镜像中隔离处理，避免污染宿主机）。
2. **可复现、排除噪声**：性能与负载对比使用固定 `config.yaml`、本地回环可控服务端与目标 HTTP 服务，排除公网抖动；关键测试至少重复 5 轮，报告中位数与尾部（p95）。
3. **安全破坏**：TUN 强杀、路由污染与防误伤测试优先在隔离环境（Linux Docker network namespace / Windows 虚拟机快照）内执行，避免搞断开发宿主机网络。
4. **诚实标注局限**：虚拟机和容器的绝对时间/帧率仅用于同环境相对比较及功能/权限验证，**不直接作为实体低配设备的 L1/L0 硬预算**。

### 1.2 Docker 能测什么、不能测什么

| 能力维度 | Linux Docker 是否适用 | 原因说明 |
|---|---|---|
| Linux TUN 启停、强杀、防误伤 | **非常适用（强烈推荐）** | 独立 network namespace + `--cap-add=NET_ADMIN --device /dev/net/tun`，容器路由表弄乱秒删重建，宿主机零风险 |
| Concord 子进程 vs `concord-embed` 对比 | **非常适用** | 可用 `--cpus=2 --memory=2g` 模拟受限资源，本地容器网络零公网抖动 |
| Linux 多账号 IPC 权限隔离 | **非常适用** | 容器内轻松创建 `user_a` / `user_b` / `root`，验证 `SO_PEERCRED` 与目录权限 |
| CPUI 窗口、DPI 与原生托盘 | 不适用 | 依赖真实 Wayland/X11 桌面合成器与 StatusNotifierItem 宿主机服务，直接在 Linux 宿主机跑 |
| Windows Wintun / Named Pipe / 服务 | 不适用 | 容器共享 Linux 内核，无法运行 Windows 内核对象与服务管理器 |
| macOS `utun` / DNS / 菜单栏 | 不适用 | 容器无法运行 Darwin 内核与 AppKit 菜单栏 |

---

## 2. 测试环境矩阵与三阶段推进路线

### 2.1 环境矩阵

| 环境 | 成本 | 承担实验 | 数据定位 |
|---|---|---|---|
| **当前 Linux 宿主机** | 零成本（已有） | S1（CPUI 窗口、原生托盘、`TrayIdle` 内存与唤醒） | Linux 桌面真实行为与基线 |
| **Linux Docker 容器** | 零成本（已有） | S2（内核对比）、S3（Unix IPC 安全）、S4（Linux TUN 沙箱） | Linux 功能/安全/稳定性与成对相对对比 |
| **KVM / QEMU Windows 10/11 VM** | 免费评估镜像（Linux KVM 接近原生速度） | S3（Named Pipe DACL）、S4（Wintun 最低权限、服务与恢复）、Windows 托盘 | 功能、权限门禁与相对趋势（非实体机硬预算） |
| **GitHub Actions `macos-latest`** | 公开仓库免费 | macOS 编译、单元测试、`getpeereid` IPC、Concord 构建校验 | CI 持续保障非 GUI 兼容性 |
| **真机 Mac 或按小时云 Mac** | 发版前按需短期租用 | macOS `utun` 生命周期、DNS 恢复、`phys_footprint`、菜单栏托盘 | 发版前集中验收 |

### 2.2 三阶段推进路线

```mermaid
flowchart LR
    A["阶段 A：Linux 宿主机 + Docker<br/>(零额外硬件，立即启动)"] --> B["阶段 B：KVM Windows VM<br/>(补齐 Wintun 与权限门禁)"]
    B --> C["阶段 C：GitHub Actions + 按需云 Mac<br/>(macOS CI 与发版前验收)"]
```

- **阶段 A（立即执行，敲定约 70% 核心架构决策）**：完成 S1（宿主机）与 S2/S3/S4 Linux 部分（Docker），确定 CPUI `TrayIdle` 销毁/隐藏策略、Concord 默认集成形态、IPC 安全基线和 Linux TUN 状态机。
- **阶段 B（Windows 专项收口）**：在 KVM Windows 虚拟机内完成 Windows Wintun 权限、服务安装/崩溃恢复、Named Pipe ACL 与任务栏托盘验证，正式敲定 Windows core 权限门禁。
- **阶段 C（macOS 持续保障与发版前验收）**：先用 GitHub Actions 保证 macOS 编译和基础测试持续通过；在文档中诚实标记 `utun`/菜单栏待真机/云 Mac 验收，不阻塞 Linux 与 Windows 先行落地。

---

## 3. 四项核心实验详细设计

### S1：CPUI 窗口、原生托盘与 `TrayIdle` 内存回收

- **执行环境**：Linux 宿主机（真实桌面会话，记录 Wayland 或 X11 及桌面环境）；阶段 B/C 分别在 Windows VM 和 macOS 复测托盘表现。
- **实验物**：极简 `cpui` + `cpui-desktop` Demo（`800×600` 窗口、高 DPI 大窗口、模拟 10,000 行 `ui.list`、系统原生托盘菜单）。
- **测试步骤**：
  1. **空闲基线**：主窗口可见静止 60 秒，采样 CPU 唤醒次数与内存；
  2. **列表滚动**：快速滚动 10k 行列表，采样帧耗时 p50/p95 与内存峰值；
  3. **`TrayIdle` 隐藏窗口（hide）**：关闭主窗仅隐藏窗口，静止 30 秒采样内存；
  4. **`TrayIdle` 销毁窗口（destroy）**：关闭主窗并销毁窗口仅留托盘，静止 30 秒采样内存；随后点击托盘菜单重新拉起主窗，记录重开耗时；
  5. **托盘兼容性**：测试托盘图标显示、右键原生菜单勾选动态更新、锁屏/唤醒后图标存活与点击响应。
- **决策输出**：拍板关闭主窗进入 `TrayIdle` 采用「销毁」还是「隐藏」，并记录 CPUI 实测空闲基线。

### S2：Concord 子进程 vs `concord-embed` 同场对照

- **执行环境**：Linux Docker（`--cpus=2 --memory=2g`），同一容器网络内置本地可控代理服务端与本地目标 HTTP 服务。
- **实验物**：固定一份测试 `config.yaml`，编写两个极简驱动：
  - `spike-sidecar`：启动 Concord 子进程 + JSON-RPC 2.0（长度前缀帧 + session token 握手）；
  - `spike-embed`：宿主进程内拉起 `concord-embed`（分别测试 Tokio worker 数 = 2 / 4）。
- **测试步骤（成对重复 5 轮，取中位数与 p95）**：
  1. **启动**：冷/暖启动至首个代理 HTTP 请求成功耗时；
  2. **空闲**：无流量静止 60 秒的 CPU 时间（`utime + stime`）、线程数与内存；
  3. **吞吐与并发**：本地回环大流量传输（计算 CPU 秒/GiB）、`1k / 5k` 并发连接建立与关闭后的内存回落；
  4. **故障与退出**：`SIGKILL` 杀掉子进程测试重启恢复耗时；测试 `embed` 退出时端口/线程是否干净释放、有无全局 runtime/tracing 冲突；
  5. **工具链与坐标核查**：记录所用 Concord 固定 tag/commit 与 `cargo xtask` 构建/拉取方式（Rust 1.100+ 要求已由本机 `rustc 1.101.0` 核实）。
- **决策输出**：用实测数据决定 v1 默认采用子进程还是 `concord-embed`（同时结合 GPL-3.0-or-later 许可边界评估）。

### S3：认证本地 IPC 与「用户态 ↔ 特权服务」切换

- **执行环境**：Linux Docker（创建 `user_a`、`user_b` 与 `root`）；阶段 B 在 KVM Windows VM 验证 Named Pipe DACL 与 Windows Service。
- **实验物**：最小 `cpclashd`（支持 `--user` 普通用户态 与 `--service` 特权服务，共用同一套版本化本地 IPC 协议）+ 极简客户端。
- **测试步骤**：
  1. **身份隔离负向测试**：用非会话所属账号 `user_b` 连接 `user_a` 的 Unix Socket（`SO_PEERCRED`）或 Windows Named Pipe（DACL），验证**必须被拒绝**；
  2. **输入与资源安全**：传入路径穿越（`../../etc/passwd`）、超长报文、高并发请求洪泛，验证返回明确错误且进程不崩溃、不 OOM；
  3. **双托管切换**：普通用户态启动运行 `ManualPort` / `SystemProxy` → 模拟安装并启动特权服务 → 客户端平滑切换连接至特权服务 → 强杀服务并自动拉起，验证客户端自动重连与状态同步。
- **决策输出**：确认零提权开箱体验与特权服务边界安全可靠。

### S4：TUN 事务、破坏性回滚与防误伤

- **执行环境**：
  - Linux：Docker 容器（`--cap-add=NET_ADMIN --device /dev/net/tun`），保护宿主机网络不受破坏；
  - Windows：KVM Windows 10/11 VM（操作前创建干净快照，便于秒级回滚）。
- **实验物**：自动化启停脚本 + 故障注入；每次操作前后自动抓取路由与 DNS 快照做 diff：
  - Linux：`ip route show table all`、`ip rule`、`resolvectl status`；
  - Windows：`route print`、`Get-DnsClientServerAddress`；
  - macOS（阶段 C）：`netstat -rn`、`scutil --dns`。
- **测试步骤**：
  1. **幂等循环**：连续开启/关闭 TUN **20 次**，校验每次虚拟网卡、路由、DNS 均正确生效，关闭后与初始快照 100% 一致、无残留；
  2. **中途强杀恢复**：在 `Preparing` 与 `Active` 阶段直接 `SIGKILL` / 强制结束服务与 core；重启服务后校验准确进入 `RecoveryRequired` 并彻底清理登记的残留资源；
  3. **防误伤测试**：预先创建一条无关的虚拟网卡/测试路由，验证清理流程**绝不误删其他组件的路由规则**；
  4. **网络变化恢复**（宿主机/VM 适用场景）：断开重连接口或休眠唤醒，验证 `PlatformControl` 上报事件并自动软恢复，不出现“绿灯但断网”；
  5. **Windows 权限专项（阶段 B）**：实测 Wintun + Concord 在 Windows 服务下的最低可行权限，确认是否必须高权限托管 core，或能否由服务创建设备并安全委派给低权限 core。
- **决策输出**：验证 TUN 事务状态机在异常场景下不导致永久断网，并正式敲定 Windows core 运行权限方案。

---

## 4. 统一度量口径与报告模板

### 4.1 跨平台内存与耗时口径

| 平台 | 内存指标 | 耗时/CPU 指标 |
|---|---|---|
| Linux / Docker | `/proc/<pid>/smaps_rollup` 的 **PSS / USS**（辅以 RSS） | 单调时钟 + `/proc/<pid>/stat` `utime + stime` |
| Windows VM | **Private Working Set** 与 **Commit Size** | 高精度计时器 + 进程 CPU 时间 |
| macOS | **`phys_footprint`** | 单调时钟 + 进程 CPU 时间 |

> 说明：不要把单一 RSS 数字直接跨操作系统比较；每项指标必须绑定具体场景（窗口尺寸、DPI、流量状态、连接数）。

### 4.2 `docs/m0-spike-report.md` 报告模板

完成阶段 A（及后续阶段）后，按以下精简结构沉淀结论：

```markdown
# cpclash M0 Spike 实测报告

## 环境指纹
- OS / 内核 / 桌面环境（Wayland 或 X11）
- CPU / 内存 / 存储 / 容器或 VM 资源限制
- Rust 工具链 / Concord commit / CPUI 版本

## 实验结果汇总
- S1（CPUI 托盘与 TrayIdle）：可见空闲 / 滚动 / 隐藏 / 销毁 / 重开耗时
- S2（sidecar vs embed）：启动 / 空闲 / 吞吐 / 并发 / 故障恢复 / 实际 MSRV
- S3（IPC 安全与双托管切换）：负向用例通过率 / 平滑切换耗时
- S4（TUN 事务与 Windows 权限）：20 次 diff / 强杀恢复 / 防误伤 / 最低权限记录

## 架构冻结决策
- `TrayIdle` 策略：销毁 vs 隐藏
- 默认 Core 形态：Concord 子进程 vs `concord-embed`
- Windows Core 权限模式（阶段 B 冻结）
```

---

## 5. 分阶段退出标准

### 阶段 A（Linux 宿主机 + Docker）
- [x] S1 已在 Linux 宿主机实测完毕，明确 `TrayIdle` 采用**单二进制双进程（`--tray` 常驻 + `--window` 按需拉起、关窗 `exit(0)`）**，并记录原生托盘表现（详见 [m0-spike-report.md](./m0-spike-report.md) §2.1）。
- [x] S2 已在受限 Docker 环境完成 5 轮成对测试（`linux-gnu` `workers=2/4`）与 `concord-embed` 源码审计，冻结默认采用 **Concord 子进程侧车（`TOKIO_WORKER_THREADS=2`）**。
- [x] 已锁定 `cpui 0.4.3` / `concord v0.1.1+3` 实验坐标与 `xtask` 驱动方式（Rust 1.100+ 已由 `rustc 1.101.0` 核实）。
- [x] S3 Linux Unix Socket（`SO_PEERCRED`）隔离、输入边界及用户态↔特权服务切换全部通过（Rust 单测 4/4 + Docker 11/11）。
- [x] S4 Linux Docker TUN 20 次幂等循环、`SIGKILL` 残留 `ip rule` 发现、`RecoveryRequired` 定向清理与 `dummy99` 防误伤 diff 全部通过。

### 阶段 B（KVM Windows VM）
- [ ] Windows Named Pipe DACL 跨用户拒绝与服务崩溃重连通过。
- [ ] Windows Wintun + Concord 最低所需权限已实测记录，并完成信任域评估。
- [ ] Windows 原生任务栏托盘菜单可用。

### 阶段 C（macOS CI 与发版前验收）
- [ ] GitHub Actions `macos-latest` 编译与非 GUI 单元测试持续通过。
- [ ] 发版前在真机或云 Mac 完成 `utun`、DNS 恢复、`phys_footprint` 与菜单栏托盘验收。
