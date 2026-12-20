> [English](./README.md)

---

# RhetSim

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.78%2B-orange.svg)](./Cargo.toml)
[![CI](https://github.com/hetworld/rhetsim/actions/workflows/ci.yml/badge.svg?branch=dev)](https://github.com/hetworld/rhetsim/actions/workflows/ci.yml)

RhetSim 是一个用 Rust 编写的开源异构硬件仿真框架。通过声明式 Manifest 系统、可插拔执行后端以及 QEMU 兼容接口层，实现多 ISA 混合平台仿真。

## 核心特性

- **异构多 ISA** — 在同一平台中并行仿真 ARM、RISC-V、x86 处理器核心
- **声明式平台描述** — 用 JSON/TOML Manifest 文件定义完整硬件拓扑，替换组件无需修改代码
- **可插拔执行后端** — 当前提供 Functional 解释器、Cranelift JIT、可选 MTTCG 与 KVM 加速；Timing/RTL 协仿真接口在路线图中
- **八种总线类型** — Memory、IRQ、PCIe、Sync、Data、Reset、Power、Interconnect 总线均为一等公民
- **QEMU 风格接口** — 兼容 QEMU 命令行，并提供最小本地 QMP 兼容前端；尚不能直接替换 libvirt/virt-manager
- **开放可扩展** — 组件 crate 自注册，新增硬件模型无需改动框架核心

## 当前状态

`dev` 分支由 [rhetsim-dev-platform](https://github.com/hetworld/rhetsim-dev-platform)
端到端验证：

- **RISC-V** — OpenSBI + Linux 在解释器或 JIT 下支持 1、2、4、8 hart 启动；
  4/8 hart 配置使用可选 MTTCG 与分频虚拟时钟。CPU 配置档覆盖
  `rhetsim-rv64imac`、`rhetsim-rv64-advanced`、SiFive U74 和玄铁 C908，
  并支持 SoC/Board/Machine 分层 manifest。
- **x86-64** — KVM 后端可启动 Linux bzImage 或扁平负载，带 ACPI、PCIe root
  complex 与现代 virtio-pci（blk、net、console、rng）、MSI-X/INTx、
  raw/qcow2 磁盘和 socket/TAP 网络。
- **异构 SoC** — PCIe endpoint（`1af4:5256`）内嵌 4-hart RISC-V SoC，可运行
  自带 OpenSBI/Linux，并通过内层 Linux 数据面提供 virtio-blk。virtio-iommu +
  ACPI VIOT 提供 IOVA 翻译，宿主 Linux 可通过 vDPA（`vp_vdpa` +
  `virtio_vdpa`）驱动该 function。内层 UART 接受宿主键盘输入。
- **GPGPU** — 功能级 SIMT 原型可通过 MMIO/VRAM 执行 RV64I kernel，并通过
  单元/运行时测试。PCIe 端到端集成和 GPU 软件栈尚未实现。

## 快速上手

**环境要求**

```bash
# Rust toolchain 1.78 或更高版本
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup update stable
```

**构建**

```bash
git clone https://github.com/hetworld/rhetsim.git
cd rhetsim
cargo build --workspace
```

**启动 RISC-V Linux**

安装 RISC-V 交叉编译工具链：

```bash
# Ubuntu/Debian
sudo apt install gcc-riscv64-linux-gnu

# Arch Linux
sudo pacman -S riscv64-linux-gnu-gcc
```

编译 OpenSBI 固件：

```bash
git clone https://github.com/riscv-software-src/opensbi.git ../opensbi
cd ../opensbi
make CROSS_COMPILE=riscv64-linux-gnu- PLATFORM=generic FW_JUMP_ADDR=0x80200000
cd -
```

编译 Linux 内核（参考配置由 rhetsim-dev-platform 维护在
`env/configs/linux/rv64imac_defconfig`）：

```bash
git clone --depth 1 --branch v6.1 https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git ../linux-6.1
cd ../linux-6.1
cp /path/to/rhetsim-dev-platform/env/configs/linux/rv64imac_defconfig .config
make ARCH=riscv CROSS_COMPILE=riscv64-linux-gnu- -j$(nproc)
cd -
```

设备树文件（`riscv-virt*.dtb`）已包含在仓库中。

启动模拟器：

```bash
# 快速启动 — 默认使用 ../opensbi 和 ../linux-6.1
./run.sh

# 或显式指定路径
./run.sh --firmware /path/to/fw_jump.bin --kernel /path/to/Image

# 非交互批处理模式
./run.sh --batch --steps 100000000
```

也可以通过环境变量覆盖默认路径：

```bash
RHETSIM_FIRMWARE=/path/to/fw_jump.bin RHETSIM_KERNEL=/path/to/Image ./run.sh
```

**场景 / manifest 运行主路径**

`rhetsim` 是统一 CLI 入口，可直接运行场景或 manifest：

```bash
rhetsim run ./manifest.toml
rhetsim run demo                        # ./scenarios/demo.toml 或 $RHETSIM_SCENARIOS/demo.toml
rhetsim run ./scenario.toml --dry-run   # 只校验并打印 boot plan
```

- 场景文件就是普通 manifest TOML（flat、layered 或 expanded v2），可附带
  可选 `[scenario]` 表，保存 demo 元数据（`description`、`markers`）和默认
  运行参数：

  ```toml
  [scenario]
  schema_version = 1
  description = "demo scenario"

  [scenario.run]
  run_time_ns = 1000000
  quantum_ns = 100000
  ```

- 在终端上 `run` 默认交互执行；管道/CI 默认 batch。可用 `--batch` 或
  `--monitor stdio` 显式覆盖。终端的 Platform 会话默认启用 stdio 用户
  monitor（`status`、`list`、`run`、`stop`、`shutdown`、`console`、
  `evidence`、`logs`、`help`）；`Ctrl-A c` 在 guest 控制台与 monitor 间切换，
  `--dev-monitor unix:<path>` 暴露开发者 socket。FirmwareBoot manifest 保持
  原有的交互 guest 控制台和 batch 行为。
- `--dry-run` 只解析/校验运行来源并打印 boot plan，不执行 guest。

**快速模式（QEMU 风格）**

最常见的“启动一个 Linux 镜像”场景可以直接用 QEMU 风格参数，CLI 会从 manifest 生成匹配的 DTB：

```bash
rhetsim -machine virt -cpu rv64imac -m 64M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0 earlycon=sbi" -nographic
```

- `-machine` 预设：`virt`（默认，`rhetsim-rv64imac`）、`advanced`、`k230`（C908）、
  `visionfive2`（U74）。
- `-cpu`、`-m`、`-smp` 覆盖预设；`-smp` 需要与内核的 `CONFIG_NR_CPUS` 一致
  （仓库提供的内核启动 2 个 hart）。
- DTB 由 manifest 生成。`--print-dtb` 查看 DTS，`--dtb-out <path>` 写出，
  `-dtb <path>` 使用外部 DTB；`-append` 会 patch 其 `/chosen/bootargs`。
- `--print-manifest` 输出扁平 TOML，便于过渡到 manifest/拓扑模式。
  Manifest 模式不变：`rhetsim <manifest.toml> [options]`。
- `-nographic` 当前等价于 `--batch`（非交互 UART 输出），与 QEMU 仅关闭图形
  显示的语义不同；脚本和 CI 的规范非交互参数是 `--batch`。详见
  [docs/guides/quick-mode.zh-CN.md](./docs/guides/quick-mode.zh-CN.md)。
- `rhetsim --help` 显示用户选项，`--help-all` 包含开发者/测试开关，
  `--help <topic>` 只显示一个分组。`--version` 输出版本、构建 commit 和模拟器
  pin；`--list-machines` 列出快速机器及别名、默认 CPU 和描述。help/version
  输出到 stdout；用法错误退出码 2，运行失败退出码 1。

x86-64 客户机改用 KVM 后端：

```bash
rhetsim -machine x86-kvm -kernel vmlinuz -initrd initramfs.cpio \
  -m 512M -smp 2 --boot-timeout 30 \
  -append "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr" \
  -nographic
```

`-machine x86-kvm` 需要 x86_64 宿主机和 `/dev/kvm`；支持 Linux bzImage 以及
扁平 real/protected/long 模式负载，并建模 ACPI、PCIe root complex 和
virtio-pci 设备。详见 [docs/guides/quick-mode.zh-CN.md](./docs/guides/quick-mode.zh-CN.md)。

**CPU 配置档**

RISC-V CPU 单元通过平台 manifest 的 `cpu_type` 选择配置档：

| `cpu_type` | 扩展 | 用途 |
|---|---|---|
| `rhetsim-rv64imac`（默认） | I/M/A/C + S/U + Zicsr/Zifencei/Sstc | 稳定 Linux 档；匹配 `rv64imac` 内核与 lp64 软浮点用户态 |
| `rhetsim-rv64-advanced` | 全部已实现的标准扩展（含 F/D） | 完整标准档；随新扩展实现而增长 |
| `sifive-u74` | RV64GC + Zba/Zbb + Sscofpmf | SiFive U74 对齐 |
| `thead-c908` | RV64GC + B、CMO/vmem、Sstc、Sscofpmf | 玄铁 C908 基础档 |
| `thead-c908-full` | C908 + Smepmp + XThead 厂商扩展 | 玄铁 C908 完整档 |
| `thead-c908-v` | C908 完整档 + RVV 1.0（128 位） | K230 大核；向量子集，未支持编码 trap |

参考机器位于 `platforms/cpu/embedded/`（`riscv-virt`、`canmv-k230`、
`visionfive2`）和 `platforms/cpu/server/`（`riscv-virt-advanced`、`x86-kvm`）；
`k230` 机器预设使用 `embedded/c908-full/`。设备项目的 board/SoC 层位于
`platforms/device/`（GPGPU 的 `hetero`）；`x86-kvm-gpgpu` 这类主机 machine
组合放在 dev-platform 实例中。每个分层机器目录在 `soc/` 下保存对应的 SoC 配置档；
`dc2-ap-scp`、`dc3-cxl`、`chiplet-d2d`、`em2-mcu-soc` 四个仅声明
manifest 已移至 `tests/fixtures/manifests/` 作为校验夹具（只校验与列出，
不作为完整机器启动）。
`rhetsim-rv64-advanced` 声明了 F/D，但参考内核配置设置 `CONFIG_FPU=n`；要运行
浮点代码，需在内核中启用 FPU 并使用 lp64d 用户态。

**分层拓扑**

扁平 manifest 继续可用，machine 目录也可以组合 board（board 内含 SoC）和
启动描述：

```toml
# platforms/cpu/embedded/riscv-virt/machine.toml
name = "riscv-virt"
board = "board.toml"

[boot]
dtb = "soc/riscv-virt.dtb"
```

`board.toml` 通过 `soc = "soc/riscv-virt.toml"` 指定它包含的 SoC；加载器把
machine、board、SoC 三层合并成同一个扁平 manifest，并校验重复 ID、悬空总线
引用、地址重叠、SoC CPU 配置档以及 DTB 的 `riscv,isa`。分层参考机器位于
`platforms/cpu/{embedded,server}/<machine>/`，每个分层机器有自己的
board 和 `soc/` 目录；`platforms/device/<project>/` 下的设备项目只声明
board 和 `soc/` 层，不含 machine 层。可用 `rhetsim <machine.toml> --flatten` 生成扁平
manifest；schema v2 域参考 manifest 见
[`platforms/README.md`](./platforms/README.md)。

**异构 RISC-V PCIe endpoint**

x86 KVM 机器可以挂载一个内嵌 4-hart RISC-V SoC 的 PCIe endpoint
（`1af4:5256`）。准备好内层 OS bundle 后，endpoint 内会启动
OpenSBI/Linux，并把 virtio-blk function 暴露给外层 x86 Linux：

```bash
rhetsim -machine x86-kvm -kernel vmlinuz -initrd rootfs.cpio \
  -m 512M -smp 2 --riscv-soc --inner-os /path/to/m5d-bundle \
  --riscv-soc-virtio-inner --riscv-soc-iommu \
  --inner-uart-log inner-uart.log --inner-uart-input inner-uart.in \
  -nographic
```

| 选项 | 说明 |
|------|------|
| `--riscv-soc` | 挂载带 4-hart RISC-V SoC 的异构 PCIe endpoint |
| `--inner-os <dir>` | 启动内层 OpenSBI/Linux bundle（`fw_jump.bin`、`Image`、`inner.dtb`、`initramfs.cpio`） |
| `--inner-uart-log <path>` | 内层 SoC UART 写入文件（默认 stdout） |
| `--inner-uart-input <fifo>` | 把宿主键盘字节送入内层 UART（需要 `--inner-os`） |
| `--riscv-soc-virtio-blk` | 挂载由 SoC SRAM 支撑的 endpoint virtio-blk function |
| `--riscv-soc-virtio-inner` | 由内层 Linux 服务执行 endpoint 块 I/O |
| `--riscv-soc-iommu` | 挂载 virtio-iommu + ACPI VIOT 并翻译 endpoint DMA |
| `--riscv-soc-vdpa` | 把 endpoint 交给宿主 Linux vDPA（隐含 inner + iommu） |

当 `--inner-uart-input` 指向宿主写入的 FIFO 时，内层控制台可直接交互；
`--inner-uart-log` 同步其输出。manifest 模式使用对应的 `riscv_soc`、
`riscv_soc_inner_os`、`riscv_soc_inner_uart_log`、
`riscv_soc_inner_uart_input`、`riscv_soc_virtio_blk`、
`riscv_soc_virtio_inner`、`riscv_soc_iommu` 和 `riscv_soc_vdpa` 键。
约束与 vDPA 配置见 [docs/guides/quick-mode.zh-CN.md](./docs/guides/quick-mode.zh-CN.md)。

CLI 选项：

| 选项 | 说明 |
|------|------|
| `--batch` | 规范非交互模式（UART 输出到 stdout） |
| `--steps <n>` | 非交互固件启动的最大指令步数（默认 100000000） |
| `--run-time <ns>` | Platform/manifest 模拟预算（纳秒；别名 `--time`；默认 10000，x86 bzImage 为 10000000000） |
| `--quantum <ns>` | 调度器/monitor 时间片（纳秒；默认 1000000，x86 bzImage 为 100000000） |
| `--boot-timeout <s>` | x86 KVM 启动时限（秒；换算为 `--run-time`） |
| `--dry-run` | 校验 `rhetsim run` 来源并打印 boot plan |
| `--help`、`--help-all [topic]` | 用户帮助，或包含开发者/测试开关的全部帮助 |
| `--version` | 版本、构建 commit 和模拟器 pin |
| `--list-machines [--json]` | 列出快速机器（别名、默认 CPU、描述） |
| `--firmware <path>` | 覆盖固件路径 |
| `--kernel <path>` | 覆盖内核镜像路径 |
| `--dtb <path>` | 覆盖设备树路径 |
| `--uart-log <path>` | UART 输出写入文件，而不是 stdout |
| `--log-level <level>` | 模拟器日志级别：`error`、`warn`、`info`（默认）、`debug`、`trace` |
| `--log-file <path>` | 模拟器日志写入文件（默认 stderr） |
| `--trace <items>` | 执行 trace 分类：`exec,cpu,jit,int,plic,clint,uart,loader,all` |
| `--trace-file <path>` | 执行 trace 写入文件（默认 stderr） |
| `--list-units` | 列出可用的硬件单元类型 |

ELF 和 raw binary 格式自动检测。ELF 文件按 PT_LOAD 段加载，入口点自动提取。

时间预算按执行路径使用明确的单位和默认值：`--steps <n>` 限制非交互固件启动
（指令条数，默认 `100000000`）；Platform 运行使用 `--run-time <ns>`（别名
`--time`，默认 `10000` ns = 10 µs，x86 Linux bzImage manifest 为
`10000000000` ns = 10 s）和 `--quantum <ns>`（默认 `1000000` ns = 1 ms，
x86 bzImage 为 `100000000` ns = 100 ms）；x86 KVM 运行可传
`--boot-timeout <s>`，按秒换算为 `--run-time`。场景 `[scenario.run]` 提供
默认值，CLI 参数优先；交互式 monitor 未显式设置时不限制时间。详见
[docs/guides/quick-mode.zh-CN.md](./docs/guides/quick-mode.zh-CN.md#时间预算与退出码)。

退出码：`0` 成功，`1` 运行/启动失败，`2` 用法/参数错误。错误输出到 stderr，
并带有 `rhetsim: error:` 前缀。

**测试前端（`rhetsim-test`）**

`rhetsim-test` 二进制（`tools/rhetsim-test`）与 `rhetsim` 共用同一个
frontend 库和选项表，不进入 SDK release 资产。测试专用选项只在
`rhetsim-test` 暴露，`rhetsim` 会拒绝。

```bash
rhetsim-test run ./manifest.toml --batch \
  --report-json out/report.json --report-md out/report.md
```

`--report-json <path>`（别名 `--report`）与 `--report-md <path>` 输出带
FNV-1a64 digest 的确定性报告（不含绝对路径或宿主时间戳）。测试退出码：`0`
pass，`1` fail/runtime，`2` usage，`3` 保留给 skip/partial。
`rhetsim-test --help` 默认包含 test hooks。详见
[docs/guides/quick-mode.zh-CN.md](./docs/guides/quick-mode.zh-CN.md#测试前端rhetsim-test)。

### 输出通道

输出分为三条独立通道，与 QEMU 的模型一致：

| 通道 | 内容 | 去向 |
|------|------|------|
| Guest 控制台 | OpenSBI / Linux 的 UART 输出 | stdout，或 `--uart-log <path>` |
| 模拟器日志 | Boot layout、进度、警告、错误 | stderr，或 `--log-file <path>` |
| 执行 trace | 指令、trap、PLIC/CLINT/UART 事件 | 默认关闭；`--trace` + `--trace-file` |

```bash
# 指令 trace 写文件，Linux 控制台仍然留在终端
./run.sh --batch --trace exec,int --trace-file trace.log

# 更详细的模拟器日志
./run.sh --log-level debug
```

`--trace exec` 和 `--trace cpu` 会关闭 JIT，让每条指令都经过解释器，保证逐指令 trace，但速度会明显变慢；只想观察 JIT basic block 时用 `--trace jit`。

## 文档

模拟器文档位于 [`docs/`](./docs/INDEX.zh-CN.md)：架构与核心契约在 `docs/architecture/`，子系统设计决策在 `docs/design/`，开发与使用指南在 `docs/guides/`；早期设计稿归档在 `docs/archive/legacy/`。

| 类别 | 文档 |
|---|---|
| 架构总览 | [`docs/architecture/overview.md`](./docs/architecture/overview.md) |
| 分层与依赖 | [`docs/architecture/layering.md`](./docs/architecture/layering.md) |
| Domain/ExecutionScope/Boundary 契约 | [`docs/architecture/domain-execution-boundary-contract.md`](./docs/architecture/domain-execution-boundary-contract.md) |
| 组件/IP 模型与 ABI | [`docs/architecture/ip-model.md`](./docs/architecture/ip-model.md)、[`docs/architecture/component-kit-abi.md`](./docs/architecture/component-kit-abi.md) |
| 子系统设计 | [`docs/design/`](./docs/design/) |
| 指南（含 quick mode） | [`docs/guides/`](./docs/guides/) |
| 计划、live 状态、收口与历史 | `rhetsim-dev-platform:docs/README.md` |

## 工程结构

```
rhetsim/
├── foundation/              # 稳定契约与可复用机制
│   ├── rhetsim-core/        # trait 与抽象，零业务依赖
│   ├── rhetsim-kit/         # 组件模型、boundary、scope、power
│   ├── rhetsim-kit-macros/
│   ├── rhetsim-fdt/         # FDT 树、DTS 打印与 /chosen patch
│   ├── rhetsim-tcg/         # TCG 引擎：前后端 trait、TB cache
│   ├── rhetsim-acpi/        # 通用 ACPI 表容器
│   ├── rhetsim-pci/         # PCI/PCIe 契约与 root-complex 支持
│   ├── rhetsim-virtio-api/  # virtio backend/host/IOMMU 契约
│   ├── rhetsim-riscv-isa/   # 共享 RV64 指令解码器（架构专用）
│   ├── rhetsim-plugin-abi/  # 插件 C ABI v1 头文件/类型
│   ├── rhetsim-plugin-host/ # dlopen 插件 loader 与 host 适配
│   └── rhetsim-plugin/      # Rust 插件作者 SDK
├── simulator/               # 模拟器产品机制
│   ├── rhetsim-manifest/    # 声明式平台描述、expander、validator
│   ├── rhetsim-realizer/    # Realizer/Platform、boot 准备、DTB/电源运行时
│   ├── rhetsim-runtime/     # 调度器、UnitThread、SimClock、BootSequencer
│   ├── rhetsim-hotplug/     # 热插拔控制器、slot 与生命周期
│   ├── rhetsim-dtb/         # 通用 DTB 容器（DtbWriter/DtbOverlay）
│   ├── rhetsim-control/     # Request/MachineProvider/execute/Session
│   ├── rhetsim-ip/          # 本地 IP 包、库与 conformance 门禁
│   ├── rhetsim-component-conformance/ # 组件 conformance harness
│   └── rhetsim-qemu-adapter/ # QMP 消息类型（本地前端在 entry/rhetsim-cli）
├── components/              # 硬件组件库
│   ├── cpu/                 # ARM、RISC-V、x86 KVM
│   ├── intc/                # GICv3、PLIC、CLINT
│   ├── memory/              # DRAM、SRAM、GDDR
│   ├── bus/                 # PCIe host bridge / ECAM
│   ├── io/                  # UART、DMA、Mailbox、I2C、媒体辅助
│   ├── virtio/              # virtio 传输层
│   ├── char/ net/ storage/  # virtio-console/rng、virtio-net/blk、磁盘镜像
│   ├── misc/                # composite 加速器、hotplug endpoint、K230/SiFive 辅助
│   └── accel/               # AI2D、DPU、GPGPU、KPU、NPU 与性能模型
├── entry/                   # 产品入口
│   ├── rhetsim-cli/         # CLI 入口（rhetsim）
│   └── rhetsim-builtin/     # 内置组件注册表
├── tests/                   # 单元/集成测试与 fixtures（rhetsim-tests）
├── platforms/               # 参考平台（cpu/device）
├── templates/               # 组件与插件作者模板
├── tools/                   # 测试前端、KPU VM runner 与调试接口（rhetsim-test、rhetsim-kpu-vm-run、rhetsim-dbg）
└── docs/                    # 技术文档
```

这里的 `tools/` 是调试与测试前端；dev-platform 仓库的 `tools/` 则是可选的
维护工具。

## 参与贡献

> 🚧 贡献指南建设中，详见 [CONTRIBUTING.md](./CONTRIBUTING.md)。

欢迎提交 issue、参与讨论和发起 pull request。项目遵循标准 Rust 规范，通过 `cargo fmt`、`cargo clippy` 和 `cargo deny` 强制执行。

## 开源协议

RhetSim 采用 [Apache License 2.0](./LICENSE) 开源协议。
