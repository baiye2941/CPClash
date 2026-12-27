# cpclash 架构与性能方案

> 状态：讨论收敛稿，尚未实现（M0 阶段 A 已完成，Linux 实测结论已冻结）。本文区分已确认决策、推荐方案和待验证项。配套前端与交互方案见 [frontend-design-plan.md](./frontend-design-plan.md)；M0 实验执行与低成本环境策略见 [m0-spike-test-plan.md](./m0-spike-test-plan.md)；阶段 A 实测报告见 [m0-spike-report.md](./m0-spike-report.md)。
>
> 资料核查日期：2026-12-26；修订日期：2026-12-27。

## 结论摘要

- **产品方向**：CPUI + **v1 纯 Concord**，Windows/macOS/Linux 桌面三端；TUN 是 v1 必备功能。
- **控制模型**：正交拆分 `CoreState`、`TakeoverMode (ManualPort | SystemProxy | Tun)` 与 `RoutingMode (Rule | Global | Direct)`，避免接管方式与分流策略耦合。
- **进程与权限**：UI 全程普通权限；普通权限用户态直连开箱即用，启用 TUN 时按需引导安装一次 `cpclashd` 特权服务，两者复用同一受认证本地 IPC 协议。Windows core 的运行权限待阶段 B spike 决定。
- **UI 生命周期与骨架**：5 个主视图（`Inspector` 收拢连接/日志/规则/DNS）+ `⌘K` 命令面板；v1 采用纯 OS 原生托盘菜单。**M0 阶段 A 已冻结为单二进制双进程模型**（`--tray` 常驻无渲染器约 `8.25 MiB` 零泄漏 + `--window` 按需拉起约 `21 ms` 首帧、关窗直接 `exit(0)`）。
- **配置管道与链式代理**：采用 `Base Profile + Override Layer → Compiled Config`（支持**三层渐进编辑 · 方案 C**：可视化开关 + `cpui::textarea` 轻量内置 Override 快编 + 外部编辑器协同），内置 **L0/L1 链式代理（`dialer-proxy` 可视化前置绑定与环路检测）**，保留 `Last Known Good` 回滚快照并支持三态校验。
- **Core 形态**：**M0 阶段 A 已冻结 v1 默认采用 Concord 子进程侧车**（默认 `TOKIO_WORKER_THREADS=2`，空闲 `USS = 4.35 MiB`、`28.35 ms` 启动、`29–46 ms` 崩溃自愈，隔离 GPL 边界）；`concord-embed` 经源码审计不作为默认形态；第二内核（Mihomo 或 sing-box）推迟至 M3/v2+ 按产品定位评估。
- **Engine 设计**：强类型命令、按领域划分的只读视图、有界更新、TUN 生命周期事务（含 `RecoveryRequired` 登记资源定向清理）；UI 线程不执行阻塞工作。
- **性能预算**：早期绝对数字不设硬门槛。先在三端低配代表设备完成纵向原型和测量，再批准 L1/L0。

## 目录

- [1. 项目目标](#1-项目目标)
- [2. 决策记录](#2-决策记录)
- [3. 技术核查与约束](#3-重要技术核查与约束)
- [4. 推荐架构](#4-推荐架构)
- [5. TUN 服务与安全设计](#5-tun-服务与安全设计)
- [6. v1 功能范围](#6-v1-功能范围建议)
- [7. 性能预算方法](#7-性能预算方法)
- [8. 模块与 workspace 演进](#8-模块与-workspace-演进)
- [9. 实施里程碑](#9-实施里程碑)
- [10. Spike 验收清单](#10-spike-验收清单)
- [参考资料](#参考资料)

## 1. 项目目标

cpclash 是一个使用 Rust 开发的 Windows、macOS、Linux 桌面代理客户端，使用 CPUI 构建原生 UI，并管理 Concord 等成熟代理 core。产品参考 FlClash 和 Clash Verge Rev，目标是功能完整、资源占用可控、界面现代，并让 TUN 在 v1 可用。

性能目标不能只由 core 吞吐决定。需要同时约束：

- **数据面**：吞吐、CPU/流量、延迟、并发连接、TUN 的资源使用。主要由 core 决定。
- **控制面**：启动、配置应用、进程管理、事件传递、订阅与日志处理。由 cpclash 自身负责。
- **UI**：帧耗时、输入反馈、空闲唤醒、大列表处理和呈现缓冲。CPUI 与应用数据结构共同决定。
- **系统集成**：TUN、系统路由/DNS、系统代理、服务恢复和安装体积。

## 2. 决策记录

### 已确认

| 项目 | 决策 |
|---|---|
| 平台 | Windows、macOS、Linux 桌面三端 |
| UI | CPUI，当前资料版本为 0.4.x；Apache-2.0 |
| Core | **v1 纯 Concord 子进程侧车**（默认 `TOKIO_WORKER_THREADS=2`，已由 M0 阶段 A 冻结）；第二内核（Mihomo 或 sing-box）推迟至 M3/v2+ 按产品定位评估 |
| TUN | **必须进入 v1** |
| 授权 | Concord 为 GPL-3.0-or-later，项目按 GPL-3.0-or-later 规划；发版前仍需审计完整依赖树 |
| 特权体验 | 用户接受安装一次特权服务；UI 保持普通权限 |
| Windows core 权限 | 暂不决定；先通过 spike 验证最低权限和设备交接路径 |
| 基准硬件 | 只定义一个低配硬件等级；各 OS 使用该等级的代表设备，分别报告数据 |
| 代理控制模型 | 正交拆分 `CoreState`、`TakeoverMode (ManualPort \| SystemProxy \| Tun)` 与 `RoutingMode (Rule \| Global \| Direct)` |
| 零提权开箱体验 | 普通权限用户态直连开箱即用（`ManualPort` / `SystemProxy`）；开启 `TUN` 时再按需引导安装一次 `cpclashd` 特权服务，共享同一本地 IPC 协议 |
| UI 骨架与托盘 | 5 个主视图（`Inspector` 收拢连接/日志/规则/DNS）+ `⌘K` 命令面板；v1 采用纯 OS 原生托盘菜单（快控浮窗排入 v1.1）；详见 [frontend-design-plan.md](./frontend-design-plan.md) |
| TrayIdle 生命周期 | **单二进制双进程**：`--tray` 常驻（无 `FontSystem`/渲染器，约 `8.25 MiB` 零泄漏）+ `--window` 按需拉起、关窗直接 `exit(0)`（取代单进程隐藏/重建窗口） |
| 链式代理 | **L0（链路展示）+ L1（基于 Override 层的可视化 `dialer-proxy` 前置绑定与环路检测）**纳入 v1 |
| 配置编辑策略 | **三层渐进（方案 C）**：可视化 Override 开关 + `cpui::textarea` 轻量内置 Override 快编（配合 `~2 ms` Dry-Run 校验，超阈值提示外编）+ 外部编辑器打开原文件与变更感知 |
| 构建与自动化 | 统一采用 Rust `xtask`（`cargo xtask`）编排构建、spike 与打包任务，不使用手写 `cmake`/`ninja` 编排脚本 |
| Git 分支策略 | `main` 仅用于发版；`dev` 作为默认开发分支；M0 等实验分支从 `dev` 切出 |

### 推荐但尚未冻结

1. Windows core 最低所需权限与设备交接路径（待阶段 B KVM Windows VM 实测后冻结）。
2. macOS `utun`、DNS 恢复与菜单栏托盘验收（待阶段 C 真机/云 Mac 验收）。
3. 所有未经实体低配代表设备测量的绝对性能数字（L1/L0 预算）均不作为硬门槛。

## 3. 重要技术核查与约束

### 3.1 Concord 的集成方式

Concord 提供两种宿主集成方式：

- 桌面文档描述 **Concord 子进程 + JSON-RPC 2.0**；
- `concord-embed` 在宿主进程中创建 runtime、core 和 RPC Hub。

Embed 的工程约束：

- 会创建独立的多线程 Tokio runtime；worker 数应明确配置并测量；
- Hub 的 `send` 会复制消息并投入内部无界 channel，宿主仍需限制自己的输入队列；
- embed 初始化的 `privileged` 报告值为 `false`，需在服务实际身份下验证能力与访问范围；
- 当前 Concord workspace 要求 Rust 1.100（已核实：当前开发环境 `rustc 1.101.0` 满足要求），且 `concord-embed` 标记为 `publish = false`；
- 构建包含原生依赖。使用时固定 tag/commit、锁定 `Cargo.lock`，升级时运行 adapter contract tests。

Concord 子进程路径包含长度前缀 JSON 帧（`u32 LE`）和 `concord-ipc/1` HMAC-SHA256 双向握手。**M0 阶段 A 已完成实测与源码审计**：

- `config.apply` 后必须显式调用 **`engine.start`** 才会打开代理监听端口；
- 官方 `v0.1.1+3` `x86_64-unknown-linux-gnu` 动态依赖 **`GLIBC_2.38+`**（Ubuntu 24.04+、Arch/CachyOS 可直接运行，Debian 12 glibc 2.36 无法直接运行）；`x86_64-unknown-linux-musl` 动态依赖 `/lib/ld-musl-x86_64.so.1`、`libstdc++.so.6` 与 `libgcc_s.so.1`（并非纯静态链接），Linux 打包分发须明确目标 libc 基线；
- `concord-embed` 源码审计确认其面向移动端 C ABI，硬编码 `privileged: false` 且 `Process::start` 修改全局 `panic::set_hook`、`tracing` 与 `SIGPIPE`；结合侧车实测极低占用（空闲 `USS = 4.35 MiB`、`28.35 ms` 启动、`29–46 ms` 自愈），**v1 冻结采用 Concord 子进程侧车**。

### 3.2 TUN 的平台差异

| 平台/路径 | Concord 现有行为 | 设计影响 |
|---|---|---|
| Unix inherited descriptor | `tun.start` 可接收宿主交付的 descriptor；继承设备的路由由宿主管理 | 宿主仍负责路由/DNS 应用、回滚和清理 |
| Windows | 当前 TUN API 没有相同的 inherited descriptor 路径 | core 需要走自己的设备启动路径；服务/core 最低权限待实测 |
| Linux auto-route/auto-redirect | 失败回滚和异常退出后的残留规则需要处理 | 测试清理行为，并限制同 namespace 的 TUN owner 数量 |
| macOS utun | 设备、路由和 DNS 生命周期需单独验证 | Unix descriptor 能力不能直接证明 macOS 权限分离已完成 |

因此，“安装一次服务 + core 普通权限 + 三端统一 FD 交接”尚未得到证明。服务可以是 TUN owner，但 core 是否需要在服务上下文运行，需逐平台 spike 确认。

## 4. 推荐架构

### 4.1 逻辑拓扑

```mermaid
flowchart LR
    subgraph UserSession["用户会话：普通权限"]
        UI["cpclash-ui<br/>CPUI"]
    end

    subgraph ServiceContext["服务上下文：权限待 spike"]
        Service["cpclashd<br/>安装一次的服务 / 唯一 TUN owner"]
        Engine["Engine<br/>生命周期 / 能力 / 规范化视图"]
        Platform["PlatformControl<br/>TUN / 路由 / DNS / 系统代理"]
        Adapter["CoreAdapter"]
        Sidecar["Concord 子进程<br/>基线候选"]
        Embed["concord-embed<br/>spike 候选"]
    end

    UI <-->|认证本地 IPC<br/>命令 / 快照 / 增量| Service
    Service --> Engine
    Engine --> Platform
    Engine --> Adapter
    Adapter -. 二选一，spike 后决定 .-> Sidecar
    Adapter -. 二选一，spike 后决定 .-> Embed
```

进程拓扑是部署建议，不要求第一步就拆成多个 Cargo crate。`cpclashd` / Engine 支持**用户态直连**（普通权限开箱即用 `ManualPort` / `SystemProxy`）与**特权服务**（按需安装以管理 `TUN`）双托管形态，两者对外暴露同一套版本化本地 IPC 协议，确保 UI 无需分支业务逻辑。服务必须保证单一 TUN owner；profile、连接数据和 IPC 权限按用户隔离。服务不监听未认证 TCP 端口。

UI 生命周期已由 M0 S1 实测冻结为**单二进制双进程模型**并与 IPC `ViewMask` 强联动：`--tray` 常驻进程（不加载 `FontSystem`/渲染器，仅订阅极轻摘要，实测约 `8.25 MiB PSS` 且连续 6 轮零泄漏）；`--window` 子进程在用户点击托盘时按需拉起（实测冷启首帧 `20.4–22.3 ms`），关闭主窗口直接 `exit(0)` 由操作系统 100% 回收渲染缓冲与 glibc `[heap]`。v1.1 规划按需扩展 `QuickPanel`。

### 4.2 Engine module 与 interface

Engine 是 UI 和 core 之间的深模块。UI 不直接依赖 Concord JSON-RPC 类型或 Mihomo REST 路径。界面读取服务维护的规范化视图，发送强类型领域命令：

```rust
// 说明性草图，不是冻结的公开 API。
trait EngineClient {
    fn subscribe(&self, views: ViewMask) -> ViewSubscription;
    fn submit(&self, command: Command) -> Result<CommandTicket, SubmitError>;
}

trait ViewSubscription {
    fn snapshot(&self) -> Arc<ViewSnapshot>;
    async fn changed(&mut self);
}

enum CoreState { Stopped, Starting, Running, Degraded, Error }
enum TakeoverMode { ManualPort, SystemProxy, Tun }
enum RoutingMode { Rule, Global, Direct }

struct ConnectionsQuery {
    filter: Option<String>,
    sort_by: ConnectionSortKey,
    sort_dir: SortDir,
    paused: bool,
}

struct LogsQuery {
    min_level: LogLevel,
    filter: Option<String>,
    paused: bool,
}

enum Command {
    SetTakeoverMode(TakeoverMode),
    SetRoutingMode(RoutingMode),
    ValidateProfile(ProfileId),
    ApplyProfile(ProfileId),
    SelectNode { group: GroupId, node: NodeId },
    RunDelayTest { targets: Vec<NodeId> },
    CloseConnection(ConnectionId),
    QueryDns { name: String, record_type: DnsRecordType },
    RunDiagnostic,
}
```

正式 interface 还必须写清：命令排队/取消、错误类型、能力缺失、确认与视图更新的先后关系、连接标识在 core 重启后的有效期、查询切片与 `paused` 冻结快照语义，以及队列过载时的行为。

`PlatformControl` 除 TUN / 路由 / DNS / 系统代理控制外，还需向上报告 `SystemEvent`（如 `PowerResume`、`NetworkInterfaceChanged`），由 Engine 触发轻量接口探测、DNS 刷新或 TUN 软恢复，并推送短暂状态变更通知给 UI。

**UI 线程规则**：CPUI 的 `ui()` 只读本地投影、构建组件并提交轻量命令。Profile 解析、网络请求、core RPC、排序和磁盘 I/O 都在后台执行。IPC 后台任务合并有界变更，再通过 CPUI `Waker` 唤醒界面。CPUI 空闲时不持续绘制。

### 4.3 数据所有权与更新

- 服务拥有 core 真值、命令状态、TUN 生命周期和能力表。
- UI 进程拥有用于绘制的**客户端投影**；它由快照和有界增量维护，不允许 UI 自行推断 core 真值。
- 视图按领域拆分：overview/groups/connections/logs/config-status，各自带 generation。traffic 更新不应重建整份连接表。
- 客户端按**当前可见页面与生命周期状态**动态调整 `ViewMask`：切离 `Connections` / `Logs` 或关闭主窗口进入 `TrayIdle` 时，立即退订对应高频流并释放客户端缓存。
- 高频大数据视图（`connections` / `logs`）采用带参查询订阅（`ConnectionsQuery` / `LogsQuery`），由 Engine 侧完成索引过滤、排序与 `paused` 冻结快照切片下发。
- `Arc` 快照可用于同进程内部读路径；跨进程必须通过传输消息。不能把 `Arc` 当作 IPC 零拷贝承诺。
- 连接按稳定 ID 更新；ID 带 core 生命周期代数，防止重启前的迟到事件改写新连接。
- 连接 UI 使用虚拟列表。UI 只请求/缓存需要展示的视图，不能因虚拟化而默认常驻数万完整连接行。
- 日志按**字节数**限制，而非只限制条数；超限报告丢弃数，错误/警告可优先保留。
- traffic 使用有界时间桶。若要显示尖峰，可在桶内保留 min/max，而非只保留平均值。

### 4.4 背压和调度

不可用一条 FIFO 队列或统一 10Hz 更新所有数据：长延迟测试不应阻塞节点切换，日志与连接生命周期也不能用同一种丢弃策略。

| 数据/操作 | 推荐策略 |
|---|---|
| profile/config apply | 单独串行队列；先校验、原子应用；失败保留当前有效配置 |
| 交互命令 | 有界队列；节点选择、TUN 状态优先；拥塞时返回明确忙碌错误 |
| delay test / provider 更新 | 独立并发限制，支持超时与取消 |
| traffic 与连接计数 | 可合并到最新值；按 UI 需要的频率发布 |
| connection open/close | 保留语义；队列缺口时要求快照 resync |
| logs | 有界、有损；报告丢弃量，错误和警告优先 |
| TUN/core 状态变化 | 及时发布，不等待遥测周期 |

Concord 的 `latest`、`resync`、`drop_oldest` 和 credit 机制应在 adapter/Engine 内按流映射。其 `defaultBatchMs = 16` 不是 UI 重绘周期，也不代表所有调用路径都由同一信用流控覆盖。Mihomo 的具体连接更新方式需按固定版本验证；只有确认其快照语义后，才用受控频率和稳定 ID diff。

## 5. TUN 服务与安全设计

### 5.1 TUN 状态机

```mermaid
stateDiagram-v2
    [*] --> Off
    Off --> Preparing: 启用请求
    Preparing --> Active: 设备、路由、DNS 与 core 就绪
    Preparing --> RollingBack: 启动失败
    RollingBack --> Off: 清理确认完成
    RollingBack --> RecoveryRequired: 清理未完成
    Active --> Stopping: 停用或服务关闭
    Stopping --> Off: 清理完成
    Stopping --> RecoveryRequired: 清理未完成
    RecoveryRequired --> Recovering: 服务恢复流程
    Recovering --> Off: 资源清理并验证完成
    Recovering --> RecoveryRequired: 仍有资源未确认
```

TUN 启用按事务处理：验证能力与 profile → 获取机器级 TUN owner 锁 → 建立或交接设备 → 配置路由和 DNS → core 确认 ready → 报告 `Active`。失败时逆序回滚。停用时等待设备、路由和 DNS 清理完成。清理未确认前不得直接重试；服务重启进入 `RecoveryRequired` 检查登记资源，不按名称清理其他 core 的路由。M0 S4 已实测证实：Linux 上 `SIGKILL` 强杀 Concord 后，虽然网卡与 table 2022 路由自动回收，但 **8 条 `ip rule`（优先级 `9000–9010`，含 `[detached]` 条目）会永久残留**，通过持久化登记资源定向清理后可 100% 恢复基线且零误伤无关接口。

```mermaid
sequenceDiagram
    actor User as 用户
    participant UI as cpclash-ui
    participant Service as cpclashd
    participant Engine
    participant Core as Concord
    participant OS as TUN / 路由 / DNS

    User->>UI: 选择 TUN 模式
    UI->>Service: SetMode(Tun)
    Service->>Engine: 校验 profile 与 capability
    Engine->>OS: 获取唯一 TUN owner 锁
    alt core 自行创建和管理设备/路由
        Engine->>Core: 启动 TUN
        Core->>OS: 创建设备并配置路由/DNS
    else 宿主创建设备并管理路由
        Engine->>OS: 创建设备并保留路由所有权
        Engine->>Core: 交付 descriptor 并启动 TUN
    end
    OS-->>Engine: 配置已生效
    Core-->>Engine: core ready
    Engine-->>Service: Active 快照
    Service-->>UI: 状态增量 / 唤醒
```

`TakeoverMode` 统一管理 `ManualPort` / `SystemProxy` / `Tun`，避免系统代理和 TUN 处于半切换状态，并与出站分流策略 `RoutingMode`（`Rule` / `Global` / `Direct`）正交解耦。每种模式都定义进入、退出、失败回滚和 UI 展示。

### 5.2 权限决策门

| 候选模式 | 优势 | Spike 必须验证 |
|---|---|---|
| 服务托管 Concord 子进程 | 故障隔离、单独重启；协议边界清晰、便于独立更新 core，且隔离 GPL-3.0-or-later 链接传染边界；接近 Concord 桌面文档路径 | 三端服务权限、TUN、core 更新和崩溃恢复 |
| 服务内使用 `concord-embed` | 少一个 core 进程；可能减少资源与生命周期开销（注意静态链接会使宿主强绑定 GPL-3.0-or-later） | worker 限制、TUN 生命周期、`privileged` 语义、runtime/tracing 副作用、内存和服务退出 |
| 服务管理 TUN，低权限 core | 有机会缩小 core 的权限范围 | Unix descriptor 路径仍由宿主管路由；Windows 的 Wintun 设备/句柄能否委派，可能需要 Concord upstream 支持 |

若 Windows 必须让 core 在高权限服务上下文运行，UI 仍保持普通权限，但 profile 和脚本会进入更高权限信任域。只有在 profile 路径隔离、IPC 无任意命令/raw RPC、服务可恢复、脚本权限有明确策略后，才可接受该运行模式。否则应与 Concord 上游协作实现宿主管理 Windows TUN 的受限接口。

### 5.3 IPC 安全

| 控制项 | 要求 |
|---|---|
| 身份验证 | Windows named pipe 使用 ACL 限定用户/会话；Unix socket 验证 peer credentials，并限制 socket 目录权限 |
| 协议 | `hello` 协商版本和能力；请求支持 ID、超时、取消和稳定错误类别 |
| 命令面 | 只开放领域命令；禁止任意命令行、环境变量、任意文件路径和 UI 可用的 `core.raw` |
| 资源限制 | 请求大小、并发数和队列容量有上限；过载时返回明确错误 |
| 数据保护 | profile、日志和连接输出进行敏感字段处理；文件读写通过受控 profile ID，拒绝路径穿越和越界符号链接 |

## 6. v1 功能范围建议

| 功能 | v1 建议 |
|---|---|
| TUN / 系统代理 | 必须；用统一模式状态机、服务授权、回滚和三端测试 |
| Profile 导入、覆写、校验、应用 | 必须；`Base Profile + Override Layer → Compiled Config`，保留 `Last Known Good` 一键回滚；Dry-Run 采用 `Valid / ValidWithWarnings / Invalid` 三态校验并呈现 Concord Warning；**方案 C 三层渐进编辑**（可视化 Override 开关 + `cpui::textarea` 轻量内置 Override 快编配 `~2 ms` 校验 + 外部编辑器修改原文件与保存变更感知） |
| 链式代理（`dialer-proxy`） | 必须（**L0 + L1**）；原生透传 Concord `dialer-proxy`，在 Override 层提供可视化前置代理绑定（支持多跳与环路检测），在节点/连接详情展示完整跳数链路，前置节点缺失时输出告警 |
| 订阅更新 | 基本更新、进度、错误、取消；订阅更新不得覆盖独立 Override 层；复杂转换可分阶段 |
| 代理组与节点选择 | 必须；显示能力和选择状态 |
| 延迟测试 | 必须；并发受限，可取消，不阻塞 UI 命令 |
| 连接列表与断开 | 必须；虚拟化、服务端筛选排序、一键冻结快照、分域更新 |
| 流量图 | 必须；有界时间桶、节流绘制（无流量停止重绘） |
| 日志 | 必须；有界字节环、丢弃提示（Error/Warn 优先）、筛选 |
| DNS 查询、规则查看 | 视功能对齐优先级纳入；与路由沙箱测试联动；不自建数据面规则引擎 |
| 一键链路自检（Diagnostic Probe） | 必须；核验内核运行、本地端口、OS 系统代理/TUN 状态、DNS 解析与节点连通性 |
| 托盘与快捷控制 | 必须；v1 采用 `cpui-desktop` 纯 OS 原生托盘菜单 + `⌘K` 全局命令面板；紧凑快控浮窗（Quick-Popover）排入 v1.1 |
| MITM/mesh/脚本编辑 | v2+；但若 core 高权限运行，脚本安全策略必须在 v1 做决定 |
| 第二内核 adapter（Mihomo / sing-box） | v1 专注纯 Concord；v2+ / M3 按长期产品定位再评估选型（同生态兜底选 Mihomo，跨生态互补选 sing-box），不为“可插拔”提前实现抽象层 |

## 7. 性能预算方法

### 7.1 撤销未测数字

此前讨论的总 RSS 65MB、可代理启动 350ms、空闲 CPU 0.3%、事件延迟 1ms、每连接 16KB 等数字没有 cpclash 原型数据，**不作为批准的硬预算**。它们只能作为待测假设，需由完整纵向原型校准。

CPUI 性能文档给出的数据来自 Apple M4 Pro：800×600 可见空闲窗口约 28MB，6K 全屏空闲约 53MB，持续重绘约 118–119MB；它证明渲染缓冲随窗口/物理像素尺寸增长，不能直接作为低配 Windows/Linux 预算。CPUI 10 万行 `ui.list` 滚动成本很低，但应用自己的排序、筛选、格式化仍必须在变化时计算，不能每帧重复。

Concord 发布资产也说明安装体积预算需重新设定：当前列出的部分 core 可执行文件已约 28.6MB（macOS ARM64）或 38.2MB（Windows ARM64），压缩包和安装后体积应分开记账；不需要 mesh 时应避免分发非必要 Tailscale 组件。

### 7.2 一档低配等级，分 OS 测量

低配基准是一档硬件等级，不要求一台机器代表三个系统。每个平台选择代表设备，并记录 CPU、内存、存储、OS 版本、电源模式、显示器尺寸/缩放和网络拓扑。不同设备的绝对时间分开报告。

统一工作负载建议：逻辑窗口 800×600、一个较大/高 DPI 窗口；0/1k/5k/10k 连接；固定 profile、节点、proxy server 和 origin；无流量、低流量、饱和流量分开测。高 DPI 是单独场景，不混入普通窗口结果。

### 7.3 指标与口径

| 场景 | 指标 | 口径 |
|---|---|---|
| 启动 | UI 首帧、服务 ready、core ready、TUN active、首个代理请求成功 | 分阶段记录；冷/暖启动分开 |
| 空闲 | 各进程 CPU time、唤醒次数、内存 | 区分「窗口可见空闲」与「`TrayIdle` 关窗静默空闲」（对比销毁 window vs 隐藏 window 的内存回收），无流量与低频统计分开；固定观察窗口 |
| UI | 帧耗时 p50/p95/p99、输入到状态/画面反馈 | dashboard、连接表、日志页分别测 |
| 并发 | 连接数、建连/关闭速率、内存增量 | 0/1k/5k/10k 与 churn 测试 |
| 数据面 | 吞吐、CPU 秒/GiB、建连率、p50/p95/p99 延迟 | 相同 core 配置、server、origin 和网络路径成对比较 |
| 配置 | 校验、compose/解析、apply、生效时延 | 不把订阅网络下载时间混入本地处理时间 |
| TUN | 启停、路由/DNS 生效、回滚、网络变化恢复 | 每个 OS 单独定义成功条件 |
| 分发 | 压缩下载体积、安装后体积、core 体积 | UI、服务、core、可选数据分开报告 |

内存跨平台口径不同：Linux 报 PSS/USS 等；macOS 报 `phys_footprint`；Windows 报 private working set 与 commit。也记录进程级明细和系统增量，不把单一 RSS 作为跨 OS 精确比较值。

### 7.4 从基线生成预算

1. 做完整纵向原型：CPUI + 服务 IPC + Concord + profile + TUN + 连接视图。
2. 低配代表设备上多轮测量；吞吐采用 Concord/Mihomo 配对测试，启动采用重复冷/暖启动。
3. 报告中位数、尾部和测量波动。先用同一 runner 建噪声范围，再设目标值和回归门槛。
4. L1 是产品目标，L0 是 release 上限；值必须绑定具体场景和计量方式。
5. CI 只在重复测量超过噪声阈值时阻断；夜间专用 runner 跑宏基准。预算可在功能范围变化时调整，需记录原因，不采用“只能收紧”的规则。

## 8. 模块与 workspace 演进

先在当前 Cargo package 内按模块组织，等 seams 经过 spike 再拆 crate。避免为尚未证明的抽象增加包维护成本。

```text
src/
  app/                 # CPUI、导航、用户交互；不做阻塞 I/O
  engine/              # 命令调度、能力、规范化视图
  core/                # CoreAdapter trait、Supervisor、类型
  core/concord/        # Concord JSON-RPC / embed adapter
  platform/            # TUN、系统代理、安装服务适配
  ipc/                 # UI ↔ cpclashd 版本化本地协议
  profile/             # profile 存储、校验编排、订阅任务
```

确认进程模型后，再拆成 `cpclash-ui`、`cpclashd`、`engine`、`platform` 等 workspace members。Mihomo crate 等产品范围确定后加入。

## 9. 实施里程碑

```mermaid
flowchart LR
    M0[M0：平台服务与 TUN spike] --> M1[M1：最小纵向原型]
    M1 --> M2[M2：v1 功能与预算基线]
    M2 --> M3[M3：第二 core 与扩展]
```

### M0：平台服务与 TUN spike

- 验证 Win/macOS/Linux 服务安装、启动、卸载和普通 UI 身份 IPC。
- 测试 TUN 启停、DNS/路由恢复、冲突检测及服务/core 崩溃恢复。
- 对照 Concord 子进程和 embed，记录权限、构建、内存、线程与启动差异。
- 决定 Windows core 身份；若需要高权限，完成 profile/脚本风险评审。
- 具体实验设计（S1–S4）、Docker 沙箱与 KVM/CI 分阶段环境策略见 [m0-spike-test-plan.md](./m0-spike-test-plan.md)。

### M1：最小纵向原型

- CPUI 主窗口、profile 校验/应用、proxy group 选择、traffic 与连接视图。
- 有界 IPC、Waker 更新、命令取消/超时和 TUN 模式状态机。
- 三端跑通普通代理和 TUN 路径。

### M2：v1 功能与预算基线

- 落地订阅、延迟测试、连接断开、日志、DNS、规则查看、托盘/自启等确认范围。
- 建立多平台宏基准、首版 `budget.toml` 和夜间回归报告。
- 根据实测冻结 L1/L0；未通过时先优化热点或缩小 v1 范围。

### M3：第二内核与扩展（v2+）

- v1 保持纯 Concord；v2+ 仅在明确产品定位后评估引入 Mihomo（Clash 同生态兜底）或 sing-box（跨生态原生 JSON 支持），并定义 degraded/unsupported 行为。
- MITM、mesh 和更细的规则/provider 管理进入后续版本，各自维护资源和安全预算。

## 10. Spike 验收清单

- [ ] 三端服务安装/升级/卸载和用户身份 IPC 已验证（Linux 阶段 A 已测，详见 [m0-spike-report.md](./m0-spike-report.md)；Win/macOS 待阶段 B/C）。
- [x] UI 全程普通权限，IPC 无任意命令、raw RPC 或任意文件访问（Linux 阶段 A S3 已通过：Rust 单测 4/4 + Docker 多账号负向测试 11/11）。
- [ ] TUN 启停重复执行安全；失败回滚和网络恢复有自动化测试（Linux 阶段 A S4 已通过：20 次循环零残留、`SIGKILL` 8 条残留 `ip rule` 定向恢复成功、零误伤；Win/macOS 待阶段 B/C）。
- [x] 机器级单一 TUN owner 生效；不误清理其他 core 的资源（Linux 阶段 A S4 已验证 `dummy99` 防误伤）。
- [ ] Windows core 最低所需权限有实测记录和明确选择（待阶段 B KVM Windows VM）。
- [ ] profile、provider、证书、模块的服务访问范围与脚本风险已评审。
- [x] Concord embed 与子进程已完成审计与基准评估；默认选择 **Concord 子进程侧车（`TOKIO_WORKER_THREADS=2`）** 有实测数据支撑（见 [m0-spike-report.md](./m0-spike-report.md) §2.2）。
- [ ] UI、服务、core 的内存、CPU、启动和 TUN 时延均分项记录（Linux 阶段 A 已记录，Win/macOS 待阶段 B/C）。
- [x] 普通权限用户态直连开箱即用与按需安装 `cpclashd` 服务切换流程已验证，共享同一 IPC 协议（Linux 阶段 A S3 已通过，切换 `30.27 ms` / 重连 `41.20 ms`）。
- [x] `TrayIdle` 内存策略与高频流退订已实测并冻结为单二进制双进程模型（Linux 阶段 A S1 已通过：`8.25 MiB PSS`、6 轮 0 泄漏、冷启 `20.4–22.3 ms`）。
- [ ] 基于测量噪声设置的第一版预算已批准，未测数字仍标为假设。

## 参考资料

### CPUI

- [仓库与许可](https://github.com/DEEIX-AI/cpui)
- [性能](https://cpui.io/zh-cn/guides/performance/)
- [入门与后台任务](https://cpui.io/zh-cn/guides/guide/)
- [桌面集成](https://cpui.io/zh-cn/guides/desktop/)
- [版本策略](https://cpui.io/zh-cn/guides/versioning/)

### Concord

- [仓库](https://github.com/concord-net/concord)
- [使用、嵌入与 TUN 说明](https://github.com/concord-net/concord/blob/main/docs/usage.md)
- [API schema](https://raw.githubusercontent.com/concord-net/concord/main/schema/api.json)
- [与 Mihomo 兼容性](https://github.com/concord-net/concord/blob/main/docs/compatibility.md)
- [性能测试方法与结果](https://github.com/concord-net/concord/blob/main/docs/performance.md)
