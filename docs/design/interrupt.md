# 中断 / MSI 设计决策

> 状态：讨论定稿 · 2026-12-11
>
> 本文是中断子系统的**决策记录**，不是实现方案。GICv3/PLIC 的具体寄存器
> 行为、MSI-X mask/PBA 细节、IRQ 事件分类留到实现时再定。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/hotplug.md`、
> `docs/design/evidence.md`、`docs/architecture/domain-execution-boundary-contract.md`、
> `rhetsim-dev-platform:docs/status/roadmap.md`（A5）。

## 1. 范围与目标

- CPU 中断输入模型（沿用 CPU 设计）；
- 中断控制器范围：CLINT / PLIC / GICv3；
- MSI / MSI-X 功能路径；
- IrqDomain / remap；
- level / edge / latch / claim / EOI；
- INTx 路由；
- 与 hotplug / FLR / DMA / timer / KVM / evidence 的关系。

v1 的目标是 **functional 正确性 + 可校验路由**，不是完整 ITS/IMSIC/vGIC
硬件模型。

## 2. CPU 中断输入

沿用 `docs/design/cpu.md`：

- CPU class 声明输入线（name、kind、可选 role 元数据）和稳定的 `LineId`；
- `CpuContainer::bind_irq(hart, LineId, Arc<dyn IrqLineSource>)`；
- 每条线按 hart 绑定；
- CPU 在指令边界轮询 `IrqLineSource`（polled level）；
- edge 线由 source/controller latch，CPU 不区分 edge/level；
- manifest/IRQ bus 按名字或 LineId 接线。

## 3. 中断控制器范围（IC1）

v1 functional：

- **CLINT**：msip / mtimecmp、timer/software、per-hart、wake hook；
- **PLIC**：sources/contexts、claim/complete、SMP/local view、wake hook；
- **GICv3**：distributor/redistributor/CPU interface 的现有功能范围。

只声明 / test double：

- RISC-V **AIA**（APLIC/IMSIC）；
- ARM **GIC ITS / vGIC**；
- x86 **local APIC / IOAPIC**：KVM 内部处理，不进本模型。

覆盖矩阵标 `◐`，不声称完整硬件模型。

## 4. MSI / MSI-X（MS1）

v1 做 functional MSI/MSI-X 路径：

- 设备按 MSI-X table 生成 `MsiDesc { addr, data, vector }`；
- MSI-X table / PBA / per-vector mask 在 BAR 内功能可用；
- 传统 MSI capability 同理；
- MSI 写作为一次映射访问走总线/irq domain；
- `RemapMsiSender` / `IrqDomain` 把 MSI 路由到目标控制器/`IrqLine`；
- 目标控制器按 IE1 latch pending。

不做：

- ITS 命令队列 / LPI；
- IMSIC doorbell MMIO / APLIC；
- vGIC 注入；
- 完整 MSI 地址/数据解码硬件。

INTx fallback 保留；热插拔按 `docs/design/hotplug.md` 的 I1：先 INTx，
MSI 后续。

## 5. IrqDomain / remap（IR1）

- 设备 MSI 写和 INTx line 都按 **manifest 声明的 mapping** 路由到目标
  控制器/`IrqLine`；
- `IrqDomainDesc`：intid_base、vectors、routes、its/vgic 声明；
- `RemapMsiSender` 用 `IrqRemapTable` 把 `(stream, vector)` 映射到
  `IrqLine`；
- 未映射/非法 route → fault + checker，不静默丢弃；
- FLR/reset 只失效该 stream/device 的 translation + IRQ route
  （复用 `PcieFunctionRouting`）；
- ITS/vGIC 的 CMDQ/LPI/vGIC 注入只声明/test double。

不做：

- 按 addr/data 隐式解码；
- 完整 ITS command queue；
- vGIC 注入。

## 6. Level / edge / latch / claim（IE1）

- CPU 输入是 **polled level**；
- 边沿源（MSI、SGI/IPI）由 irq domain/controller **latch 为 pending**，
  直到 guest claim/EOI；
- level 源（PLIC 外部线）在条件成立期间保持 assert；
- claim/complete（PLIC）和 IAR/EOI（GIC）按控制器语义清 pending；
- MSI 写是一次 pulse，controller latch 后对 CPU 表现为 level；
- WFI 在 pending enabled interrupt 上唤醒；
- 优先级/抢占留以后。

## 7. INTx 路由（IX1）

- manifest/IRQ bus 声明 slot/root port 的 INTx line → 控制器 line；
- DTB `interrupt-map` 对 guest 描述同一映射；
- PCIe config 的 Interrupt Pin/Line 和 swizzle 功能可用；
- 热插拔按 `docs/design/hotplug.md` 的 R1 使用 **slot 固定的 INTx line**；
- 设备 absent 时不 assert；
- 不引入隐式全局 IRQ 编号；
- FLR 只影响 function，不影响 slot 的 INTx line。

## 8. 与其他子系统的关系

### hotplug

- R1：slot 固定 INTx；I1：先 INTx，MSI 后续；
- `slot power`/`presence` 变化不重新分配 INTx；
- FLR 只失效 function 的 translation/IRQ route。

### FLR / reset

- reset 作用域归 `docs/design/power-clock-reset.md` §3.4；
- `PcieFunctionRouting` 持有可选 TranslationState/IrqDomainState + stream/
  device id；reset 只失效该 stream/device 的 IR route，不动
  slot/controller/harts（IR1）。

### DMA / IOMMU

- MSI 写是 SC 顺序下的一次映射访问（M1）；
- translation/security 与 DmaPort 共用；
- remap fault 进 checker/evidence。

### timer

- CLINT timer/software；GIC generic timer；
- `TimeSource` 只给 ticks；`next_deadline` per-hart（CPU 设计 T1）。

### KVM

- x86 KVM 的中断（LAPIC/IOAPIC/PIC）在 KVM 内处理；
- 本模型的 CLINT/PLIC/GIC 不适用于 host-driven CPU；
- 设备 IRQ 接线仍由 manifest/DTB/ACPI 描述。

### evidence

- IRQ raise / claim / complete 是 canonical 事件；
- remap fault / checker violation 进 `checker.json`；
- 走 `docs/design/evidence.md` 的 EV1/CK1。

## 9. 未定项（实现时再定）

- GICv3 functional 的 distributor/redistributor/CPU interface 细节、affinity；
- PLIC context/affinity、SMP claim、local view 细节；
- MSI-X mask/PBA、MSI vs MSI-X 的细节；
- AIA/ITS/vGIC/test double 的接口声明；
- IRQ canonical 事件分类与 correlation id；
- 中断优先级/抢占；
- KVM 中断注入；
- vGIC/vIRQ 后续设计。

## 10. 决策索引

| ID | 决策 |
|---|---|
| IRQ-CPU | CPU 输入用 class 稳定 LineId + polled level；per-hart bind |
| IRQ-IC1 | v1 functional CLINT/PLIC/GICv3；AIA/ITS/vGIC/x86 LAPIC 声明 `◐` |
| IRQ-MS1 | v1 functional MSI/MSI-X；ITS/IMSIC/vGIC 只声明 |
| IRQ-IR1 | 显式 manifest 路由；(stream, vector)→IrqLine；fault/checker；FLR 只失效目标 |
| IRQ-IE1 | CPU polled level；边沿源 latch pending；claim/complete/EOI 按控制器 |
| IRQ-IX1 | INTx 按 slot/root port 显式声明；hotplug 固定 slot INTx |
| IRQ-EVID | IRQ 事件 canonical；remap/checker 进 evidence（A6） |
