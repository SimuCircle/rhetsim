# 平台模型：两类用户、两套入口、一个内核

> 状态：定稿（v1 方向）· 2026-12-08
>
> 本文件定义 RhetSim 作为**平台产品**的用户模型、对象模型和控制面，
> 是 `docs/architecture/ip-model.md` 的产品面补充。配套：
> `rhetsim-dev-platform:docs/reference/vision.md`。

## 1. 两类用户

| | 软件用户 | 组件开发者 |
|---|---|---|
| **目标** | 在目标机器上跑自己的软件，拿结果和证据 | 写硬件模型/IP，让它能被平台加载和选择 |
| **入口** | 场景选择、`run/stop/shutdown`、控制台、证据 | Component Kit、插件模板、conformance、IP 打包/安装 |
| **需要知道** | 场景（哪台机器）、启动参数、怎么接控制台 | Component API、schema、生命周期、ABI、证据规则 |
| **不需要知道** | 插件 ABI、Domain/Boundary、注册表、总线映射 | 场景怎么用、guest 怎么启动 |
| **成功标准** | 选一个 demo 场景就能跑，不写平台代码 | 一个 crate/IP 包，不改核心/CLI，conformance 通过 |

> 外部动态 IP 在 ABI v1 仅覆盖简单设备（显式 `ip.toml`、MMIO/IRQ/DMA/简单
> memory、`Functional` fidelity）；DPU/GPGPU/Corundum/CPU 等首版为内置
> `ComponentClass` 参考模型，完整外部 IP 能力属 ABI v2（post-v1.0，
> `DEC-007`）。详见 `component-kit-abi.md` §2.1 与 §16。

**硬规则：软件用户的默认路径上不出现 plugin、ABI、registry、domain、
boundary 这些词。** 复杂度只能出现在组件开发者入口或显式的开发者通道里。

验证工程师视为"软件用户 + 证据消费者"，不单独设第三套入口。

## 2. 对象模型

```text
IP 库（默认库 + 已安装库）
   └── 场景（模板/蓝图：机器 + 启动 + 参数 + demo 元数据）
          └── 实例（一次运行：拓扑 + 状态 + 日志/证据）
```

三个动作不能混：

| 动作 | 语义 | 作用域 |
|---|---|---|
| **install** | 把 IP 包放进本地库 | 持久，跨会话 |
| **load** | 把库中的 IP 注册进当前实例的注册表，使其"可被选择" | 单实例 |
| **add** | 在实例中真正实例化组件（拓扑变更） | 单实例 |

### 2.1 场景包 `scenario.toml`（schema v1）

`scenario.toml` = author/layered/expanded manifest + 可选 `[scenario]` 表
（`simulator/rhetsim-control/src/scenario.rs` 是唯一 schema/parser/Provider）。
`[scenario]` 不改变拓扑，只携带用户面元数据与默认执行选项，与现有
`machine → board → soc` 分层兼容：

```toml
[scenario]
schema_version = 1        # 默认 1；其他版本拒绝
description = "minimal demo"
markers = ["RHETSIM_INIT_OK"]
ips = ["acme-timer@1.2.0"]

[scenario.run]
run_time_ns = 1000000
quantum_ns = 1000
max_reboots = 0
```

- **字段语义**：`markers` 是预期 guest console marker 列表（非空、单行、
  不重复）；`ips` 是外部 IP 包版本引用 `name@version`（不重复）；
  `[scenario.run]` 给出默认 `--run-time`/`--quantum`/`--max-reboots`，
  显式 CLI 参数覆盖场景默认值。
- **marker 判定语义（v1）**：marker 从 guest console 字节流按行匹配；每行
  去掉行尾 ``/`
` 后与 marker 做**整行精确字节比较**（不做子串、前缀或
  正则匹配）。跨 chunk 的半行拼接后匹配，shutdown/finish 时 flush 末尾无
  换行的半行。每个 marker 只记录第一次命中：产生 canonical timeline 事件
  `boot.marker`（correlation id `boot`，detail `marker=<marker>`），重复
  出现忽略。marker 是 demo/CI 检查点，不是停止条件；判定“marker 达到”
  以 timeline 中出现对应 `boot.marker` canonical 事件为准，缺少即未达到。
  marker 只在 monitor/session/replay 的 console 路径扫描；child 停止
  marker（`--child-stop-marker`）与 profile 的 init/AI done marker 属于
  各自的停止逻辑，不能与 `markers` 混用。
- **IP 版本引用与证据**：manifest 的 unit 引用 ComponentClass `kind`；
  外部 IP 版本由 `ip.toml` 的 `name`/`version`/`digest`/`abi` 定义。场景用
  `[scenario] ips` 锁定所需 `name@version`，v1 启动时由
  `--ip name@version` 从本地库加载；缺失所需版本在 realize 前失败，不回退
  到其他版本。证据的 `ips.loaded` / `ips.packages` / `ips.audit` 记录实际
  加载包的 `name`/`version`/`digest`/`abi`/`license`/`platform` 与 class
  conformance digest。
- 跨层覆盖优先级（scenario 默认值、CLI 参数、`machine → board → soc`、
  embedded provider 层）冻结为单一事实源：见
  [`manifest-composition.md`](manifest-composition.md)。

> 术语区分：本文件的"实例"是**产品侧运行实例**；`workspace/instances/`
> 下的 instance 是 dev-platform 的**构建环境实例**，两者不同层。

## 3. 控制面：QEMU 式单实例 + 双通道 monitor

v1 不做常驻 daemon。一条命令行启动一个实例，monitor 是这个实例的通道，
与 QEMU 的 `-monitor stdio` / `-qmp` 同构：

```bash
rhetsim run scenarios/demo/riscv-linux.toml \
  --monitor stdio \
  --dev-monitor unix:/tmp/rhetsim-dev.sock
```

一条启动命令，三个通道：

| 通道 | 开关 | 使用者 | 默认 |
|---|---|---|---|
| guest 控制台 | tmux pane 或 `Ctrl-a c` 切换 | 软件用户 | 开 |
| 用户 monitor | `--monitor stdio` | 软件用户 | 开 |
| 开发者 monitor | `--dev-monitor unix:...` | 组件开发者 | 关（显式 opt-in） |

单终端快速使用时，用 QEMU 式 `Ctrl-a c` 在"guest 串口 ↔ 用户 monitor"
之间切换；多控制台场景沿用现有 tmux 方案，开发者 monitor 放独立 pane。

### 两个 monitor，一套命令引擎

monitor 不是两套实现，而是同一个控制 API 的两个前端。每个命令在注册表
里带 `audience = user | dev` 标签，前端按标签过滤；帮助与补全也按
audience 生成，避免复杂度泄漏。

**用户 monitor（少而稳）**

```text
status  list  run  stop  shutdown  console  evidence  logs  help
```

**开发者 monitor（opt-in）**

```text
# 当前可用
slot list|status|plug|unplug|power|attention
component add|del
ip list|install|remove|load|unload
metrics  timeline

# 规划中的扩展命令
bus list|map
irq list
trace  check
conformance run
domain tree
registry  schema
```

> 命令的运行时状态机、准入矩阵、Session/事件与 QMP 语义见
> [`../design/control-plane.md`](../design/control-plane.md)。

规则：

- `add/del`、`ip load/unload` 等拓扑变更**只在开发者通道出现**；
- 两者调用同一套命令语义与实例对象，输出格式一致（文本/JSON 由前端决定）；
- 传输方式（stdio / unix socket / 未来 Web UI）不影响语义；
- 开发者 monitor 可做破坏性操作，默认不暴露给软件用户。

## 4. 实例生命周期

```text
run <scenario>        创建实例并启动
running ──stop──▶ stopped ──run──▶ running
   │                │
   └────shutdown────┴──▶ shutting_down ──▶ destroyed
```

| 命令 | 语义 | 状态 |
|---|---|---|
| `run <scenario>` | 创建并启动；对已存在的 stopped 实例表示恢复 | → running |
| `stop <instance>` | 冻结仿真，保留状态，可再 `run` | running → stopped |
| `shutdown <instance>` | 优雅关闭：guest poweroff → 落证据 → 释放资源 → 销毁 | → destroyed |

- `stop` 是暂停，不是终止；状态（内存、设备、时间线）保留；
- `shutdown` 是唯一销毁路径，必须完成证据落盘（digest、时间线、日志、
  checker 结果）；
- 实例有运行锁，禁止同一实例重复 `run`；命令幂等（重复 stop/shutdown
  返回当前状态而非报错）；
- 开发者通道可以发起同样的生命周期命令，并额外做拓扑变更。

Session 运行时状态机与命令边界语义见
[`../design/control-plane.md`](../design/control-plane.md) §7。

## 5. 确定性与证据

- 确定性按 ExecutionScope 限定：Deterministic scope 产出 canonical
  timeline、digest 与可复现证据；HostDriven（KVM）/FreeRunning scope 的
  timeline 为 observed 或 best-effort，`replayable = false`，只保证
  canonical 控制/拓扑事件与不变量检查，但仍落在同一 evidence bundle 与
  checker 门禁内；
- `install/load/add/del` 都是事件：拓扑变更写统一时间线的 canonical
  event，可 replay、可 digest；
- 用户 monitor 不改变拓扑，只做生命周期与观测；
- 场景锁定 IP 版本，证据报告记录实际库版本；未通过 conformance 的 IP
  不允许进入实例；
- 动态 `add` 的 guest 可见性：只允许插在预声明槽位（PCIe function /
  virtio-mmio slot），地址/IRQ 按槽位预分配；其余为模拟器内部挂接。

## 6. v1 范围与非目标

**v1：**

- 单实例/单进程（QEMU 式），多实例管理是外层，后加；
- 默认组件库启动即加载，场景选择/构建，`run/stop/shutdown`；
- 用户 monitor + 可选开发者 monitor；
- 证据报告（manifest、digest、日志、checker）。

**非目标：**

- 不做 daemon-first / 多实例常驻管理器；
- 不做 GUI/Web 控制台优先；
- 不在软件用户路径上提供动态拓扑变更；
- 首版不支持 CPU 核热插拔；
- 不做场景市场/在线 IP 商店。

## 7. 评估与试金石

### 7.1 合理性：有成熟先例

| 构想 | 先例 |
|---|---|
| 组件 = 插件（内置 `=y` / 外部 `=m`） | Linux 驱动模型 |
| 加载 ≠ 使用，选择才实例化 | `insmod` 注册 driver，probe 才绑定 |
| IP 包 + 元数据 + 合规测试 | SystemC/TLM + IP-XACT + VIP |
| 场景/实例 + QEMU 式 monitor | QEMU `-monitor stdio` / `-qmp` |
| 外设即插件、平台描述文件 | Renode |
| 证据优先 | 芯片验证签核文化 |

现有 `Unit` / `ComponentCatalog` / `ScopedUnitRegistry` / `Realizer` /
分层 manifest 已经覆盖技术路径；本模型是把架构语言翻译成产品语言，不是
另起炉灶。

### 7.2 人性化：两个试金石

1. **软件用户**：没看过 RhetSim，只读 README，10 分钟内跑起一个 demo 场景；
2. **组件开发者**：只读 Component API 文档，一天内写出 UART IP 并通过
   conformance。

两条过不了，说明抽象还不合格。用户可见词汇控制在 5 个以内：**场景、
实例、组件（IP）、monitor、证据**；Domain/Boundary/Registry/ABI 只出现
在开发者文档和内部设计里。

CLI 侧的落地方案见 `docs/design/cli-ux.md`：audience/help、`--version`/
`--list-machines`、退出码与 monitor v1。

### 7.3 需要收敛的部分

| 想法 | 判断 |
|---|---|
| 任意组件动态加到运行中的机器 | 只有预声明槽位（PCIe function / virtio-mmio）对 guest 可见；任意拓扑只给开发者通道 |
| CPU 核热插拔/插件化 | 远比设备难（DT/ACPI、CLINT/PLIC context、SMP）；首版不承诺 |
| 运行时组件库做成"应用商店" | 本地安装可早做；注册表、签名、授权、分发是多年工程 |
| 多实例 daemon / Web 控制台 / GUI | 外层，以后再做；v1 单实例 QEMU 式足够 |
| AI agent API / MCP | 等控制 API 稳定、证据 JSON 定型后再做 |
| C ABI 长期维护 | 动态插件 ABI v1 已提供外部作者入口（见 `component-kit-abi.md`）；长期兼容承诺与 v2 扩展按外部作者反馈演进 |

**最大风险不是技术，是生态冷启动**：IP 化的价值取决于有人写 IP，而写
IP 的前提是平台已经有用户。只能靠参考 IP + demo 场景 + 外部作者 trial
打破，不能靠设计解决。
