# 快速模式与 DTB 生成

`rhetsim` 有两个入口，共用同一套 manifest、校验和启动路径：

- **Manifest 模式** — `rhetsim <manifest.toml> [options]`，加载扁平
  manifest 或 SoC/Board/Machine 分层组合。
- **快速模式** — 用 QEMU 风格参数选择 `rhetsim-control` 中的
  `MachineProvider` 预设、对 manifest 应用覆盖、生成/patch 匹配 DTB，并走同一
  条 `execute` 路径启动。

## 用法

```bash
rhetsim -machine virt -cpu virt -m 64M -smp 2 \
  -bios fw_jump.bin -kernel Image -initrd initramfs.cpio \
  -append "console=ttyS0 earlycon=sbi" -nographic --steps 200000000
```

| 参数 | 含义 |
|---|---|
| `--arch <riscv64\|x86_64>` | 未指定 `-machine` 时必填；选择架构默认 machine（`riscv64` → `riscv-virt`，`x86_64` → `x86-kvm`） |
| `-machine <virt\|advanced\|canmv-k230\|visionfive2\|x86-kvm>` | 预设；未指定 `--arch` 时必填 |
| `-cpu <profile>` | CPU 配置档；覆盖预设 |
| `-m <size>` | DRAM 大小（`64M`、`128M`、`1G`…；默认 64M） |
| `-smp <n>[,sockets=<n>]` | hart 数量（默认 2）；`sockets=S` 生成 S 个 socket 的 cpu-map |
| `-bios`、`-firmware` | OpenSBI/固件镜像 |
| `-kernel`、`-initrd` | Linux 镜像和 initrd |
| `-dtb <path>` | 外部 DTB（默认：machine 参考 DTB；拓扑覆盖时生成） |
| `-append <args>` | 内核命令行 |
| `-nographic` | 非交互 UART 输出 |
| `--dtb-out <path>` | 写出生成（或 patch 后）的 DTB |
| `--print-dtb` | 打印 DTS 后退出 |
| `--print-manifest` | 打印扁平 manifest 后退出 |

已有的运行时参数（`--steps`、`--run-time`、`--quantum`、`--uart-log`、
`--no-jit`、`--trace`、`--log-level` 等）保持不变。

### 非交互模式与 `-nographic`

RhetSim 的 `-nographic` 当前与 `--batch` 等价：选择非交互执行并把客户机
UART 输出写到 stdout。这与 QEMU 不同：QEMU 的 `-nographic` 只关闭图形显示，
串口仍可能保持交互。为不破坏已有脚本，RhetSim 保留历史语义；脚本和 CI
应把 `--batch` 作为规范的非交互参数。

### 发现与版本

`rhetsim --help` 按主题打印用户选项；`--help-all` 额外包含开发者选项和
测试开关；`--help <topic>` 只显示一个分组（`general`、`boot`、`devices`、
`debug`、`fidelity`、`platform`、`x86`、`test`、`inspection`；开发者分组
`test`、`inspection` 需配合 `--help-all`）。
`--list-machines` 从 machine-provider registry 列出快速机器（名称、别名、
默认 CPU、描述），并支持 `--json`。`--version` 打印 CLI 版本、构建 commit 和
模拟器 pin。help/version 输出到 stdout 并退出 0；用法/参数错误输出到 stderr
并退出 2；运行/启动失败退出 1。

### 时间预算与退出码

时间预算参数按执行路径区分，单位明确：

| 参数 | 单位 | 默认值 | 生效路径 |
|---|---|---|---|
| `--steps <n>` | 指令条数 | `100000000` | 非交互的固件启动（`-bios`/`[boot] firmware`）；交互式固件启动不限制步数。Platform/manifest 运行忽略该参数。 |
| `--boot-timeout <s>` | 秒 | 跟随 `--run-time` | 仅限 x86 KVM 平台运行；换算为 `--run-time` 预算，不能与 `--run-time` 同时使用。 |
| `--run-time <ns>`（别名 `--time`） | 纳秒 | manifest/Platform 运行 `10000`（10 µs）；x86 KVM manifest（含 flat payload 与 Linux bzImage）`10000000000`（10 s） | Platform/manifest 调度器预算。`[scenario.run] run_time_ns` 可提供场景默认值，CLI 参数优先。交互式 monitor 未显式设置时不限制时间。固件启动忽略该参数。 |
| `--quantum <ns>` | 纳秒 | `1000000`（1 ms）；x86 Linux bzImage manifest 为 `100000000`（100 ms） | 调度器/monitor 时间片。`[scenario.run] quantum_ns` 可提供场景默认值，CLI 参数优先。 |

manifest/Platform 默认值 `10000` ns（10 µs）为兼容性保留；需要更长运行时间时
请传入 `--run-time`（或使用场景默认值）。

`rhetsim` 的退出码保持稳定：

| 退出码 | 含义 |
|---:|---|
| `0` | 成功 |
| `1` | 运行或启动失败 |
| `2` | 用法或参数错误 |

运行时错误和用法错误都输出到 stderr，并带有 `rhetsim: error:` 前缀。

## 运行主路径与场景

统一入口 `rhetsim` 提供运行主路径：

```bash
rhetsim run ./manifest.toml
rhetsim run demo --dry-run
rhetsim run ./demo.toml --monitor stdio
```

场景文件就是普通 manifest TOML（flat、layered 或 expanded v2），可附带
可选 `[scenario]` 表：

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

`[scenario.run]` 提供默认运行参数，CLI 参数优先覆盖。裸场景名会在
`$RHETSIM_SCENARIOS`（冒号分隔目录）、`./scenarios/<name>.toml` 和
`./<name>.toml` 中查找；也可以直接传路径。

`run` 按终端选择默认行为：TTY 进入交互（Platform manifest 启动 stdio
用户 monitor，firmware boot 使用原有交互 guest 控制台），管道/CI 进入
batch。可用 `--batch`、`--monitor stdio` 或 `--dev-monitor unix:<path>`
显式覆盖。`--dry-run` 只校验来源并打印 boot plan。

stdio 用户 monitor 提供 `status`、`list`、`run`、`stop`、`shutdown`、
`console`、`evidence`、`logs`、`help` 命令。`Ctrl-A c` 在 guest 控制台和
monitor 间切换；有 guest 控制台时，`console` 命令从 monitor 切到 guest
控制台。

## 测试前端（`rhetsim-test`）

`rhetsim-test` 由 `tools/rhetsim-test` 构建，与 `rhetsim` 共用同一个
frontend 库和选项表，不进入 SDK release 资产。测试专用选项只在
`rhetsim-test` 暴露，`rhetsim` 会拒绝；测试二进制提供确定性报告：

```bash
rhetsim-test run ./manifest.toml --batch \
  --report-json out/report.json --report-md out/report.md
```

- `--report-json <path>`（别名 `--report`）写出确定性 JSON 报告；
  `--report-md <path>` 写出 Markdown 摘要。
- 报告只包含执行元数据（`report`、`schema_version`、`manifest`、`source`、
  `route`、`checker`、`status`、`exit_code`、`executed`、`run_time_ns`、
  `quantum_ns`），以及去掉 digest 字段后的紧凑规范 JSON 的 FNV-1a64
  digest（不含绝对路径或宿主时间戳）。
- 测试前端退出码：`0` pass，`1` fail/runtime，`2` usage，`3` 保留给
  skip/partial。
- `rhetsim-test --help` 默认显示适用于它的选项（含 test hooks）；
  `--help-all` 仍可用。
- 用法错误不写报告；运行时失败在可能时写出 `failed` 报告；报告写入失败
  退出 `1`。

## 设备树来源

1. **machine 参考 DTB（预设默认）** — 每个 quick machine 内嵌其参考
   machine manifest 配置的同一份 DTB。没有 CPU/内存/SMP 覆盖时直接使用
   该 DTB；启动时平台 patch `/chosen`，并以 overlay 补齐组件描述而板级树
   中缺失的节点，不覆盖已有板级属性。
2. **生成（有拓扑覆盖或 machine 无参考 DTB）** — `rhetsim-realizer::system_desc`
   从 manifest 组装设备树：先添加通用 root、`/memory` 和 `/chosen` 节点，
   再调用各组件 class 的 `SystemDescriber` 贡献 `/cpus`、`/soc`（CLINT、
   PLIC、UART 使用 manifest 的 IRQ 与 reg-shift）和 console 属性。
   `-cpu`、`-m`、`-smp` 修改 manifest，因此设备树不会和硬件模型脱节。
3. **外部（`-dtb`）** — 作为基础设备树使用。快速模式会与 manifest 对齐校验：
   CPU 数量对配置的 CPU、内存大小对配置的 DRAM、使用 `-initrd` 时要求存在
   `/chosen/linux,initrd-start/end`。启动时平台 patch `/chosen`（含
   `-append`）、应用显式内存覆盖，并通过 `DtbOverlay` 补齐缺失的组件描述
   节点（不覆盖已有板级属性）。
4. **内嵌在固件/内核** — 计划中。用 `FW_FDT_PATH` 构建的 OpenSBI，或带
   built-in/appended DTB 的内核，将优先于生成/外部设备树。

优先级：外部 `-dtb` > machine 参考 DTB > 生成。

## 生成的节点

| 节点 | 来源 |
|---|---|
| `/cpus/cpu@N` | `rhetsim-cpu-riscv` describer：每个 CPU 一个；`riscv,isa` 来自 CPU 配置档 |
| `/cpus/cpu-map` | `rhetsim-cpu-riscv` describer：CPU 单元声明 socket 时生成 socketN/cluster0/coreN；否则不生成 |
| `/memory@base` | 平台通用内存节点：manifest 中 `rhetsim-mem-dram` 的 base/size |
| `/soc/clint@base` | `rhetsim-intc-clint` describer：每 hart 的软件/定时器中断 |
| `/soc/interrupt-controller@base` | `rhetsim-intc-plic` describer：M/S context |
| `/soc/serial@base` | `rhetsim-io-uart` describer：IRQ/target 来自 manifest（reg-shift 来自 config） |
| `/chosen` | 平台通用骨架（bootargs、initrd 占位）与 console describer（`stdout-path`） |

`--print-dtb` 查看生成的 DTS；`--dtb-out` 写出 DTB，配合
`--print-manifest` 输出的扁平 manifest 即可在 manifest 模式下启动。

## CPU socket 分组

manifest 模式下，`rhetsim-cpu-riscv` 单元可以在 `[units.config]` 里声明
`socket = <id>`。要求所有 CPU 都声明或者都不声明，id 从 0 开始连续。声明后
`rhetsim-cpu-riscv` 的 describer 会生成标准的 `/cpus/cpu-map`：

- 多 socket → `cpu-map/socketN/cluster0/coreN`，每个 core 的 `cpu` 属性指向
  对应 `cpu@N` 的 phandle；
- 单 socket → `cpu-map/cluster0/coreN`（binding 约定的单 socket 形式）；
- 完全没有 `socket` → 不生成 `cpu-map`，Linux 保持扁平 fallback 拓扑。

Linux 会把该层级映射为 `physical_package_id`（socket）、`cluster_id` 和
`core_id`；设备树 binding 没有 die 层级。快速模式用
`-smp <n>,sockets=<n>` 暴露同样的布局（n 必须能被 sockets 整除），并按连续
区间把 CPU 分配到 socket。目前只建模 socket 分组，`cores=` 和 `threads=`
会被拒绝。manifest 模式显式传入 `-dtb` 时使用该设备树；要带上 cpu-map 需要
用同一 manifest 重新生成 DTB（`--dtb-out`）。

## x86 KVM 模式

`-machine x86-kvm` 在 `/dev/kvm` 上运行 x86 客户机（仅 x86_64 宿主机）。
`-kernel` 既接受扁平镜像，也接受 Linux bzImage；bzImage 走 32 位启动协议，
使用内核内 irqchip/PIT 和最小 ACPI 表。

```bash
# 2 vCPU Linux bzImage，带 ACPI 和 initramfs
rhetsim -machine x86-kvm -kernel vmlinuz -initrd initramfs.cpio \
  -m 512M -smp 2 --boot-timeout 30 \
  -append "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr" \
  -nographic

# 扁平实模式负载
rhetsim -machine x86-kvm -kernel payload.bin --mode real16 -nographic
```

- 扁平负载：`--mode real16|protected32|long64`、`--load-addr`、`--entry`、
  `--stack`。
- bzImage：`-smp 1..64`、`-initrd`、`-append`；默认启用 ACPI，通过内核内
  irqchip 和 PIT 启动。
- `--boot-timeout <秒>` 限制 x86 KVM 启动时长，换算为 Platform 的
  `--run-time` 预算（不能与 `--run-time` 同时使用）；未指定时 bzImage 使用
  10 s 的 `--run-time` 默认值。通过 ACPI S5 关机的客户机会提前结束。
- `--max-reboots <n>` 在 ACPI reset 时重建 VM 并最多重启 N 次（默认 0 表示
  结束运行）；console 输入队列和 UART 日志跨重启保留，磁盘镜像会重新打开。
- `--virtio-blk <镜像>` 通过现代 virtio-pci 挂载 raw 或 qcow2 磁盘镜像；
  可重复该参数挂载多块磁盘。raw 镜像就地写入（非空、大小为 512 字节的整数倍）；qcow2 镜像以只读方式打开，
  客户机写入进入同目录的 `<镜像>.cow` 覆盖层，可跨多次运行保留。ext4 rootfs
  镜像可无需 initrd 直接启动：`-append "... root=/dev/vda rw rootwait
  rootfstype=ext4 init=/init"`。`--virtio-net` 挂载 virtio-net 网卡。
  `--net-backend null`（默认）丢弃全部报文，`loopback` 把发送的帧回送到 RX
  队列，`socket-connect:HOST:PORT` / `socket-listen:HOST:PORT` 通过 TCP 交换
  32 位长度前缀的以太网帧，`tap[:NAME]` 使用 Linux TAP 设备（需要
  `CAP_NET_ADMIN`）。
- `--virtio-console` 挂载单端口 virtio-console（`/dev/hvc0`），客户机输出
  镜像到 stdout，宿主 stdin 投递到接收队列，`console=hvc0` 可直接交互。`--virtio-rng` 挂载
  基于 `/dev/urandom` 的 virtio-rng 设备；客户机需要内建或加载 virtio-rng
  驱动才能看到 `/dev/hwrng`。
- `--uart-log` 把 COM1 输出写入文件；`--max-exits` 用于扁平负载的退出上限。

manifest 模式声明一个 `rhetsim-cpu-x86` machine-core 单元，其 config 只保留
CPU 规格（`harts`）；启动资产与客户机内存放在 domain 的 `[boot]` 描述里。
COM1、CMOS/RTC、PM timer、SMI、S5、reset、fw_cfg、KVM service 和 PCI host
都是显式 ComponentClass 单元；author manifest 只声明 `rhetsim-cpu-x86` 时
expander 会为域补齐这些默认单元，reference TOML 直接声明它们。virtio 外设是
独立的 `*-pci` 组件单元，通过 IRQ bus 挂到 machine core：

```toml
name = "x86-kvm"

[boot]
route = "platform"
memory = { size = 536870912 }
kernel = "vmlinuz"          # bzImage，或扁平负载镜像
initrd = "initramfs.cpio"
append = "console=ttyS0 earlycon=uart8250,io,0x3f8,115200n8 nokaslr"
acpi = true
console = true

[[units]]
id = "cpu0"
kind = "rhetsim-cpu-x86"
backend = "kvm"

[units.config]
harts = 2

[[units]]
id = "virtio-blk0"
kind = "rhetsim-io-virtio-blk-pci"

[units.config]
host = "cpu0"
backend = "auto"            # file/auto 按 magic 区分 raw/qcow2；或 memory
path = "disk.img"

[[units]]
id = "virtio-net0"
kind = "rhetsim-io-virtio-net-pci"

[units.config]
host = "cpu0"
backend = "loopback"        # null、loopback、socket-* 或 tap[:NAME]

[[buses]]
kind = "irq"
id = "pci-irq"
[[buses.connections]]
from = "virtio-blk0"
to = "cpu0"
port = "irq"
irq = 16
[[buses.connections]]
from = "virtio-net0"
to = "cpu0"
port = "irq"
irq = 17
```

参考 machine（`platforms/cpu/server/x86-kvm` 的 machine/board/SoC 分层）
或 `x86-kvm` quick provider 生成同构的形态。其他单元 kind 还有
`rhetsim-io-virtio-console-pci`、`rhetsim-io-virtio-rng-pci` 和
`rhetsim-io-virtio-iommu-pci`；iommu 单元由其他设备的 `iommu` 配置引用。
作者 manifest 的 `iommu = "<iommu 单元>"` 糖在展开时合成显式的
`TranslationDomain` boundary 及每个引用设备的 `<unit>.dma` DmaPort；
expanded manifest 必须显式声明它们。
相对路径按 manifest 所在目录解析。KVM manifest 默认使用
`--run-time 10000000000`（10 s）；其中 bzImage manifest 同时把 quantum 设为
`100000000`（100 ms），flat payload 的 KVM host slice 按 scheduler budget 有界执行，
`VcpuFd` 与 `max_exits` 跨 slice 保持，pause 在 step 边界冻结。其他 manifest/Platform
运行保持 `--run-time 10000`（10 µs）和 `--quantum 1000000`（1 ms）默认值，除非显式覆盖。
`mode/load_addr/entry/stack` 只适用于扁平负载；`harts` 决定 bzImage 的
vCPU 数（扁平负载固定单 vCPU）。

当前模型覆盖 COM1（16550 + IRQ4）、内核内 PIC/IOAPIC/LAPIC 和 PIT（由
`rhetsim-x86-kvm-service` 单元声明）、ACPI PM timer/SMI_CMD、S5 关机以及
FADT 复位寄存器（0xCF9）；这些设备都是显式 ComponentClass 单元并经 PIO
契约挂到 KVM host。PCI host bridge 单元使用传统 0xCF8/0xCFC 配置机制和
MCFG/ECAM 窗口，挂载带 64 位 BAR 的现代
virtio-pci（MSI-X）设备：基于宿主
文件的 virtio-blk（raw 镜像就地持久化，或 qcow2 只读基镜像 + 持久化
`<镜像>.cow` 覆盖层，均支持 VIRTIO_BLK_F_FLUSH）；支持 12 字节 virtio-net
头、TX 聚合和 RX 投递的 virtio-net；TX 输出镜像到 stdout、接收宿主 stdin 的
单端口 virtio-console；以及基于 `/dev/urandom` 的 virtio-rng。网卡后端按设备选择：
`null` 丢弃报文，`loopback` 把发送帧回送到 RX 队列，`socket-*` 通过 TCP 交换长度
前缀帧，`tap[:NAME]` 桥接到 Linux TAP 接口（接口需外部配置，创建需要
`CAP_NET_ADMIN`）。socket/TAP 读线程会唤醒 vCPU，客户机空闲时也能收到 RX
报文。MSI-X 被禁用时（例如 `pci=nomsi`），virtio 设备通过 INTA# 和 ACPI
`_PRT` 回退到 INTx，设备 1–4 分别路由到 GSI 17–20。raw 镜像就地读写、
qcow2 覆盖层会持久化，`/dev/vda` 上的 ext4 rootfs
写入可跨多次运行保留。没有 PCI 热插拔或 HPET；qcow2
v2/v3 镜像（含压缩 cluster）必须未加密且不依赖 backing file。使用
`--max-reboots N` 时 ACPI reset 会重建 VM 并重新引导（最多 N 次），否则结束
本次运行。`/dev/kvm` 不可用时 x86 KVM 测试会自动跳过。

## 异构 RISC-V SoC endpoint

快速模式可以把加速器类 PCIe endpoint（`1af4:5256`）挂到 x86 KVM 机器上。
endpoint 内含 4-hart RISC-V SoC；只给 `--riscv-soc` 时暴露裸机作业接口并从
`--riscv-soc-firmware` 或 `RHETSIM_RISCV_SOC_FIRMWARE` 加载平台固件镜像，
`--inner-os <dir>` 则会从包含 `fw_jump.bin`、`Image`、`inner.dtb` 和
`initramfs.cpio` 的 bundle 中启动内层 OpenSBI/Linux。

```bash
rhetsim -machine x86-kvm -kernel vmlinuz -initrd rootfs.cpio \
  -m 512M -smp 2 --riscv-soc --inner-os /path/to/m5d-bundle \
  --riscv-soc-virtio-inner --riscv-soc-iommu \
  --inner-uart-log inner-uart.log --inner-uart-input inner-uart.in \
  -nographic
```

| 选项 | 说明 |
|---|---|
| `--riscv-soc` | 挂载带 4-hart RISC-V SoC 的 PCIe endpoint |
| `--riscv-soc-firmware <path>` | 裸机内层 SoC 固件（默认 `$RHETSIM_RISCV_SOC_FIRMWARE`） |
| `--inner-os <dir>` | 启动内层 OpenSBI/Linux bundle（需要 bzImage 负载） |
| `--inner-uart-log <path>` | 内层 SoC UART 写入文件（默认 stdout） |
| `--inner-uart-input <fifo>` | 把宿主键盘字节送入内层 UART（需要 `--inner-os`） |
| `--riscv-soc-virtio-blk` | 挂载由 SoC SRAM 支撑的 endpoint virtio-blk function |
| `--riscv-soc-virtio-inner` | 由内层 Linux 服务执行 endpoint 块 I/O（需要 `--inner-os`） |
| `--riscv-soc-iommu` | 挂载 virtio-iommu + ACPI VIOT 并翻译 endpoint DMA（需要块后端） |
| `--riscv-soc-vdpa` | 把 endpoint 交给宿主 Linux vDPA（隐含 inner + iommu，需要 `--inner-os`） |

当 `--inner-uart-input` 指向宿主写入的 FIFO 时，内层控制台可直接交互：模拟器
以非阻塞方式打开 FIFO，把每个字节送入内层 16550 接收队列。`--inner-uart-log`
同步内层 UART 输出，宿主侧 relay 可以一边显示日志一边转发键盘输入。

宿主 vDPA 流程在外层 Linux 客户机内完成：从 `virtio-pci` unbind endpoint
function，加载 `vdpa.ko`/`vp_vdpa.ko`/`virtio_vdpa.ko`，绑定 `vp-vdpa`，执行
`vdpa dev add name blk0 mgmtdev pci/<bdf>`，最后由 `virtio_vdpa` +
`virtio_blk` 创建 `/dev/vdb`。外层 rootfs 需提供这些模块和 `vdpa` 工具。

manifest 模式把 endpoint 声明为 composite `rhetsim-dpu-sapphire` 单元；展开会
生成 endpoint 子域以及 `<id>.pf` `pcie_function` boundary。`iommu` 指向一个
`rhetsim-io-virtio-iommu-pci` 单元：

```toml
[[units]]
id = "dpu"
kind = "rhetsim-dpu-sapphire"

[units.config]
host = "cpu0"
firmware = "hetero.bin"       # 裸机固件（或环境变量回退）
inner_os = "m5d"              # bundle 目录
inner_uart_log = "inner.log"
inner_uart_input = "inner.in"
virtio_blk = true
virtio_inner = true           # 需要 inner_os
iommu = "virtio-iommu0"       # 需要块后端
# vdpa = true                 # 隐含 inner + blk，且需要 iommu
```

## 限制

- `riscv-virt`、`riscv-virt-advanced` 和 `visionfive2` 复用参考 virt board
  设备图；`canmv-k230` 使用真实 K230 内存图（CLINT/PLIC 位于 4 GiB 之上）、
  UART0/UART3 以及建模的 K230 媒体/加速设备。
- `-smp` 不得超过客户内核的 `CONFIG_NR_CPUS`。rhetsim-dev-platform 的内核
  使用平台最大值（64），`scripts/build-smp-kernel.sh` 构建的共享基准内核也
  使用同样的上限，因此 1–64 hart 都无需重建内核。
- RISC-V 预设的快速模式覆盖 DRAM、CLINT、PLIC、UART；RISC-V PCIe 和异构拓扑
  请使用 manifest 模式。x86 KVM 机器通过上述选项暴露 virtio-pci 和异构
  endpoint。
- 异构 endpoint 仅支持 x86 KVM，且需要预先准备内层 OS bundle；vDPA 流程还
  需要外层 rootfs 中提供匹配的宿主模块和 `vdpa` 工具。
- x86 KVM 需要宿主机 `/dev/kvm`；其机器设备（COM1、CMOS/RTC、PM timer、
  SMI、S5、reset、fw_cfg、KVM service 与 PCI host）都是经 foundation PIO
  契约挂接的显式 ComponentClass 单元，内核 PIC/IOAPIC/LAPIC/PIT 由 KVM
  service 单元声明。模型覆盖 ACPI 以及 CF8/CFC + MCFG/ECAM PCI host
  bridge、64 位 BAR 和 MSI-X virtio 设备（INTx 经 `_PRT` 回退），不支持
  热插拔或 HPET。raw 或 qcow2 ext4 镜像可作为 rootfs，qcow2 写入进入
  `<镜像>.cow` 覆盖层。ACPI reset 后可用 `--max-reboots N` 重建 VM 并重新
  引导（默认 0 表示结束运行）；manifest 模式仍会结束运行。
  virtio-net 支持 null、loopback、TCP socket 和 TAP 后端；TAP 需要
  `CAP_NET_ADMIN`，socket 后端没有认证，也不支持 QEMU vnet 头。
  `/dev/hwrng` 需要客户内核加载 virtio-rng 驱动。

## 实现位置

- `foundation/rhetsim-fdt` — 通用 FDT 树、解析、序列化、DTS 打印和 `/chosen`
  patch。
- `simulator/rhetsim-dtb` — 通用 DTB 容器：`DtbWriter` 与板级树 overlay
  `DtbOverlay`，实现 `rhetsim_kit::system_desc::SystemDescSink`；不感知架构或
  具体组件。
- `simulator/rhetsim-realizer/src/system_desc.rs` — 平台侧 DTB 组装：调用各组件
  class 的 `SystemDescriber`，补通用 root、`/chosen`、`/memory` 节点，并在
  `boot_prepare.rs` 中对板级树应用 overlay。
- 组件 describer — 架构/设备节点由组件贡献，如
  `components/cpu/rhetsim-cpu-riscv/src/system/description.rs`（`/cpus`、
  cpu-map）、`components/intc/rhetsim-intc-{clint,plic}/src/system_desc.rs`
  （`/soc` 中断控制器）和 `components/io/rhetsim-io-uart/src/system_desc.rs`
  （`/soc/serial`、`/chosen/stdout-path`）。
- `simulator/rhetsim-control/src/builtin_presets.rs` — 内建 `MachineProvider`
  预设（reference machine + overrides），覆盖 RISC-V、K230 与 x86 KVM。
- `simulator/rhetsim-control/src/execute.rs` — quick/manifest/scenario 共用的
  统一 `Realizer -> Scheduler` 执行与 Session runtime。
- `simulator/rhetsim-manifest` — 声明 schema/expander/validator；自持 slot
  schema，不依赖 realizer 或 hotplug controller。
- `entry/rhetsim-cli/src/quick.rs` — 参数解析、DTB 来源选择和外部 DTB 校验；
  不再做 per-machine boot 拼装。
- `entry/rhetsim-builtin` — 生产 `ComponentCatalog` link anchor 与 boot adapter
  façade；测试 fixture 不进入生产 catalog。
