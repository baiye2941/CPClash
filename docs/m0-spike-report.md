# cpclash M0 Spike 实测报告（阶段 A：Linux 宿主机 + Docker）

> 状态：阶段 A 已完成并沉淀结论；阶段 B（KVM Windows VM）与阶段 C（macOS CI / 真机验收）待后续执行。
>
> 报告日期：2026-12-27 | 分支：`spike/m0-stage-a` | 配套方案：[m0-spike-test-plan.md](./m0-spike-test-plan.md) · [architecture-and-performance-plan.md](./architecture-and-performance-plan.md) · [frontend-design-plan.md](./frontend-design-plan.md)

## 1. 环境指纹

| 项目 | 实测值 |
|---|---|
| 宿主机 OS / 内核 | CachyOS Linux (`7.4.0-6-cachyos`, x86_64) |
| 桌面环境 | `wayland` + `niri`（托盘宿主：`noctalia` `org.kde.StatusNotifierWatcher`） |
| Rust 工具链 | `rustc 1.101.0` / `cargo 1.101.0`（满足 Concord MSRV `>= 1.100`） |
| Docker | `Docker 29.10.2`；隔离沙箱镜像 `cpclash-m0-sandbox:latest`（`ubuntu:24.04` + `iproute2` + `iptables` + `musl` + `python3`） |
| UI 依赖版本 | `cpui 0.4.3` · `cpui-desktop 0.4.3` · `cpui-render 0.4.3`（未 strip release 二进制 `18 MiB`） |
| Concord 依赖版本 | `v0.1.1+3`（commit `fcd534e14290150415c52bff02509ad330499105`），官方 `SHA256SUMS` 校验通过 |

> 防污染核查：全程未安装任何宿主机系统包，未修改宿主机网络/路由/DNS，未改动 `main` / `dev` 分支、根 `Cargo.toml` 与 `src/main.rs`。所有 Concord 二进制存放于已忽略的 `target/concord-bin/`，所有容器测试均使用 `docker run --rm`。

---

## 2. 实验结果汇总

### 2.1 S1：CPUI 窗口、原生托盘与 `TrayIdle` 内存回收

**测试环境**：Linux 宿主机（`niri` + `noctalia` Wayland 真实桌面会话），10,000 行虚拟列表（`ui.list`），release 模式。

#### 单进程方案（`close_window` 销毁后重开）

| 观察点 | PSS (MiB) | USS (MiB) | RSS (MiB) | 关键发现 |
|---|---:|---:|---:|---|
| 刚起首帧 `visible(cycle=0)` | 38.14 | 37.82 | 44.75 | `[anon]: 26.3 MiB`，程序段 `8.9 MiB`，`[heap]: 2.6 MiB` |
| 渲染平铺稳定 `before-destroy(0)` | 76.19 | 64.91 | 93.82 | 相比首帧新增 ~27 MiB 私有缓冲与共享 Wayland SHM |
| 销毁 → 重开首帧 `visible(cycle=1)` | 65.84 | 65.49 | 72.49 | `[heap]` 飙升至 **`52.8 MiB`**，`[anon]` 降至 `2.3 MiB` |
| 重开后稳定 `before-destroy(1)` | **104.10** | **92.79** | **121.71** | **仅关开 1 轮即暴涨 +27.84 MiB USS** |

**根因定位（已核对 `cpui 0.4.3` 源码）**：
1. Wayland 下 `hide_window()` 调用 `winit::Window::set_visible(false)` 为空操作，`cpui-render 0.4.3` Linux `soft` 后端 `set_occluded()` 亦为空实现，无法靠隐藏窗口降内存。
2. 最后一个窗口销毁后 `Renderer` 与 `FontSystem` 被释放，重开时重建；叠加 Linux glibc 动态抬高 `M_MMAP_THRESHOLD`，导致后续大分配滞留 `[heap]` 不归还操作系统。

#### 双进程方案（`--tray-host` 常驻 + `--window-only` 按需启停，6 轮实测）

| 指标 | 实测结果 |
|---|---|
| `--tray-host` 纯托盘启动 | **`PSS = 7.75 MiB` / `USS = 7.68 MiB` / `RSS = 10.80 MiB`**（6 线程，代码段 `6.6 MiB`，`[heap]: 0.3 MiB`） |
| 连续 6 轮子窗退出后托盘内存 | **`8.24 → 8.25 → 8.25 → 8.25 → 8.25 → 8.25 MiB` PSS（0.00 MiB 泄漏）** |
| 点击托盘拉起独立主窗冷启首帧 | **`spawn→first_ui`：`20.44–22.26 ms`**（`main→first_ui`：`19.49–21.28 ms`） |
| 子窗首帧内存 | `PSS = 32.76–33.40 MiB` / `USS = 30.34–30.66 MiB`（关窗即 `exit(0)`，内核 100% 回收） |
| 10,000 行 `ui.list` 滚动帧耗时 | **`total p50 = 0.05–0.06 ms` / `p95 = 0.12 ms` / `paint p50 = 0.01 ms`** |
| `niri` + `noctalia` 原生托盘 | ✅ 图标注册、左键点击、右键菜单与动态勾选切换（`Rule` / `Global`）全部正常 |

---

### 2.2 S2：Concord `v0.1.1+3` 侧车基准与 `concord-embed` 源码审计

**测试环境**：Docker 容器（`--rm --cpus=2 --memory=2g`，`ubuntu:24.04` glibc 2.39），容器内闭环启动本地 HTTP Origin 与本地 Concord Shadowsocks 2022（`2022-blake3-aes-128-gcm`）服务端，通过真实 `concord-ipc/1` HMAC-SHA256 双向握手 + `u32 LE` JSON-RPC 2.0 驱动（`core.hello` → `core.init` → `config.apply` → `engine.start`）。

#### 侧车实测数据（每组 5 轮启动 / 3 轮 `SIGKILL` 恢复）

| 指标 | `linux-gnu` (`workers=2`) | `linux-gnu` (`workers=4`) |
|---|---:|---:|
| `concord -t -c` 预检耗时 | `2.07 ms` | `2.53 ms` |
| 启动→握手→apply→首个 SS2022 HTTP 200 | **`28.35 ms`** (p95 `35.34 ms`) | `29.09 ms` (p95 `29.72 ms`) |
| 15s 空闲内存 (`PSS / USS / RSS`) | **`14.04 / 4.35 / 24.43 MiB`** | `13.87 / 4.78 / 23.66 MiB` |
| 15s 空闲线程 / CPU 时间 | **`3 线程 / 0.0 ms`** | `5 线程 / 0.0 ms` |
| 128 MiB SS2022 吞吐 / CPU 开销 | `2,034.4 MiB/s` / `0.56 s/GiB` | **`2,162.4 MiB/s`** / `0.56 s/GiB` |
| 1k 并发短连接峰值 (`PSS / USS`) | **`20.53 / 10.84 MiB`** | `22.45 / 13.35 MiB` |
| `core.releaseMemory` + 3s 回落 (`PSS / USS`) | **`16.21 / 6.52 MiB`** | `17.10 / 8.00 MiB` |
| `SIGKILL` 崩溃拉起恢复（3 轮） | `46.05 ms` (max `47.88 ms`) | **`29.05 ms`** (max `32.52 ms`) |

#### 关键工程发现

1. **Linux 分发兼容性发现**：
   - 官方 `concord-v0.1.1.3-x86_64-unknown-linux-gnu` 动态依赖 **`GLIBC_2.38+`**（弱依赖 `GLIBC_2.39`），在 Debian 12 Bookworm（glibc 2.36）无法直接运行，在 Ubuntu 24.04（glibc 2.39）正常运行。
   - 官方 `concord-v0.1.1.3-x86_64-unknown-linux-musl` **并非纯静态链接**，动态依赖 `/lib/ld-musl-x86_64.so.1`、`libstdc++.so.6` 与 `libgcc_s.so.1`（面向 Alpine/musl 发行版）。
2. **`core.hello` 能力实测**：官方 Linux 构建返回 `features: { mitm: true, ech: true, systemStack: false }`；`config.apply` 后必须显式调用 **`engine.start`** 才会开启代理监听端口。
3. **`concord-embed` 源码审计结论**：`crates/embed/src/lib.rs` 标记为 `publish = false`，内部 `Process::start` 会修改全局 `panic::set_hook`、全局 `tracing` subscriber 和 `SIGPIPE`，`ControlOptions.privileged` 硬编码为 `false`，且静态链接会将宿主强绑定至 GPL-3.0-or-later。对照侧车本身极低的占用（**`USS = 4.35 MiB`、`28.35 ms` 启动、`29–46 ms` 自愈、`0.0 ms` 空闲 CPU**），侧车在隔离性、升级弹性和内存上已完全足够优秀。

---

### 2.3 S3：认证本地 IPC 安全边界与双托管切换

**测试环境**：`spikes/s3-ipc-spike` Rust 契约单测 + Docker 多 Linux 账号（`user_a`=1001, `user_b`=1002, `root`=0）。

| 用例 | 结果 |
|---|---|
| Rust 契约单测（帧长上限 / 版本协商 / 禁 `core.raw` 与 shell / 路径穿越与符号链接越界） | **4 / 4 PASS** (`0.00s`) |
| `user_a` 正常访问用户态 `0700` 目录 socket | **PASS** |
| `user_b` 访问 `user_a` 用户态 socket（目录权限拒绝） | **PASS** |
| `user_b` 访问特权服务 socket（权限拒绝 + 放宽测试验证 `SO_PEERCRED` 明确拒绝 `unauthorized_uid:1002`） | **PASS** |
| 拒绝 `core.raw`、拒绝 `../../etc/passwd`、拒绝符号链接逃逸、拒绝超大帧（`1 MiB > 64 KiB`） | **PASS** |
| 100 并发突发请求压测 | **PASS** (`ok=100, overloaded=0`) |
| 用户态 → 特权服务双托管切换耗时 | **`30.27 ms`** |
| 特权服务 `SIGKILL` 后重启自动重连耗时 | **`41.20 ms`** |

---

### 2.4 S4：Linux TUN 事务、破坏性回滚与防误伤

**测试环境**：Docker 容器（`--rm --cap-add=NET_ADMIN --device /dev/net/tun`），驱动真实 `concord-gnu` 发送 `tun.start` / `tun.stop`，预置无关接口 `dummy99` 与路由 `10.99.1.0/24` 作为防误伤哨兵。

| 测试项 | 实测结果 |
|---|---|
| 20 次幂等 `tun.start` / `tun.stop` 循环 | **`dirty_cycles_after_stop = 0`**（100% 干净还原） |
| `tun.start` 耗时（20 轮） | **`median = 21.88 ms`**（p95 `25.01 ms`） |
| `tun.stop` 耗时（20 轮） | **`median = 20.98 ms`**（p95 `27.01 ms`） |
| Active 态新增网络对象 | 1 个网卡（`utun_cpclash`）、4 条路由（table 2022 + kernel）、**8 条 `ip rule`**（优先级 `9000/9001/9002/9003/9010`） |
| **`SIGKILL` 强杀 `concord` 后残留实况** | **发现真实残留**：网卡与 table 2022 路由自动消失，但 **8 条 `ip rule`（含 `utun_cpclash [detached]`）永久残留在内核中** |
| 宿主 `RecoveryRequired` 定向清理后 | **`post_recovery_clean = true`**（100% 回归基线） |
| 无关接口 `dummy99` 及路由防误伤 | **`dummy99_intact = true`** |
| 模拟接口 `down`/`up` 抖动后 TUN 存活 | **`tun_survived_iface_flap = true`** |
| 收尾完整退出后快照对比 | **`final_clean = true`** |

> **关键设计验证**：`SIGKILL` 后 `ip rule 9000–9010` 残留的实测证据，直接证明了架构文档 §5.1 中「`RecoveryRequired` 状态 + 登记资源定向清理」是必备设计，而非过度工程化。

---

## 3. 阶段 A 架构冻结决策

| 决策项 | 冻结结论 | 数据依据 |
|---|---|---|
| `TrayIdle` 生命周期模型 | **单二进制双进程**：`--tray` 常驻（无 `FontSystem`/渲染器）+ `--window` 按需拉起、关窗直接 `exit(0)` | 后台静默内存 `104.10 → 8.25 MiB`（降 92%）、6 轮 0 泄漏、冷启首帧 `20.4–22.3 ms` |
| 默认 Core 集成形态 | **Concord 子进程侧车**（默认 `TOKIO_WORKER_THREADS=2`，可按需调至 4），复用 `concord-ipc/1` 协议 | `USS = 4.35 MiB`、`28.35 ms` 启动、`29–46 ms` 崩溃自愈、`2,034–2,162 MiB/s` 吞吐，且隔离 GPL-3.0-or-later 链接传染 |
| IPC 安全与双托管模型 | 用户态直连 + 特权服务共享同一受控本地 IPC（`SO_PEERCRED` + `0700`/`0660` + 帧长上限 + 禁止 `core.raw`） | S3 全部 11 项通过，双托管切换 `30.27 ms`，崩溃重连 `41.20 ms` |
| Linux TUN 恢复机制 | 必须在 `cpclashd` 持久化登记本次创建的 `ip rule`/路由/表，重启进入 `RecoveryRequired` 定向清理 | S4 证实 `SIGKILL` 后 8 条 `ip rule` 会残留，`RecoveryRequired` 清理后 100% 干净且零误伤 |
| Linux 发行版构建策略 | 面向现代 glibc 发行版分发 `linux-gnu`（`GLIBC_2.38+`）；如需兼容 Debian 12/旧 glibc 需单独低 glibc 环境编译或静态链接 C++ 运行时 | S2 发现官方 `linux-gnu` 需 glibc 2.38+，`linux-musl` 依赖 `libstdc++.so.6` 与 `libgcc_s.so.1` |

---

## 4. 仍待执行（阶段 B / 阶段 C）

- [ ] **阶段 B（KVM Windows 10/11 VM）**：Named Pipe DACL 跨用户拒绝、Wintun + Concord 最低权限门禁实测、Windows 原生任务栏托盘验证。
- [ ] **阶段 C（GitHub Actions `macos-latest` + 发版前真机/云 Mac）**：macOS 编译与非 GUI 测试 CI、`utun` / DNS 恢复、`phys_footprint` 与菜单栏托盘验收。
