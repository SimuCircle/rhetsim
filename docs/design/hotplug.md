# 热插拔设计决策（H1 / H2）

> 状态：设计决策 · 2026-12-10
>
> 本文是**决策记录**，记录已定语义、边界与验收轮廓；寄存器/字段/
> evidence 细节分别落入对应子系统契约。
>
> 相关文档：`docs/design/simulator-control-flow.md`、
> `docs/architecture/domain-execution-boundary-contract.md`、
> `docs/architecture/platform-model.md`、`docs/INDEX.md`。

## 1. 范围

- **H3 架构，H1 先做**：设备级和域级热插拔共用一套 **container-owned
  child** 生命周期；H1 = PCIe endpoint（slot-owned unit），H2 = PCIe
  device domain（parent-owned child domain）。
- **实际只做 PCIe**：不为 virtio-mmio、UART 等其他设备实现热插拔，也不
  建议；但底层机制保持总线无关，PCIe slot 只是第一个具体 container。
- **平台控制**：物理 plug/unplug 的发起权归平台。guest 可以**感知**，
  不能**操作**物理 presence；guest 对 slot power/attention 的写是
  mediated request，由 port model 翻译，平台可 accept/deny。
- **monitor 共享控制面**：monitor、scenario、CLI 与测试 harness 共用
  同一个 control-plane API，slot 操作进入同一套命令/事件模型。
- **H1 验收目标**：virtio-pci（E1）；最小 test endpoint 作为 lifecycle
  单测 fixture（E2）。

## 2. 生命周期与所有权

### 2.1 container-owned child

slot 和 domain 都是 **container**；child 可以是 unit（H1）或 domain
（H2）。统一状态：

```text
Absent → Realized → Plugged/Active → Quiesced → Unplugged → Unrealized
```

- container 持有 child 的**唯一强引用**（O1）；
- bus / IRQ / DMA / BAR 只持有可 detach 的注册 token；
- quiesce 完成后才 detach，detach 完成后才 shutdown/drop；
- 不把 endpoint 包成 `Arc` 到处传；`force` 只用于 quiesce 卡住的逃生口，
  且必须记录 evidence。

### 2.2 作用域内结构静态

**一个所有权作用域内结构静态；动态性只发生在容器边界。** 域内 unit
列表在域生命周期内不变；热插拔不是往运行中的域里塞 unit，而是让
container 拥有/释放一个 child。H2 的 child 是 domain，不是 unit。

### 2.3 生命周期钩子

`Unit` trait 增加默认实现（L1）：

- `quiesce(&mut self) -> QuiesceStatus`（Ready / Pending / Busy）；
- `set_power(PowerState)`；
- `shutdown(&mut self)`。

container 反复调用 `quiesce` 直到 Ready 或超时，detach 后调 `shutdown`，
再 drop；`Drop` 只做兜底。普通 unit 不需要改。

### 2.4 命令状态机

hotplug 命令不是一次函数调用，而是多步状态机（X1）：

```text
Submitted → Quiescing → Detaching → Completed / Denied
```

service 在 platform step 边界推进；quiesce 有 timeout；`force` 可跳过卡住
的 quiesce；completion 携带最终 slot state 和 deny 原因。

## 3. Slot 模型

### 3.1 unit 图中的位置（U2）

root complex 是**一个 unit**；每个 root port / slot 是它的**内部状态**，
不是 sub-unit。slot 不是 Unit，但保留稳定的 `SlotId`（如
`pcie0/slot0`），endpoint 的 UnitId 和 trace/evidence 带上它。

hotplug 逻辑放在 root complex 内的 `SlotController`，避免 root complex
本体变成 god object。

### 3.2 资源（SLOT-R1）

每个 slot 有固定的 root port 资源：

- BDF：root port 在 `00:1c.x`，secondary bus 为 `xx`，endpoint 在
  `xx:00.0`；
- INTx line；
- MMIO window。

plug/unplug 只切换 presence/power，地址不变。slot 的资源跨 plug/unplug
不变。

### 3.3 状态轴（M1）

```text
presence:  absent | present
power:     off | on
attention: idle | asserted
```

动作：

```text
plug      : absent  -> present   (authoritative)
unplug    : present -> absent    (authoritative; 复合动作，见 UP1)
power_on  : off -> on            (request 或 authoritative; 要求 present)
power_off : on -> off            (request 或 authoritative; 先 quiesce)
attention : idle <-> asserted    (request; 只更新状态/中断)
```

Slot Status/Control 寄存器是这三个轴的投影；interlock、power indicator
等以后再加。

### 3.4 power 语义（PW1）

- power off = quiesce + 禁用 config/BAR 路由（config 读回全 F）+ 重置；
  quiesce 未 Ready 时保持 pending/超时报错，控制器与 `PciHost` slot
  `power_on` 同步，失败回滚；H2 卸载移除子域发布的 `SharedServices` 条目
  endpoint 状态；endpoint **仍然 realized**，因为物理 presence 没变。
- power on = endpoint 复位到默认状态，config 可见，BAR 未分配，guest
  重新枚举。
- power 是槽位供电，presence 是物理在不在；power off 不销毁 endpoint。
- H2 的 child domain 复用同一语义：power off 停 scope/丢状态，unrealize
  只在物理 unplug 时发生。

### 3.5 reboot（REBOOT-R1）

platform reboot 回到 manifest 声明的初始状态：

- slot 的 presence/power 重置为 `initial_presence` / `initial_power`；
- 运行时 plug 进来的设备被 unplug/unrealize；
- boot sequence 重跑；
- guest-only reboot 不碰 slot 状态。

需要跨 platform reboot 持久化的设备，直接在 manifest 里声明
`initial_presence = present`。

## 4. 控制面

### 4.1 分层（C1）

- **平台级 `HotplugController` 服务**：确定性队列、authoritative/request
  区分、accept/deny 策略、completion、evidence。
- **`HotplugContainer` trait**：`rhetsim-hotplug` 定义的 child 生命周期
  契约；H1 由 `UnitContainer` 适配 slot-owned unit，H2 由
  `rhetsim-control` 的 `DomainSlotContainer` 管理动态 child domain
  （`Realizer::realize_hotplug_domain`）；root complex 仍由 `PciHost`
  提供固定 BDF/slot 机制。
- monitor/scenario 调服务；port/EP 模型拿请求句柄；guest 永远看不到。

### 4.2 accept/deny（P3）

两层策略：

- **平台服务**：全局策略 + 审计（哪些 guest request 允许、哪些动作要
  evidence）；
- **container**：局部安全（presence/power 前置条件、设备 busy、
  DMA/IRQ 是否排空）。

completion 返回 `Accepted { state }` 或 `Denied { reason }`。authoritative
动作绕过 guest 策略，但仍过局部安全；可以显式 `force`。

### 4.3 API 形状（K1）

typed command + 单一 `apply`：

- command 包含 `slot`、`action`（Plug/Unplug/PowerOn/PowerOff/Attention）、
  `source`（Authoritative/Request）、`force`；
- container 返回 `Accepted` / `Denied`；
- service 提供 `submit(cmd) -> RequestId` 和 completion 事件。

### 4.4 请求语义（Q1）

异步排队：`request_*` 只是入队；平台在下一个 platform step 边界处理；
Session tick 与 batch run loop 是唯一推进点，每个 step 只调用一次
`BuiltPlatform::hotplug_step()`（hooks 只提交定时 slot action），避免
双步进；completion 同步写入 Session event/timeline 与 `slots.history`，
batch evidence 从 `BuiltPlatform` 的 initial/current/history 记录；
EP/port model 在请求后不能再发起新的 DMA/IRQ，但不需要阻塞。平台处理完
给 completion / quiesce 回调。

### 4.5 guest 感知（N1 / I1）

- 标准 PCIe native hotplug：root port 暴露 PCIe Capability + Slot
  Capabilities / Slot Control / Slot Status；presence/attention 变化触发
  hotplug 中断；guest `pciehp` 处理插入/移除。
- H1 先走 **INTx**：每个 slot 已有固定 INTx line；MSI 作为后续增强。
- guest 可以请求 power/attention；物理 plug/unplug 仍由平台控制。

## 5. Manifest 模型

### 5.1 manifest 是单一事实源（D1）

slot 和 device template 必须在 manifest 里声明；monitor 只能从已声明的
template 里选，不能凭空创建未声明的设备。plug/unplug 只切换 presence。

### 5.2 放置（V1 / DT2）

- **unit template**：放在 root complex unit 的 typed config 里，和 slot
  声明一起校验。
- **domain template**：放顶层 `[[domain_templates]]`，slot 通过 id 引用；
  domain schema 保持一套。
- slot config 包含：SlotId、BDF/secondary bus、INTx、MMIO window、
  initial presence/power、允许的 template、guest 策略。

### 5.3 H2 的 PCIe function（F1）

domain template 通过 `pcie_function = "<unit id>"` 指定一个
`SlotEndpoint` unit（`SlotEndpoint::prepare_slot` 在 realize 前收到固定
`SlotBinding`）；slot 用它作为 endpoint，把 config/BAR/MSI-X/DMA 接到
slot 的固定资源上，container host 参数为类型化 `PciSlotHost`（由
`PciHost` 实现，无 `dyn Any`/`downcast_mut`）。domain 的 CPU/内存/内部总线
不暴露给 guest。

### 5.4 BAR（B1）

guest 枚举时分配 BAR：slot 提供固定 MMIO window；template 声明 BAR
大小/类型；guest 写 BAR，root complex 按 BAR 寄存器路由；平台校验 BAR
落在 slot 的 window 内。

## 6. H2 流程

### 6.1 plug（H2-P1）

`Plug` 等 child domain ready 后再置 presence=present：

```text
Realizing → PowerOn → Booting → WaitingReady → Present → Completed
```

child domain 通过它声明的 ready 契约报告就绪后，才置 presence=present 并
触发 hotplug 中断。device 起不来就 timeout，slot 保持 absent，guest 不会
看到一个半启动的设备。

### 6.2 unplug（H2-U1）

平台权威的复合动作：

```text
quiesce guest 可见的 PCIe function
  → 停 child domain 的 scope
  → detach function
  → presence=absent
  → 通知 guest
  → unrealize domain
```

不要求 device 域固件 ack；`force` 只用于卡住的 quiesce。

## 7. 与 ready gate 的关系

- ready 走平台控制通道（G-B），由 domain 声明（O1），boot step / hotplug
  plug 只引用 domain，不出现 magic value。
- ready Channel 的 host 侧是 **root 域本身**（A），不映射进应用核地址
  空间；只有平台 sequencer / hotplug service 通过 `Boundary::probe` 读。
  boundary 归平台所有，root Off/Held 时仍然存在；guest 永远看不到。
- **L1（READY-L1）：ready 是 level，平台按 generation latch**。device 固件写 ready
  后必须保持，直到平台观察到或设备 reset；平台在 generation 开始时清
  寄存器，第一次匹配就 latch；release/presence 之后不再重新评估；
  reboot/re-plug 开新 generation，重新 arm。
- **M1（READY-M1）：一个 domain 一个 ready 条件**。域内部的多阶段由固件组合，最后
  只置一个 ready；命名条件（M2）留到以后。
- **RELEASE-R2 / RELEASE-R1**：root release 采用 R2 语义、R1 默认路径：`Release` 后置条件是
  `power == On && execution == Running`；root 初始 Off/Held + 非空序列
  必须有 `Release { root }`；已 Running 时 `Release` 是 no-op。

## 8. 已定实现边界与后续项

已定语义（与决策索引及对应子系统契约一致）：

- Slot Capabilities/Control/Status 使用标准 PCIe hotplug bit 子集；guest
  写 Slot Control 只产生 mediated request，平台在 step 边界处理；
- DTB 描述 root port 与 `interrupt-map`；slot 使用固定 BDF/INTx/MMIO
  window，root-port hotplug INTx 与 endpoint INTx 使用独立 PLIC source；
- `QuiesceStatus` 为 `Ready`/`Pending`/`Busy`；`quiesce_timeout_steps` 与
  `force` 语义、失败回滚和 slot 状态机由 `rhetsim-hotplug` 承担；
- ready gate 使用平台控制 Channel 寄存器，按 domain 提供 level +
  generation latch；manifest/validator 校验 ready 条件与 boot sequence 的
  `WaitReady`/`Release` 顺序；
- monitor/slot 命令与事件、evidence/timeline 字段由
  [`control-plane.md`](control-plane.md) 与 [`evidence.md`](evidence.md)
  定义；
- service/contracts 落在 `rhetsim-hotplug` 与 foundation 的契约类型中；
  H1 验收由测试/门禁覆盖。

### 8.1 2026-12-21 收口实现

- **H1 不变式**：`SlotSpec::effective_domain()` 让未声明 `domain` 的 slot
  显式落入 root；validator 要求固定 BDF（bus ≥ 1、device 0）/MMIO window
  与唯一 memory bus。root port secondary/subordinate bus 宿主权威且 guest
  只读；`PciHost` 的 PF/VF config 与 VF MMIO 统一受 slot presence/power
  门控。
- **生产 E1**：`VirtioPciUnit` 实现 `SlotEndpoint`（`prepare_slot` 进入
  slot 模式，固定 BDF attach/presence/power/reset），生产
  `rhetsim-io-virtio-blk-pci`/`net-pci` 可直接作为 slot template；boot/
  session 路径在 slot 初始化前把根域 IRQ sink 接到共享 `PciHost`，
  slot 固定 INTx 注册在真实根域 `IrqRouter`，child realize 使用真实根域
  `UnitRegistry`/`Services`/`Clock`；guest 请求拒绝产生显式 error
  completion；attach 失败先 detach 再 unrealize/shutdown；支持 per-slot
  `quiesce_timeout_steps`。
- **H2 容器**：控制器通过 `HotplugContainer` 驱动 H1/H2 child；
  `SlotLifecycle` 增加 `waiting_ready`/`detaching`；`[[domain_templates]]`
  支持 `pcie_function` + `[domain_templates.ready]` inline Channel ready
  契约，`ReadyGate` 提供 level 探测与 generation latch（每 plug/reboot
  重新 arm）。`DomainSlotContainer` 持有 container-owned child domain
  （realizer 动态 realize、scope handle 保存随容器回收、root ready view
  不映射 guest）、ready 超时保持 absent、unplug 经 Detaching 步骤后停/
  detach/unrealize；`initial_presence` 的 H2 slot 进入同一 plug 状态机。
  H2 v1 覆盖最小 child-domain fixture（ready producer + production
  virtio-pci function）；带可执行 CPU/固件与动态 scheduler scope 的完整
  H2 domain 调度留后续。
- **CONTROL-REGRESS（2026-12-21）**：slot template validator 要求模板组件
  声明 `SlotEndpoint` capability（`UnitCaps::SLOT_ENDPOINT`）；session/
  batch 单步进与 `slots.history` evidence 收口；`HotplugEndpoint` fixture
  实现真实 `SlotEndpoint`。
- **B10b 类型化与错误边界（2026-12-25）**：`rhetsim-core::pci` 提供
  `PciFunction`/`PciSlotHost`，`PciHost` 实现；`SlotEndpoint`/`SlotRealizeEnv.host`
  改为 `&mut dyn PciSlotHost`，`VirtioPciUnit` 与 hotplug fixture 删除
  `downcast_mut::<PciHost>`；`HotplugContainer`/hooks/steps、`HotplugController::new`/
  `initialize` 与 `ReadyGate::poll` 返回 `OrchestrationError`；slot completion
  的 `detail` 仍是 evidence/wire 字符串，边界处 `.to_string()` 保留失败文本。

后续/开放项：

- H1 guest notification 以 INTx 路径验证；通用 `PciHost` 上 MSI-X 的显式
  `IrqDomain`/endpoint line 路由已由 `docs/design/interrupt.md` 定义，但
  完整热插拔 MSI/MSI-X guest 路径和 attention 的 OS graceful 流程留后续；
- snapshot 是否纳入 hotplug 状态；
- H2 的可执行 child domain 调度、嵌套 boundary 与更多故障/恢复细节。

## 9. 验收轮廓

### H1

- E1：plug virtio-pci → guest `pciehp` 枚举 → virtio 驱动 bind；
- unplug → guest surprise removal → 驱动 remove；
- power off/on → guest 重新枚举；
- 全程 deterministic；
- E2 fixture 覆盖：生命周期状态机、accept/deny、timeout/force、资源
  回滚。

### H2

- plug child domain → domain ready → presence=present → guest 枚举；
- unplug → quiesce function → 停 scope → detach → absent → unrealize；
- platform reboot 回到 manifest 初始状态；
- ready timeout 确定性失败，slot 保持 absent。

## 10. 非目标

- H1 不实现非 PCIe 设备热插拔（机制通用，产品面只开 PCIe）；
- 不让 guest 控制物理 plug/unplug；
- 不允许 monitor 运行时创建 manifest 未声明的设备（D1）；
- H1 不做 MSI（先 INTx）；
- x86 KVM 路径的 hotplug 由 KVM 自身处理，不在本模型内。

## 11. 决策索引

| ID | 决策 |
|---|---|
| HP-SCOPE | H3 架构、H1 先做；PCIe 专用、机制通用 |
| HP-OWN-S1/S2 | slot-owned unit / parent-owned child domain |
| HP-UNIT-U2 | root complex 一个 unit，slot 内部状态 |
| HP-SLOT-R1 | slot 固定 BDF/INTx/MMIO window |
| HP-STATE-M1 | presence × power + attention |
| HP-POWER-PW1 | power off 保留 realized，丢状态 |
| HP-UNPLUG-UP1 | authoritative unplug 复合动作，force 逃生口 |
| HP-OWN-O1 | container 唯一强引用，显式 detach |
| HP-API-K1 | typed command + 单一 apply |
| HP-EXEC-X1 | 多步状态机，step 边界推进 |
| HP-LIFE-L1 | Unit 生命周期 hooks，默认实现 |
| HP-CTRL-C1 | 平台 service + container trait |
| HP-POLICY-P3 | 平台全局策略 + container 局部安全 |
| HP-ASYNC-Q1 | request 异步排队 |
| HP-GUEST-N1 | 标准 PCIe native hotplug |
| HP-IRQ-I1 | INTx 先行，MSI 后续 |
| HP-MANIFEST-D1 | manifest 声明 slots + templates |
| HP-MANIFEST-V1 | unit template 在 root complex config |
| HP-MANIFEST-DT2 | domain template 顶层 |
| HP-BAR-B1 | guest 枚举分配 BAR |
| HP-TARGET-E1/E2 | virtio-pci + 最小 fixture |
| HP-H2-P1 | plug 等 child domain ready |
| HP-H2-U1 | 平台权威 H2 unplug |
| HP-FUNC-F1 | domain template 指定 pcie_function_unit |
| HP-REBOOT-R1 | platform reboot 回 manifest 初始状态 |
| GATE-B | ready 走平台控制通道，domain 声明 |
| GATE-O1 | domain 声明 ready 契约，boot step 引用 domain |
| GATE-A | ready Channel host 侧是 root，不映射 guest |
| GATE-L1 | ready 是 level，平台按 generation latch |
| GATE-M1 | 一个 domain 一个 ready 条件 |
| RELEASE-R2/R1 | Release 后置条件；R1 为默认路径 |
