> [English](./use-case-handbook.md)

---

# RhetSim — 应用场景手册

> **状态：当前指南（Manifest / 场景用法）· 2026-12-15**
>
> 本文用当前 Manifest schema、参考拓扑和 CLI 路径说明常见用法。
> 快速模式与 CLI 细节见 [`quick-mode.zh-CN.md`](./quick-mode.zh-CN.md)；组件/
> 插件/IP 开发见 [`component-dev-guide.zh-CN.md`](./component-dev-guide.zh-CN.md)；
> 架构契约见 [`../architecture/overview.md`](../architecture/overview.md)。
> 阶段性范围、覆盖矩阵与 live 状态在 dev-platform 的
> `rhetsim-dev-platform:docs/status/`，不在本文维护。

## 1. 模型速览

RhetSim 用声明式 Manifest 描述机器，再由平台展开、校验、实例化并运行：

```text
Manifest source
  ├── Quick mode        preset machine + overrides（QEMU 风格 CLI）
  ├── Flat manifest     author manifest（units/buses/...）
  ├── Layered manifest  machine.toml → board.toml → soc.toml
  ├── Domain manifest   schema_version = 2，domains/boundaries/boot
  └── Scenario          manifest + [scenario] / [scenario.run]
        → expand/validate → Realizer → execute
```

几个核心概念：

- **Domain**：地址/IRQ/时钟命名空间与执行作用域；多域机器用
  `[[domains]]` 表达。
- **Unit**：组件/IP 实例（CPU、DRAM、UART、中断控制器、accelerator 等）。
- **Bus**：域内地址窗口与连接声明。
- **Boundary**：跨域交互的唯一正式通道（PCIe function、Channel、
  TranslationDomain、IrqDomain、FabricPort、ExternalDomain、CXL、Chiplet 等）。
- **Boot**：固件/内核/initrd/DTB 资产与可选 typed boot sequence。
- **Fidelity/model**：组件的功能/性能模型与 metrics；由组件 `ComponentClass`
  声明，运行时按 `--fidelity` 等选择。

Manifest 的作者面/展开面规则见 dev-platform
`rhetsim-dev-platform:docs/memory/manifest-authoring-model.md`，Domain/Boundary
冻结契约见
[`../architecture/domain-execution-boundary-contract.md`](../architecture/domain-execution-boundary-contract.md)。

## 2. CLI 入口

主路径是统一二进制 `rhetsim`（保留 `rhetsim-cli` 兼容名）：

```bash
rhetsim --list-machines
rhetsim --list-units --json
rhetsim --print-models

rhetsim run ./scenario.toml
rhetsim run ./manifest.toml --dry-run
rhetsim run ./manifest.toml --monitor stdio --dev-monitor unix:/tmp/dev.sock

rhetsim validate ./manifest.toml --json
rhetsim inspect ./manifest.toml --list-domains
rhetsim inspect ./manifest.toml --list-boundaries
rhetsim inspect ./manifest.toml --print-boot-plan
rhetsim evidence show ./rhetsim-runs/<id>/
```

QEMU 风格 quick mode 仍由 `rhetsim-cli`/`rhetsim` 的 `-machine ...` 参数
提供；完整选项、时间预算与退出码见 [`quick-mode.zh-CN.md`](./quick-mode.zh-CN.md)。

## 3. 常见用法

### 3.1 Quick mode 启动 RISC-V Linux

```bash
rhetsim-cli -machine virt -cpu rv64imac -m 64M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0 earlycon=sbi" -nographic --steps 200000000
```

- `-machine` 选择 provider（`virt` / `advanced` / `canmv-k230` / `visionfive2` 等），
  `--list-machines` 给出别名、默认 CPU 与描述；
- quick mode 在内存中构造 Manifest，并生成匹配的 DTB；`--print-manifest` /
  `--print-dtb` 可查看展开结果；
- 固件启动用 `--steps`；Platform/manifest 运行用 `--run-time` 与
  `--quantum`（单位 ns）。

### 3.2 检查参考 manifest

仓库内 `platforms/reference/` 提供分层机器和 v2 域 manifest 的结构示例：

```bash
# 分层 machine/board/soc
rhetsim-cli platforms/reference/embedded/riscv-virt/machine.toml --print-expanded
rhetsim inspect platforms/reference/embedded/riscv-virt/machine.toml --list-domains

# 域/边界/启动序列结构检查
rhetsim inspect platforms/reference/server/dc2-ap-scp/manifest.toml --list-domains
rhetsim inspect platforms/reference/server/dc2-ap-scp/manifest.toml --list-boundaries
rhetsim inspect platforms/reference/server/dc2-ap-scp/manifest.toml --list-power
rhetsim inspect platforms/reference/server/dc2-ap-scp/manifest.toml --print-boot-plan
```

完整可启动资产（固件、内核、initrd、磁盘等）由 `rhetsim-dev-platform` 的
构建实例准备；仓库内参考 manifest 主要用于结构校验、展开检查和示例。

### 3.3 Scenario 文件

scenario 是普通 manifest（flat、layered 或 expanded v2）加可选
`[scenario]`：

```toml
[scenario]
schema_version = 1
description = "demo scenario"
markers = ["RHETSIM_INIT_OK"]

[scenario.run]
run_time_ns = 1000000
quantum_ns = 100000
max_reboots = 0
```

```bash
rhetsim run ./demo.toml --dry-run
rhetsim run ./demo.toml --batch --timeline timeline.json
```

- 裸场景名从 `$RHETSIM_SCENARIOS`、`./scenarios/<name>.toml`、
  `./<name>.toml` 解析；
- TTY 默认进入交互（用户 monitor 或固件控制台），管道/CI 自动 batch；
  用 `--batch`、`--monitor stdio`、`--dev-monitor unix:<path>` 覆盖；
- `[scenario.run]` 只提供默认值，CLI 参数优先。

### 3.4 最小 flat manifest（单组件）

```toml
name = "timer-platform"

[[units]]
id = "timer0"
kind = "component-timer"
[units.config]
period_ns = 1000

[[buses]]
kind = "mem"
id = "sys-bus"
initiators = []
targets = [{ unit = "timer0", base = 0x1000, size = 0x100 }]
```

组件的编写、注册与 ip 包见
[`component-dev-guide.zh-CN.md`](./component-dev-guide.zh-CN.md)。

### 3.5 多域、Boundary 与 Boot sequence

v2 域 manifest 用 `schema_version = 2`，在 `[[domains]]` 中声明单元、总线、
电源与启动资产；跨域交互在 `[[boundaries]]`/`[[domains.boundaries]]` 中声明。
下面摘自 DC-2 示例（AP + SCP）：

```toml
schema_version = 2
name = "dc2-ap-scp"

[[domains]]
id = "root"
initial_power = "off"

[[domains.units]]
id = "cpu0"
kind = "rhetsim-cpu-arm"
[domains.units.config]
mem_base = 0x80000000

[domains.boot]
firmware = "firmware/ap.bin"
sequence = [
  { step = "power_on", domain = "scp" },
  { step = "wait_ready", domain = "scp", boundary = "mhu0", side = "b", register = 0, value = 0x53435021, timeout_steps = 200000 },
  { step = "release", domain = "root" },
]

[[domains]]
id = "scp"
parent = "root"
execution = { local = "deterministic" }
always_on = true
initial_power = "on"
```

要点：

- `parent` 建立 domain 树；`initial_power`、`always_on`、power grants 控制
  域电源；boot sequence 支持 `power_on` / `power_off` / `reset` /
  `load_firmware` / `wait_ready` / `release` / `delay`；
- 跨域 DMA 走 boundary-owned `DmaPort` + `TranslationDomain`；中断重映射
  走 `IrqDomain`；完整规则见 `../design/` 下各子系统文档；
- 声明/test double 类能力（如部分 SMMU/ITS/NoC/TrustZone/CXL）不会声称
  完整硬件模型；以覆盖矩阵为准。

### 3.6 模型、检查与证据选项

- `--fidelity fast|balanced|accurate` 或 `--fidelity-for <kind>=<level>` 选择
  模型级别；
- `--checker off|warn|fail` 控制运行 checker；
- `--timeline <path>` 输出 canonical timeline；`--run-dir <dir>` 指定产品
  run dir；
- 完整 evidence bundle 的格式、digest/replay/checker 契约见
  [`../design/evidence.md`](../design/evidence.md)。

## 4. 参考拓扑索引

| 位置 | 用途 |
|---|---|
| `platforms/reference/embedded/riscv-virt/` | 分层 machine/board/soc 的 RISC-V virt 示例 |
| `platforms/reference/server/riscv-virt-advanced/` | 进阶 RISC-V 配置 |
| `platforms/reference/embedded/canmv-k230/` | K230 SoC/manifest 与 profile 示例 |
| `platforms/reference/embedded/c908-full/` | 大核/多核 C908 示例 |
| `platforms/reference/embedded/visionfive2/` | VisionFive2 分层示例 |
| `platforms/reference/hetero/arm-riscv-gpgpu/` | Arm + RISC-V + GPGPU 异构拓扑示例 |
| `platforms/reference/server/dc2-ap-scp/` | Arm AP + RISC-V SCP、BootSequencer、SMMU/ITS test double、composite NPU |
| `platforms/reference/embedded/em2-mcu-soc/` | SoC + MCU 子域、FabricPort/QoS 声明、identity DMA port |
| `platforms/reference/server/dc3-cxl/` | Host + CXL memory/device + ExternalDomain 声明与 loopback test double |
| `platforms/reference/server/chiplet-d2d/` | 双域 chiplet d2d 声明与 loopback test double |

参考 manifest 的 README 给出各自的检查命令；不是所有参考拓扑都在当前版本
作为完整整机启动，具体能力与阶段状态以
`rhetsim-dev-platform:docs/status/roadmap.md` 和
`rhetsim-dev-platform:docs/status/coverage.md` 为准。

## 5. 测试与调试入口

- 测试/CI 前端使用 `rhetsim-test`，与用户 CLI 共享同一套控制/执行内核；
  例如：

```bash
rhetsim-test run ./manifest.toml --batch \
  --report-json out/report.json --report-md out/report.md
```

- 退出码：`0` 成功、`1` 运行/启动失败、`2` usage、`3` skip/partial；
- 逐组件开发与 conformance 见
  [`component-dev-guide.zh-CN.md`](./component-dev-guide.zh-CN.md)；
- quick mode、DTB 来源、x86 KVM 与异构 endpoint 选项见
  [`quick-mode.zh-CN.md`](./quick-mode.zh-CN.md)。

## 6. 文档与状态去向

- 架构/契约：[`../architecture/overview.md`](../architecture/overview.md)
- 子系统设计：[`../design/`](../design/)
- 组件开发：[`component-dev-guide.zh-CN.md`](./component-dev-guide.zh-CN.md)
- 快速模式与 CLI：[`quick-mode.zh-CN.md`](./quick-mode.zh-CN.md)
- 计划、live 状态、覆盖矩阵和实现收口记录：
  `rhetsim-dev-platform:docs/README.md`
