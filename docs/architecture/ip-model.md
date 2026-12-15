# IP 模型：组件即插件即 IP

> 状态：定稿 · 2026-12-08
>
> 本文件展开 `rhetsim-dev-platform:docs/reference/vision.md` 第 1 条初心（组件积木化），定义 RhetSim 的
> 组件形态、插件加载与 IP 交付模型。配套：`rhetsim-dev-platform:docs/status/roadmap.md`
> （A1/A3/A7）、`docs/architecture/domain-execution-boundary-contract.md`、
> `rhetsim-dev-platform:docs/status/coverage.md`。

## 1. 定位：虚拟原型，而不是又一个模拟器

RhetSim 是**异构 SoC 虚拟原型（Virtual Prototyping）平台**，与 EDA 的
RTL 仿真/硬件仿真互补，而不是替代：

- **抽象层次**：指令级/功能/解析时序，足以启动真实 Linux/RTOS 和 AI
  workload；不做门级、周期精确签核。
- **用途**：软件先行、架构探索、异构系统联调、性能评审和验证证据；
  RTL 就绪后，同一份 IP 描述可按概念映射接力到 RTL 仿真/VIP。
- **与 QEMU 的边界**：QEMU 是"能跑软件的模拟器"；RhetSim 是
  "IP 契约 + 注册表 + 验证门禁 + 场景证据"的平台。QEMU/SystemC/RTL
  可以作为外部 Domain 接入（A7），而不是被迫重写。

组件、插件、IP 是同一个东西的三种视角：

| 视角 | 含义 |
|---|---|
| **组件** | 代码对象：实现 Component API 的硬件模型 |
| **插件** | 加载单元：可独立编译，按链接期/加载期两种方式进入平台 |
| **IP** | 交付资产：自描述、可配置、可验证、可分发、可版本化 |

## 2. 三个核心命题

1. **组件即插件**：内置组件（链接期注册）和外部插件（加载期注册）是
   同一种 ComponentClass，同一份元数据、工厂、生命周期和 conformance；
   区别只有链接时刻，对应 Linux 的 `=y` 与 `=m`。内置组件没有特权。
2. **插件即 IP**：每个组件都是独立、自描述、可配置、可验证、可分配的
   IP 交付物；平台核心不依赖任何具体硬件组件。
3. **加载 ≠ 使用**：加载只把 IP 注册进组件注册表，使其"可被选择"；
   只有 manifest 或控制面显式选择时才实例化，才产生 MMIO/IRQ/DMA 和
   时间推进。

## 3. IP 交付包

每个 IP 是一个自包含目录（分发时打包为 `rhetsim-ip-<kind>-<version>`）：

```text
my-ip/
├── ip.toml            # 自描述元数据：kind、version、caps、schema、fidelity
├── models/            # functional / performance / timing 模型入口
├── regs.json          # 寄存器图（RegisterBank 规范）
├── conformance/       # 合规测试 + golden data
├── dts/               # 可选：设备树片段
└── docs/              # 集成说明、寄存器手册、已知限制
```

`ip.toml` 与运行时 `ComponentDesc` 同源（草案）：

```toml
name    = "acme-uart16550"
kind    = "acme-io-uart16550"
version = "1.2.0"
abi     = 1

[component]
category = "char"
roles    = ["serial"]
caps     = ["mmio", "irq"]
schema   = "schema.json"

[[models]]
fidelity = "functional"
entry    = "models/functional"
guarantees = { io_contract = true, preserves_invariant_metrics = true,
               latency_modeled = false, deferred_completion = false,
               deterministic = true }
metrics  = ["jobs", "bytes"]

[[models]]
fidelity = "loose"
entry    = "models/performance"
guarantees = { io_contract = true, preserves_invariant_metrics = true,
               latency_modeled = true, deferred_completion = true,
               deterministic = true }
metrics  = ["jobs", "bytes", "last_duration_ns"]

[conformance]
suite = "conformance/uart16550.toml"

[[dts.node]]
compatible = ["acme,uart16550"]
```

内置组件同样用这个格式描述，只是以静态注册进入二进制；外部组件以动态
加载进入。**同一份 `ip.toml`，两种加载方式。**

A4 的运行时投影是 `ComponentDescriptor`（含 `ModelDesc` 的
name/fidelity/guarantees/metrics）加 `ComponentClass.model_factories`；
`ip.toml` 的 `entry` 动态绑定仍属 A7。`fidelity` 取值是
`functional|analytical|loose|approximate|cycle_accurate`；预设
`fast|balanced|accurate` 只在 manifest/CLI 中使用。

## 4. 两段式生命周期

```text
load（注册） → select（选择） → instantiate（实例化） → unload（卸载）
```

| 阶段 | 发生什么 | 不做什么 |
|---|---|---|
| **load** | 插件入口把 `ComponentDesc` + 工厂注册进 `ComponentRegistry`；`list-kinds` 可见并标注来源（builtin/plugin） | 不创建实例、不占地址、不接 IRQ |
| **select** | manifest 的 `kind` 引用或控制面 `add` 命令选中该 IP；按 schema 校验配置 | 不产生副作用 |
| **instantiate** | Realizer 创建 Unit、映射地址窗口、接 IRQ/DMA、调用 `realize` | — |
| **unload** | 引用计数为零时卸载插件；有活实例则拒绝（`busy`） | 不允许带走活实例 |

对应的控制面命令（演进中）：

```text
--plugin <path>                      启动时加载原始动态库（作者/调试）
--ip <name[@version]>                启动时从本地 IP 库加载（可重复）
ip list|install|remove               本地 IP 库管理（A7.2）
ip load|unload                       当前 Session 加载/卸载（dev monitor，A7.2）
slot list|status|plug|unplug|power|attention  预声明 slot 生命周期（A7.3a）
component add|del                    预声明 slot/template 的拓扑别名（A7.3a）
```

启动顺序：先加载插件/内置注册表，再解析并校验 manifest——因此 manifest
可以直接引用插件提供的 kind。产品侧的控制通道（用户 monitor / 开发者
monitor）与场景/实例生命周期见 `docs/architecture/platform-model.md`。

## 5. 插件 ABI

插件 ABI 的规范与决策见 [`component-kit-abi.md`](component-kit-abi.md)：
设备类组件、opaque handle/vtable、版本协商、所有权、panic 隔离、线程安全、
host API 与 IP package。本节不重复维护 ABI 细节；早期 ABI v0.1 草案已归档到
`docs/archive/legacy/ip-model-plugin-abi-v0.1-draft.md`。

## 6. 确定性、证据与信任

动态 IP 不能破坏平台的确定性承诺：

- 插件加载/卸载、实例 add/del 都是**拓扑事件**，写入统一时间线，可 replay；
- IP 必须声明它触碰的能力（MMIO/IRQ/DMA/时间/外部 IO），checker 据此归因；
- 每个 IP 必须通过 conformance（realize、MMIO、IRQ、DMA、reset、fidelity
  切换、错误路径、多实例）；**没有证据的 IP 不算交付**；
- 运行证据（manifest、digest、metrics、violations）必须能标注到具体 IP
  和版本。

## 7. 与 EDA 虚拟原型的对应关系

| EDA 虚拟原型 | RhetSim |
|---|---|
| SystemC/TLM 模型作为 IP | Component / IP 交付包 |
| IP-XACT（IEEE 1685）描述接口、寄存器、地址空间 | `ip.toml` + `ComponentDesc` + `RegisterBank` |
| VIP + 合规测试套件 | conformance harness + checker |
| Synopsys Virtualizer / Cadence / Siemens Veloce Virtual | RhetSim 平台 |
| SoC 集成 | Manifest + Realizer |

相同点是形态：**IP 库 + 集成器 + 合规测试 + 分发**。不同点：

| 维度 | EDA 仿真平台 | RhetSim |
|---|---|---|
| 抽象层次 | RTL/门级/周期精确 | 指令级/功能/解析时序 |
| 加载方式 | 多为编译期静态链接（SystemC） | 运行时 `dlopen`，像 OS 驱动/QEMU 模块 |
| 开放性 | 封闭商业生态，IP/VIP 单独授权 | 开源核心 + 公开契约，IP 可开源可商业 |
| 验证证据 | formal、断言、覆盖率 | checker、digest、场景证据、确定性 replay |
| 目标 | 芯片验证签核 | 软件先行、架构探索、异构联调 |

结论：RhetSim 走的是 **EDA 虚拟原型的产品形态**，但加载机制更动态、
生态更开放、验证面向软件场景。它与 RTL 仿真互补，不是又一个 VCS 或
又一个 QEMU。

## 8. 非目标

- 不做 RTL/门级仿真，不替代 VCS/ZeBu/XP 等签核工具；
- 不做周期精确签核；
- 首版不支持 CPU 核热插拔（CPU 仍是声明式；执行契约单独演进）；
- 不要求插件用 Rust；ABI 是 C，Rust 只是首选作者语言。

## 9. 与架构计划的对应

| 阶段 | 本模型中的角色 |
|---|---|
| **A1** | **静态插件加载器**：自注册、ComponentClass、移除 `create_unit` 中央 match；内置组件走与插件相同的契约 |
| **A3（完成）** | Component API + conformance；对象安全、plain-data 配置/描述符、能力位图，为 C ABI 留薄封装空间 |
| **A7** | **动态插件加载器**：`dlopen` + C ABI v1（设备类优先）、IP 包格式、注册表/分发、控制面与拓扑事件 |

A1 与 A7 共用同一个 `ComponentRegistry` 和同一份 `ComponentDesc`；差别只是
注册发生在链接期还是加载期。A3 的运行时投影是 `ComponentDescriptor` +
`rhetsim-component`；A7 应复用同一份描述符。

## 10. 实现记录（非规范性）

逐阶段实现、门禁、digest 与限制记录在 memory：

- A3 Component API / 描述符 / conformance：[a3-closeout](rhetsim-dev-platform:docs/memory/a3-closeout.md)
- A4 ModelDesc 与模型族：[a4-closeout](rhetsim-dev-platform:docs/memory/a4-closeout.md)
- A7.1 动态插件 ABI：[a7-plugin-abi](rhetsim-dev-platform:docs/memory/a7-plugin-abi.md)
- A7.2 IP 包与本地库：[a7-ip-package](rhetsim-dev-platform:docs/memory/a7-ip-package.md)
- A7.3a 动态拓扑：[a7-dynamic-topology](rhetsim-dev-platform:docs/memory/a7-dynamic-topology.md)
- A7.3b 外部边界：[a7-external-boundaries](rhetsim-dev-platform:docs/memory/a7-external-boundaries.md)
- A7.4a/A7.4b slot 与 guest hotplug：[a7-slot-resources](rhetsim-dev-platform:docs/memory/a7-slot-resources.md)、
  [a7-guest-hotplug](rhetsim-dev-platform:docs/memory/a7-guest-hotplug.md)

`ip.toml` 的 `[[models]] entry` 动态绑定仍留后续增强。
