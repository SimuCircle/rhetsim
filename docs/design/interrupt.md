# 中断 / MSI 设计决策

> 状态：设计决策 · 2026-12-15
>
> 本文是中断子系统的**决策与契约记录**；寄存器细节以对应中断控制器组件
> 实现为准。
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
- 每条输入线按 hart 绑定，由 CPU 组件在 realize 时解析/绑定
  `Arc<dyn IrqLineSource>`；
- CPU 在指令边界轮询 `IrqLineSource`（polled level）；
- edge 线由 source/controller latch，CPU 不区分 edge/level；RISC-V
  `mip.SEIP` 与 `STIP`/`SSIP` 一样按"平台线置位才由平台线清除"归属，避免
  PLIC S-line 同步抹掉 M-mode 软件注入（OpenSBI SBI external 注入）；
- manifest/IRQ bus 按名字或 LineId 接线。

## 3. 中断控制器范围（IC1）

v1 functional：

- **CLINT**：msip / mtimecmp、timer/software、per-hart、wake hook；msip/ssip
  窗口按访问宽度与字节偏移做部分写入；`Clint::try_new` 校验 hart 数与基址
  溢出，`local_core_view` 仅为实例显式配置；
- **PLIC**：sources/contexts、claim/complete、gateway、wake hook；默认纯 PLIC
  规范语义，K230 的 `auto_complete_claims`/`local_core_view` 只在实例配置
  中显式声明（默认 false）。
- **GICv3**：distributor/redistributor/CPU interface 的现有功能范围。
  GICD_IROUTER 从 bits[63:32] 解码 affinity、bit31 为 IRM；GICD_CTLR 保留
  ARE/分组使能（EnableGrp0/1NS/1S）等可写位并屏蔽保留位；SPI/PPI/SGI
  分组由 GICD_IGROUPR 按 INTID 保存，pending 选择同时检查 GICD 组使能与
  GICC IGRPEN1（Group 1 需要两侧使能，Group 0 需要 GICD EnableGrp0）；
  GICD_TYPER IDbits 按配置 `num_irqs` 动态计算（`ceil(log2(n))-1`）；
  level SPI 在 deactivate/EOI 后若 line 仍 assert 则重挂，ACK 前或 EOI
  前撤除则清 pending；跨 CPU 并发 broadcast ACK 由 claim 锁串行化，
  active 状态记录 owner CPU，EOI/DIR 只接受 owner 的 deactivate 并可要求
  先 deactivate 后 EOI（`ICC_CTLR_EL1.EOImode` + `ICC_DIR_EL1`）；EOI 前
  需按 active 归属校验，非 owner EOI 不改变状态；GICR SGI/PPI 与 GICD SPI
  按 (priority, INTID) 统一比较优先级并受分组过滤；`pulse`（MSI/边沿）
  锁存 pending 并在 ACK/EOI 后自清除；`Gicv3::try_new`/`Gicd::try_new`
  校验 CPU/SPI 数量与基址溢出，工厂使用类型化 `Gicv3Config`
  （`num_cpus`/`num_irqs`/`base`）校验且 describer 检查 `num_cpus` 不小于
  平台 hart 数；U128 MMIO 访问显式拒绝。CLINT 使用类型化 `ClintConfig`
  （`num_harts`/`base`/`local_core_view`），最大 hart 数与 SSIP/stimecmp
  窗口一致为 1024。

只声明 / test double：

- RISC-V **AIA**（APLIC/IMSIC）；
- ARM **GIC ITS / vGIC**；
- x86 **local APIC / IOAPIC**：KVM 内部处理，不进本模型。

覆盖矩阵标 `◐`，不声称完整硬件模型。

## 4. MSI / MSI-X（MS1）

v1 做 functional MSI/MSI-X 路径：

- 设备按 MSI-X table 生成 `MsiDesc { addr, data, vector }`；
- MSI-X table / PBA / per-vector mask / function mask（Message Control
  bit14）在 BAR 内功能可用；
- 传统 MSI capability 同理；
- MSI 写作为一次映射访问走总线/irq domain；
- `RemapMsiSender` / `IrqDomain` 把显式 `(stream, vector)` 路由到目标
  `intid` + `IrqSink`，以 `IrqSink::pulse(intid)` 投递；
- 目标控制器按 IE1 latch pending。

**MSI 消息语义（IRQ-MSG1）**：非 x86/无 ITS/IMSIC 的平台不按地址/数据做硬件
解码；消息地址必须位于平台 MSI 窗口 `MSI_ADDR_BASE..+MSI_ADDR_WINDOW_SIZE`
（`0xFEE0_0000` 起 1 MiB），`data` 承载目标 INTID/中断号。显式 `IrqDomain`
路由以 manifest `(stream, vector) -> intid + irq_sink` 为准，投递时校验
`data == intid`；`IrqSinkMsiSender` 在无 per-vector 路由时将 MSI-X 路由到
manifest 声明的 endpoint IRQ line（`data` 必须匹配该 line；`addr` 仍须在
MSI 窗口内），以 pulse 投递。非法地址、未映射 route、`data` 不匹配或缺失
`irq_sink` 都返回错误，不静默丢弃。

MSI-X 行为：

- MSI-X 未 Enable（Message Control bit15=0）时才回落 legacy INTx；
- MSI-X 已 Enable 但 function mask 置位、entry masked 或 address 为 0 时，
  vector 记入 PBA（pending），不得回落 INTx；
- 清除 function mask 或 entry mask 时重放 pending（且仅重放当前可投递的
  条目）；BAR 表写对整次访问原子生效，只有条目从 masked 变为 unmasked 才
  重放，不允许半写条目触发；
- PBA 字节按 `vector/8` 索引，读返回 pending 位；PBA 对 guest 只读，写被
  忽略（pending 仅由可投递状态变化/重放维护）；table 写入后重放当前可投递
  的 pending 条目。

不做：

- ITS 命令队列 / LPI；
- IMSIC doorbell MMIO / APLIC；
- vGIC 注入；
- 完整 MSI 地址/数据解码硬件（非 x86 使用上述显式窗口校验 + manifest
  路由，不做按 `addr/data` 查目标控制器的硬件译码）。

INTx fallback 保留；热插拔按 `docs/design/hotplug.md` 的 I1：先 INTx，
MSI 后续。生产 virtio-pci（blk/net/console/rng/iommu）可接入通用 `PciHost`：
配置 `irq_domain` + `stream_id` 时经 `RemapMsiSender` 路由；未配置时经
endpoint 的 manifest IRQ line 以 pulse 投递。x86 KVM host 仍走
`KvmMsiSender`。

## 5. IrqDomain / remap（IR1）

- 设备 MSI 写和 INTx line 都按 **manifest 声明的 mapping** 路由到目标
  控制器/`IrqLine`；
- `IrqDomainDesc`：intid_base、vectors、routes、its/vgic 声明；
- 每条 route 的 `irq_sink` 侧 A（host/controller）域内 unit 名；realizer
  在侧 A 域单元 realize 后解析为 `IrqSink` 并绑定 `IrqLine::new(sink, intid)`；
- `RemapMsiSender` 用 `IrqRemapTable` + route 表把 `(stream, vector)` 映射到
  `intid` + `IrqLine`，以 `pulse(intid)` 投递（返回的 INTID 即投递线号，
  不再被丢弃）；
- route programming 的 `MsiDesc` 使用平台 MSI 窗口基址与 `data = intid`；
  投递校验 `addr` 窗口与 `data == intid`；
- 未映射/非法 route、缺失 `irq_sink` 绑定 → 返回明确错误（可进 checker），
  不静默丢弃；单测/声明型 route（无 `irq_sink`）可被程序化但不投递；
- FLR/reset 只失效该 stream/device 的 translation + IRQ route
  （复用 `PcieFunctionRouting`，其可选 `msi_sender()` 输出 route sender）；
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
- PLIC 源 ID 1..=1023（source 0 保留），bitmap 为 `N/32 + 1` word（N 为 32
  倍数时最高源在下一 word bit0）；priority/threshold 仅保留 3 位；非法配置
  经 `PlicConfig`/`try_new` 返回错误而非 assert；`MemTarget` footprint 至少
  4 MiB，context 阈值区超过时按 `0x200000 + num_contexts * 0x1000` 扩展；
- PLIC claim 清 pending 并记录 owner，complete 后若 level 源仍 assert 则
  由 gateway 重新挂起；claim 前 level 撤除则清 pending；`pulse`（MSI/边沿）
  锁存 pending，claim 清除后 complete 不重挂（自清除）；complete 只接受当前
  上下文拥有的源，irq 0/越界忽略；
- MSI 写是一次 pulse（`IrqSinkMsiSender::send_msi` 与 IRQ domain delivery
  均走 `IrqSink::pulse`），controller latch 后对 CPU 表现为 level；
- WFI 在 pending enabled interrupt 上唤醒；
- 优先级/抢占留以后。

## 7. INTx 路由（IX1）

- manifest/IRQ bus 声明 slot/root port 的 INTx line → 控制器 line；
- DTB `interrupt-map` 对 guest 描述同一映射；PCI host 自身
  `#interrupt-cells = <1>` 表示 INTx pin，`interrupt-map` 的父中断
  specifier 由主中断控制器 class 声明的 `SystemDescriptionBehavior
  .interrupt_spec` 决定（PLIC `Linear` 1 cell；GICv3 `ArmGicV3` 3 cells，
  SPI/PPI/SGI 编号与 level-high flag），`interrupt-map-mask` 使用
  `<0xf800 0 0 7>` 匹配 root-port device bits 与 pin；PCI DT `ranges`
  发出 32/64-bit memory window，并支持配置 64-bit prefetchable 窗口
  （`mmio64_base`/`mmio64_size`，flag `0x43000000`）；
- PCIe config 的 Interrupt Pin/Line 和 swizzle 功能可用；Interrupt Line
  （0x3c）只是 guest 可写的信息字段，INTx 路由始终使用 host 在 attach 时
  分配的不可变 GSI/slot line，不读取 guest 写入的 config 值；virtio-pci
  与 DPU VF virtio-net 函数在 attach/创建时装载该 host-assigned line，使
  MSI-X 未 Enable 时可回落 INTx；
- 通用 PCI host 仅当 `COMMAND.MEMORY_ENABLE`（0x04 bit1）置位时解码 BAR
  MMIO（VF BAR 同样检查 VF command），BAR 偏移使用 checked 运算；
- DT 单元的多条 IRQ 连接全部输出，同一 parent 用 `interrupts`、混合
  parent 用 `interrupts-extended`；GICv3 父节点使用 3-cell
  `[type, intid, flags]` specifier；ARM 平台同时识别 GIC 作为 timer 与
  interrupt provider，避免把「clint」角色误判为 PLIC 统计；
- 热插拔按 `docs/design/hotplug.md` 的 R1 使用 **slot 固定的 INTx line**；
  平台在 slot 初始化前把根域 IRQ sink/root-port handler 接到共享
  `PciHost`，并把固定 slot INTx 注册到真实根域 `IrqRouter`；
- 设备 absent 时不 assert；
- 不引入隐式全局 IRQ 编号；
- FLR 只影响 function，不影响 slot 的 INTx line。

## 8. 与其他子系统的关系

### hotplug

- R1：slot 固定 INTx；I1：先 INTx，MSI 后续；
- `slot power`/`presence` 变化不重新分配 INTx；
- FLR 只失效 function 的 guest 可编程 translation/IRQ remap/route；
  manifest 静态 route/sink line 保留。

### FLR / reset

- reset 作用域归 `docs/design/power-clock-reset.md` §3.4；
- `PcieFunctionRouting` 持有可选 TranslationState/IrqDomainState + stream/
  device id；reset 只失效该 stream/device 的 guest 可编程 IR remap/route，
  manifest 静态 route 与 sink line 保留以便 FLR 后继续投递，不动
  slot/controller/harts（IR1）。

### DMA / IOMMU

- MSI 写是 SC 顺序下的一次映射访问（M1）；
- translation/security 与 DmaPort 共用；
- remap fault 进 checker/evidence。

### timer

- CLINT timer/software；GIC generic timer；
- `TimeSource` 只给 ticks；per-hart wake deadline 由 CPU 组件/`MttcgHart::wake_deadline` 提供（CPU 设计 T1）。

### KVM

- x86 KVM 的中断（LAPIC/IOAPIC/PIC）在 KVM 内处理；
- 本模型的 CLINT/PLIC/GIC 不适用于 host-driven CPU；
- 设备 IRQ 接线仍由 manifest/DTB/ACPI 描述。

### evidence

- IRQ raise / claim / complete 是 canonical 事件；
- remap fault / checker violation 进 `checker.json`；
- 走 `docs/design/evidence.md` 的 EV1/CK1。

## 9. 后续扩展

- 中断优先级/抢占模型；
- RISC-V AIA（APLIC/IMSIC）与 ARM ITS/LPI/vGIC 的完整硬件模型（当前仅
  声明/test double）；
- vGIC/vIRQ 注入与后续虚拟中断设计；
- GICv3/PLIC 更多寄存器、affinity/分组细节与 MSI-X mask/PBA 扩展（按需）；
- HostDriven/KVM 路径中更多设备中断注入细节；
- 中断延迟/时序保真与更细粒度的事件归因。

## 10. 决策索引

| ID | 决策 |
|---|---|
| IRQ-CPU | CPU 输入用 class 稳定 LineId + polled level；per-hart bind |
| IRQ-IC1 | v1 functional CLINT/PLIC/GICv3；AIA/ITS/vGIC/x86 LAPIC 声明 `◐` |
| IRQ-MS1 | v1 functional MSI/MSI-X；ITS/IMSIC/vGIC 只声明 |
| IRQ-MSG1 | 平台 MSI 窗口校验 + data=INTID；显式 manifest route 决定目标；禁隐式 addr/data 解码 |
| IRQ-MSIX1 | function/entry mask hold pending（不回落 INTx）；unmask 重放；表写按访问原子生效 |
| IRQ-IR1 | 显式 manifest 路由；(stream, vector)→IrqLine；fault/checker；FLR 只失效目标 |
| IRQ-IE1 | CPU polled level；边沿源 latch pending；claim/complete/EOI 按控制器 |
| IRQ-IX1 | INTx 按 slot/root port 显式声明；hotplug 固定 slot INTx |
| IRQ-IX2 | PCI DT 父中断 specifier 按控制器声明的 encoding 泛化（PLIC 1 cell / GICv3 3 cells）；mask 0xf800/7；`ranges` 支持 64 位窗口 |
| IRQ-IX3 | INTx 路由使用 host 分配的不可变 GSI/slot line，忽略 guest 可写 Interrupt Line；BAR MMIO 受 COMMAND.MEMORY_ENABLE 门控 |
| IRQ-EVID | IRQ 事件 canonical；remap/checker 进 evidence（A6） |
