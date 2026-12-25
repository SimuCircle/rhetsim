# RhetSim — 文档索引 / Documentation Index

> 本索引只覆盖模拟器仓库的架构、规范与设计文档。
> 计划、live 状态、构建/发布操作与历史记录见
> `rhetsim-dev-platform:docs/README.md`。

## 文档分类

### Architecture — 总体架构与核心契约

| 文档 | 说明 |
|---|---|
| [`architecture/overview.md`](./architecture/overview.md) | 架构总览与文档去向 |
| [`architecture/layering.md`](./architecture/layering.md) | 分层、依赖方向、crate 边界与测试布局 |
| [`architecture/domain-execution-boundary-contract.md`](./architecture/domain-execution-boundary-contract.md) | Domain / ExecutionScope / Boundary v1 冻结契约 |
| [`architecture/adr/0001-domain-lifecycle-v1.md`](./architecture/adr/0001-domain-lifecycle-v1.md) | ADR-0001：Domain 生命周期契约 v1 实施范围（I9 / 错误模型） |
| [`architecture/ip-model.md`](./architecture/ip-model.md) | 组件即插件即 IP：生命周期、IP 交付模型 |
| [`architecture/platform-model.md`](./architecture/platform-model.md) | 平台产品模型：两类用户、场景/实例与 monitor 控制面 |
| [`architecture/component-kit-abi.md`](./architecture/component-kit-abi.md) | Component Kit / 动态插件 ABI 设计决策 |

### Design — 子系统设计决策与细则

| 文档 | 说明 |
|---|---|
| [`design/cpu.md`](./design/cpu.md) | CPU 模型、配置、执行契约与模块化 |
| [`design/memory-dma-iommu.md`](./design/memory-dma-iommu.md) | Memory / DMA / IOMMU / 一致性 |
| [`design/cxl-coherency.md`](./design/cxl-coherency.md) | CXL.io / CXL.mem / CXL.cache 与 CoherencyDomain 数据面契约 |
| [`design/external-adapters.md`](./design/external-adapters.md) | ExternalDomain 外部模拟器适配器（进程传输与帧协议）契约 |
| [`design/interrupt.md`](./design/interrupt.md) | 中断、MSI/MSI-X、INTx 与 remap |
| [`design/virtio.md`](./design/virtio.md) | Virtio 传输、virtqueue 健壮性、feature 协商与 ACCESS_PLATFORM |
| [`design/hotplug.md`](./design/hotplug.md) | 热插拔 H1/H2、slot 模型与 ready gate |
| [`design/power-clock-reset.md`](./design/power-clock-reset.md) | Power / Clock / Reset 子系统 |
| [`design/security.md`](./design/security.md) | world / 内存保护 / 设备隔离 |
| [`design/x86-kvm.md`](./design/x86-kvm.md) | x86 host-driven KVM 设计决策 |
| [`design/control-plane.md`](./design/control-plane.md) | Monitor / Control Plane（Session、命令、事件） |
| [`design/evidence.md`](./design/evidence.md) | Evidence / 可观测 / 门禁契约 |
| [`design/simulator-control-flow.md`](./design/simulator-control-flow.md) | Request → MachineProvider → execute 控制流 |
| [`design/cli-ux.md`](./design/cli-ux.md) | CLI 人机接口设计与决策 |
| [`design/runtime-safety.md`](./design/runtime-safety.md) | 锁 poisoning 策略、ABI unsafe 验证与热点拆分 |

### Guides — 开发与使用指南

| 文档 | 说明 |
|---|---|
| [`guides/component-dev-guide.md`](./guides/component-dev-guide.md) / [中文](./guides/component-dev-guide.zh-CN.md) | Component Kit / 插件 / IP 包开发指南 |
| [`guides/use-case-handbook.md`](./guides/use-case-handbook.md) / [中文](./guides/use-case-handbook.zh-CN.md) | 当前 Manifest / 场景用法与参考拓扑入口 |
| [`guides/quick-mode.md`](./guides/quick-mode.md) / [中文](./guides/quick-mode.zh-CN.md) | Quick mode、DTB 生成与 CLI 运行路径 |

> 指南类文档保留英文/中文对照；较早的架构/接口/指南稿已归档，当前契约
> 以 `architecture/` 与 `design/` 下文档为准。

### Archive — 历史设计稿

| 文档 | 说明 |
|---|---|
| [`archive/legacy/01-architecture.md`](./archive/legacy/01-architecture.md) / [中文](./archive/legacy/01-architecture.zh-CN.md) | 旧四层架构设计稿（历史，已由 architecture/ 取代） |
| [`archive/legacy/02-interface-spec.md`](./archive/legacy/02-interface-spec.md) / [中文](./archive/legacy/02-interface-spec.zh-CN.md) | 旧接口规范（历史，已由 layering/component-kit-abi 取代） |
| [`archive/legacy/03-component-dev-guide.md`](./archive/legacy/03-component-dev-guide.md) / [中文](./archive/legacy/03-component-dev-guide.zh-CN.md) | 旧组件开发指南（A1–A7 Component Kit 之前） |
| [`archive/legacy/04-use-case-handbook.md`](./archive/legacy/04-use-case-handbook.md) / [中文](./archive/legacy/04-use-case-handbook.zh-CN.md) | 旧应用场景手册（v2 manifest 之前） |
| [`archive/legacy/ip-model-plugin-abi-v0.1-draft.md`](./archive/legacy/ip-model-plugin-abi-v0.1-draft.md) | 早期插件 ABI v0.1 草案 |

旧 roadmap 文档已归档到
`rhetsim-dev-platform:docs/memory/archive/sim-legacy/`；当前计划见
`rhetsim-dev-platform:docs/plans/`（`PLAN-REL` / `PLAN-MASTER` / `DEC-###`
与子项目计划），live 状态见 `rhetsim-dev-platform:docs/status/`。

## 相关仓库文档

- dev-platform 文档地图：`rhetsim-dev-platform:docs/README.md`
- 计划体系与计划注册表：`rhetsim-dev-platform:docs/plans/README.md`
- 路线图（`PLAN-REL`）：`rhetsim-dev-platform:docs/plans/roadmap.md`
- 顶层计划（`PLAN-MASTER`）：`rhetsim-dev-platform:docs/plans/master-plan.md`
- 决策台账（`DEC-###`）：`rhetsim-dev-platform:docs/plans/decisions.md`
- 子项目计划：`rhetsim-dev-platform:docs/plans/projects/`（如 `PLAN-DPU`、
  `PLAN-GPGPU`、`PLAN-ARM-M6G`、`PLAN-RVSRV`、`PLAN-RDMA`）
- live 状态：`rhetsim-dev-platform:docs/status/status.json`
- 覆盖矩阵：`rhetsim-dev-platform:docs/status/coverage.md`
- 实现收口与历史经验：`rhetsim-dev-platform:docs/memory/`
