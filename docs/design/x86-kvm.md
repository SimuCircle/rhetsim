# x86 / KVM 设计决策

> 状态：设计决策 · 2026-12-17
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

> 现状（Phase 3 后）：`x86-kvm` quick provider 嵌入
> `platforms/cpu/server/x86-kvm` 的 machine/board/SoC 配置；domain `[boot]`
> 承载 firmware/kernel/initrd/append/mode/load/entry/stack/memory/acpi/
> console/max_exits，`rhetsim-cpu-x86` unit config 只保留 `harts`/`cpu`。
> virtio-blk/net/console/rng/iommu 是独立 virtio-pci ComponentClass 单元，
> 经通用 `VirtioPciHost` 接口和显式 IRQ manifest 路由挂到 machine core；
> x86 machine core 的内建设备（COM1、CMOS/RTC、PM timer、SMI、S5、reset、
> fw_cfg、KVM service、PCI host）同样是显式 ComponentClass 单元，无
> `builtin_devices` 旁路；`rhetsim-dpu-sapphire` 是 composite PCIe endpoint
> ComponentClass 单元，展开生成 endpoint 子域和 `<id>.pf`
> `pcie_function` boundary，CLI 不再有 DC-1 fold adapter；旧
> boot/设备/`riscv_soc_*` 字段由 validator 拒绝。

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
- inner OS / endpoint 参数不属于 boot 资产，归 `rhetsim-dpu-sapphire`
  endpoint 组件 config（见 §5）。
- validator：
  - 每个 x86 域只允许一个 boot 权威（domain boot / 顶层 boot 二选一，
    沿用 `check_boot_selection`）；
  - x86 host-driven 域必须有 image；
  - mode/entry 按 format 校验；
  - unit config 中旧的 `payload` / `kernel` / `firmware` 字段已拒绝
    （`X86CpuConfig` 为 `deny_unknown_fields`，只保留 `harts` / `cpu`）。
- quick provider 把 `--kernel/--mode/--load-addr/--entry/--append/
  --initrd` 映射为 domain boot；manifest 同构。

## 3. quick / manifest 收敛（X86-QUICK-A）

- `x86-kvm` 是内建 **MachineProvider**，与 `virt`、`k230` peer；
- quick 参数 → `Overrides` → provider 在参考 machine 配置上应用 overrides
  （启动/memory 是 domain boot；virtio 外设是 provider 生成的独立
  virtio-pci 单元 + 显式 IRQ 路由；`--riscv-soc*` 生成
  `rhetsim-dpu-sapphire` endpoint 单元，`iommu` 绑定到 provider 生成的
  virtio-iommu 单元）；
- 设备组件 / endpoint 由 provider 默认或 manifest 声明；
- `quick::try_run` 已无 x86 特判，`x86.rs` 的直接 `KvmCpu::new_*` 执行
  路径已删除；
- quick 与 manifest 共用 `execute`；backend 只由 manifest / CPU class
  决定，不看 machine 名；
- x86 平台默认值（默认 memory、cmdline、mode）留在 provider；
  `quick.rs` 保持架构无关。

## 4. KVM machine core 与 x86 内建设备（X86-MACHINE-A / X86-DEV-A）

`rhetsim-cpu-x86` 在 HostDriven/KVM 下是 **machine core 执行后端**，只拥有：

- VM、vCPU（`harts` → vCPUs）；
- guest RAM（KVM slot、host buffer）；
- 可选 firmware flash slot；
- 提供给设备单元的 machine host 服务（PIO attach、IRQ line、power
  request、console/fw_cfg 注册）与共享状态。

guest RAM 与 firmware flash 是 **domain 内存/启动资源**，不是 `Unit`：

- memory **声明**归 domain/SoC；machine core 对 HostDriven 域把声明
  物化为 host memory（KVM slot + host buffer）；deterministic 域由
  DRAM/MemBus 物化；
- firmware flash 由 domain boot 的 firmware 资产加载进 VM slot；它不是
  独立设备单元。
- guest RAM 与 firmware buffer 的页对齐尺寸计算使用 checked 运算，溢出
  返回 `InvalidConfig`；未映射 MMIO 按 x86 总线语义处理（读返回全 1、写
  忽略），其它访问尺寸/设备错误保持上抛。

### 4.1 I/O port 契约与 KVM host attach

foundation `rhetsim-core::pio` 提供平台级 I/O port 契约：

- `IoPortDevice`：`pio_read` / `pio_write` 返回是否处理该访问；
- `PioBus`：按 `(base, size)` 注册设备，允许重叠区间并按注册顺序 fall
  through 到下一个处理者；
- `PioHost`：设备单元在 `realize` 时通过 `attach_pio` 挂到 machine
  host，用 `set_irq_line` 拉 IRQ line，用 `request_power(PioPowerAction)`
  请求关机（S5）或复位（reset）。

KVM host 在 VM 创建时持有一个 `PioBus` 并实现 `PioHost`。vCPU run loop
把 `KvmExit::IoIn` / `IoOut` 分发到 `PioBus::read` / `write`；未处理的
读填 0，未处理的写丢弃（调试端口 0x402 仍回退到 stderr）。电源请求经
共享的 `KvmSharedState` 传给所有 vCPU run loop，由 loop 消费并停止/复位
VM。

### 4.2 显式 ComponentClass 单元

x86 machine 设备全部是 `ComponentClass` 单元，由 expanded manifest 显式
声明并参与 `--list` / evidence：

| 单元 kind | 职责 | 默认 PIO |
|---|---|---|
| `rhetsim-x86-com1` | COM1 16550（含 console 注册与 IRQ4） | `0x3F8`×8 |
| `rhetsim-x86-cmos` | CMOS/RTC 与 memory-size 寄存器 | `0x70`×2 |
| `rhetsim-x86-pm-timer` | ACPI PM timer 与 `SCI_EN` | `0x600`×0x10 |
| `rhetsim-x86-smi` | ACPI SMI_CMD（`0xF0`/`0xF1` 切换 `SCI_EN`） | `0xB2`×1 |
| `rhetsim-x86-s5` | S5 soft-off 电源请求 | `0x604`×4 |
| `rhetsim-x86-reset` | FADT reset（`0xCF9`）与键盘复位端口（`0x64`） | 各 1 字节 |
| `rhetsim-x86-fw-cfg` | QEMU fw_cfg 端口并注册到 host | `0x510`×2 |
| `rhetsim-x86-kvm-service` | KVM 内核服务边界（in-kernel PIC/IOAPIC/LAPIC 与 PIT 的 `irqchip`/`pit` 配置） | 无 |
| `rhetsim-bus-pci` | PCI host bridge；发布共享 `PciHost` 服务并挂 legacy CF8/CFC（地址/数据窗口支持 1/2/4 字节部分宽度与字节 lane） | `0xCF8`×8 |

- 单元 config 的 `host` 指向 machine core unit id。设备单元在 `realize`
  时经 `SharedServices` 中的 `pio.host:<host>` / `kvm.host:<host>` /
  `pci.host:<host>` 查找 machine host 或 PCI host；省略 `host` 的单
  machine 平台也可按已发布服务发现。
- `rhetsim-x86-kvm-service` 把 KVM 内核 PIC/IOAPIC/LAPIC/PIT 建模为明确的
  service 单元：unit factory 发布 `KvmServiceConfig`（`irqchip`/`pit`），
  CPU machine core 在创建 VM 时读取；其 IRQ sink capability 暴露给 manifest
  路由。flat payload 需要架构级 `HLT` exit，provider 在该模式下把
  `irqchip`/`pit` 配置为 false；bzImage/firmware 默认使用内核 irqchip 和
  PIT。
- 旧 `builtin_devices` 旁路已移除：platform/manifest 路径构造 machine core
  时不再自动安装任何设备。author manifest 的 `Expander` 为只声明
  `rhetsim-cpu-x86` 的域合成上述默认单元的显式声明
  （`synthesize_x86_machine_units`，写回 expanded manifest）；reference
  x86 SoC TOML 直接显式声明这些单元。低层直接 `KvmCpu::new*` 构造器为
  既有组件测试保留 `install_standalone_devices` 便利 helper，但不经过
  platform/manifest 路径。

#### ACPI 表与 fw_cfg loader

`rhetsim-acpi` 同时提供两种布局：memory layout 直接发布 RSDP/RSDT/XSDT
与 FADT/DSDT/FACS 绝对地址；fw_cfg layout 生成 `etc/acpi/tables` blob 与
`etc/table-loader` 命令流，由 OVMF 在运行时分配地址并重定位指针：

- XSDT 条目、FADT `X_DSDT`（0x8c）与 `X_FIRMWARE_CTRL`（0x84）以相对偏移
  写入 blob，由 `ADD_POINTER`（8 字节）在分配后定位；高区布局下 32 位
  `FIRMWARE_CTRL`/`DSDT` 字段保持 0，由 ACPI 2.0+ 的 X_ 字段承载地址；
- FACS 不是 XSDT 条目（无标准表头校验和字节），但作为独立数据块保留在
  blob 中并由 FADT 指针引用；
- XSDT 与普通 ACPI 表的 checksum 槽先清零，loader 在指针重定位后通过
  `ADD_CHECKSUM` 填充（XSDT checksum 覆盖整个 XSDT block）；FACS 不参与。

ACPI 的 MCFG 与 DSDT 资源（`_CRS`/`_PRT`）不再写死：`rhetsim-pci` 的
`PciHostWindows` 由 `PciHostUnit` 按 `PciHostConfig` 写入，x86 ACPI
describer 从 pci unit 配置（或显式 windows）生成 ECAM/MCFG、总线范围、
32/64-bit MMIO window，KVM `fw_cfg` 与 `bzImage` 路径使用 host 上报的同一
组 windows 生成表与 E820 reserved ECAM 范围，保证 guest 看到的窗口与
`PciHost` 解码一致。

### 4.3 外设与 DMA

- virtio-pci、inner SoC/DPU、加速器等是**独立组件**；
- machine core 通过类型化 shared handle（`shared::<VirtioPciHostHandle>()`）
  暴露通用 `VirtioPciHost` 接口，设备单元在 `realize` 时按 `host` unit id
  查找并 attach（virtio-pci 设备用 `attach_virtio_pci`，任意 PCIe endpoint
  用 `attach_pcie_endpoint`）；
  非可执行设备先于可执行 machine core 按声明顺序 realize，machine core 在
  其后完成启动收尾；
- 经 MMIO/PIO/PCI 挂到平台；组件不持有 CPU/VM 内部指针；
- DMA 沿 memory 决策走 DmaPort / TranslationDomain；guest RAM 由
  machine core 以 `HostMemory` target 暴露，DmaPort 可直接绑定该 target；
- 设备访问 guest RAM 的接口是平台契约，不是 CPU 私有 API：host 传给设备
  的 `GuestMem` 都是 `DmaPortGuestMem`（`iommu` 设备绑定 manifest 合成的
  `<unit>.dma` 端口，其他设备使用 host memory 上的 identity DMA 视图）；
  virtio-iommu 组件经 `IommuProgram` 编程共享 `TranslationDomain` 状态，
  KVM host 只按运行时 VIOT endpoint 重绑端口 stream。

不做：

- 不让 machine core 拥有或自动创建 COM1/CMOS/PM timer/SMI/S5/reset/
  fw_cfg/PCI host 等设备；
- 不让 machine core 拥有 virtio / inner SoC 等外设；
- 不把 guest RAM / firmware flash 建模为 Unit。

## 5. inner RISC-V SoC / DPU（X86-INNER-A）

- inner SoC / DPU 是 x86 域里的一个 **composite PCIe endpoint 组件**：
  - `rhetsim-dpu-sapphire` ComponentClass 声明在 host/root domain；config 包含
    `host`、`firmware`、`inner_os`、`inner_uart_*`、`virtio_blk`、
    `virtio_inner`、`vdpa`、`iommu`、`vf_net`；quick 入口
    `--riscv-soc-vf-net <backend>` 透传到该字段，VF virtio-net 在 MSI-X 关闭
    时使用 endpoint 分配的固定 INTx line（写入 Interrupt Line 寄存器但不作为
    路由权威）；endpoint/virtio DMA 使用 `RealizeCtx.world`，不硬编码 Normal；
  - composite factory 根据 `DpuConfig` 生成 child domain（`execution = local
    free_running`）和 `<id>.pf` `pcie_function` boundary（side b view 仍为
    `soc0`）。子域包含真实 units：`cpu0..3`（`rhetsim-cpu-riscv`）、
    `dram0`、`clint0`、`plic0`、`uart0`、`virtio_sram0`、`service0`、
    `doorbell0` 以及需要 inner virtio 时的 `hostwin0`；`soc0`
    （`rhetsim-dpu-sapphire-soc`）作为 bridge/anchor；
  - child domain 的 FreeRunning scope 由统一 Scheduler 驱动（通用
    `MttcgHartCapability` + `MttcgPlatform` 契约）；`DpuRunGate` 已退休，
    Off 通过 scope lifecycle 丢弃子域状态，On 冷启动并重新加载 boot 资产；
  - endpoint unit 在 `realize` 时通过 `VirtioPciHost::attach_pcie_endpoint`
    向 host 申请 root port，创建 `RiscvSocDevice`（PCIe 配置/MSI-X/SR-IOV/
    DMA/virtio functions）及可选 multifunction virtio-blk 函数，经
    `SharedServices` 桥接子域 DRAM/SRAM、PLIC、CLINT 时间源和 UART；
    MSI/MSI-X/FLR 走 host 提供的能力；
  - `rhetsim-dpu-sapphire` 不依赖 inner-SoC 组件 crate，仅使用 foundation
    契约（`rhetsim-pci`、`rhetsim-virtio-api` 等）。
- `riscv_soc_*` 已从 `rhetsim-cpu-x86` config 移除并由 validator 拒绝；
  inner OS/vDPA/IOMMU 参数只存在于 `rhetsim-dpu-sapphire` config。
- DC-1 由 manifest 组合 x86 machine core + DPU endpoint；CLI 的
  `dc1.rs` 折叠 adapter 已删除，quick/manifest 共用 composite 展开与通用
  Realizer。
- hotplug 沿用 U2/PW1/UP1：slot 固定 BDF/INTx/MMIO window；endpoint
  的 child domain 生命周期由 composite owner 拥有。

## 6. 设备中断 → GSI（X86-IRQ-A）

- IRQ bus / manifest 显式声明每个设备 line（INTx/MSI）→ GSI 的映射；
- x86 machine core 分配/持有 GSI，配置 KVM routing（in-kernel
  irqchip）；virtio-pci 单元按声明顺序占用 PCIe root port，manifest 的
  `irq` 必须等于 `16 + root-port 索引`，否则 attach 报错；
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
- `ExecutionBackend::exec(budget)` 给 vCPU/vCPUs host 时间片；
  scheduler 按 ns budget 调用（TCG CPU 后端以退休指令为步并映射 1 step =
  1 simulated ns 伪时间，见 `docs/design/cpu.md` 的 CPU-QUANTUM-Q1）。flat payload 走有界 host slice：deadline
  checker 用 SIGUSR1 中断阻塞的 `KVM_RUN`，`VcpuFd` 与累计 `max_exits`
  跨 slice 持久（超时只结束当前 slice，不销毁 VM）；bzImage/SMP 保留
  最小 100 ms slice 累积以避免打断内核早期 timer probing。
- pause/resume 走 `ExecutionBackend`：deterministic CPU（RISC-V/ARM）
  `supports_pause()=true` 且 pause/resume no-op，KVM backend 支持真实
  pause/resume。scope 生命周期状态统一由共享 `ExecutionScope` 权威持有
  （Platform/Scheduler/SessionRuntime 观察同一状态，不再各自维护 map/
  paused bool）；普通 pause 在 step 边界冻结，Session stop 暂停 vCPU 但
  不销毁 VM，run 恢复。
- KVM reset 通过 per-vCPU reset 助手复位全部 vCPU：BSP 回到配置的 boot
  模式，AP 回到 wait-for-SIPI（`KVM_MP_STATE_INIT_RECEIVED`）与架构 reset
  寄存器；SMP vCPU 线程 panic 由 `catch_unwind` 捕获，vCPU 按 index 收齐
  （不缩短 `vcpus`），BSP 访问可失败并传播为受控 `RhetError::Internal`。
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
- 设备 DMA 经 DmaPort/TranslationDomain；machine core 暴露 `HostMemory`
  target（同域 root/root DmaPort），不向组件发裸 host 指针或裸
  `GuestMem`/私有 `IovaMap`。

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

- DPU child domain 已是真实 child-domain units（cpu0..3、DRAM、CLINT、
  PLIC、UART、virtio SRAM/service/doorbell/hostwin），由通用 FreeRunning
  scope/lifecycle 驱动；root endpoint 仍保留 `RiscvSocDevice` 承载 PCIe
  配置/MSI-X/SR-IOV/DMA/virtio functions；
- 如需 RISC-V/ARM KVM adapter，可沿用同一 HostDriven 契约（当前未实现，
  不在 v1 范围）；
- x86 KVM 路径的 PCIe slot hotplug 接线（当前以固定 endpoint 拓扑为主）；
- 更多 x86 legacy 设备按需作为 ComponentClass Unit 扩展（沿用 PIO 契约与
  显式 manifest 声明），以及它们在 list/evidence 中的细粒度暴露；
- x86 KVM 的更多 ACPI/boot family 变体与错误恢复细节。

## 10. 决策索引

| ID | 决策 |
|---|---|
| X86-BOOT-A | flat payload/bzImage 启动资产归 domain boot；ctx 注入；unit config 只留 CPU 属性 |
| X86-QUICK-A | `x86-kvm` 收敛为 MachineProvider；quick/manifest 共用 `execute` |
| X86-MACHINE-A | `rhetsim-cpu-x86` = host-driven machine core（VM/vCPU/guest RAM slot + firmware flash slot + host 服务）；外设独立组件；memory 归 domain；`vcpus`→`harts` |
| X86-DEV-A | foundation `PioBus`/`IoPortDevice`/`PioHost` + KVM I/O exit 分发；COM1/CMOS/PM timer/SMI/S5/reset/fw_cfg/PCI host 为显式 ComponentClass Unit；KVM 内核 PIC/IOAPIC/LAPIC/PIT 为 KVM service unit；guest RAM/firmware flash 不是 Unit；无 `builtin_devices` 旁路 |
| X86-PAUSE-A | `ExecutionScope` 单一权威管理 scope 生命周期；deterministic CPU pause no-op 契约；flat payload bounded host slice（deadline checker/SIGUSR1），VcpuFd 与 max_exits 跨 slice 持久 |
| X86-INNER-A | inner SoC/DPU = composite PCIe endpoint ComponentClass + child domain/pcie_function boundary；参数变组件 config；DC-1 无 CLI fold |
| X86-IRQ-A | manifest IRQ 路由 → GSI；machine core 配置 KVM routing；ACPI 同映射 |
| X86-ACPI-A | memory/fw_cfg 两套 ACPI 布局统一 FADT/FACS 指针规则；fw_cfg blob 包含 FACS，XSDT/FADT 指针经 ADD_POINTER 重定位，XSDT/表 checksum 由 ADD_CHECKSUM 在重定位后填充 |

沿用（不在本文重复）：CPU-BACKEND-X1/K1/H1、CPU-CFG-BOUNDARY、
IRQ-IC1/IR1/IX1、A6-TL1/RP1、HP-U2/PW1/UP1。
