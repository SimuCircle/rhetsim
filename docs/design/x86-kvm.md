# x86 / KVM 设计决策

> 状态：设计决策 · 2026-12-15
>
> 本文是 x86 host-driven KVM 的**设计决策与契约记录**；具体 manifest/
> ACPI/GSI 字段以对应 crate 与 manifest schema 为准。
>
> 相关文档：`docs/design/cpu.md`、`docs/design/simulator-control-flow.md`、
> `docs/architecture/layering.md`、`docs/design/interrupt.md`、`docs/design/evidence.md`、
> `docs/design/hotplug.md`、`docs/architecture/component-kit-abi.md`。

## 1. 范围与目标

- x86 的 host-driven KVM 模型（沿用 CPU 设计）；
- x86 quick 与 manifest 收敛；
- flat payload / bzImage / firmware 的启动资产归属；
- KVM machine core 的边界；
- inner RISC-V SoC / DPU 的形态；
- 设备 IRQ → GSI 路由；
- 与控制面、evidence、hotplug 的关系。

v1 目标：x86 走与 RISC-V 相同的 **Manifest → Realize → execute** 路径；
KVM 仍是 host-driven、observed、不可 replay 的执行后端。

## 2. 启动资产（X86-BOOT-A）

> 现状：`rhetsim-cpu-x86` 仍从 unit config 读取 `payload`/`kernel`/`firmware`、
> `memory_size` 与 `riscv_soc_*` 等字段，quick provider 仍合成单 CPU 扁平
> manifest；迁移到 domain boot / endpoint config 属于后续扩展（见 §9）。
> 以下规则是 X86-BOOT-A 的目标契约。

flat payload / bzImage / firmware 的启动资产**不是 CPU 属性**：

- image 文件、format、启动 mode（real16 / protected32 / long64）、
  load/entry、cmdline、initrd；
- 归 **domain / SoC boot**（`DomainDesc.boot` / `BootDesc`）。

规则：

- `ComponentBuildCtx` 增加“所属域的 boot 描述”注入；组件用
  `manifest_dir` 解析相对路径并自行加载镜像。
- `rhetsim-cpu-x86` unit config 只保留 CPU 属性：`harts`、`cpu`
  （host / 忽略）。
- `memory_size` 不在 CPU config；归 domain/SoC memory 声明。
- `riscv_soc_*` / inner OS 参数不属于 boot 资产，归 DPU endpoint
  组件（见 §5）。
- validator：
  - 每个 x86 域只允许一个 boot 权威（domain boot / 顶层 boot 二选一，
    沿用 `check_boot_selection`）；
  - x86 host-driven 域必须有 image；
  - mode/entry 按 format 校验；
  - unit config 中旧的 `payload` / `kernel` / `firmware` 字段在迁移完成后
    拒绝（当前仍兼容解析）。
- quick provider 把 `--kernel/--mode/--load-addr/--entry/--append/
  --initrd` 映射为 domain boot；manifest 同构。

## 3. quick / manifest 收敛（X86-QUICK-A）

- `x86-kvm` 是内建 **MachineProvider**，与 `virt`、`k230` peer；
- quick 参数 → `Overrides` → provider 合成 manifest（当前为单 CPU 扁平
  manifest，启动、memory 与 inner SoC 字段暂在 unit config；root domain +
  domain boot 是 §2 的目标形态）；
- 设备组件 / endpoint 由 provider 默认或 manifest 声明；
- `quick::try_run` 已无 x86 特判，`x86.rs` 的直接 `KvmCpu::new_*` 执行
  路径已删除；
- quick 与 manifest 共用 `execute`；backend 只由 manifest / CPU class
  决定，不看 machine 名；
- x86 平台默认值（默认 memory、cmdline、mode）留在 provider；
  `quick.rs` 保持架构无关。

## 4. KVM machine core（X86-MACHINE-A）

`rhetsim-cpu-x86` 在 HostDriven/KVM 下是 **machine core**，拥有：

- VM、vCPU（`harts` → vCPUs）；
- guest RAM（KVM slot、host buffer）；
- in-kernel irqchip / PIT；
- 传统 x86 machine 设备：COM1（16550）、CMOS/RTC、PCI host bridge、
  fw_cfg；
- 可选 firmware slot。

声明与物化分开：

- memory **声明**归 domain/SoC；machine core 对 HostDriven 域把声明
  物化为 host memory；deterministic 域由 DRAM/MemBus 物化。
- machine core 的内建设备必须在 expanded manifest / `--list` / evidence
  中显式可见，不是隐藏状态。

外设：

- virtio-pci、inner SoC/DPU、加速器等是**独立组件**；
- 经 MMIO/PIO/PCI 挂到平台；组件不持有 CPU/VM 内部指针；
- DMA 沿 memory 决策走 DmaPort / TranslationDomain；guest RAM 由
  machine core 以 host memory target 暴露；
- 设备访问 guest RAM 的接口是平台契约，不是 CPU 私有 API。

不做：

- 不把 legacy x86 设备逐个组件化（v1）；
- 不让 machine core 拥有 virtio / inner SoC 等外设。

## 5. inner RISC-V SoC / DPU（X86-INNER-A）

- inner SoC / DPU 是 x86 域里的一个 **PCIe endpoint 组件**：
  - 内部拥有自己的子域（RISC-V CPU + DRAM + 设备）；
  - 通过 `pcie_function` boundary 暴露 BAR/MSI/INTx；
  - manifest 显式声明 endpoint；x86 machine core 只看到 PCI function。
- `riscv_soc_*`、`inner_os`、`vf_net` 等参数变成该 endpoint 组件的
  config，不再出现在 `rhetsim-cpu-x86` unit config。
- DC-1 由 reference manifest 组合 x86 machine core + DPU endpoint；
  CLI 不再特判。
- 实现上 endpoint 组件最初可驻留在 cpu-x86 crate，但契约/manifest
  按独立 PCIe endpoint 形态定义。
- hotplug 沿用 U2/PW1/UP1：slot 固定 BDF/INTx/MMIO window；endpoint
  的 child domain 生命周期由 container 拥有。

## 6. 设备中断 → GSI（X86-IRQ-A）

- IRQ bus / manifest 显式声明每个设备 line（INTx/MSI）→ GSI 的映射；
- x86 machine core 分配/持有 GSI，配置 KVM routing（in-kernel
  irqchip）；
- ACPI `_PRT`/MADT/IOAPIC 和 PCI MSI capability 向 guest 呈现同一映射；
- 设备组件通过 host API raise INTx / 发 MSI；KVM LAPIC/IOAPIC 投递；
- 不允许隐式全局 IRQ 编号；
- FLR/reset 作用域见 `docs/design/power-clock-reset.md` §3.4；x86 只失效
  该 function 的 MSI/INTx route（复用 IR1/IX1）；
- MSI/MSI-X 功能路径沿用 `docs/design/interrupt.md` MS1；x86 没有
  ITS/LPI/vGIC。

## 7. 执行 / 时间 / 证据

- x86 KVM 是 **HostDriven backend**：`Unit` + `ExecutionBackend`，
  不伪造 TCG `MttcgHart`（CPU-BACKEND-X1）。
- 时钟是 **KvmHost observed**；`replayable = false`（A6-TL1/RP1）。
- `ExecutionBackend::exec(budget_ns)` 给 vCPU/vCPUs host 时间片；
  scheduler 按 ns budget 调用；KVM 内部可累积 slice（实现细节）。
- pause/resume 走 `ExecutionBackend`；Session stop 暂停 vCPU，不销毁
  VM。
- KVM exit、IRQ、reset 等按 **observed** 记录；canonical timeline 只包
  平台侧控制/拓扑/boot marker。
- evidence 记录实际 backend、host CPU、KVM 能力；不承诺 digest 级
  determinism。

## 8. 与其他子系统的关系

### control flow / Provider

- `x86-kvm` 是 provider；quick/manifest 共用 `execute`；machine 名只
  出现在 provider / reference manifest。

### CPU

- 沿用 CPU-ISA/CONTAINER/HARTID：x86 `harts` 是 vCPUs；
- x86 的 BSP/AP（INIT/SIPI）是 KVM/guest 架构行为，不走 RISC-V
  lottery；
- CPU config 边界：只 `harts` / `cpu`。

### IRQ

- x86 LAPIC/IOAPIC/PIC 在 KVM 内；设备路由见 §6；沿用 IR1/IX1。

### memory / DMA

- guest RAM 是 HostDriven 域的 **observed memory**；平台 SC/DmaPort/
  TranslationDomain 决策对模拟内存成立；
- 设备 DMA 经 DmaPort/TranslationDomain；machine core 暴露 guest
  memory target，不向组件发裸 host 指针。

### hotplug

- x86 root complex 的 slot/BDF/INTx/MMIO window 固定；
- endpoint child domain 生命周期由 container 拥有；guest 只能感知、
  不能操作物理 hotplug；物理操作由平台 control-plane（dev 命令）发起。

### evidence

- KvmHost observed；`replayable=false`；canonical 事件只包平台侧；
- machine core 内建设备在 evidence / list 可见。

### Component Kit

- DPU endpoint 是设备类组件，适用 A7 的 device ABI；
- CPU / exec 动态 ABI 仍然不做。

## 9. 后续扩展

- X86-BOOT-A / X86-INNER-A 的收尾：把 x86 启动资产和 `riscv_soc_*` 参数
  从 `rhetsim-cpu-x86` unit config 迁到 domain boot / DPU endpoint config；
- RISC-V KVM adapter 的时间点与支持范围（沿用同一 HostDriven 契约）；
- x86 KVM 路径的 PCIe slot hotplug 接线（当前以固定 endpoint 拓扑为主）；
- machine core 内建设备与更多 legacy x86 设备的按需扩展、以及它们在
  list/evidence 中的更细粒度暴露；
- x86 KVM 的更多 ACPI/boot family 变体与错误恢复细节。

## 10. 决策索引

| ID | 决策 |
|---|---|
| X86-BOOT-A | flat payload/bzImage 启动资产归 domain boot；ctx 注入；unit config 只留 CPU 属性 |
| X86-QUICK-A | `x86-kvm` 收敛为 MachineProvider；quick/manifest 共用 `execute` |
| X86-MACHINE-A | `rhetsim-cpu-x86` = host-driven machine core；外设独立组件；memory 归 domain；`vcpus`→`harts` |
| X86-INNER-A | inner SoC/DPU = PCIe endpoint composite/child domain；参数变组件 config；DC-1 由 manifest 组合 |
| X86-IRQ-A | manifest IRQ 路由 → GSI；machine core 配置 KVM routing；ACPI 同映射 |

沿用（不在本文重复）：CPU-BACKEND-X1/K1/H1、CPU-CFG-BOUNDARY、
IRQ-IC1/IR1/IX1、A6-TL1/RP1、HP-U2/PW1/UP1。
