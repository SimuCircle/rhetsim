# 分层与 crate 边界

> 状态：定稿 · 2026-12-11
>
> 本文是**分层与依赖决策记录**，只记录顶层分层、依赖方向、crate 落点、
> 测试布局和架构决策索引；具体 API/实现不在此文。
>
> 相关文档：`docs/architecture/overview.md`、`docs/design/cpu.md`、
> `docs/design/hotplug.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/domain-execution-boundary-contract.md`、
> `docs/architecture/ip-model.md`、`docs/architecture/platform-model.md`。
>
> 范围：**rhetsim 模拟器仓库**。dev-platform 仓库的 `env/`、`scripts/`、
> `software/`、`sdk/`、`repos/`、`workspace/` 不在本文内。

## 1. 顶层分层

```text
rhetsim/
├── foundation/     # 稳定契约 + 可复用基础/机制
├── simulator/      # 模拟器产品机制
├── components/     # IP / 设备模型
├── entry/          # 入口 / 组合根
├── tests/          # 单元/集成测试与 fixtures（主体在根 tests/）
├── tools/          # 维护/调试工具与测试前端
├── platforms/      # 声明式平台数据（TOML）
├── scripts/        # 构建/运行脚本
├── templates/      # 组件与插件作者模板
└── docs/
```

含义：

- **foundation**：稳定契约 + 可复用基础/机制；组件、插件、Plugin API、模拟器
  机制都可以依赖；**policy-free**，不含设备 IP、模拟器产品策略或入口。
- **simulator**：模拟器产品机制；设备组件**不可依赖**。
- **components**：IP / 设备模型。
- **entry**：入口/组合根，负责 argv、Request、链接具体组件。
- **tests**：所有 workspace 单元/集成测试与 fixtures 都在根 `tests/` 包
  `rhetsim-tests`，通过公开 API / 受控契约测试生产 crate；workspace 生产
  crate 禁止 crate-local `tests/` 目录与 inline `#[cfg(test)]`（严格零例外，
  由 `scripts/check-arch-contracts.py` 的 `LAYOUT-001`/`LAYOUT-002` 门禁）。
  `tests/` 包、`tests/fixtures/` 与独立 `templates/` 模板属于测试资产，不在
  此禁令范围；生产构建不启用测试模块或 test hooks。
- **tools**：测试/CI 前端（`rhetsim-test`）与 KPU VM 运行工具
  （`rhetsim-kpu-vm-run`）。
- **platforms**：声明式 TOML 数据，不是 Rust crate。

## 2. 依赖规则

```text
entry/       -> simulator/ + components/ -> foundation/
simulator/   -> foundation/
components/  -> foundation/
foundation/  -> 不依赖 simulator/、components/、entry/
tests/       -> 所有层
```

约束：

- `simulator/` 通过 `ComponentClass` / `ComponentCatalog` / registry 使用
  组件，不直接依赖具体设备实现；`rhetsim-control` 使用 foundation
  `rhetsim-pci` 的 PCI host/slot 契约类型处理 hotplug。
- `entry/` 负责把具体组件链接进来（`rhetsim-builtin`）；CLI 生产依赖只
  允许 foundation、simulator 与 `rhetsim-builtin`，不直接依赖组件或测试
  fixture（`scripts/check-layer-deps.sh` 强制）。
- `foundation/` 不依赖 simulator/components/entry；`simulator/` 不依赖
  `components/` 或 `entry/`；`rhetsim-manifest` 不依赖 `rhetsim-realizer`。
  `entry/rhetsim-builtin` 生产依赖只允许 foundation 与 components；
  `tools/` 只依赖 foundation/simulator/components/entry；`components/` 不依赖
  simulator/entry/tests/tools；tests 与 fixtures 只能通过 dev-dependencies
  被测试引用。`scripts/check-layer-deps.sh` 与
  `scripts/check-component-deps.sh` 一起构成依赖方向门禁。
- `components/` 不依赖 simulator。IP class crate 的普通依赖只允许
  `rhetsim-kit` façade + allowlist foundation（`rhetsim-tcg`/`rhetsim-fdt`/
  `rhetsim-acpi`/`rhetsim-pci`/`rhetsim-virtio-api`，以及仅允许
  `rhetsim-cpu-riscv` 与 `rhetsim-gpgpu-sagora` 使用的架构专属
  `rhetsim-riscv-isa`）+ 模型 API crate（`*-model-api`）+ 共享支持库
  `rhetsim-disk-image`；禁止直接依赖 `rhetsim-core`、`linkme` 或兄弟组件。
  模型 crate（`*-perf`，如 `rhetsim-kpu-k230-perf`、
  `rhetsim-ai2d-k230-perf`）保持独立，经 `register_model_provider!` 把
  model descriptor/factory 注入 class crate 注册的 `ComponentClass`，不直接
  依赖功能模型 class crate。`scripts/check-component-deps.sh` 自动覆盖全部
  class/model/model-api/support crate。
- 复合组件 `rhetsim-dpu-sapphire` 通过 Rust composite factory 生成真实
  child-domain units（cpu0..3、DRAM、CLINT、PLIC、UART、virtio SRAM、
  service/bridge 等），endpoint 经 `SharedServices` 与子域桥接；不再直接
  依赖 inner-SoC 兄弟组件，门禁无过渡例外。
- `foundation/` 保持依赖倒置的底座地位。

## 3. foundation

```text
foundation/
├── rhetsim-core/                 # Unit 身份/生命周期 + capability 注册表 + MemBus/IRQ/... 契约
├── rhetsim-kit/                  # ComponentClass/registry/context/
│                                 # lifecycle/scope/power/boundary 契约（Boundary 定义在此）
├── rhetsim-kit-macros/           # ComponentConfig/register_component 派生
├── rhetsim-fdt/                  # 通用 FDT 解析/构建
├── rhetsim-tcg/                  # 公共 IR/优化/codegen
├── rhetsim-acpi/                 # 通用 ACPI 表容器/布局辅助
├── rhetsim-pci/                  # PCI/PCIe 契约与通用 root complex 机制
├── rhetsim-virtio-api/           # virtio backend/host/IOMMU 契约
├── rhetsim-riscv-isa/            # RISC-V 指令解码基础（架构专用）
├── rhetsim-plugin-abi/           # C ABI v1 头文件与描述符/回调类型
├── rhetsim-plugin-host/          # dlopen 插件 loader 与 host 适配
└── rhetsim-plugin/               # Rust Plugin API（ABI 封装）
```

- `rhetsim-core::capability` 是 Unit 横切能力的唯一注册表：`Unit` trait 只保留
  身份与生命周期（`id`/`kind`/`realize`/`unrealize`/`reset`/`quiesce`/
  `reset_on_domain_lifecycle`/`set_power`/`shutdown` 共 9 个方法），MMIO/IRQ/
  执行/调试/快照/属性/host 服务等视图通过 `rhetsim_kit::unit::unit_capabilities!`
  注册到每类型静态 `CapabilityTable`，调用方按类型查询
  `capability::<T>()`/`capability_mut::<T>()`/`capability_owned::<T>()`/
  `into_capability::<T>()`/`shared::<T>()`；宏同时实现对象安全的运行时
  `UnitCapabilities` 与静态 `UnitCapsSchema::declared_caps()`，`UnitCaps`
  由已注册视图派生并通过 `UnitCaps::of(&dyn Unit)` 查询；内置组件的
  `ComponentClass` 使用 `.unit_caps::<Unit>()` 从同一 schema 派生 class caps，
  插件/动态 class 保留 `.explicit_caps(descriptor)`。新增能力只扩展注册表与
  查询 trait，不改 `Unit` 本体；`check-arch-contracts.py` 的
  `UNIT-001`/`UNIT-002` 棘轮门禁锁定 `Unit` 方法集合并禁止 `impl Unit` 内
  旧能力方法回归，插件 ABI v1 二进制契约保持不变。
- **实验/未接线契约**：`rhetsim-core::bus` 中运行期接线的是 Memory / IRQ /
  Sync 总线；`DataBus`、`ResetBus`、`PowerBus`、`InterconnectBus` 与
  `coherence` / `network` / `dataflow` 契约、manifest 的
  `data`/`reset`/`power`/`interconnect` 总线均为 experimental/unimplemented
  声明占位，不接入 Realizer 数据面；内存 `MemoryTiming`/`Dram::with_timing`
  与 `DramTransaction` 是未接入 `MemBus` 访问路径的 accounting/test-double
  声明，不作为访存延迟交付。代码删除或接线评估留待后续批次。
- `rhetsim-tcg` 只留公共 IR/优化/codegen；per-arch frontend（RISC-V/ARM/
  AArch64）在各自 CPU 组件。
- CPU profile 表归 CPU 组件所有：RISC-V 在
  `components/cpu/rhetsim-cpu-riscv/src/isa/profile.rs`，ARM/AArch64 在
  `components/cpu/rhetsim-cpu-arm/src/isa/profile.rs`。平台不建通用
  `rhetsim-cpu-profile` crate，也不使用 `CpuArch` 枚举；发现面统一用
  `rhetsim-kit` 的 `ProfileDescriptor`（class 声明、CLI/插件 ABI 透传）。
- `rhetsim-core::slot` 只承载 manifest 与 hotplug controller 共用的纯值
  slot 声明契约（`SlotSpec`/`SlotBdf`/`SlotWindow`/`SlotPowerState`，
  含 `effective_domain()`）；`rhetsim-manifest` 自持声明 schema 并
  re-export（`[[domain_templates]]`、`ReadyGateDesc` 等），不再依赖
  `rhetsim-hotplug`；`rhetsim-hotplug` 保留运行时 controller/状态机、
  `HotplugContainer`/`UnitContainer` 与 `ReadyGate`。
- `rhetsim-pci` 提供 `PciFunction`/`PciConfig`/slot/MSI-X 契约与通用 PCI
  host bridge 机制；`rhetsim-bus-pci` 组件保留 `PciHostUnit` class/unit
  适配与注册（旧 `PcieRootComplex`/`PcieEndpoint` 模型已移除）。`rhetsim-virtio-api` 提供 `VirtioBackend`、`VirtioDesc`、
  `VirtioPciHost`、IOMMU translation 与 transport provider 契约；virtio-pci/
  virtio-mmio/virtio-iommu 实现留在 `rhetsim-virtio` 组件，通过
  `register_virtio_transport!` 绑定。IOMMU translation 状态归
  `TranslationDomain` boundary（`TranslationState`/core `Iommu`，经
  `IommuProgram` 运行时编程 API 操作），`rhetsim-virtio-api` 不再持有私有
  `IovaMap`；设备边界通过 `DmaPortGuestMem` 走 `DmaPort`，realizer 的
  `DmaPort` 目标支持 `MemBus` 与 host `HostMemory`（KVM guest RAM），并允许
  requester/target 同域。`rhetsim-pci` 同时提供 `pci.host:<id>` 共享服务
  helper（`publish_pci_host`/`find_pci_host`），供 `rhetsim-bus-pci` 组件与
  x86 machine core 共享同一个 `PciHost`。
- `rhetsim-core::pio` 定义平台 I/O port 契约 `IoPortDevice`/`PioBus`/
  `PioHost`/`PioPowerAction`；设备单元通过 `PioHost` 注册 PIO decoder、
  拉 IRQ line 和请求电源动作，CPU/KVM host 只实现 host attach 与 I/O exit
  分发，不持有具体设备模型。guest RAM/firmware flash 是域内存/启动资源，
  不是 Unit。
- `rhetsim-riscv-isa` 只含 RV64 解码器，供 `rhetsim-cpu-riscv` 与
  `rhetsim-gpgpu-sagora` 共用；GICv3 模型在
  `components/intc/rhetsim-intc-gicv3`。
- `rhetsim-core` 的 `ProfileHook`/`ProfileComposer` 是组件 profile 摘要与
  报告契约：组件通过 `ProfileHookCapability` 暴露自身格式；组合报告由
  组件侧 crate（如 `rhetsim-k230-pipeline-perf`）实现并通过
  `register_profile_composer!` 自注册；`rhetsim-builtin` 只做 link anchor
  与注册表聚合，entry 按 `ProfileDesc` 与 hook key 驱动，不 downcast 具体
  加速器/性能模型类型。
- `rhetsim-kit` 的 `register_model_provider!`/`ModelProvider` 是独立
  模型 crate 接入 class 的契约：`ComponentCatalog::builtin()` 把 provider
  提供的 `ModelDesc` + factory 合并进已有 `ComponentClass`。
- 插件三 crate 只依赖 foundation 契约；`rhetsim-plugin-host` 把加载的动态库
  转成 `ComponentClass`，`rhetsim-plugin` 是作者侧封装。

## 4. simulator

```text
simulator/
├── rhetsim-manifest/             # data/expand/validate/loader
├── rhetsim-realizer/             # 平台实现：Realizer/Platform/boot 准备
├── rhetsim-runtime/              # 通用执行引擎
├── rhetsim-hotplug/              # 热插拔控制面
├── rhetsim-dtb/                  # 通用 DTB 容器（DtbWriter/DtbOverlay）
├── rhetsim-control/              # Request/MachineProvider/execute/Session
├── rhetsim-ip/                   # 本地 IP 包、库与 conformance 门禁
├── rhetsim-component-conformance/ # 组件 conformance harness
├── rhetsim-external/             # 外部适配器 RHEX 帧/消息协议、进程 transport、握手
└── rhetsim-qemu-adapter/         # QMP 消息类型（本地 unix 前端在 entry）
```

### 4.1 manifest / realizer

- `rhetsim-manifest`：flat/expanded schema、expander、validator、loader、
  view；只负责声明数据，不依赖 realizer 或其他 simulator 实现，也不依赖
  `rhetsim-fdt`。`embedded_platforms.rs` 保留在 manifest loader 中，作为
  编译期内嵌 `platforms/cpu`/`platforms/device` TOML 的声明数据，不承载
  执行策略。`lib.rs` 同时 re-export 运行时契约类型（`Boundary*`、
  `DomainPowerState`、`PowerAction`/`PowerGrant`、`ExecutionScope*`、
  `ScopeId`、`Slot*`、`QosArbitration` 等），来源分别是 `rhetsim-core` /
  `rhetsim-kit`；这些类型是声明面与运行时共用的契约词汇，不表示 manifest
  层依赖或控制运行时代码。
- `rhetsim-realizer`：已落地的当前 realizer 实现，expanded manifest →
  units/buses/boundaries/domains/power，以及 boot 资产规划
  （`boot_plan`/`BootPlan`/`plan_boot_assets`/`domain_dram`）、boot 资产
  加载与 DTB 准备（`BootContext`/`BootProtocol`，辅助镜像经
  `BootProtocol::load_aux_image`）；平台 DTB CPU 节点计数 helper 在
  `boot_dtb`。`realizer/pipeline.rs` 以 `PreparedDocument`/`RealizePipeline`
  统一作者/expanded/root/child/reserved 入口的展开、校验与装配；
  `boundary_ext/{external,fabric,irq_domain,pcie_function,security,translation}.rs`
  按 boundary kind 拆分（external 再分 `boundary/events/memory`），原公开
  导出保持兼容。
- `rhetsim-kit::Boundary` 主 trait 保留兼容默认方法；可选能力通过
  `power_ops`/`probe_ops`/`qos_ops`/`security_ops`/`function_reset_ops`
  返回 capability sub-trait（`BoundaryPowerOps`/`BoundaryProbeOps`/
  `BoundaryQosOps`/`BoundarySecurityOps`/`BoundaryFunctionResetOps`），
  调用方按能力是否存在决定路径；`rhetsim-core::pci` 定义类型化
  `PciFunction`/`PciSlotHost`（`PciHost` 实现），
  `SlotEndpoint`/`SlotRealizeEnv.host` 使用 `&mut dyn PciSlotHost`，
  不含 `dyn Any`/`downcast_mut`。`ARCH-005` 同时禁止
  `downcast_mut` 与借用型 `dyn Any`。

### 4.2 runtime

- `rhetsim-runtime` 只做**通用执行引擎**：scheduler、deterministic /
  MTTCG backend、BootSequencer、clock/time 协调。
- 正常依赖只有 foundation；per-arch adapter（`ExecutionBackend`/`MttcgHart`
  的实现）在各自 CPU 组件里。
- `ExecutionBackend` / `MttcgHart` 等 trait 必须在 foundation（core/
  component），不能在 runtime；否则 CPU 组件会反向依赖 simulator。

### 4.3 hotplug

- `rhetsim-hotplug` 独立 crate：`HotplugController` service、确定性队列、
  accept/deny 策略、completion、slot 状态机、`HotplugContainer` 契约与
  H1 `UnitContainer`、`ReadyGate`（level + generation latch）。
- H2 child-domain container（`DomainSlotContainer`）在 `rhetsim-control`：
  通过 `Realizer::realize_hotplug_domain` 动态 realize template，持有
  container-owned `DomainRuntime`/scope handle 与平台侧 ready Channel
  boundary；realizer/control 不依赖组件具体类型；PCI slot 固定资源仍由
  `rhetsim-pci::PciHost`/`SlotEndpoint` 提供。
- `rhetsim-control` / entry 负责 tick/接线（含真实根域 IRQ sink、
  `IrqRouter` slot line、slot child realize env）。

### 4.4 dtb / system description

- `rhetsim-dtb`：通用 DTB 容器（`DtbWriter` 与预编译树 overlay
  `DtbOverlay`），实现 `rhetsim-kit::system_desc::SystemDescSink`；依赖
  fdt/kit，不感知架构或具体组件。
- 平台侧 DTB 组装在 `rhetsim-realizer::system_desc`：调用各 class 的
  `SystemDescriber` 贡献节点/属性，并补 root/chosen/memory；架构/设备内容
  归组件 describer。预编译 DTB 作为权威板级资产：平台只做通用 `/chosen`/
  memory override，并以 overlay 增补缺失节点、按 `SystemDescSink` 绑定解析
  phandle（不覆盖已有板级属性和 phandle）；通用 ACPI 表容器/内存布局在
  `foundation/rhetsim-acpi`，x86 的 QEMU fw_cfg ACPI loader 策略与
  `FirmwareAcpi` 在 `components/cpu/rhetsim-cpu-x86/src/acpi.rs`。

### 4.5 control

- `rhetsim-control`：Request、MachineProvider、ScenarioProvider、execute、
  Session/monitor 控制面 API、证据/metrics/timeline 编排；`free_running`
  提供通用 FreeRunning scope 与 `free_running_platform`（foundation
  `IrqProvider`/`TimerSource`/`ConsoleIo`/`ShutdownSink` 契约），
  `manifest_overrides` 负责把类型化 `BootOverrides` 应用于已加载 manifest，
  设备类通过 catalog 的 `ComponentBehavior.attach` 元数据解析，不再匹配
  具体 kind；x86 默认伴随设备由 `ComponentBehavior.companions` 在
  `expand_with_catalog` 中通用展开。`manifest_overrides` 的 PCI 窗口/INTx
  默认值取自 `rhetsim-pci` 常量，缺 IRQ provider 时显式报错而非静默跳过；
  x86 quick manifest/provider typed config 与 boot payload/profile 归一数据
  下沉到 `rhetsim-manifest::data::x86_quick` 和声明式
  `quick_presets.toml`（CLI flag 保持兼容入口）。
- `Session` 按 runtime/events/lifecycle/timeline/evidence/commands 子模块
  拆分；批处理 `execute/run.rs` 与 incremental `SchedulerRuntime` 共用
  `execute/scheduler.rs::SchedulerCore`（scope 生命周期、quantum 预算、
  boundary sync 与 hooks）；monitor/replay 共用 Session/IP/run-dir/console/
  metadata 装配 helper。编排/CLI/hotplug 公共边界使用
  `rhetsim_core::error::OrchestrationError`（`Session`/`SessionRuntime`/
  `PlatformHooks`/`build_platform`/`HotplugContainer`/`ReadyGate`/hotplug
  hooks/CLI boot hooks/quick）；插件 C ABI、external wire contract 与组件
  validator/conformance 的 `Result<_, String>` 外部契约保留并记录 defer。
- 控制面端点走通用契约：console 通过 `ComponentRole::Console` +
  `ConsoleIoCapability`/`ConsoleWriterCapability` 按 catalog role 与声明顺序发现；
  guest shutdown/reset 通过 `ShutdownSink`/`ExitRequest` 轮询（SiFiveTest、
  x86 ACPI S5/reset 等组件实现），平台不依赖具体 finisher 类型或硬编码
  console id。
- entry 的公共流程保持薄：argv → Request、Inspect/execute 分发。
- firmware boot 的 entry adapter（`boot/`）负责启动 preflight、console/
  脚本输入、hooks、big-core 辅助镜像 handoff 和 free-running scope 配置；
  CPU 按 catalog 的 `Executable` 角色发现，执行调优/局部核心视图经通用
  `MachineCoreControl` 契约，时间源走 `TimerSource`，PCI host 经 `Platform`
  暴露的 `SharedServices` 查找；MTTCG platform 复用 control 的
  `free_running_platform`，hart adapter 通过 `MttcgHartCapability` 消耗式查询复用组件的 MTTCG hart 转换，
  架构辅助镜像经 `BootProtocol::load_aux_image` 加载，CLI 不再依赖具体 CPU/
  中断控制器类型或 downcast。
- MachineProvider 注册表放 control 的模块；不再单独建
  `rhetsim-machines`。`builtin_presets.rs` 是允许保留 machine 名与 kind 模板数据的
  provider 实现模块；平台通用路径由 `scripts/check-arch-contracts.py` 静态
  门禁检查（`ARCH-001..006` / `FOUND-001/002` / `UNIT-001/002`，带 `--self-test` 与棘轮基线）。
  `ARCH-001` 覆盖全部组件 kind 前缀，roots 包含 `simulator`、
  `entry/rhetsim-cli`、`entry/rhetsim-builtin` 与 `tools`；声明式
  `quick_presets.toml` 也纳入扫描，仅允许显式 allowlist 中的预设 kind，
  新增 preset kind 必须同步更新门禁。
- 依赖：manifest、runtime、hotplug、ip、foundation 与 PCI host/slot 契约。

### 4.6 ip

- `rhetsim-ip`：本地 IP 包（`ip.toml`）解析、内容 digest、conformance
  门禁安装、本地库 store 与 Session 级 load/unload 状态。
- 通过 `rhetsim-plugin-host` 加载动态库；与 control 的 `ip` 命令/session
  集成；格式见 `docs/architecture/ip-model.md`。
- 组件 conformance harness 在 simulator 层 `rhetsim-component-conformance`：
  纯报告/类元数据/模型/配置检查在 foundation `rhetsim-kit::conformance`
  （只做数据与 `to_json`/`to_markdown` 序列化，不做文件系统/环境变量 IO），
  需要 `Realizer` 的 realize/fidelity/多实例检查留在 harness；证据落盘由
  `rhetsim-component-conformance` 的显式 `write_evidence_if_requested`/
  `run_with_evidence` 或调用侧负责；`rhetsim-ip` 的安装门禁和组件测试共用
  同一 harness。

### 4.7 qemu-adapter / external-adapter

- `rhetsim-external`：外部模拟器适配器的 RHEX 帧编解码（16 字节大端帧头，
  严格长度/版本/flags/类型校验）、strict JSON 消息 schema 与上限校验、
  `unix:<path>`/`stdio`/`inproc` transport（含直接 exec 子进程监督与超时）、
  `hello`/`quiesce`/`reset`/`shutdown` 握手与生命周期客户端，以及可复用的
  `run_conformance` 适配器协议一致性套件（test_double 与 stdio/Unix mock
  进程覆盖）；`rhetsim-realizer` 的 `ExternalDomainBoundary` 在 `arm` 时建立
  transport 并执行握手。该 crate 只依赖 foundation，不反向依赖 simulator/entry。
- `rhetsim-qemu-adapter`：QMP 兼容层的线协议消息类型（`qmp::types`）。
- 不承载 QEMU CLI 解析或 QMP 服务端；本地 unix-socket QMP 前端在
  `entry/rhetsim-cli/src/qmp_monitor.rs`，把请求映射到 control 的
  Session/typed commands。
- 仅依赖序列化库（`serde`/`serde_json`），不依赖 simulator 内其他 crate；
  **不反向依赖 entry**，避免循环。

### 4.8 不建的 crate

- `rhetsim-exec-*`：不建。per-arch 执行适配在 CPU 组件；runtime 保持
  ISA-agnostic。
- `rhetsim-platform`：已改名并迁入 `rhetsim-realizer`。

### 4.9 simulator 内部依赖顺序

```text
manifest ──→ realizer
   ↑            ↑
  dtb         control ← runtime
   ↑            ↑     ← hotplug / ip
   └────────────┘
```

- runtime / hotplug 只依赖 foundation；
- dtb 依赖 fdt + kit（通用 DTB 容器）；系统描述组装在 realizer，ACPI 容器在 foundation/rhetsim-acpi；
- control 是唯一编排层；
- qemu-adapter 只提供 QMP 线协议类型，不参与 simulator 内部依赖；
  entry 的 QMP 前端通过 control Session 接入控制面。
- external 只依赖 foundation（core/serde/libc），提供外部适配器协议与
  transport；realizer 的 `ExternalDomainBoundary` 消费它，不形成反向依赖。

## 5. components

```text
components/
├── cpu/      arm / riscv / x86
├── accel/    ai2d / ai2d-model-api / dpu / gpgpu / kpu / kpu-model-api /
│             npu / perf-ai2d / perf-kpu
├── bus/      pci
├── char/     virtio-console / virtio-rng
├── intc/     clint / gicv3 / plic
├── io/       dma / i2c-dw / k230-media / mailbox / rng / uart
├── memory/   dram / gddr / sram
├── misc/     composite-npu / hotplug-endpoint / k230 / sifive-test
├── net/      virtio-net
├── storage/  disk-image / io-sdhci / virtio-blk
└── virtio/   rhetsim-virtio
```

- `rhetsim-cpu-mock`、`rhetsim-misc-hotplug-virtio-pci` 不在 components；
  在 `tests/fixtures/mock_cpu`、`tests/fixtures/hotplug-virtio-pci`，后者只
  由 `cli-hotplug` fixture CLI harness 显式注册。
- `rhetsim-k230-ai2d`/`rhetsim-kpu-k230` 是 IP class crate，注册类与功能
  模型；共享模型语义在 `*-model-api`（KPU 另含 job trace、count-only 重放
  分析、解析时序与报告模型，供功能与性能两侧共用）；`rhetsim-ai2d-k230-perf`/
  `rhetsim-kpu-k230-perf` 是独立模型 crate，经 model-provider 契约注入性能
  模型。
- `rhetsim-disk-image` 是共享支持库（block transport 共用镜像格式），不是 IP
  class crate。
- CPU frontend（decode/fp/jit）随 CPU 组件走；RISC-V 通用解码器在
  foundation `rhetsim-riscv-isa`，TCG 只留公共 IR。
- x86 machine 内建设备（COM1、CMOS/RTC、PM timer、SMI、S5、reset、
  fw_cfg、KVM service）作为 `rhetsim-cpu-x86` 注册的 ComponentClass 单元，
  与 `rhetsim-bus-pci` 一起由 expanded manifest 显式声明、经 PIO 契约挂到
  KVM machine host；manifest author 语法糖与 reference x86 TOML 展开后同样
  显式可见，不存在 `builtin_devices` 旁路。
- 新组件应通过 Component API 注册（见 `docs/guides/component-dev-guide.md`）。

## 6. entry 与 tools

```text
entry/
├── rhetsim-cli/                  # rhetsim 二进制的入口（crate 路径名）
└── rhetsim-builtin/              # 内置组件聚合/link anchor
```

- `entry/rhetsim-cli`（crate）：`options.toml` + argv → ParsedArgs → Request；Inspect /
  execute 分发；输出与退出码。公共流程不判断 machine；生产依赖只允许
  foundation、simulator 与 `rhetsim-builtin`；具体架构 boot adapter 经
  `rhetsim-builtin::boot` façade 提供，测试 fixture（mock CPU/hotplug
  fixture）不进入生产 catalog。RISC-V firmware boot adapter 保留在
  `entry/rhetsim-cli/src/boot/`（`platform.rs` 的 prepare/run、`platform/attach.rs`
  的 scope 组装、`platform/hooks.rs` 的 hooks/电源生命周期），其共享 MTTCG
  platform、boot 镜像加载、manifest override、boot asset plan 与 `BootPlan`
  组装已迁至 control/realizer/foundation。行数 ratchet 预算由
  `scripts/check-arch-contracts.py` 的 `SIZE-001` 约束：
  `entry/rhetsim-cli/src` 与 `src/boot/` 的生产行数不得超过当前基线
  （B10b 收口后预算由 13126/3773 下调到 13059/3766，`builtin_presets`
  由 866 下调到 567）；新增生命周期/驱动/策略逻辑应落到
  `rhetsim-control` 或 `rhetsim-realizer`。
- `rhetsim-builtin`：内置组件聚合/link anchor，提供 `builtin_catalog()`；
  依赖具体组件 + `rhetsim-kit`；由 entry 链接，control/simulator
  不依赖具体组件。
- 未来 monitor/GDB 前端也放 entry。
- `tools/rhetsim-test` 是测试/CI 前端，共享 `rhetsim-control` 与
  frontend 库；独立交互调试器未交付，`DebugBackend` 契约保留在 core。
- `tools/rhetsim-kpu-vm-run` 是 KPU VM 运行维护工具，依赖 foundation/
  simulator/components 的公开契约。

## 7. tests

### 7.1 分级

| 等级 | 内容 | 位置 |
|---|---|---|
| L0 unit | 单 crate 逻辑（公开 API / 受控契约） | 根 `tests/unit/`（`<package>/<module>/tests.rs`） |
| 集成测试 | manifest/runtime/fdt/cli/components/ip/plugin | 根 `tests/` 包 `rhetsim-tests` |
| L3 system | 启动/closeout/bench | Rust 驱动在 `tests/`；脚本在 dev-platform `scripts/tests/` |

### 7.2 目录

```text
tests/
├── Cargo.toml            # rhetsim-tests（autotests = false，显式 [[test]]）
├── README.md
├── unit/                 # crate 单元测试（<package>/<module>/tests.rs）
├── support/              # repo_root/cli_bin 等共享 helper
├── fixtures/             # 横切 fixture（不是测试等级）
│   ├── cross_model/         # 跨模型 conformance fixture
│   ├── hotplug-fixture-cli/ # 注册 hotplug fixture class 的 CLI harness
│   ├── hotplug-virtio-pci/  # slot-owned virtio-pci 测试 fixture
│   ├── mock_cpu/
│   ├── plugin-high-fidelity/
│   ├── plugin-timer/
│   └── virtual_cpu/
├── manifest/             # manifest/expander/validator/realizer/domain/boundary
├── runtime/              # platform/scheduler/boot/CPU/设备 runtime
├── fdt/                  # 设备树测试
├── cli/                  # CLI/控制面/热插拔/IP 端到端测试
├── components/           # 组件/ISA/conformance 测试
├── ip/                   # IP 包/本地库/会话加载测试
└── plugin/               # ABI/loader/static-dynamic parity 测试
```

- target 命名：单元 target 为 `unit-<package>-<module>-tests`（如
  `unit-rhetsim-core-time-tests`）；集成 target 为相对 `tests/` 的路径把
  `/` 换成 `-`（如 `manifest-profile`、`cli-x86_kvm`、`plugin-abi`）。
- 命令：
  - 全部集成测试：`cargo test -p rhetsim-tests`
  - 单个 target：`cargo test -p rhetsim-tests --test manifest-profile`
  - 全 workspace：`cargo test --workspace`（单元 + 集成）
  - CLI 二进制定位：`support::cli_bin()` / `support::test_bin()`；详见 `tests/README.md`。
- 平台脚本映射与测试布局背景见 dev-platform `rhetsim-dev-platform:docs/memory/test-layout.md`。

## 8. 后续扩展

- CPU 组件 profile 表是否支持外部 TOML override（future，由组件决定）；
- QMP 兼容子集扩展（slot/`device_add`/`device_del`）；
- 是否将 AArch64 从 `rhetsim-cpu-arm` 拆为独立 class（当前 ARM/AArch64
  profile family 共用 `rhetsim-cpu-arm`）；
- timing / CPI / cache coherence 模型的落点。

## 9. 决策索引

| ID | 决策 |
|---|---|
| LAYER-TOP | foundation / simulator / components / entry / tests / tools / platforms / templates |
| LAYER-DEPS | entry→simulator+components→foundation；simulator→foundation（manifest 不依赖 realizer；simulator 不依赖 components）；components→foundation（兄弟组件按 class/model/model-api/support 规则）；CLI 生产依赖仅 foundation/simulator/builtin；builtin 仅 foundation/components；tools 仅 foundation/simulator/components/entry；tests/fixtures 仅 dev 依赖可达；`check-component-deps.sh` + `check-layer-deps.sh` 门禁 |
| LAYER-FOUNDATION | core、kit、kit-macros、fdt、acpi、tcg、pci、virtio-api、riscv-isa、plugin-abi/host/plugin |
| LAYER-SIMULATOR | manifest、realizer、runtime、hotplug、dtb、control、ip、component-conformance、qemu-adapter |
| LAYER-COMPONENTS | CPU（riscv/arm/x86）+ 设备目录 + model API/perf model crates；disk-image 共享支持库 |
| LAYER-ENTRY | cli、builtin |
| LAYER-TESTS | 所有测试只在根 tests/（rhetsim-tests）；生产 crate 禁止 crate-local tests/ 与 inline `#[cfg(test)]`（LAYOUT-001/002 门禁）；tests/、tests/fixtures/ 与独立 templates/ 为测试资产 |
| LAYER-FIXTURES | tests/fixtures（mock_cpu、plugin-timer、hotplug-virtio-pci）横切；组件 conformance harness 在 simulator/rhetsim-component-conformance（纯报告/类检查在 foundation/rhetsim-kit::conformance） |
| LAYER-REMOVED | exec-* 不建；platform→realizer；cpu-mock→tests/fixtures；component-test→rhetsim-component-conformance |
| LAYER-OPEN | 第 8 节后续扩展 |
