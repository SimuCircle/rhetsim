# 模拟器控制流：Request / MachineProvider / execute

> 状态：设计决策 · 2026-12-10
>
> 本文定义从命令行到运行的公共控制流及其源码职责映射。
> 产品面的场景/实例/monitor 见 `docs/architecture/platform-model.md`；
> Domain/Scope/Boundary 语义见 `docs/architecture/domain-execution-boundary-contract.md`；
> x86 启动/拓扑决策见 `docs/design/x86-kvm.md`。

## 1. 目标

把“命令行传什么 → 解析 → 执行”收敛成一条公共流程：

```text
argv
  → ParsedArgs（options.toml 驱动）
  → Request
  → MachineProvider / ManifestSource
  → Manifest
  → execute
```

原则：

- **命令是模式**（quick / manifest / scenario / inspect），不是 machine。
- **machine 是配置/Provider**，不是公共流程里的 `if`。
- **Manifest 是组合的唯一事实源**；quick、layered manifest、scenario 只是
  Manifest 的不同来源。
- **执行后端由 Manifest/ComponentClass 决定**，不由 machine 名字决定。
- 新增 machine 或组件不修改 CLI 公共流程。

## 2. Request

`ParsedArgs` 只负责按 `options.toml` 解析选项；随后转换成与 CLI 语法无关的
Request：

```rust
pub enum Request {
    /// QEMU 风格参数：选择一个 machine provider，再叠加覆盖项。
    Quick { machine: MachineRef, overrides: Box<Overrides> },
    /// 直接加载 author/expanded manifest。
    Manifest { path: PathBuf, overrides: Box<Overrides> },
    /// 场景文件：manifest + 可选 scenario 元数据。
    Scenario { path: PathBuf, overrides: Box<Overrides> },
    /// 只读检查：print/list/flatten/schema 等。
    Inspect { source: ManifestSource, action: InspectAction },
}

pub enum ManifestSource {
    Quick { machine: MachineRef, overrides: Box<Overrides> },
    File(PathBuf),
    Scenario(PathBuf),
}
```

`Overrides` 是 quick/CLI 参数对 machine 默认值的覆盖，包含 CPU、内存、SMP、
固件/内核/initrd/DTB/append、virtio-blk、backend、fidelity，以及 provider
解释的 machine-specific 字段（如 x86 选项）。

`ManifestSource::resolve` 统一完成来源加载：

- Quick → 解析 provider 并调用 `build()`，得到 author manifest；
- File → 加载 flat/layered/expanded manifest；
- Scenario → 通过 `ScenarioProvider` 加载 manifest 与可选
  `[scenario]`/`[scenario.run]` 元数据；
- Inspect 与运行共享同一个解析结果。

## 3. MachineProvider

machine 的默认值（units、buses、CPU、地址、DTB、boot）由 Provider 提供：

```rust
pub trait MachineProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn aliases(&self) -> &'static [&'static str] { &[] }
    fn description(&self) -> &'static str { "" }
    fn default_cpu(&self) -> Option<&'static str> { None }
    /// 产出 author manifest；不实例化、不执行。
    fn build(&self, overrides: &Overrides) -> RhetResult<Manifest>;
    /// 可选的 machine 预置 DTB 字节（与 manifest 模式共享同一机器配置）。
    fn boot_dtb(&self) -> Option<&'static [u8]> { None }
    /// quick 模式是否按 manifest 准备/校验 DTB。
    fn prepares_dtb(&self) -> bool { false }
    /// 检查/打印处理后校验 quick 启动资产。
    fn validate_quick_boot(&self, manifest: &Manifest) -> Result<(), String> { Ok(()) }
}
```

`MachineRegistry` 维护 canonical name 与别名，重复注册报错；`--list-machines`
从注册表生成发现信息。每个 Provider 可以：

- 引用 `platforms/cpu/<machine>` 的声明式 machine；
- 或是一个很小的 preset（例如 quick mode 的最小 units），但 preset 也只
  产出 `Manifest`，不做执行；
- scenario provider 走同一套 `ScenarioProvider` + Request 路径。

`riscv-virt`、`canmv-k230`、`visionfive2`、`x86-kvm` 等
是 peer；公共流程不按 machine 名字分支。

## 4. execute 与执行后端

所有 Manifest 来源最终进入同一个 `execute`：

```text
Manifest（+ RunOptions）
  → 展开/规范化（expander、composite）
  → 校验（validator）
  → Realize：按 ComponentClass 构建 units、Domain、Boundary、Power
  → 选择执行后端
  → 启动/推进/停止，产生日志、timeline、metrics、evidence
  → 返回执行结果；错误和退出码由 CLI 前端统一处理
```

后端的唯一选择依据是 Manifest/CPU class 的声明：

| Manifest 内容 | 后端 |
|---|---|
| `rhetsim-cpu-riscv`，deterministic scope（非启动平台文档） | Deterministic（顺序 quantum 循环） |
| `rhetsim-cpu-riscv`，启动文档 / free-running scope | FreeRunning（MTTCG + PlatformHooks） |
| `rhetsim-cpu-x86`，`backend = "kvm"` | HostDriven（KVM） |
| Passive Domain | 无执行，仅 Boundary 同步 |
| `shared_devices` 执行域 | 使用 provider 域设备视图的独立 scope；FreeRunning 时由共享平台组驱动 |

公共流程不出现 `if machine == ...`，也不出现 `if cpu == ...`；后端由配置
决定。Session/monitor 驱动时复用同一套 Realizer/Scheduler，由
`SchedulerRuntime` 在 step 边界推进并应用命令。

## 5. 源码映射

| 位置 | 职责 |
|---|---|
| `entry/rhetsim-cli/options.toml` + `build.rs` | CLI 选项、help、audience 的单一事实源 |
| `entry/rhetsim-cli/src/cli/args.rs` | `ParsedArgs`；不解析 machine 语义 |
| `entry/rhetsim-cli/src/main.rs` / `lib.rs` | argv → Request；`Inspect` 与 `execute` 分发；统一退出码 |
| `entry/rhetsim-cli/src/quick.rs` | quick flags → `Overrides`；DTB 准备/校验与 boot 资产检查由 provider 能力驱动，不在 CLI 里按 CPU 架构特判 |
| `entry/rhetsim-cli/src/inspect.rs` | 只读检查动作渲染 |
| `entry/rhetsim-cli/src/boot/` | 启动 plan preflight、console、hotplug 动作、power 适配与统一 platform hooks；`platform/attach.rs` 按 catalog `Executable` 角色提取 `Box<dyn Unit>`，经通用 `MachineCoreControl` 应用 JIT/直接内存/辅助镜像/局部核心视图配置，并经 `TimerSource` 驱动时间；`platform/hooks.rs` 负责 hooks/电源生命周期；console 按 `ComponentRole::Console` + `ConsoleIo` 绑定，guest shutdown/reset 通过轮询 `ShutdownSink`（`ExitRequest`）驱动，不依赖具体 CPU/中断类型或 downcast |
| `entry/rhetsim-cli/src/composition/` | catalog/registry 锚点与插件/IP 加载 |
| `simulator/rhetsim-control/src/request.rs` | `Request` / `ManifestSource` / `Overrides` |
| `simulator/rhetsim-control/src/machine_provider.rs` | `MachineProvider` / `MachineRegistry` |
| `simulator/rhetsim-control/src/builtin_presets.rs` | 内置 quick machine providers；x86 quick typed config/拓扑与 boot payload/profile 归一数据在 `rhetsim-manifest::data::{x86_quick,quick_presets}`（含声明式 `quick_presets.toml`） |
| `simulator/rhetsim-control/src/scenario.rs` | scenario 解析与默认值 |
| `simulator/rhetsim-control/src/execute.rs` | Realizer→Scheduler 执行与 Session runtime；`execute/scheduler.rs::SchedulerCore` 被批处理与 `SchedulerRuntime` 共用 |
| `simulator/rhetsim-control/src/free_running.rs` | 通用 FreeRunning scope 组装、`free_running_platform` 与共享设备域的 `FreeRunningPlatformGroup`（独立 scope slice/console、共享 timer/IRQ 与 wake 广播）；按 `ComponentRole::Console`/`ShutdownSink` 与声明顺序发现 console 和 exit sinks |
| `simulator/rhetsim-control/src/manifest_overrides.rs` | 类型化 `BootOverrides` 的 manifest 归一化/unit-bus 注入；通过 catalog 的 `AttachRole` 元数据选择设备类，不判断 kind |
| `simulator/rhetsim-ip` | 本地 IP 包、conformance 门禁与 session 加载 |
| `simulator/rhetsim-manifest` | manifest 文档、expander、validator、loader/view（仅声明数据） |
| `simulator/rhetsim-realizer` | Realizer/Platform（暴露 `SharedServices`，`pipeline.rs` 统一入口）、`boundary_ext/` 按 kind 拆分、boot asset plan/`BootPlan`、boot 资产与 DTB 准备（`BootContext` + 组件 `SystemDescriber` + `DtbOverlay`，辅助镜像经 `load_aux_image`）、scope/power 运行时 |
| `simulator/rhetsim-runtime` | scheduler、boot sequencer、MTTCG 引擎（trait 在 foundation）；`SimClock` 包装共享 `rhetsim_kit::Clock`，由 scheduler 驱动并注入组件构建上下文；已移除空壳 `UnitThread`/`VmExitDispatcher` |
| `components/cpu/rhetsim-cpu-*` | per-arch CPU 组件与执行适配；trait 在 foundation |
| `foundation/rhetsim-plugin*` | 动态插件 ABI、loader 与 Plugin API |

`rhetsim-realizer` 持有 Realizer/Platform 实现与 boot 资产/DTB 准备；
`rhetsim-manifest` 只保留声明数据、展开、校验与 loader。

## 6. 不变量（进 CI）

1. `entry/rhetsim-cli` 的公共流程中禁止出现具体 machine 名字
   （`virt`、`canmv-k230`、`x86-kvm` 等）；只允许出现在 Provider 实现和
   reference manifest 中。
2. 禁止在 `cli/`/`boot/` 手写 argv 解析；选项只来自 `options.toml`。
3. quick、manifest、scenario 必须共享 `execute`；差异只在 Manifest 来源。
4. 设备构造必须经 ComponentClass；CLI/boot 不按 unit kind 直接 `new`。
5. 后端选择只看 Manifest/CPU class 的声明，不看 machine 名字。
6. 新增 machine：新增 Provider 或 reference manifest，不改 CLI 公共流程。
7. 平台通用层禁止具体 CPU/设备 kind 字面量、具体类型、downcast 与架构分支；
   由 `scripts/check-arch-contracts.py --self-test && scripts/check-arch-contracts.py`
   验证（provider 数据模块与 builtin 链接锚点按规则白名单）。

CI/门禁包含相应的 grep 与来源等价检查（dev-platform
`scripts/lib/check_5a_invariants.py`）：覆盖全部 machine provider 名称、
quick/manifest/scenario 共用 `run_document -> execute`、backend 经
`unit.execution_backend()` 声明选择、组件注册 exactly-once 链接与锁
poisoning 策略；该门禁接入 `test sim`、`a6-closeout` 与 CI `source-gates`。
详见 [`runtime-safety.md`](./runtime-safety.md)。

## 7. 相关设计决策

1. `MachineProvider` 注册表：`rhetsim-control`（LAYER / CP-P1）。
2. `rhetsim-platform` → `rhetsim-realizer`（已完成；LAYER）。
3. x86 flat payload：domain boot，不是 unit config（X86-BOOT-A）。
4. scenario 作为 Provider：`ScenarioProvider` 在 control（CP-SC1）。
5. `rhetsim-exec-*`：不建；per-arch adapter 在 CPU 组件（LAYER-REMOVED）。

实现细节（JSON-lines、`scenario.toml` schema、x86 boot family 范围等）见
各自决策文档的“后续扩展”。

## 8. 非目标

- 不在本文定义 monitor 命令表；它按 `docs/architecture/platform-model.md`
  的 audience 模型设计，运行时语义见 `docs/design/control-plane.md`。
- 不在本文定义组件 ABI；见 `docs/architecture/component-kit-abi.md`。
- 不为“目录整齐”迁移文件；每一步都必须对应一条不变量或验收。
