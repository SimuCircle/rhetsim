# 架构总览

> 状态：架构说明 · 2026-12-15
>
> 本文是模拟器仓库的架构入口，只给出顶层结构与文档去向；具体契约与设计
> 细节见 `architecture/`、`design/` 下的对应文档。历史设计稿保留在
> `docs/archive/legacy/`；计划、live 状态、实现收口与经验记录在
> `rhetsim-dev-platform:docs/`。

## 1. 定位

RhetSim 是异构 SoC **虚拟原型平台**：用声明式 Manifest 组合可替换的
Component/IP，在统一时间线与可观测/证据模型下运行真实固件和操作系统。
它不与 RTL 仿真替代，也不追求 QEMU 的设备数量；差异化在于：

- 组件即插件即 IP：内置组件与外部动态插件共用同一 `ComponentClass`；
- Domain / ExecutionScope / Boundary 作为核心运行时抽象；
- 功能模型与性能模型按 `fidelity` 显式切换，并声明 guarantees/metrics；
- 确定性 scope 产出 canonical 时间线、digest 与可复现证据；HostDriven（KVM）/
  FreeRunning scope 产出 observed/best-effort 时间线（`replayable = false`）
  与不变量检查，所有运行共用同一 evidence bundle 与 checker 门禁。

总体产品模型见 [`platform-model.md`](platform-model.md)，组件/IP 模型见
[`ip-model.md`](ip-model.md)；项目初心见
`rhetsim-dev-platform:docs/reference/vision.md`。

## 2. 分层与依赖

```text
foundation/     # 稳定契约 + 可复用基础/机制（组件/Plugin API 可依赖）
simulator/      # 模拟器产品机制（组件不可依赖）
components/     # IP / 设备模型
entry/          # 入口 / 组合根
tests/          # 集成测试（L1/L2/L3）与 fixtures
tools/          # 维护/调试工具
platforms/      # 声明式平台数据（TOML）
```

依赖方向：`entry -> simulator + components -> foundation`，
`simulator -> foundation`，`components -> foundation`。详细约束、crate
落点与测试布局见 [`layering.md`](layering.md)。

## 3. 核心抽象

- **Unit / Component**：域内可组合的硬件模型，具有身份、能力和生命周期；
  组件通过 `ComponentClass` 自注册，内置与外部插件走同一注册表与 conformance。
- **Domain / ExecutionScope / Boundary**：Domain 拥有地址/IRQ/时钟命名空间，
  ExecutionScope 拥有调度与时间推进，跨域交互只经 Boundary。冻结契约见
  [`domain-execution-boundary-contract.md`](domain-execution-boundary-contract.md)。
- **Manifest / Realizer**：作者 Manifest 保持声明式与简单，Realizer 展开
  Domain/Boundary/Scope 并校验。控制流见
  [`../design/simulator-control-flow.md`](../design/simulator-control-flow.md)。
- **Memory / IRQ / DMA**：见
  [`../design/memory-dma-iommu.md`](../design/memory-dma-iommu.md) 与
  [`../design/interrupt.md`](../design/interrupt.md)。
- **CPU / 执行后端**：容器/ hart、配置、执行后端与调试契约见
  [`../design/cpu.md`](../design/cpu.md)。
- **可观测与证据**：evidence bundle、timeline、digest、replay 与 checker
  契约见 [`../design/evidence.md`](../design/evidence.md)。
- **实验/未接线声明（experimental/unimplemented，B10b D6 审计）**：
  `DataBus` / `ResetBus` / `PowerBus` / `InterconnectBus`、`coherence` /
  `network` / `dataflow` 公共类型以及未接线内存时序
  （`MemoryTiming` / `Dram::with_timing` / `DramTransaction`、GDDR channels
  参数）只保留 schema/API 占位与 accounting 声明，不接入运行期数据面，
  不按已交付能力宣称；运行期实际接线的是 Memory / IRQ / Sync 总线、PCIe
  host bridge、Domain/Boundary lifecycle 与 PowerManager。2026-12-25 B10b
  按 D6 选 A（保留标注 + defer 代码删除/接线）完成公共导出与构造点审计：

  | 公共导出 / 声明 | 声明与构造点 | 运行期消费 | 决策 |
  |---|---|---|---|
  | `core::bus::data_bus::DataBus`、`core::dataflow::{DataDesc,DataEndpoint,DataOp,DataToken,DataResult}` | `BusDesc::Data` 经 expander/validator；`realizer/domain.rs` 构造并存入 `BusSet.data_buses` | 无访问/传输路径消费；仅占位构造 | 保留 experimental 标注，defer 删除 |
  | `core::bus::reset_bus::ResetBus` | `BusDesc::Reset`；`realizer/domain.rs` 构造并存入 `BusSet.reset_buses` | 无；域生命周期走 Domain/ExecutionScope 级联，不走该总线 | 保留标注，defer 删除 |
  | `core::bus::power_bus::PowerBus` | `BusDesc::Power`；`realizer/domain.rs` 构造并存入 `BusSet.power_buses` | 无；电源策略走 PowerManager/PowerGrant | 保留标注，defer 删除 |
  | `core::bus::interconnect_bus::InterconnectBus` | `BusDesc::Interconnect`；`realizer/domain.rs` 构造 windowed/unified 占位并存入 `BusSet.interconnect_buses` | 无路由/backend 消费 | 保留标注，defer 删除 |
  | `core::coherence`、`core::network` | 公共模块类型（`CoherenceDomain`/协议枚举、`NetworkBackend`/`Packet`） | 无运行期消费者；CXL/coherency 仅规格文档 | 保留标注，defer 删除/接线 |
  | `core::mem::MemoryTiming` / `Dram::with_timing` / `DramTransaction` | 组件 accounting/test-double 参数；DRAM 可选 timing 字段与 transaction 引擎测试 | `MemBus` 访问路径不读取 timing，不产生访存延迟 | 保留 accounting 声明，defer 接线 |
  | `kit::boundary` Channel MMIO 寄存器表 / `BoundaryProbe`（ARCH-M9） | foundation 共享控制通道寄存器常量与 test-double 探针 | Channel boundary views 与 boot ready gate（`PlatformBootBackend`/`DomainSlotContainer`） | 设计取舍保留并文档化，不移动/删除 |

  `BusSet` 仍由 realizer 构造并在 `DomainRuntime.buses` 暴露上述占位字段；
  删除公共类型或把内存时序接入 `MemBus` 需单独评审。

## 4. 子系统文档去向

| 主题 | 文档 |
|---|---|
| 热插拔 H1/H2、slot 模型、ready gate | [`../design/hotplug.md`](../design/hotplug.md) |
| Power / Clock / Reset | [`../design/power-clock-reset.md`](../design/power-clock-reset.md) |
| Security / world / PMP | [`../design/security.md`](../design/security.md) |
| CXL / coherency 数据面 | [`../design/cxl-coherency.md`](../design/cxl-coherency.md) |
| 外部模拟器适配器（ExternalDomain 进程传输） | [`../design/external-adapters.md`](../design/external-adapters.md) |
| x86 / KVM、ACPI、PCIe、DPU endpoint | [`../design/x86-kvm.md`](../design/x86-kvm.md) |
| Monitor / Control Plane / Session | [`../design/control-plane.md`](../design/control-plane.md) |
| CLI 人机接口 | [`../design/cli-ux.md`](../design/cli-ux.md) |
| Evidence / 可观测 / 门禁 | [`../design/evidence.md`](../design/evidence.md) |
| Component Kit ABI | [`component-kit-abi.md`](component-kit-abi.md) |
| 组件开发指南 / 应用场景 / 快速模式 | [`../guides/`](../guides/) |
| Manifest 组合优先级 | [`manifest-composition.md`](manifest-composition.md) |

## 5. 状态、计划与历史

- live 状态唯一来源：`rhetsim-dev-platform:docs/status/status.json`；
- 阶段计划与路线图：`rhetsim-dev-platform:docs/status/roadmap.md`；
- 覆盖矩阵与缺口：`rhetsim-dev-platform:docs/status/coverage.md`；
- 收口 evidence、digest、commit 与调试经验：
  `rhetsim-dev-platform:docs/memory/`（历史记录，非规范性）；
- 历史设计稿与旧指南：`docs/archive/legacy/`（旧四层架构、旧接口规范、旧组件开发指南、旧应用场景手册）。

## 6. 文档组织约定

- 模拟器仓库 `docs/` 维护架构、规范与设计细则；
- dev-platform `docs/` 维护计划、live 状态、构建/发布操作与历史记录；
- 跨仓库引用使用仓库限定路径：`rhetsim:docs/...` 与
  `rhetsim-dev-platform:docs/...`，不使用跨仓相对链接。
