# 平台模型：两类用户、两套入口、一个内核

> 状态：定稿（v1 方向）· 2026-12-08
>
> 本文件定义 RhetSim 作为**平台产品**的用户模型、对象模型和控制面，
> 是 `docs/architecture/ip-model.md` 的产品面补充。配套：`rhetsim-dev-platform:docs/reference/vision.md`、
> `rhetsim-dev-platform:docs/status/roadmap.md`。实现与收口记录见 §9。

## 1. 两类用户

| | 软件用户 | 组件开发者 |
|---|---|---|
| **目标** | 在目标机器上跑自己的软件，拿结果和证据 | 写硬件模型/IP，让它能被平台加载和选择 |
| **入口** | 场景选择、`run/stop/shutdown`、控制台、证据 | Component Kit、插件模板、conformance、IP 打包/安装 |
| **需要知道** | 场景（哪台机器）、启动参数、怎么接控制台 | Component API、schema、生命周期、ABI、证据规则 |
| **不需要知道** | 插件 ABI、Domain/Boundary、注册表、总线映射 | 场景怎么用、guest 怎么启动 |
| **成功标准** | 选一个 demo 场景就能跑，不写平台代码 | 一个 crate/IP 包，不改核心/CLI，conformance 通过 |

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

场景包格式（后续细化）：`scenario.toml` = machine manifest + boot +
参数 + demo 元数据（预期 marker/证据/演示脚本），与现有
`machine → board → soc` 分层兼容。场景引用 IP 的 kind + version，
运行证据记录实际使用的库版本，保证可复现。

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
ip list|install|remove|load|unload
component add|del
bus list|map
irq list
trace  timeline  check  metrics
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
- 不做场景市场/在线 IP 商店（A7 之后再议）。

## 7. 与架构计划的对应

| 阶段 | 平台模型中的角色 |
|---|---|
| **A1** | 注册表 + ComponentClass：两个 monitor 的 `list`/`schema` 数据来源 |
| **A2** | Domain/Boundary 运行时与实例生命周期（run/stop/shutdown 的底座） |
| **A3** | Component API + conformance：开发者入口与证据门禁 |
| **A6** | 可观测/证据：monitor 的 trace/timeline/check 面 |
| **A7** | IP 安装/分发、动态加载、控制面与开发者 monitor |
| **CLI-UX** | 用户入口的 help/version/发现/退出码/monitor 体验见 `docs/design/cli-ux.md` |

## 8. 评估、分期与试金石

### 8.1 合理性：有成熟先例

| 构想 | 先例 |
|---|---|
| 组件 = 插件（内置 `=y` / 外部 `=m`） | Linux 驱动模型 |
| 加载 ≠ 使用，选择才实例化 | `insmod` 注册 driver，probe 才绑定 |
| IP 包 + 元数据 + 合规测试 | SystemC/TLM + IP-XACT + VIP |
| 场景/实例 + QEMU 式 monitor | QEMU `-monitor stdio` / `-qmp` |
| 外设即插件、平台描述文件 | Renode |
| 证据优先 | 芯片验证签核文化 |

现有 `Unit` / `ComponentRegistry` / `Realizer` / 分层 manifest 与 A1–A7
计划已经覆盖技术路径；本模型是把架构语言翻译成产品语言，不是另起炉灶。

### 8.2 人性化：两个试金石

1. **软件用户**：没看过 RhetSim，只读 README，10 分钟内跑起一个 demo 场景；
2. **组件开发者**：只读 Component API 文档，一天内写出 UART IP 并通过
   conformance。

两条过不了，说明抽象还不合格。用户可见词汇控制在 5 个以内：**场景、
实例、组件（IP）、monitor、证据**；Domain/Boundary/Registry/ABI 只出现
在开发者文档和内部设计里。

CLI 侧的落地方案见 `docs/design/cli-ux.md`：audience/help、`--version`/
`--list-machines`、退出码与 monitor v1。

### 8.3 需要收敛的部分

| 想法 | 判断 |
|---|---|
| 任意组件动态加到运行中的机器 | 只有预声明槽位（PCIe function / virtio-mmio）对 guest 可见；任意拓扑只给开发者通道 |
| CPU 核热插拔/插件化 | 远比设备难（DT/ACPI、CLINT/PLIC context、SMP）；首版不承诺 |
| 运行时组件库做成"应用商店" | 本地安装可早做；注册表、签名、授权、分发是多年工程 |
| 多实例 daemon / Web 控制台 / GUI | 外层，A6 之后；v1 单实例 QEMU 式足够 |
| AI agent API / MCP | 等控制 API 稳定、证据 JSON 定型后再做 |
| C ABI 长期维护 | 等外部作者出现再承诺；先做静态插件 |

**最大风险不是技术，是生态冷启动**：IP 化的价值取决于有人写 IP，而写
IP 的前提是平台已经有用户。只能靠参考 IP + demo 场景 + 外部作者 trial
打破，不能靠设计解决。

### 8.4 分期

在 §6 的 v1 范围之上，完整分期为：

- **v1（A1–A3）**：静态插件 + 场景/实例 + `run/stop/shutdown` + 用户
  monitor + 证据报告；
- **v2（A4–A6）**：IP 包格式 + 本地安装/load、开发者 monitor、槽位级
  动态 `add`、时间线可视化、静态 HTML 证据；
- **v3（A7）**：C ABI 动态插件、IP 分发/注册表、多实例管理、Web 控制台、
  agent API。

分期不是砍功能；愿景保留，用 §6 的非目标和本节试金石保护焦点。

## 9. 实现记录（非规范性）

本文的实现、门禁、digest 与限制记录在 memory：

- A2 Domain/ExecutionScope/Boundary 运行时：[a2-closeout](rhetsim-dev-platform:docs/memory/a2-closeout.md)
- A5 横切能力 / A6 证据门禁：[a5-closeout](rhetsim-dev-platform:docs/memory/a5-closeout.md)、
  [a6-closeout](rhetsim-dev-platform:docs/memory/a6-closeout.md)
- A7.2 IP 库与控制面：[a7-ip-package](rhetsim-dev-platform:docs/memory/a7-ip-package.md)
- A7.3a 动态拓扑：[a7-dynamic-topology](rhetsim-dev-platform:docs/memory/a7-dynamic-topology.md)
- A7.3b 外部边界：[a7-external-boundaries](rhetsim-dev-platform:docs/memory/a7-external-boundaries.md)
- A7.4a/A7.4b slot 资源绑定与 guest hotplug：
  [a7-slot-resources](rhetsim-dev-platform:docs/memory/a7-slot-resources.md)、
  [a7-guest-hotplug](rhetsim-dev-platform:docs/memory/a7-guest-hotplug.md)

注：dev-platform 的 `workspace/instances/<name>/run/lock` 是构建实例锁，
不等同于这里的实例生命周期。
