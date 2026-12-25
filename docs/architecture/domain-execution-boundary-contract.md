# Domain / ExecutionScope / Boundary 契约 v1

> 状态：**frozen** · 2026-12-07
>
> 本文件是设计契约，不是实现说明。规范用语：
> **MUST**（必须）、**MUST NOT**（禁止）、**SHOULD**（建议）、**MAY**（可选）。
>
> 范围：组合域、执行域、跨域边界三者的职责、所有权、生命周期和不变量。
> 不在本契约内：Fabric/Translation/Coherency/Security/CXL 的具体细节，它们是
> 可增量添加的 capability 或 Domain/Boundary kind，不得改变本契约的核心不变量。

## 1. 术语与所有权

| 概念 | 定义 | 所有者 |
|---|---|---|
| **Platform** | 顶层协调器：根 Domain、ExecutionScope 集合、Boundary 集合、Timeline、PowerManager | 宿主程序 |
| **Domain** | 组合/资源作用域：命名、地址空间、IRQ 空间、时钟引用、复位、生命周期、子域 | 父 Domain 或 Platform |
| **ExecutionScope** | 执行所有者：调度、线程/后端、时间推进、pause/step、scope 生命周期 | Platform |
| **Component** | 域内的可替换积木：class、id、属性、Unit 行为；可拥有子 Domain | 所在 Domain |
| **Unit** | 域内的根行为抽象：身份、能力、生命周期 | Component |
| **Boundary** | 跨域唯一交互面：两个 side、视图、共享状态、capability | Platform 或拥有它的 Composite Component |
| **View / Endpoint** | Boundary 在某一 Domain 内的可见面（MMIO/IRQ/DMA 入口） | 所在 Domain |
| **Window** | Boundary 的地址窗口：base/size/offset/attrs/方向 | Boundary |
| **Route** | Boundary 的 IRQ 路由：source→sink、level/edge、向量/掩码 | Boundary |
| **DmaPort** | Boundary 的 DMA 端口：requester、翻译域、完成语义 | Boundary |
| **PowerDomain** | Domain 内的电源子域；v1 允许整个 Domain 作为一个 PowerDomain | Domain |
| **Timeline** | 全局事件轴：canonical/observed 事件、因果链接、digest | Platform |
| **PowerManager** | 电源状态机与权限执行者 | Platform |

## 2. 核心不变量

1. **I1 — Domain 无执行。** Domain MUST NOT 拥有 scheduler、线程或时间推进；执行只属于 ExecutionScope。
2. **I2 — 域隔离。** 任何 Domain MUST NOT 持有另一个 Domain 内部 Component/Unit 的直接句柄；跨域只能通过 Boundary 的 view/window/route/DmaPort/power 请求。
3. **I3 — Scope 绑定。** 一个 Domain MUST 最多绑定一个主 ExecutionScope；一个 ExecutionScope MAY 驱动多个 Domain。
4. **I4 — 默认继承。** 拥有子 Domain 的 Component 默认使用父 Domain 的 ExecutionScope（Inherit）；只有显式 `Local` 或 `Passive` 才分出去。
5. **I5 — Boundary 两侧。** v1 的 Boundary MUST 恰好有两个 side（A/B）；多端口 Fabric/switch MUST 建模为“Domain + 每个端口一个 Boundary”，而不是 N 侧 Boundary。
6. **I6 — Boundary 不属域。** Boundary MUST NOT 是任何 Domain 的成员；它的 side view 才注册在各自 Domain 中。Boundary 的 owner 是 Platform 或拥有它的 Composite Component。
7. **I7 — 共享状态单一所有者。** Boundary 的共享状态 MUST 由 Boundary 唯一拥有；两个 side view MUST NOT 各自持有互相独立的协议状态。
8. **I8 — 命名空间局部化。** 地址、IRQ、clock、reset、UnitId MUST 域内局部；跨域引用 MUST 通过 Boundary 或显式层次路径（仅用于调试/配置）。
9. **I9 — 生命周期跟随所有权。** 父拥有子；realize 自底向上，reset/unrealize 自顶向下；断电 MUST NOT 销毁 Domain。
10. **I10 — 电源权限。** 只有 PowerManager 能写 Domain/PowerDomain 的电源状态；Boundary 的 PowerControl MUST 以请求形式提交，且 MUST 在 Manifest 授权范围内。
11. **I11 — 确定性优先。** 跨 scope 事件 MUST 显式排序（Synchronous/Event/Handshake）；Boundary MUST NOT 依赖宿主墙钟决定事件顺序。
12. **I12 — 非对称生命周期。** `always_on` Domain/PowerDomain MUST NOT 被对端断电；其所属 Boundary 在目标域断电期间 MUST 保持。

## 3. Domain 契约

### 3.1 身份与树

- Domain 有 `DomainId`、可选 `parent`、`children`。
- `DomainId` 在 Platform 内唯一；层次路径用于调试和跨域引用，不用于域内路由。
- Domain 树由 Manifest 声明，Realizer 创建；禁止运行时隐式创建子 Domain（热插拔另议）。

### 3.2 拥有的资源

Domain MUST 拥有并隔离：

- **命名空间**：域内 `UnitId` 唯一；跨域同名允许。
- **地址空间**：一个或多个 `MemBus`；域内 Component 只看到本域映射。
- **IRQ 空间**：域内 `IrqRouter`；IRQ 编号局部，不占全局 source。
- **时钟引用**：`ClockDomainId`（由绑定的 ExecutionScope 提供）加可选的 per-domain 比例/频率引用（§3.6）；Passive Domain 无时钟。
- **复位状态**：warm/cold reset 状态与顺序。
- **电源状态**：`Off/On/Suspended/Resetting/Transitioning/Error`；只由 PowerManager 写。
- **生命周期**：realize/unrealize/reset/power/snapshot；子域顺序由父协调。

### 3.3 不拥有的东西

Domain MUST NOT 拥有：

- scheduler、线程、时间推进、pause/step；
- 另一个 Domain 的内部句柄；
- Boundary 的共享状态；
- 跨域电源决策（只能请求 PowerManager）。

### 3.4 共享设备域组合（shared-device composition）

v1 允许一个非根执行域声明与祖先域的共享设备关系，用于同一 SoC 内多个
执行域共享 DRAM/中断控制器/外设的拓扑（EM-1 K230）：

- Manifest 声明：`shared_devices = { domain = "<ancestor>" }`；共享域必须
  是非 Passive 且拥有独立 Local ExecutionScope，provider 域必须是非 Passive
  且至少声明一条 `MemBus`。
- 所有权：设备、地址映射与中断控制器仍只属于 provider 域；共享域不复制
  Unit，不持有另一个 Domain 的内部句柄。
- 平台视图：Realizer 为共享域建立平台拥有的共享设备视图——把 provider
  MemBus 的静态映射复制到共享域的地址空间（同一 `MemTarget` 句柄、独立映射
  表），并把 provider 的 `HartIrqProvider` 作为 IRQ 视图暴露给共享域的可执行
  Unit。跨域直接配置引用仍被禁止；provider 的 `MemBus.initiators` 可以引用
  共享域内的 Unit。
- 执行：共享域的设备视图绑定到共享域自己的 ExecutionScope；同一 provider
  组内的可执行 Unit 按规范域顺序分配连续的 guest hart / bus initiator 编号，
  用于 CLINT/PLIC 的 per-core 视图。
- provider 的 Bus/Unit 被多个执行域共享时，FreeRunning 平台必须以共享组
  形式建立：每个 scope 保留独立 slice/console，timer/IRQ provider 共享且
  wake 广播到组内所有活跃 scope；空闲时间推进必须由平台协调，只有组内
  所有活跃 hart 都停驻（WFI）时才推进共享 timer，单个 parked scope 不得
  在其它 scope 运行时推进共享时钟。判定与推进覆盖须在同一临界区完成
  （`WakeHub` 检查全部 parked 后经平台 `idle_gate` 再确认无 Running scope
  且 leader 匹配，随后推进共享 timer），避免判定与推进分离窗口。

### 3.5 状态模型

| 状态 | 含义 | 执行 |
|---|---|---|
| `Off` | 无电，状态丢失 | 无 scope 活动 |
| `On` | 正常 | scope Running |
| `Suspended` | 保持状态，暂停执行 | scope Paused |
| `Resetting` | 复位中 | scope Stopped |
| `Transitioning` | 上电/掉电中 | scope 停止/启动中 |
| `Error` | 电源错误 | 由 PowerManager 处理 |

- 同一 Domain/PowerDomain 同一时刻 MUST 最多一个转换；并发请求排队或合并。
- `Off` 期间该域的 MMIO/IRQ/DMA MUST 返回错误或被静默丢弃（由 fidelity 决定），MUST NOT 产生 canonical 事件。
- `always_on` MUST 在 Manifest 中显式声明；不能由对端断电。

### 3.6 绑定

- Domain 的 `execution` 声明为：`Inherit`（默认）| `Local(scope_kind)` | `Passive`。
- `Inherit`：使用父 Domain 的 scope；共享时钟和调度。
- `Local`：为子树创建新的 ExecutionScope；与父 scope 之间只能通过 Boundary 交互。
- `Passive`：无 ExecutionScope；MUST NOT 含可执行 Unit；只被 Boundary 同步调用驱动。
- 每个非 Passive Domain 都有一个由绑定 scope 派生的 `DomainClock`：引用 scope
  的 `ClockDomainId`，并可声明相对 scope 时钟的比例 `ratio_num/ratio_den`
  与可选名义频率 `frequency_hz`（默认 1/1、无频率）。比例必须非零；Passive
  Domain MUST NOT 声明时钟。v1 不实现 clock gating/动态变频/clock tree；
  `DomainClock.local_ns(scope_ns)` 给出确定性的域本地时间换算。

### 3.7 Passive Domain 的限制与升级路径

v1 限制：

- Passive Domain MUST NOT 含 CPU 或任何可执行 Unit，MUST NOT 声明
  `DomainClock`；没有 boot/firmware 执行、timer/IRQ 产生或调度 step；
- Passive 只能由 Boundary（Channel/共享状态/Boundary 同步调用）驱动，
  可作为共享状态/被动从设备侧；validator 拒绝 Passive + executable unit、
  Passive + clock，boot plan 对 Passive child 的 boot 资产只给警告且不执行；
- EM-2 的 `mcu` 域、以及仅需要共享寄存器的拓扑在 v1 保持 Passive；MCU 固件
  不在当前交付范围。

升级路径（不改变 Domain/Boundary 契约）：

1. **主路径：Local execution scope + 独立 boot**。将目标域显式改为
   `execution = { local = "deterministic" }`（或 `free_running`，后者
   v1 best-effort），声明自己的 CPU/DRAM/CLINT/PLIC/UART 等 Unit 与
   `[domains.boot]` 固件/内核资产；复用 Channel/mailbox + PowerControl 做
   release / wait-ready 同步，BootSequencer 的 active child 路径启动该域。
   原 Passive 侧共享寄存器可继续由 Channel Boundary 承载。
2. **轻量本地后端**：同一 Local scope 下以显式 boot step/时间预算限制
   MCU 执行；它仍遵守 ExecutionScope 的时间/确定性/边界语义，不是把
   Passive 变成隐式执行或旁路 Boundary。

迁移后必须重新满足：跨域交互只经 Boundary、电源授权走 PowerGrant、
Deterministic scope 的 canonical 事件可复现。

## 4. ExecutionScope 契约

### 4.1 模式

| 模式 | 时间推进 | 确定性 |
|---|---|---|
| `Deterministic` | 协调器按虚拟时间推进 | canonical；全局 digest |
| `HostDriven` | 宿主线程推进 | 宿主时间 observed；跨域事件 canonical 化 |
| `FreeRunning` | 本地工作时钟 | v1 best-effort；不承诺全局 digest |
| `Passive` | 不推进 | Boundary 调用同步生效 |

### 4.2 所有权与绑定

- ExecutionScope 由 Platform 创建和销毁；Composite Component 可以请求 `Local` scope，但不拥有 scope 本身。
- 一个 scope MAY 驱动多个 Domain；一个 Domain MUST 最多一个主 scope。
- 默认 Inherit；`Local`/`Passive` MUST 显式声明（Component class 或 Manifest override）。

### 4.3 Scope 拥有的东西

- 调度策略（quantum/事件驱动/自由运行）。
- 线程/后端生命周期：create/start/pause/resume/stop/destroy。
- 时钟：`ClockDomain` 的推进。
- 时间模式与确定性属性。
- pause/step 能力（`HostDriven`/`FreeRunning` MAY 不支持 step）。

### 4.4 与 Domain 的边界

- scope MUST NOT 直接修改 Domain 的地址/IRQ/命名空间；它只驱动 Domain 内可执行 Unit。
- Domain 的时钟引用 MUST 指向其 scope 的 ClockDomain，并可带 per-domain 比例/
  频率（`DomainClock`）；`Passive` Domain 无时钟。同一 scope 内多个 Domain
  共享调度时间轴，但可拥有不同的时钟引用与本地时间换算。
- scope stop MUST NOT 销毁 Domain；Domain 的电源状态由 PowerManager 管理。

### 4.5 未来

- FreeRunning v1 best-effort；未来升级为确定性排序不得改变 Boundary 契约或 Domain 契约。
- 升级路径：scope 增加确定性同步模式；Boundary 事件已经显式排序，无需改语义。

## 5. Boundary 契约

### 5.1 身份与所有权

- Boundary 有 `BoundaryId`、`kind`、`owner`、两个 side、capability 集合。
- `owner` 是 Platform 或拥有它的 Composite Component。
  - Platform-owned：连接两个对等 Domain（如 host↔SCP channel）；生命周期独立于两侧 Domain 的电源状态。
  - Composite-owned：连接父 Domain 与 Composite 的子 Domain（如 PCIe DPU）；生命周期跟随 Composite。
- Boundary MUST NOT 是任何 Domain 的成员；其 side view 注册在各自 Domain。

### 5.2 Side 与 View

- v1 恰好两个 side：A/B。
- 每个 side MUST 在对应 Domain 中有一个 view；view 是该 Domain 可见的 MMIO/IRQ/DMA 入口。
- view MUST 只做本域适配（寄存器、中断、窗口），MUST NOT 持有独立于 Boundary 的协议状态。
- view 可以是 Boundary owner 本身（Composite 的对外面），也可以是子组件。

### 5.3 Capability

Boundary 的 capability 是可选集合；没有某 capability 的 Boundary MUST 拒绝相应请求。

| Capability | 语义 |
|---|---|
| **AddressWindow** | 地址窗口：base/size/target/offset/attrs/方向；跨域翻译只在此发生 |
| **IrqRoute** | IRQ 路由：source→sink、level/edge、MSI/向量、掩码；域内编号局部 |
| **DmaPort** | DMA：requester、翻译域、地址空间、完成语义；跨域 DMA 必须经此 |
| **SharedState** | 共享寄存器/队列/内存；Boundary 唯一拥有；view 只做协议访问 |
| **PowerControl** | 目标 PowerDomain 的 on/off/suspend/resume/reset/wake 请求 |
| **Sync** | `Synchronous` / `Event` / `Handshake`；协调器据此排序 |
| **Qos** | 带宽/延迟/队列/仲裁；用于 analytical/timing fidelity；契约与 test double 见 `docs/design/timing-qos.md`（A3），`FabricQosDesc` 当前落在 `FabricPortBoundary` |
| **Security** | secure/non-secure 视图；v1 预留，不要求 |

### 5.4 共享状态

- SharedState MUST 由 Boundary 唯一拥有；MUST NOT 是两个独立设备靠全局静态共享。
- v1 默认“寄存器/拷贝”语义；双域映射共享内存 MAY 作为 v2 优化，但 MUST 显式声明内存模型和 fence。
- 共享状态 MUST 有 reset 语义；任一域复位后 MUST 清除/重建，不能残留旧消息。
- 多实例 MUST 独立；MUST NOT 使用 per-type 可变全局状态。

### 5.5 电源控制与权限

- PowerControl 的请求 MUST 提交给 Platform PowerManager；Boundary MUST NOT 直接改 Domain/scope 状态。
- Manifest MUST 声明授权：`PowerGrant { boundary, side, target, actions }`。
- 控制图 MUST 无环；`always_on` 目标 MUST NOT 被授权 `Off`。
- 越权 MUST 返回 `Denied`；非法状态返回 `InvalidState`；并发返回 `Busy`。
- secure/non-secure 电源控制 MUST 走各自的 view/channel。

### 5.6 生命周期

v1 的最小可验证实施范围见
[`adr/0001-domain-lifecycle-v1.md`](adr/0001-domain-lifecycle-v1.md)。

- 创建：Boundary shared state → side views → 注册到 Domain → Domain realize 自底向上 → Boundary armed。
- 复位：父 Domain 先、子域后；Boundary 先 quiesce、排空在途事件，再 reset 状态。
- 断电：quiesce scope → 排空 Boundary 事件 → Domain 标记 Off；Boundary 和共享状态保持（非 owner 被销毁时除外）。
- 销毁：stop scope → unrealize Domain → 销毁 Boundary → 销毁 Domain。
- Platform-owned Boundary MUST 在两侧 Domain 断电/上电期间保持可用；Composite-owned 随 Composite 销毁。

### 5.7 错误模型

至少包含：`Denied`、`InvalidState`、`Busy`、`TargetOff`、`NoWakeSource`、`ProtocolError`、`InFlight`。
错误 MUST 可观测（timeline/日志），MUST NOT 静默改变状态。

运行时补充（2026-12-25 B10b，不改变 v1 契约）：boundary 内部仍使用
`RhetError`；编排/CLI/hotplug 公共边界使用 `OrchestrationError`（见
`rhetsim-core::error`），插件 C ABI、external wire contract 与组件
validator/conformance 的字符串契约保留为 staged defer。`Boundary` 主 trait
保留兼容默认方法，可选能力经
`power_ops`/`probe_ops`/`qos_ops`/`security_ops`/`function_reset_ops`
查询对应 capability sub-trait，未声明能力返回 `None` 并保持旧默认错误语义。
Channel 的 foundation MMIO 寄存器表与 test-double 探针（`kit::boundary`）
按设计取舍保留（ARCH-M9），供 Channel views 与 boot ready gate 共用。

### 5.8 Kind

v1 允许的 kind（可增量扩展）：

- `PcieFunction`：config/BAR/MSI-X/DMA/FLR；hotplug slot 的 PCI host 资源
  通过 foundation `PciSlotHost` 类型化契约访问（无 `dyn Any`/`downcast_mut`）。
- `Channel`：MMIO/共享状态 + 双端 IRQ + 可选共享窗口。
- `FabricPort`：多端口 Fabric 的单个端口；Fabric 本身是 Domain，每个端口一个 Boundary。
- `TranslationDomain`（IOMMU/stream 翻译）、`IrqDomain`（IRQ/MSI remap）与
  `SecurityDomain`（两侧 world 检查）；运行时为对应契约的
  functional/test-double 实现。`TranslationDomain` boundary 持有
  `TranslationState`/core `Iommu` 并向组件暴露 `IommuProgram` 运行时编程
  API；跨域/同域 DMA 经显式 `DmaPort`，设备侧 `GuestMem` 为
  `DmaPortGuestMem`，不传递裸 `GuestMem` 或私有 `IovaMap`。
- 声明/接口 kind：`ExternalDomain`、`Cxl`、`Chiplet`（含 `COHERENCY`
  capability；运行时为声明/loopback test double）。
- side view 模型：具体 `Channel` 与 `PcieFunction` 拥有 side view；
  声明式 `Channel`、`ExternalDomain`、`FabricPort`、`TranslationDomain`、
  `IrqDomain`、`SecurityDomain`、`Cxl`、`Chiplet` 显式 viewless，不合成
  side view id；`ExternalDomain` 的窗口视图由 `external.windows` 派生并参与
  view id 冲突校验。
- 未来：`DebugRas`、`MemoryWindow`、`IrqLink`。

新增 kind MUST NOT 改变 §2 的核心不变量；只添加 capability/协议。

## 6. Platform / Coordinator 契约

Platform MUST：

- 拥有根 Domain、ExecutionScope 集合、Boundary 集合、Timeline、PowerManager。
- 创建/销毁 scope；把 Domain 绑定到 scope；执行 inherit/local/passive。
- 校验 Manifest：Domain 树、Boundary 两侧、窗口/路由、PowerGrant、singleton。
- 协调 realize/reset/power/unrealize 顺序。
- 让 PowerManager 独占 Domain 电源状态写入；执行授权和安全检查。
- 对跨 scope 的 Boundary 事件排序；维护 canonical/observed 时间线。
- 未来全 scope 确定性排序时，MUST NOT 改变 Boundary/Domain 契约。

## 7. Canonical 拓扑映射

| 拓扑 | Domain | Scope | Boundary |
|---|---|---|---|
| DC-1 x86+DPU | host / dpu.soc | HostDriven / Local | PcieFunction（Composite-owned） |
| DC-2 ARM+SCP | ap / scp | HostDriven / FreeRunning | Channel + PowerControl（Platform-owned） |
| DC-3 CXL | host / cxl.mem / cxl.device / ext | HostDriven / Local | Cxl / ExternalDomain（声明 + loopback test double） |
| EM-1 K230 | soc（shared-device provider）/ little（shared_devices=soc）/ big（shared_devices=soc） | Deterministic / Local | Channel（IPCM）、IrqRoute、PowerControl |
| EM-2 MCU+NPU | mcu / soc | Deterministic / Passive | Channel、FabricPort、PowerControl |

## 8. 冻结范围与增量范围

**v1 frozen：**

- §2 全部不变量；
- Domain 的职责与状态模型；
- ExecutionScope 的四种模式、绑定规则、时间语义；
- Boundary 的两侧性、非 Domain 成员、共享状态所有权、PowerControl 权限模型；
- Platform/PowerManager 的职责；
- 错误模型和所有权规则。

**可增量添加（不改变核心契约）：**

- 新 Boundary kind/capability（Fabric、Translation、Coherency、Security、CXL、Chiplet）；
- PowerDomain 更细粒度；
- 新 ExecutionScope 模式（实时/安全）；
- 新 Component category/role/model；
- QoS/timing fidelity（A3 已定义 foundation `QosModel`/test double 与 `FabricQosDesc` 落点，周期精确模型后续接入）。

**不在 v1：**

- 汽车 lockstep/safety island/deadline；
- 多租户沙箱。

动态二进制插件 ABI 不属于本契约的范围，由
[`component-kit-abi.md`](component-kit-abi.md) 单独演进（同属可增量扩展，
不改变 §2 的核心不变量）。

## 9. Conformance 要求

以下用例 MUST 能仅用本契约表达并验证：

1. **DC-1**：host Domain + DPU Composite + PcieFunction Boundary + 子 Domain；BAR/MSI-X/DMA/FLR。
2. **EM-1**：Linux + RT-Smart 两个执行域 + IPCM Channel + PLIC 路由 + 电源模型。
3. **双域 Channel**：Passive 共享状态、双向 IRQ、任一域 reset 后无残留。
4. **PowerControl**：always-on 域不可断电；越权 `Denied`；FLR 只复位目标 function 的子域。
5. **域隔离**：无跨域直接句柄；所有跨域访问经 Boundary 窗口/路由/DmaPort。
6. **多实例**：两个同 kind Composite/Channel 互不影响。
7. **确定性**：Deterministic scope 的 canonical digest 可复现；FreeRunning 标记 best-effort。
8. **默认绑定**：未声明 execution 的 Composite 使用 Inherit；显式 Local/Passive 才分出去。
9. **共享设备域与 per-domain clock**：provider/共享域的 MemBus 视图、IRQ 视图、
   连续 hart 编号、时钟比例换算与 Passive/非 Local 拒绝规则可独立验证；
   provider 域不会因共享生成重复 Unit。

## 10. 变更流程

- 本契约的语义变更 MUST 通过 ADR，并更新覆盖矩阵与 conformance。
- 新增 capability/kind 是 minor；改变所有权/生命周期/确定性语义是 major。
- 实现可以分阶段；契约冻结不要求所有 capability 立即实现。
