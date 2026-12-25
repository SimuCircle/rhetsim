# IP 模型：组件即插件即 IP

> 状态：定稿 · 2026-12-15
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

每个 IP 是一个自包含目录（分发时可打包为 `rhetsim-ip-<name>-<version>`）：

```text
my-ip/
├── ip.toml            # 包元数据、class 与平台动态库声明
├── lib/               # 按平台放置的动态库
├── config/            # 可选：代表配置（conformance 用）
├── conformance/       # 可选：附加合规数据
└── docs/              # 可选：集成说明、寄存器手册、限制
```

实际 v1 `ip.toml`（`schema_version = 1`）：

```toml
schema_version = 1
name = "acme-uart16550"
version = "1.2.0"
abi = "1.0"
license = "Apache-2.0"
source = "local"            # 可选，默认 "local"
description = "..."         # 可选

[[class]]
kind = "acme-io-uart16550"
config = "config/conformance.json"   # 可选：代表 conformance 配置

[[library]]
platform = "linux-x86_64"           # <os>-<arch>
path = "lib/libacme_uart16550.so"
```

字段语义：

- 顶层 `schema_version` 固定为 1；`name`/`version` 是本地库目录与引用的
  稳定身份，`abi` 为 `major.minor`；
- `license`/`source`/`description` 进入安装记录与 evidence，`source`
  默认 `local`；
- `[[class]]` 列出插件导出的每个组件 `kind`；可选 `config` 指向一个代表
  配置 JSON，供安装时 conformance 使用；
- `[[library]]` 按 host `<os>-<arch>` 选择动态库路径，安装时检查路径
  安全性并选择当前平台条目。

安装与加载（`simulator/rhetsim-ip`）：

1. `ip install <dir>` 解析并校验包结构、ABI 与 host 库；
2. 加载动态库，对每个声明的 class 运行 Component Kit `Conformance`；
3. 全部通过后复制包树到本地库，写入生成的 conformance JSON/Markdown、
   `install.json`（digest、ABI、license、platform、class 报告）并追加
   `audit.jsonl`；失败不会安装；同 digest 重复安装幂等，同版本不同
   digest 拒绝；
4. `ip load` 先校验已安装包与 conformance 报告 digest，再注册插件；
5. 本地库默认根目录为 `$RHETSIM_IP_DIR`，否则 `$XDG_DATA_HOME/rhetsim/ip`
   或 `$HOME/.local/share/rhetsim/ip`。

模型能力（`fidelity`、guarantees、metrics）由插件导出的
`ComponentClass`/ABI 描述符声明（含 `ModelDesc` 等），不是 `ip.toml` 中
单独的 `[[models]]` 表；`fidelity` 取值是
`functional|analytical|loose|approximate|cycle_accurate`，预设
`fast|balanced|accurate` 只在 manifest/CLI 中使用。v1 不做远程 registry、
签名或在线分发；native 插件是受信任的进程内代码。

内置组件同样使用同一份 `ComponentClass` 元数据，只是以静态注册进入二进制；
外部组件以动态插件加载。**同一套 class/描述符，两种加载方式。**

### 3.1 Fidelity 证据义务（A1 / `A1-ME1`）

每个非纯功能模型必须在 `ModelDesc.evidence` 中声明证据，不能只写一个
`fidelity` 名称：

| 字段 | 含义 |
|---|---|
| `kind` | `unverified | analytical | calibrated | rtl_cosim | silicon` |
| `method` | 推导/校准/验证方法，非空 |
| `reference` | 方法文档、参数来源、benchmark 数据或 RTL/silicon 工件引用 |
| `confidence` | `low | medium | high`（时序模型必须显式声明） |
| `error_bound_pct` | 校准/验证声明给出的误差上界（百分比） |

`Conformance::run` 的 `models` 用例与 `ip install` 共用同一套准入规则
（`rhetsim-kit::conformance::check_model_evidence`）：

| 声明 | 最低证据义务 |
|---|---|
| `Functional`，不声明 latency/deferred completion | 可为 `unverified`；若填证据则必须自洽 |
| 非 `Functional` fidelity（`Analytical`/`Loose`/`Approximate`/`CycleAccurate`）或 `ModelGuarantees` 含 `latency_modeled`/`deferred_completion` | `kind >= analytical`，非空 `method` + `reference` + 显式 `confidence` |
| `Analytical` 证据 | `confidence` 为空或 `low`；不得声明 `error_bound_pct`（解析推导不是实测误差界） |
| `Calibrated` 证据 | `confidence = medium`，非空 `reference` 与 `error_bound_pct` |
| `RtlCosim` / `Silicon` 证据 | `confidence` 为 `medium`/`high`（`high` 只保留给这两类），非空 `reference` 与 `error_bound_pct` |
| `CycleAccurate` fidelity | 必须是 `rtl_cosim` 或 `silicon`，`confidence` 为 `medium`/`high`，且有 `error_bound_pct` |

补充约束：

- `Functional` 模型不得声明 latency/deferred completion 保证；
- 类声明了非 `Functional` fidelity 却没有任何 `ModelDesc` 时直接拒绝
  （防止“声明高 fidelity 但无模型/无证据”的空壳进入注册表）；
- 内置的解析/accounting 模型（GPGPU/NPU/KPU/AI2D/DRAM/SRAM）如实声明
  `analytical` + `low` confidence，并引用假设所在的源码/文档；它们不冒充
  `calibrated`/`rtl_cosim`/`silicon`。其中内存类 accounting 声明
  （`MemoryTiming`/`Dram::with_timing`/`DramTransaction`、SRAM analytical
  描述、GDDR channels 参数）尚未接入 `MemBus`/`MemTarget` 访存路径，只作为
  独立的解析/诊断或 opt-in transaction adapter，不能视为访存时序已交付；
- 动态 ABI v1 描述符只携带 fidelity 位掩码，不携带 `ModelDesc`/evidence，
  因此 v1 动态插件只能声明 `Functional`；声明更高 fidelity 会在加载时被
  loader 直接拒绝（`rhetsim-plugin-host` 在 `convert_class` 返回
  `PluginError::Invalid`，`ComponentClassBuilder::build` 的 `check_models`
  仍作兜底，`--plugin` 与 `ip install` 同样无法进入注册表；见
  `component-kit-abi.md` §16）；
- `--print-models` 人类输出显示 `evidence=<kind>/<confidence>`，JSON 输出
  包含完整 `ModelEvidence`；
- 非 invariant metric 的跨 fidelity 偏差用 `ModelDesc.tolerances`
  （`ModelTolerance`）声明式约束，规则见
  `docs/design/cross-validation.md`（`A2-CV1`）。

### 3.2 外部 IP 范围（ABI v1，DEC-007）

ABI v1 的外部动态 IP 只覆盖简单设备：显式 `ip.toml`、MMIO/IRQ/DMA/简单
memory、`Functional` fidelity；经 `--plugin`/`--ip`/Session
`ip load|unload` 注册与管理，DMA 经 `<unit-id>.dma` boundary
`DmaPort`/`TranslationDomain` 绑定，非 Functional fidelity 在 load 被拒绝。
`ComponentBehavior`/`SystemDescriber`（DT/ACPI）、`ModelDesc`/evidence/
metrics、timer/async/生命周期与 PCIe endpoint/composite/executable 等
完整外部 IP 能力留 ABI v2（post-v1.0，`DEC-007` 触发式工作流）；v1.0 的
DPU/GPGPU/Corundum/CPU 等以内置 `ComponentClass` 参考模型交付。
能力矩阵见 `component-kit-abi.md` §2.1。

## 4. 两段式生命周期

```text
load（注册） → select（选择） → instantiate（实例化） → unload（卸载）
```

| 阶段 | 发生什么 | 不做什么 |
|---|---|---|
| **load** | 插件入口把 `ComponentClass`/`ComponentDescriptor` + 工厂注册进 `ComponentCatalog`；`--list-units` 可见并标注来源（builtin/external） | 不创建实例、不占地址、不接 IRQ |
| **select** | manifest 的 `kind` 引用或控制面 `add` 命令选中该 IP；按 class 的 `validate_config`（若提供）校验配置 | 不产生副作用 |
| **instantiate** | Realizer 创建 Unit、映射地址窗口、接 IRQ/DMA、调用 `realize` | — |
| **unload** | 引用计数为零时卸载插件；有活实例则拒绝（`busy`） | 不允许带走活实例 |

对应的入口：

```text
--plugin <path>                      启动时加载原始动态库（作者/调试）
--ip <name[@version]>                启动时从本地 IP 库加载（可重复）
ip list|install|remove               本地 IP 库管理
ip load|unload                       当前 Session 加载/卸载（dev monitor）
slot list|status|plug|unplug|power|attention  预声明 slot 生命周期
component add|del                    预声明 slot/template 的拓扑别名
```

启动顺序：先加载插件/内置注册表，再解析并校验 manifest——因此 manifest
可以直接引用插件提供的 kind。产品侧的控制通道（用户 monitor / 开发者
monitor）与场景/实例生命周期见 `docs/architecture/platform-model.md`。

CLI 进程生命周期：`--plugin <path>` 是进程级作者/调试注册（无 CLI 卸载
路径；嵌入 frontend/测试可在丢弃旧 catalog/session 后调用
`reset_composition_state()` 释放）。`--ip <spec>` 启动预加载进入首个
`IpSession` 的强引用所有权，composition root 只保留弱引用与记录，因此
dev monitor 的 `ip unload` 会移除共享 catalog 中的 class 并在最后一个
`Arc<PluginLibrary>` 释放时 `dlclose`；运行期 `ip load/unload` 只改变当前
Session registry。

## 5. 插件 ABI

插件 ABI 的规范与决策见 [`component-kit-abi.md`](component-kit-abi.md)：
设备类组件、opaque handle/vtable、版本协商、所有权、panic 隔离、线程安全、
host API 与 IP package。本节不重复维护 ABI 细节；早期 ABI v0.1 草案已归档到
`docs/archive/legacy/ip-model-plugin-abi-v0.1-draft.md`。
ABI v1 外部 IP 范围与能力矩阵见 `component-kit-abi.md` §2.1；完整外部 IP
能力（ABI v2，post-v1.0，`DEC-007` 触发）见同文档 §16。

## 6. 确定性、证据与信任

动态 IP 不能破坏平台的确定性承诺：

- 确定性证据按 ExecutionScope 限定：Deterministic scope 的 canonical
  timeline/digest 可复现；HostDriven/FreeRunning scope 标记
  `replayable = false`，只保证 canonical 控制/拓扑事件与不变量检查；
- 插件加载/卸载、实例 add/del 都是**拓扑事件**，写入统一时间线，可 replay；
- IP 必须声明它触碰的能力（MMIO/IRQ/DMA/时间/外部 IO），checker 据此归因；
  DMA 能力同时要求 class 声明 `DMA_INITIATOR` 角色，运行时按
  [`component-kit-abi.md`](component-kit-abi.md) §10 绑定 `<unit-id>.dma`
  boundary port，存在翻译/DMA 边界但无匹配 port 时 fail-closed；
- 每个 IP 必须通过 Component Kit conformance 的自动用例（metadata、models、
  config、realize、reset、unrealize、fidelity 切换、多实例）；MMIO/IRQ/DMA
  与错误路径由组件作者在仓库测试中通过 `.case(...)` / `.cross_model(...)`
  补充（`ip install` 当前运行自动用例与 `ip.toml` 指定的代表 config，不执行
  包外自定义测试）；内置内存类（`rhetsim-mem-sram` / `rhetsim-mem-dram` /
  `rhetsim-mem-gddr`）通过 `unit_factory` 注册为普通 `Unit`（expose `MemTarget`
  与 `HostMemory` capability），因此自动覆盖 reset/unrealize 生命周期；
  兼容路径 `ComponentFactory::Memory`（fixture/外部插件）仍以总线目标
  （`MemTarget`）形式 realize，没有 `Unit` 的 reset/unrealize 生命周期，
  conformance 检查其 metadata/models/config、目标映射可读性、fidelity 与
  multi-instance；
  `Conformance::companion` 可提供宿主拓扑（如 PCI host），
  `Conformance::catalog_class` 可注册 composite 子域类，使 composite 端点的
  conformance 覆盖真实子域展开；内置组件同样纳入覆盖 ratchet：
  `tests/conformance_coverage.toml` 记录每个 built-in class 的 Conformance
  suite 或显式豁免，`components-conformance-inventory` 测试要求新增 class
  必须先接入自动用例或登记豁免；剩余 27 个 built-in waiver 保持 baseline，
  其中未声明 `ModelDesc` 的 core/virtio functional-only class 以 Functional
  fidelity 的隐式功能语义运行（不参与多 fidelity/交叉校验）；新增或扩展
  fidelity 的 class 必须声明 `ModelDesc` 与对应证据；**没有证据的 IP 不算交付**：模型声明必须满足
  §3.1 的 `ModelEvidence` 义务，class 构造（build）、IP install 与组件
  conformance 共用同一套 `check_models` 门禁；纯延时/无数据面性能模型使用
  `ModelGuarantees::TIMING_ONLY`（`io_contract = false`）明确不承诺 guest
  data-plane 输出，conformance 只对其检查不变量指标/延时声明与偏差包络，
  不做 canonical MMIO/IRQ/DMA 事件序列一致性比较（KPU/AI2D perf 模型采用
  此声明）；
- 运行证据（manifest、digest、metrics、violations）必须能标注到具体 IP
  和版本。

## 7. 与 EDA 虚拟原型的对应关系

| EDA 虚拟原型 | RhetSim |
|---|---|
| SystemC/TLM 模型作为 IP | Component / IP 交付包 |
| IP-XACT（IEEE 1685）描述接口、寄存器、地址空间 | `ip.toml` + `ComponentDescriptor` + `RegisterMap` |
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

## 9. 内置与动态加载

内置组件（链接期注册）与外部插件（加载期注册）共用同一个
`ComponentCatalog`（域内运行时注册表为 `ScopedUnitRegistry`）和同一份
`ComponentClass`/描述符；差别只是注册发生在链接期还是加载期。运行时统一
投影是 `ComponentDescriptor` + `rhetsim-kit`，动态加载复用同一描述符。
