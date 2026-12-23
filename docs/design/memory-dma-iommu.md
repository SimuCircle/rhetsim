# Memory / DMA / IOMMU 设计决策

> 状态：设计决策 · 2026-12-15
>
> 本文是 Memory / DMA / IOMMU 的**决策与契约记录**。
> 完整 SMMUv3、async DMA、QoS/NoC、cache coherence 等留到实现或后续
> 阶段。
>
> 讨论中的简称（M1/IO1/SC1/DA1/FB1）在本文统一加 `MEM-` 前缀，避免与
> 其他文档冲突。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/security.md`、
> `docs/design/interrupt.md`、`docs/design/hotplug.md`、`docs/design/evidence.md`、
> `docs/design/x86-kvm.md`、`docs/architecture/domain-execution-boundary-contract.md`。

## 1. 范围与目标

- 排序 / 一致性模型；
- IOMMU / TranslationDomain 的模型范围；
- memory security 在 memory/DMA 路径的接入；
- DMA 完成模型；
- Fabric / Interconnect 范围；
- 地址空间规则；
- checker / evidence 关系。

v1 目标是**功能正确、确定、可校验**；完整硬件模型只声明/test double。

## 2. 排序与一致性（MEM-M1）

- **平台级 SC 覆盖 CPU / DMA / MMIO**：
  - CPU load/store、设备 DMA、MMIO 都走 MemBus + initiator；
  - 平台在确定性边界串行化冲突访问（全局锁/等价机制）；
  - cache functional/no-op，所以 **DMA 天然 coherent**，不需要 flush；
  - v1 DMA 同步完成（见 MEM-DA1）；
  - 对齐访问原子；不对齐/跨页按访问序列处理。
- async DMA 以后加显式 ordering/completion 规则，不破坏现有契约。

## 3. IOMMU / TranslationDomain（MEM-IO1）

v1 保持 **functional translation domain**：

- device→domain attach、flat map/translate、permissions、default deny、
  faults、reset/FLR；
- `DmaPort` 的 stream/translation/security 走这套；
- 支持 isolation、translation fault、permission fault、FLR/reset、
  stream reset；
- **运行时所有权**（step 7）：`TranslationState`/core `Iommu` 归
  `TranslationDomain` boundary；realizer 经 `TranslationDomainLookup`
  （`RealizeCtx.translation_domains`）暴露 `IommuProgram` 编程 API。
  virtio-iommu 组件只通过该 API 操作共享状态，不再持有私有 `IovaMap`；
- **设备边界**不得持有裸 `GuestMem` 或私有 `IovaMap`：DMA 设备接收
  `DmaPortGuestMem`（实现 `GuestMem`，内部走 `DmaPortLookup` 的翻译、
  权限与安全检查）；主机侧对无边界设备也只封装为 `DmaPortGuestMem`；
- `DmaPort` 目标支持域内 `MemBus` 与 host memory（KVM guest RAM 以
  `HostMemory` 暴露）；允许 requester/target 同域（root/root），
  `DmaPort` 可在运行时按 VIOT endpoint id 重绑 stream；
- 挂接 virtio-iommu 的 endpoint 仅在驱动协商 `VIRTIO_F_ACCESS_PLATFORM`
  后使用翻译后的 `DmaPortGuestMem`；未协商时使用 identity 视图（见
  `docs/design/virtio.md` VQ-AP1）；DPU inner virtio-blk 配置了平台
  IOMMU 时强制翻译，无 identity 旁路；
- virtio-iommu MAP 解析 `flags`（READ=1 / WRITE=2 / EXEC=4，未知位返回
  INVAL）并写入映射权限；ATTACH 记录 endpoint，reset 只对通过该实例
  attach 的 endpoint 执行 stream reset + detach，不触碰共享域里的其他
  stream；通用 `PciHost` 上的 virtio-iommu 通过 `register_iommu_range`
  发布占用起始总线，依赖它的 endpoint 必须与 iommu 同 host 且 BDF 起始
  总线不低于该值，realize 时绑定 `viot_endpoint(bdf, start_bus)`，ATTACH
  之前访问 fail-closed；
- expanded manifest 必须显式包含 `TranslationDomain` boundary 与
  `DmaPort`；author manifest 的 `iommu = "<iommu unit>"` 糖由 expander
  合成对应 boundary 和每个 requester 的 `<unit>.dma` 端口；
- **不实现**完整 SMMUv3：stream table、CMDQ、stage-1/2 page walk、
  ATS/PRI、event queue 只声明/test double；
- guest 不直接编程 SMMU MMIO；只使用平台提供的 translation 契约；
- 覆盖矩阵标 `◐`，明确不是完整硬件模型。

## 4. Memory security 接入（MEM-SC1）

- v1 在 memory/DMA 路径上功能化 SecurityWorld：
  - 每个 initiator / boundary side 带 world；
  - mapping 带 security 属性；
  - CPU/DMA/MMIO 访问做检查；
  - CPU 侧违规 → guest trap；
  - DMA 侧 → `DmaStatus::PermissionDenied`；
  - checker 记录；
  - `SecurityBoundary` 负责两侧 world 的路由/检查。
- **不做**完整 TrustZone/PMR 状态机、world switch 硬件；声明/test
  double；覆盖矩阵 `◐`。
- security 的最终模型（world 语义、per-arch 映射、MemBus 统一强制、
  RISC-V PMP 组合、设备/中断安全面）以 **`docs/design/security.md`（SEC-*）**
  为准；本文只记录 memory/DMA 侧的接入点。

## 5. DMA 完成模型（MEM-DA1）

- **v1 同步 DMA**：
  - `DmaPort::read/write/submit` 在当前 step 返回 `DmaCompletion`；
  - 没有 in-flight/outstanding，不存在跨 step 的寻址竞争。
- async DMA 需要 in-flight tracking、ordering、completion/IRQ、
  checker 归因，属于 timing/transaction engine；
- async DMA 留 **timing model** 阶段。
- **请求上限与分块**：core 定义统一 `MAX_DMA_BYTES = 64 MiB`（与插件 ABI
  `RH_MAX_DMA_BYTES` 对齐）和内部 `DMA_CHUNK_BYTES = 1 MiB`；
  `DmaPort::prepare` 在翻译/分配前拒绝超限请求（`DmaStatus::NotSupported`）；
  `MemBus::read_bytes`/`write_bytes`/`validate_bytes` 与
  `DmaPortGuestMem`（含 Host backing）对超限请求返回
  `RhetError::InvalidConfig`。DMA port 按 chunk 翻译、做 security/target
  预校验后再传输；MemBus 在 mapping 边界与 chunk 上限处分块并先完成全部
  校验再读写，保持失败无部分写、DMA/QoS 计数只在成功后累加。设备局部
  clamp 仍作为第一道防线保留。

## 6. Fabric / Interconnect（MEM-FB1）

v1 functional fabric：

- 路由/window/地址隔离可用；
- **不做**仲裁、QoS、credit/backpressure、NoC 拓扑时序；
- NoC/QoS/advanced fabric 只声明/test double；
- `FabricPortBoundary`：路由表 + window lookup；
- `InterconnectBus`：windowed/unified 基本形状；
- 覆盖矩阵标 `◐`。

## 7. 地址空间规则

- `MemBus` 默认 **strict overlap**；`overlap = true` 才允许别名（Shadow
  模式，后注册映射优先）；`map()` 在 Strict 下拒绝重叠并返回
  `AddressOverlap`；
- 动态映射的重叠检查与插入在同一写锁内完成，静态/动态重叠均拒绝；
- 未对齐访问保持 report-only，但不跳过越界与读写权限检查；原子
  RMW/CAS 同时要求读和写权限；
- `U128` 访问显式拒绝（`InvalidAccessSize(16)`），内存后端不再静默截断
  为 64 位；
- `visible_to` 按 initiator 过滤；
- `rfind` 最后匹配优先；
- validator 检查重叠/可见性；
- 跨域 DMA 只能经 `DmaPort` / `Boundary`。

## 8. Checker / evidence

- 走 A6 CK1；
- 跨域 DMA 只能经 `DmaPort` / `Boundary`；
- host memory / MTTCG 由 MEM-M1 的串行化覆盖；
- translation/permission/security fault 进 checker/evidence；
- DMA 计数/同步延迟可以作为 evidence 记录。

## 9. 与其他子系统的关系

### CPU
- 直接 `MemBus` + per-hart initiator，MMU/PMP 在 CPU 内（CPU-MEM-M1）；
- SC 模型、cache functional（CPU-MEM-A1/CC1）；
- address-space 访问走 MemBus。

### DmaPort / TranslationDomain
- boundary-owned；v1 同步 read/write/submit；
- translation/security/status/reset/stats；
- requester 的 stream 是翻译权威身份。

### Interrupt / MSI
- MSI 写是一次 SC 顺序下的写访问；
- IrqDomain/remap 与 DmaPort 共用 translation/security（IR1/MS1）。

### Hotplug
- FLR/reset 作用域见 `docs/design/power-clock-reset.md` §3.4；该 function
  的 translation + IRQ route 由 `PcieFunctionRouting` 失效。

### Security
- `docs/design/security.md` 为最终模型；本文的 SC1 只是 memory/DMA 接入点。

### x86 / KVM
- guest RAM 是 observed memory；machine core 暴露 host memory target；
- 设备 DMA 仍经 DmaPort/TranslationDomain（X86-MACHINE-A）。

### Evidence
- A6 `checker.json`/`timeline.jsonl`；平台违规进 checker，
  guest 架构 fault 进 trace。

## 10. 后续扩展

- 完整 SMMUv3：stream table、CMDQ、stage-1/2 page walk、ATS/PRI、
  event queue；
- async DMA / in-flight tracking / completion IRQ；
- QoS/NoC/仲裁/credit/backpressure；
- cache coherence：CXL/coherency 数据面规格见
  [`docs/design/cxl-coherency.md`](cxl-coherency.md)；
- Realm memory；
- 更多地址空间/alias/内存区域属性表达；
- DMA 硬件级 fault/error injection 与更细 checker 规则；
- 性能计数与 timing model 的接口。

## 11. 决策索引

| ID | 决策 |
|---|---|
| MEM-M1 | 平台级 SC 覆盖 CPU/DMA/MMIO；cache functional；DMA 天然 coherent；v1 同步 |
| MEM-IO1 | v1 functional TranslationDomain（boundary 持有 TranslationState/IommuProgram，设备只用 DmaPortGuestMem）；完整 SMMUv3 只声明/test double，`◐` |
| MEM-SC1 | v1 functional SecurityWorld（memory/DMA 接入）；TrustZone/PMR 声明/test double，`◐` |
| MEM-DA1 | v1 同步 DMA；async 跟 timing model 一起做 |
| MEM-FB1 | v1 functional fabric（路由/window）；无仲裁/QoS/NoC，`◐` |

沿用：CPU-MEM-M1/A1/IR1/CC1、SEC-*、IRQ-MS1/IR1、HP-*、A6-CK1。
